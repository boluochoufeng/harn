//! Schema migrations, foreign keys, STRICT/CHECK constraints, durability, and permissions tests.

use std::path::Path;
use std::sync::Arc;

use harn_protocol::{
    ApprovalAction, ApprovalId, ApprovalRequestedEvent, DriverKind, EnvironmentId, EventPayload,
    EventSeq, FocusCounts, ProviderInstanceId, ThreadStatus, TurnCompletedEvent, TurnId,
    UserMessageEvent, WorkspaceId,
};
use harn_store::{
    EnvironmentKind, EventKind, NewEvent, NewProviderInstance, NewWorkspace, Store, StoreError,
    TursoStore, VcsKind,
};

use crate::common::*;

#[tokio::test]
async fn migrate_is_idempotent_and_bootstraps_local_environment() {
    let temp = TempDbDir::new("migrate");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();

    let envs = store.list_environments().await.unwrap();
    assert_eq!(envs.len(), 1);
    assert_eq!(envs[0].id, EnvironmentId::local());
    assert_eq!(envs[0].kind, EnvironmentKind::Local);
    assert_eq!(envs[0].label, "Local");

    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::ZERO);
    assert_eq!(store.focus_counts().await.unwrap(), FocusCounts::default());

    store.close().await.unwrap();

    // Verify the migration history,
    // journal_mode is WAL, and focus_counts uses partial index idx_threads_focus.
    let (_db, conn) = open_raw_turso(&db_path).await;

    let mut mig_rows = conn
        .query(
            "SELECT version, name FROM schema_migrations ORDER BY version",
            (),
        )
        .await
        .unwrap();
    let first = mig_rows.next().await.unwrap().unwrap();
    assert_eq!(first.get_value(0).unwrap(), turso::Value::Integer(1));
    assert_eq!(
        first.get_value(1).unwrap(),
        turso::Value::Text("0001_init".to_owned())
    );
    assert!(mig_rows.next().await.unwrap().is_none());
    drop(mig_rows);

    let mut wal_rows = conn.query("PRAGMA journal_mode", ()).await.unwrap();
    let wal_row = wal_rows.next().await.unwrap().unwrap();
    assert_eq!(
        wal_row.get_value(0).unwrap(),
        turso::Value::Text("wal".to_owned())
    );
    drop(wal_rows);

    let mut plan_rows = conn
        .query(
            "EXPLAIN QUERY PLAN \
             SELECT status, COUNT(*) FROM threads \
             WHERE status IN ('needs_decision', 'ready', 'error') \
             GROUP BY status",
            (),
        )
        .await
        .unwrap();
    let mut plan_lines = Vec::new();
    while let Some(row) = plan_rows.next().await.unwrap() {
        for idx in 0..row.column_count() {
            if let Ok(turso::Value::Text(text)) = row.get_value(idx) {
                plan_lines.push(text);
            }
        }
    }
    assert!(
        plan_lines
            .iter()
            .any(|line| line.contains("idx_threads_focus")),
        "expected focus_counts query plan to use idx_threads_focus, got: {plan_lines:?}"
    );
}

#[tokio::test]
async fn foreign_key_restrict_set_null_cascade_and_not_found() {
    let temp = TempDbDir::new("fk");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let child_ws_id = WorkspaceId::try_new("ws_child").unwrap();
    store
        .create_workspace(NewWorkspace {
            id: child_ws_id.clone(),
            project_id: seed.project.clone(),
            parent_workspace_id: Some(seed.workspace.clone()),
            name: "child-wt".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/repos/harn/.worktrees/child".to_owned(),
            branch_or_change: "feat/child".to_owned(),
            base_ref: "feat/store".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 1,
            created_at_ms: 1_400,
        })
        .await
        .unwrap();

    let seq = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: "hello".to_owned(),
                context: None,
            }),
            created_at_ms: 1_500,
        })
        .await
        .unwrap();
    assert_eq!(seq, EventSeq::new(1));

    // ON DELETE RESTRICT: provider_instances referenced by threads cannot be deleted.
    let restrict_err = store
        .delete_provider_instance(&seed.provider, 1)
        .await
        .unwrap_err();
    assert!(
        matches!(restrict_err, StoreError::ConstraintViolation { .. }),
        "expected ConstraintViolation for ON DELETE RESTRICT, got: {restrict_err:?}"
    );

    // ON DELETE CASCADE: deleting thread removes its events.
    store.delete_idle_thread(&seed.thread).await.unwrap();
    assert_eq!(
        store.list_events_after(EventSeq::ZERO, 10).await.unwrap(),
        Vec::new()
    );
    assert_eq!(store.get_thread(&seed.thread).await.unwrap(), None);

    // Once unreferenced, provider_instance can be deleted cleanly.
    store
        .delete_provider_instance(&seed.provider, 1)
        .await
        .unwrap();

    // ON DELETE SET NULL: deleting parent workspace clears child's parent_workspace_id.
    store.delete_workspace(&seed.workspace).await.unwrap();
    let remaining_ws = store.list_workspaces(Some(&seed.project)).await.unwrap();
    assert_eq!(remaining_ws.len(), 2);
    assert_eq!(
        remaining_ws
            .iter()
            .find(|ws| ws.id == child_ws_id)
            .unwrap()
            .parent_workspace_id,
        None
    );

    // Deleting missing entities returns StoreError::NotFound.
    assert!(matches!(
        store.delete_idle_thread(&seed.thread).await,
        Err(StoreError::NotFound {
            entity: "thread",
            ..
        })
    ));
    assert!(matches!(
        store.delete_workspace(&seed.workspace).await,
        Err(StoreError::NotFound {
            entity: "workspace",
            ..
        })
    ));
    assert!(matches!(
        store.delete_provider_instance(&seed.provider, 1).await,
        Err(StoreError::NotFound {
            entity: "provider_instance",
            ..
        })
    ));

    store.close().await.unwrap();
}

#[tokio::test]
async fn provider_drivers_round_trip() {
    let temp = TempDbDir::new("provider-drivers");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    for driver_kind in [
        DriverKind::Codex,
        DriverKind::Agy,
        DriverKind::Qwen,
        DriverKind::Cursor,
    ] {
        let instance = store
            .create_provider_instance(NewProviderInstance {
                id: ProviderInstanceId::try_new(format!("prv_{driver_kind}")).unwrap(),
                driver_kind,
                label: driver_kind.to_string(),
                system_prompt: None,
                worker_access: Default::default(),
                isolation: harn_protocol::HomeIsolation::Managed,
                created_at_ms: 1_200,
            })
            .await
            .unwrap();
        assert_eq!(
            store
                .get_provider_instance(&instance.id)
                .await
                .unwrap()
                .as_ref(),
            Some(&instance)
        );
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn provider_instances_enforce_unique_host_default_and_driver_label() {
    let temp = TempDbDir::new("provider-unique");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();

    let codex_default = ProviderInstanceId::try_new("prv_codex_default").unwrap();
    store
        .create_provider_instance(NewProviderInstance {
            id: codex_default.clone(),
            driver_kind: DriverKind::Codex,
            label: "Primary".to_owned(),
            system_prompt: None,
            worker_access: Default::default(),
            isolation: harn_protocol::HomeIsolation::HostDefault,
            created_at_ms: 1_000,
        })
        .await
        .unwrap();

    // Second host_default for the same driver is rejected.
    let dup_default = store
        .create_provider_instance(NewProviderInstance {
            id: ProviderInstanceId::try_new("prv_codex_default_2").unwrap(),
            driver_kind: DriverKind::Codex,
            label: "Secondary".to_owned(),
            system_prompt: None,
            worker_access: Default::default(),
            isolation: harn_protocol::HomeIsolation::HostDefault,
            created_at_ms: 1_100,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        dup_default,
        StoreError::ConstraintViolation { .. }
    ));

    // Case-insensitive duplicate label for the same driver is rejected.
    let dup_label = store
        .create_provider_instance(NewProviderInstance {
            id: ProviderInstanceId::try_new("prv_codex_iso_dup").unwrap(),
            driver_kind: DriverKind::Codex,
            label: "primary".to_owned(),
            system_prompt: None,
            worker_access: Default::default(),
            isolation: harn_protocol::HomeIsolation::Managed,
            created_at_ms: 1_200,
        })
        .await
        .unwrap_err();
    assert!(matches!(dup_label, StoreError::ConstraintViolation { .. }));

    // Multiple isolated accounts with distinct labels on the same driver are allowed.
    for (id, label) in [("prv_codex_iso_1", "Work"), ("prv_codex_iso_2", "Personal")] {
        store
            .create_provider_instance(NewProviderInstance {
                id: ProviderInstanceId::try_new(id).unwrap(),
                driver_kind: DriverKind::Codex,
                label: label.to_owned(),
                system_prompt: None,
                worker_access: Default::default(),
                isolation: harn_protocol::HomeIsolation::Managed,
                created_at_ms: 1_300,
            })
            .await
            .unwrap();
    }

    // Same label and host_default on a different driver are allowed.
    store
        .create_provider_instance(NewProviderInstance {
            id: ProviderInstanceId::try_new("prv_agy_default").unwrap(),
            driver_kind: DriverKind::Agy,
            label: "Primary".to_owned(),
            system_prompt: None,
            worker_access: Default::default(),
            isolation: harn_protocol::HomeIsolation::HostDefault,
            created_at_ms: 1_400,
        })
        .await
        .unwrap();

    // Deleting the host_default instance lets a new one be created.
    store
        .delete_provider_instance(&codex_default, 1)
        .await
        .unwrap();
    store
        .create_provider_instance(NewProviderInstance {
            id: ProviderInstanceId::try_new("prv_codex_default_new").unwrap(),
            driver_kind: DriverKind::Codex,
            label: "Primary".to_owned(),
            system_prompt: None,
            worker_access: Default::default(),
            isolation: harn_protocol::HomeIsolation::HostDefault,
            created_at_ms: 1_500,
        })
        .await
        .unwrap();

    store.close().await.unwrap();
}

#[tokio::test]
async fn schema_strict_and_check_constraints_reject_invalid_writes() {
    let temp = TempDbDir::new("strict-check");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    store.close().await.unwrap();

    let (db, conn) = open_raw_turso(&db_path).await;

    // STRICT rejects TEXT in INTEGER column.
    let strict_err = conn
        .execute(
            "INSERT INTO events (thread_id, turn_id, kind, payload_json, created_at_ms) \
             VALUES (?1, NULL, 'user_message', '{}', 'not_an_integer')",
            [seed.thread.as_str()],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(strict_err, turso::Error::Constraint(_)),
        "expected STRICT constraint error, got: {strict_err:?}"
    );

    // CHECK rejects invalid provider_instances.driver_kind.
    for unsupported in ["acp", "claude"] {
        let bad_driver_err = conn
            .execute(
                "INSERT INTO provider_instances \
                 (id, driver_kind, label, created_at_ms, updated_at_ms) \
                 VALUES ('prv_bad', ?1, 'Unsupported', 1, 1)",
                [unsupported],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(bad_driver_err, turso::Error::Constraint(_)),
            "expected CHECK error on driver_kind, got: {bad_driver_err:?}"
        );
    }

    // CHECK rejects invalid threads.status.
    let bad_status_err = conn
        .execute(
            "INSERT INTO threads \
             (id, workspace_id, provider_instance_id, model_id, permission_mode, title, status, \
              created_at_ms, updated_at_ms) \
             VALUES ('thr_bad', ?1, ?2, 'm', 'ask', 't', 'paused', 1, 1)",
            [seed.workspace.as_str(), seed.provider.as_str()],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(bad_status_err, turso::Error::Constraint(_)),
        "expected CHECK error on threads.status, got: {bad_status_err:?}"
    );

    conn.execute(
        "INSERT INTO diff_annotations \
         (id, workspace_id, file_path, side, scope, start_line, end_line, hunk_fingerprint, \
          anchor_json, body_md, status, created_at_ms, updated_at_ms) \
         VALUES ('note', ?1, 'src.rs', 'new', 'working_tree', 1, 1, 'fp', '{}', 'body', 'open', 1, 1)",
        [seed.workspace.as_str()],
    )
    .await
    .unwrap();
    let mut rows = conn
        .query("SELECT revision FROM diff_annotations", ())
        .await
        .unwrap();
    assert_eq!(
        rows.next().await.unwrap().unwrap().get_value(0).unwrap(),
        turso::Value::Integer(1)
    );
    drop(rows);
    for revision in ["0", "NULL"] {
        let sql = format!("UPDATE diff_annotations SET revision = {revision}");
        assert!(
            matches!(
                conn.execute(&sql, ()).await,
                Err(turso::Error::Constraint(_))
            ),
            "{sql}"
        );
    }

    for (state, seq) in [
        ("launching", "1"),
        ("not_committed", "1"),
        ("persisted", "NULL"),
        ("sent", "0"),
        ("uncertain", "-1"),
        ("released", "NULL"),
    ] {
        let sql = format!(
            "INSERT INTO annotation_batch_receipts VALUES ('id','ws','thread','fp','[]','{state}','turn',{seq},1,1)"
        );
        assert!(
            matches!(
                conn.execute(&sql, ()).await,
                Err(turso::Error::Constraint(_))
            ),
            "{sql}"
        );
    }
    let mut rows = conn.query(
        "SELECT 1 FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'annotation_batch_receipts' \
         AND name = 'idx_ann_batch_receipts_active'",
        (),
    ).await.unwrap();
    assert!(rows.next().await.unwrap().is_some());
    drop(rows);

    // `events.kind` is validated by Rust's `EventKind` parser at read boundaries rather than a
    // hard-coded SQL CHECK enum, so corrupted rows surface as `StoreError::CorruptedData`.
    conn.execute(
        "INSERT INTO events (thread_id, turn_id, kind, payload_json, created_at_ms) \
         VALUES (?1, NULL, 'bogus_event', '{}', 1)",
        [seed.thread.as_str()],
    )
    .await
    .unwrap();
    drop(conn);
    drop(db);

    let store = TursoStore::open(&db_path).await.unwrap();
    let corrupt_err = store
        .list_thread_events(&seed.thread, None, 10)
        .await
        .unwrap_err();
    assert!(
        matches!(
            corrupt_err,
            StoreError::CorruptedData {
                location: "events.kind",
                ..
            }
        ),
        "expected CorruptedData on events.kind, got: {corrupt_err:?}"
    );
    store.close().await.unwrap();
}

#[cfg(unix)]
fn assert_unix_db_permissions(parent_dir: &Path, db_path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let db_mode = std::fs::metadata(db_path)
        .expect("state.db metadata should be readable")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        db_mode, 0o600,
        "expected state.db mode 0o600, got {db_mode:#o}"
    );
    let dir_mode = std::fs::metadata(parent_dir)
        .expect("parent dir metadata should be readable")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        dir_mode, 0o700,
        "expected created parent dir mode 0o700, got {dir_mode:#o}"
    );
}

#[tokio::test]
async fn reopen_preserves_state_and_unix_file_permissions() {
    let temp = TempDbDir::new("reopen");
    let db_path = temp.db_path();
    let parent_dir = db_path.parent().unwrap().to_path_buf();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let turn_id = TurnId::try_new("trn_persist").unwrap();
    let approval_id = ApprovalId::try_new("apr_persist").unwrap();
    let running = ThreadStatus::Running {
        turn_id: turn_id.clone(),
    };
    let needs_decision = ThreadStatus::NeedsDecision {
        turn_id: turn_id.clone(),
        approval_id: approval_id.clone(),
    };
    store
        .transition_thread_status(None, &seed.thread, &ThreadStatus::Idle, running.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(None, &seed.thread, &running, needs_decision.clone())
        .await
        .unwrap();

    let seq = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(turn_id),
            payload: EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                approval_id: approval_id.clone(),
                tool_call_id: None,
                action: ApprovalAction::CommandExecution {
                    command: "git push".to_owned(),
                    cwd: None,
                    reason: None,
                },
                options: Vec::new(),
                auto_review: None,
            }),
            created_at_ms: 4_000,
        })
        .await
        .unwrap();
    assert_eq!(seq, EventSeq::new(1));
    store.close().await.unwrap();

    #[cfg(unix)]
    assert_unix_db_permissions(&parent_dir, &db_path);

    let reopened = TursoStore::open(&db_path).await.unwrap();
    let local_env = EnvironmentId::local();
    assert_eq!(reopened.list_projects(None).await.unwrap().len(), 1);
    assert_eq!(
        reopened
            .list_projects(Some(&local_env))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(reopened.list_workspaces(None).await.unwrap().len(), 2);
    assert_eq!(
        reopened
            .list_workspaces(Some(&seed.project))
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(reopened.list_provider_instances().await.unwrap().len(), 1);
    assert_eq!(reopened.list_threads(None).await.unwrap().len(), 1);
    let thread = reopened.get_thread(&seed.thread).await.unwrap().unwrap();
    assert_eq!(thread.status, needs_decision);
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(1));
    assert_eq!(
        reopened.focus_counts().await.unwrap(),
        FocusCounts {
            needs_decision: 1,
            ready: 0,
            error: 0,
        }
    );
    let events = reopened
        .list_events_after(EventSeq::ZERO, 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind(), EventKind::ApprovalRequested);
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn object_safe_arc_dyn_store_and_non_blocking_drop() {
    let temp = TempDbDir::new("dyn-store");
    let db_path = temp.root().join("dyn.db");

    let store: Arc<dyn Store> = Arc::new(TursoStore::open(&db_path).await.unwrap());
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(store.as_ref()).await;

    let turn_id = TurnId::try_new("trn_dyn").unwrap();
    store
        .transition_thread_status(
            None,
            &seed.thread,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: turn_id.clone(),
            },
        )
        .await
        .unwrap();
    store
        .transition_thread_status(
            None,
            &seed.thread,
            &ThreadStatus::Running {
                turn_id: turn_id.clone(),
            },
            ThreadStatus::Ready,
        )
        .await
        .unwrap();

    let seq = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(turn_id.clone()),
            payload: EventPayload::TurnCompleted(TurnCompletedEvent {
                turn_id,
                duration_ms: None,
            }),
            created_at_ms: 5_000,
        })
        .await
        .unwrap();
    assert_eq!(seq, EventSeq::new(1));
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(1));
    assert_eq!(
        store.focus_counts().await.unwrap(),
        FocusCounts {
            needs_decision: 0,
            ready: 1,
            error: 0,
        }
    );
    assert_eq!(
        store
            .list_threads(Some(&seed.workspace))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store.list_events_after(EventSeq::ZERO, 0).await.unwrap(),
        Vec::new()
    );

    // Dropping Arc<dyn Store> without explicit close() must be non-blocking and panic-free.
    drop(store);
}
