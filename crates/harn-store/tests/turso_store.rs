//! Integration tests for `harn-store` covering migrations, schema constraints,
//! thread state-machine CAS, concurrency, lossy UTF-8 round-trip, durability, and object safety.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use harn_protocol::{
    AgentActivity, AgentActivityEvent, AnnotationId, AnnotationStatus, AnnotationTransitionActor,
    ApprovalAction, ApprovalId, ApprovalRequestedEvent, AssistantMessageEvent,
    ContextCompactionPhase, DiffScope, DiffSide, DriverKind, EnvironmentId, ErrorEvent,
    EventPayload, EventSeq, FocusCounts, PlanUpdatedEvent, ProjectId, ProviderInstanceId, ThreadId,
    ThreadStatus, ToolCallKind, ToolCallStatus, ToolResultEvent, TurnCompletedEvent, TurnId,
    UsageReport, UsageReportedEvent, UsageScope, UserMessageEvent, WorkspaceId,
};
use harn_store::{
    AnnotationPatch, EnvironmentKind, EventKind, NewAnnotation, NewEvent, NewProject,
    NewProviderInstance, NewThread, NewWorkspace, Store, StoreError, ThreadTransitionCommit,
    TursoStore, VcsKind,
};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDbDir {
    root: PathBuf,
}

impl TempDbDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("harn-store-{label}-{pid}-{nanos}-{seq}"));
        std::fs::create_dir_all(&root).expect("temp test directory should be created");
        Self { root }
    }

    fn db_path(&self) -> PathBuf {
        self.root.join("nested").join("state.db")
    }

    fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempDbDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct SeedFixture {
    project: ProjectId,
    workspace: WorkspaceId,
    provider: ProviderInstanceId,
    thread: ThreadId,
}

async fn seed_minimal_chain(store: &dyn Store) -> SeedFixture {
    let project = ProjectId::try_new("prj_1").expect("static fixture project id is valid");
    let workspace = WorkspaceId::try_new("ws_1").expect("static fixture workspace id is valid");
    let provider =
        ProviderInstanceId::try_new("prv_1").expect("static fixture provider id is valid");
    let thread = ThreadId::try_new("thr_1").expect("static fixture thread id is valid");

    store
        .create_project(NewProject {
            id: project.clone(),
            environment_id: EnvironmentId::local(),
            name: "harn".to_owned(),
            root_path: "/repos/harn".to_owned(),
            default_base_ref: "master".to_owned(),
            shared_config_json: "{}".to_owned(),
            created_at_ms: 1_000,
        })
        .await
        .expect("fixture project should insert");

    store
        .create_workspace(NewWorkspace {
            id: workspace.clone(),
            project_id: project.clone(),
            parent_workspace_id: None,
            name: "main".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/repos/harn/.worktrees/main".to_owned(),
            branch_or_change: "feat/store".to_owned(),
            base_ref: "master".to_owned(),
            preview_port: Some(5173),
            memory_limit_mb: Some(2048),
            sort_order: 0,
            created_at_ms: 1_100,
        })
        .await
        .expect("fixture workspace should insert");

    store
        .create_provider_instance(NewProviderInstance {
            id: provider.clone(),
            driver_kind: DriverKind::Codex,
            label: "Codex Primary".to_owned(),
            isolated_home_dir: Some("/home/harn/.harn/homes/codex-1".to_owned()),
            created_at_ms: 1_200,
        })
        .await
        .expect("fixture provider instance should insert");

    store
        .create_thread(NewThread {
            id: thread.clone(),
            workspace_id: workspace.clone(),
            parent_thread_id: None,
            provider_instance_id: provider.clone(),
            model_id: Some("gpt-5-codex".to_owned()),
            permission_mode: Some("ask".to_owned()),
            provider_session_id: None,
            title: "Implement harn-store".to_owned(),
            created_at_ms: 1_300,
        })
        .await
        .expect("fixture thread should insert");

    SeedFixture {
        project,
        workspace,
        provider,
        thread,
    }
}

async fn seed_focus_buckets(store: &dyn Store, seed: &SeedFixture) -> FocusCounts {
    let thr_ready = ThreadId::try_new("thr_ready").expect("static fixture id is valid");
    let thr_error = ThreadId::try_new("thr_error").expect("static fixture id is valid");
    for (tid, title) in [(&thr_ready, "Ready thread"), (&thr_error, "Error thread")] {
        store
            .create_thread(NewThread {
                id: tid.clone(),
                workspace_id: seed.workspace.clone(),
                parent_thread_id: None,
                provider_instance_id: seed.provider.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("ask".to_owned()),
                provider_session_id: None,
                title: title.to_owned(),
                created_at_ms: 1_350,
            })
            .await
            .expect("focus bucket thread should insert");
    }

    let turn_needs_decision = TurnId::try_new("trn_nd").expect("static fixture id is valid");
    store
        .transition_thread_status(
            &seed.thread,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: turn_needs_decision.clone(),
            },
        )
        .await
        .expect("idle -> running should succeed");
    store
        .transition_thread_status(
            &seed.thread,
            &ThreadStatus::Running {
                turn_id: turn_needs_decision.clone(),
            },
            ThreadStatus::NeedsDecision {
                turn_id: turn_needs_decision,
                approval_id: ApprovalId::try_new("apr_nd").expect("static fixture id is valid"),
            },
        )
        .await
        .expect("running -> needs_decision should succeed");

    let turn_ready = TurnId::try_new("trn_rd").expect("static fixture id is valid");
    store
        .transition_thread_status(
            &thr_ready,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: turn_ready.clone(),
            },
        )
        .await
        .expect("idle -> running should succeed");
    store
        .transition_thread_status(
            &thr_ready,
            &ThreadStatus::Running {
                turn_id: turn_ready,
            },
            ThreadStatus::Ready,
        )
        .await
        .expect("running -> ready should succeed");

    let turn_error = TurnId::try_new("trn_err").expect("static fixture id is valid");
    store
        .transition_thread_status(
            &thr_error,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: turn_error.clone(),
            },
        )
        .await
        .expect("idle -> running should succeed");
    store
        .transition_thread_status(
            &thr_error,
            &ThreadStatus::Running {
                turn_id: turn_error,
            },
            ThreadStatus::Error {
                code: "cgroup_oom".to_owned(),
                message: "memory limit exceeded".to_owned(),
            },
        )
        .await
        .expect("running -> error should succeed");

    FocusCounts {
        needs_decision: 1,
        ready: 1,
        error: 1,
    }
}

async fn open_raw_turso(db_path: &Path) -> (turso::Database, turso::Connection) {
    let path_str = db_path
        .to_str()
        .expect("temp database path should be valid UTF-8");
    let db = turso::Builder::new_local(path_str)
        .build()
        .await
        .expect("raw turso database should open");
    let conn = db.connect().expect("raw turso connection should open");
    conn.pragma_update("foreign_keys", "ON")
        .await
        .expect("foreign_keys pragma should succeed");
    conn.pragma_update("busy_timeout", 5_000_u64)
        .await
        .expect("busy_timeout pragma should succeed");
    (db, conn)
}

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
        .delete_provider_instance(&seed.provider)
        .await
        .unwrap_err();
    assert!(
        matches!(restrict_err, StoreError::ConstraintViolation { .. }),
        "expected ConstraintViolation for ON DELETE RESTRICT, got: {restrict_err:?}"
    );

    // ON DELETE CASCADE: deleting thread removes its events.
    store.delete_thread(&seed.thread).await.unwrap();
    assert_eq!(
        store.list_events_after(EventSeq::ZERO, 10).await.unwrap(),
        Vec::new()
    );
    assert_eq!(store.get_thread(&seed.thread).await.unwrap(), None);

    // Once unreferenced, provider_instance can be deleted cleanly.
    store
        .delete_provider_instance(&seed.provider)
        .await
        .unwrap();

    // ON DELETE SET NULL: deleting parent workspace clears child's parent_workspace_id.
    store.delete_workspace(&seed.workspace).await.unwrap();
    let remaining_ws = store.list_workspaces(Some(&seed.project)).await.unwrap();
    assert_eq!(remaining_ws.len(), 1);
    assert_eq!(remaining_ws[0].id, child_ws_id);
    assert_eq!(remaining_ws[0].parent_workspace_id, None);

    // Deleting missing entities returns StoreError::NotFound.
    assert!(matches!(
        store.delete_thread(&seed.thread).await,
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
        store.delete_provider_instance(&seed.provider).await,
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
                isolated_home_dir: Some(format!("/home/{driver_kind}")),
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

#[tokio::test]
async fn thread_status_state_machine_valid_paths_and_focus_counts() {
    let temp = TempDbDir::new("sm-valid");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let tid = &seed.thread;

    let turn_1 = TurnId::try_new("trn_1").unwrap();
    let turn_2 = TurnId::try_new("trn_2").unwrap();
    let turn_3 = TurnId::try_new("trn_3").unwrap();
    let turn_4 = TurnId::try_new("trn_4").unwrap();
    let approval_1 = ApprovalId::try_new("apr_1").unwrap();
    let approval_2 = ApprovalId::try_new("apr_2").unwrap();

    let running_1 = ThreadStatus::Running {
        turn_id: turn_1.clone(),
    };
    let needs_1 = ThreadStatus::NeedsDecision {
        turn_id: turn_1,
        approval_id: approval_1,
    };
    let running_2 = ThreadStatus::Running { turn_id: turn_2 };
    let errored = ThreadStatus::Error {
        code: "rate_limited".to_owned(),
        message: "retry after 30s".to_owned(),
    };
    let running_3 = ThreadStatus::Running {
        turn_id: turn_3.clone(),
    };
    let needs_3 = ThreadStatus::NeedsDecision {
        turn_id: turn_3,
        approval_id: approval_2,
    };
    let running_4 = ThreadStatus::Running { turn_id: turn_4 };

    let zero = FocusCounts::default();
    let nd = FocusCounts {
        needs_decision: 1,
        ready: 0,
        error: 0,
    };
    let rdy = FocusCounts {
        needs_decision: 0,
        ready: 1,
        error: 0,
    };
    let err = FocusCounts {
        needs_decision: 0,
        ready: 0,
        error: 1,
    };

    // Covers all valid §3.1/§3.2 edges:
    // idle -> running -> needs_decision -> running -> ready -> idle
    // idle -> running -> error -> running -> needs_decision -> idle
    // idle -> running -> ready -> running -> error -> idle
    let steps = [
        (ThreadStatus::Idle, running_1.clone(), zero),
        (running_1.clone(), needs_1.clone(), nd),
        (needs_1, running_1.clone(), zero),
        (running_1, ThreadStatus::Ready, rdy),
        (ThreadStatus::Ready, ThreadStatus::Idle, zero),
        (ThreadStatus::Idle, running_2.clone(), zero),
        (running_2, errored.clone(), err),
        (errored.clone(), running_3.clone(), zero),
        (running_3, needs_3.clone(), nd),
        (needs_3, ThreadStatus::Idle, zero),
        (ThreadStatus::Idle, running_4.clone(), zero),
        (running_4.clone(), ThreadStatus::Ready, rdy),
        (ThreadStatus::Ready, running_4.clone(), zero),
        (running_4, errored.clone(), err),
        (errored, ThreadStatus::Idle, zero),
    ];

    for (expected, next, expected_focus) in steps {
        store
            .transition_thread_status(tid, &expected, next.clone())
            .await
            .unwrap();
        assert_eq!(store.get_thread(tid).await.unwrap().unwrap().status, next);
        assert_eq!(store.focus_counts().await.unwrap(), expected_focus);
    }

    store.close().await.unwrap();
}

#[tokio::test]
async fn thread_status_rejects_invalid_transitions_cas_and_missing_thread() {
    let temp = TempDbDir::new("sm-invalid");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let tid = &seed.thread;

    let turn_1 = TurnId::try_new("trn_1").unwrap();
    let turn_2 = TurnId::try_new("trn_2").unwrap();
    let approval_1 = ApprovalId::try_new("apr_1").unwrap();
    let running_1 = ThreadStatus::Running {
        turn_id: turn_1.clone(),
    };

    // Missing thread must return StoreError::NotFound (distinct from InvalidStateTransition).
    let missing_tid = ThreadId::try_new("thr_missing").unwrap();
    assert!(matches!(
        store
            .transition_thread_status(&missing_tid, &ThreadStatus::Idle, running_1.clone())
            .await,
        Err(StoreError::NotFound {
            entity: "thread",
            ..
        })
    ));

    // Illegal from idle: idle -> ready.
    assert!(matches!(
        store
            .transition_thread_status(tid, &ThreadStatus::Idle, ThreadStatus::Ready)
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    store
        .transition_thread_status(tid, &ThreadStatus::Idle, running_1.clone())
        .await
        .unwrap();

    // Reject running -> running concurrent double-write.
    assert!(matches!(
        store
            .transition_thread_status(
                tid,
                &running_1,
                ThreadStatus::Running {
                    turn_id: turn_2.clone(),
                },
            )
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Reject stale CAS expected state where BOTH Ready -> Idle and Running -> Idle are legal
    // under the transition matrix, proving rejection comes from CAS comparison itself.
    assert!(matches!(
        store
            .transition_thread_status(tid, &ThreadStatus::Ready, ThreadStatus::Idle)
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Reject CAS mismatch on inner turn_id within the same variant.
    assert!(matches!(
        store
            .transition_thread_status(
                tid,
                &ThreadStatus::Running {
                    turn_id: turn_2.clone(),
                },
                ThreadStatus::Ready,
            )
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Reject running -> needs_decision with a different turn_id.
    assert!(matches!(
        store
            .transition_thread_status(
                tid,
                &running_1,
                ThreadStatus::NeedsDecision {
                    turn_id: turn_2,
                    approval_id: approval_1.clone(),
                },
            )
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Reject needs_decision -> ready directly.
    let needs_1 = ThreadStatus::NeedsDecision {
        turn_id: turn_1,
        approval_id: approval_1,
    };
    store
        .transition_thread_status(tid, &running_1, needs_1.clone())
        .await
        .unwrap();
    assert!(matches!(
        store
            .transition_thread_status(tid, &needs_1, ThreadStatus::Ready)
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    store.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_cas_race_allows_exactly_one_winner() {
    let temp = TempDbDir::new("cas-race");
    let db_path = temp.db_path();

    let store = Arc::new(TursoStore::open(&db_path).await.unwrap());
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(store.as_ref()).await;

    let turn_a = TurnId::try_new("trn_race_a").unwrap();
    let turn_b = TurnId::try_new("trn_race_b").unwrap();
    let next_a = ThreadStatus::Running { turn_id: turn_a };
    let next_b = ThreadStatus::Running { turn_id: turn_b };

    let (res_a, res_b) = tokio::join!(
        store.transition_thread_status(&seed.thread, &ThreadStatus::Idle, next_a.clone()),
        store.transition_thread_status(&seed.thread, &ThreadStatus::Idle, next_b.clone()),
    );

    let winner = match (res_a, res_b) {
        (Ok(()), Err(StoreError::InvalidStateTransition { .. })) => next_a,
        (Err(StoreError::InvalidStateTransition { .. }), Ok(())) => next_b,
        other => {
            panic!("expected exactly one CAS winner and one InvalidStateTransition, got {other:?}")
        }
    };
    assert_eq!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .status,
        winner
    );

    let owned_store = Arc::into_inner(store).expect("no other Arc clones exist");
    owned_store.close().await.unwrap();
}

#[tokio::test]
async fn event_seq_never_reuses_after_cascade_delete_and_reopen() {
    let temp = TempDbDir::new("seq-monotonic");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let seq1 = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                text: "first".to_owned(),
                context: None,
            }),
            created_at_ms: 2_000,
        })
        .await
        .unwrap();
    assert_eq!(seq1, EventSeq::new(1));
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(1));

    // Deleting the thread cascades its event row, leaving events empty,
    // yet latest_event_seq must not regress below 1.
    store.delete_thread(&seed.thread).await.unwrap();
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(1));
    store.close().await.unwrap();

    // Reopen and append on a new thread: cursor must advance to 2, not reuse 1.
    let reopened = TursoStore::open(&db_path).await.unwrap();
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(1));

    // A failing FK insert must roll back without advancing the sequence counter.
    let missing_thread = ThreadId::try_new("thr_nonexistent").unwrap();
    let fk_err = reopened
        .append_event(NewEvent {
            thread_id: missing_thread,
            turn_id: None,
            payload: EventPayload::Error(ErrorEvent {
                code: "missing".to_owned(),
                message: "thread not found".to_owned(),
                transient: false,
                additional_details: None,
                reset_at_ms: None,
                limit_mb: None,
                install_hint: None,
            }),
            created_at_ms: 2_100,
        })
        .await
        .unwrap_err();
    assert!(matches!(fk_err, StoreError::ConstraintViolation { .. }));
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(1));

    let thread2 = ThreadId::try_new("thr_after_delete").unwrap();
    reopened
        .create_thread(NewThread {
            id: thread2.clone(),
            workspace_id: seed.workspace.clone(),
            parent_thread_id: None,
            provider_instance_id: seed.provider.clone(),
            model_id: Some("gpt-5-codex".to_owned()),
            permission_mode: Some("ask".to_owned()),
            provider_session_id: None,
            title: "After cascade delete".to_owned(),
            created_at_ms: 2_200,
        })
        .await
        .unwrap();

    let seq2 = reopened
        .append_event(NewEvent {
            thread_id: thread2.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                text: "second".to_owned(),
                context: None,
            }),
            created_at_ms: 2_300,
        })
        .await
        .unwrap();
    assert_eq!(seq2, EventSeq::new(2));
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(2));

    // A client reconnecting from cursor 1 must observe the newly appended event.
    let replayed = reopened
        .list_events_after(EventSeq::new(1), 10)
        .await
        .unwrap();
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].seq, EventSeq::new(2));
    assert_eq!(replayed[0].thread_id, thread2);

    reopened.close().await.unwrap();
}

#[tokio::test]
async fn thread_status_five_column_hygiene_and_corrupted_data_detection() {
    let temp = TempDbDir::new("sm-hygiene");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let tid = &seed.thread;

    let turn_1 = TurnId::try_new("trn_1").unwrap();
    let running_1 = ThreadStatus::Running {
        turn_id: turn_1.clone(),
    };
    let needs_1 = ThreadStatus::NeedsDecision {
        turn_id: turn_1,
        approval_id: ApprovalId::try_new("apr_1").unwrap(),
    };
    let errored = ThreadStatus::Error {
        code: "rate_limited".to_owned(),
        message: "retry".to_owned(),
    };

    // Exercise needs_decision -> running -> error -> idle so every companion column is written
    // and then cleared back to NULL.
    store
        .transition_thread_status(tid, &ThreadStatus::Idle, running_1.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(tid, &running_1, needs_1.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(tid, &needs_1, running_1.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(tid, &running_1, errored.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(tid, &errored, ThreadStatus::Idle)
        .await
        .unwrap();
    store.close().await.unwrap();

    // Verify all 4 companion status columns are literally SQL NULL when status='idle'.
    let (raw_db, conn) = open_raw_turso(&db_path).await;
    let mut rows = conn
        .query(
            "SELECT status, active_turn_id, pending_approval_id, error_code, error_message \
             FROM threads WHERE id = ?1",
            [tid.as_str()],
        )
        .await
        .unwrap();
    let row = rows.next().await.unwrap().unwrap();
    assert_eq!(
        row.get_value(0).unwrap(),
        turso::Value::Text("idle".to_owned())
    );
    assert_eq!(row.get_value(1).unwrap(), turso::Value::Null);
    assert_eq!(row.get_value(2).unwrap(), turso::Value::Null);
    assert_eq!(row.get_value(3).unwrap(), turso::Value::Null);
    assert_eq!(row.get_value(4).unwrap(), turso::Value::Null);
    drop(rows);

    // Corrupt a persisted row (status='running' with NULL active_turn_id) and confirm
    // TursoStore surfaces StoreError::CorruptedData instead of panicking.
    conn.execute(
        "UPDATE threads SET status = 'running', active_turn_id = NULL WHERE id = ?1",
        [tid.as_str()],
    )
    .await
    .unwrap();
    drop(conn);
    drop(raw_db);

    let reopened = TursoStore::open(&db_path).await.unwrap();
    let corrupted = reopened.get_thread(tid).await.unwrap_err();
    assert!(
        matches!(corrupted, StoreError::CorruptedData { .. }),
        "expected CorruptedData on inconsistent status columns, got: {corrupted:?}"
    );
    reopened.close().await.unwrap();
}

async fn assert_all_events_paginated(store: &dyn Store, expected_total: usize) {
    let mut cursor = EventSeq::ZERO;
    let mut fetched = 0usize;
    loop {
        let page = store
            .list_events_after(cursor, 100)
            .await
            .expect("paginated event query should succeed");
        if page.is_empty() {
            break;
        }
        for event in &page {
            assert_eq!(event.seq, EventSeq::new(cursor.as_i64() + 1));
            cursor = event.seq;
            fetched += 1;
        }
    }
    assert_eq!(fetched, expected_total);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_single_writer_and_eight_readers_zero_busy() {
    const WRITER_TASKS: usize = 4;
    const EVENTS_PER_WRITER: usize = 150;
    const TOTAL_EVENTS: usize = WRITER_TASKS * EVENTS_PER_WRITER;
    const READER_TASKS: usize = 8;

    let temp = TempDbDir::new("concurrency");
    let db_path = temp.db_path();

    let store = Arc::new(TursoStore::open(&db_path).await.unwrap());
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(store.as_ref()).await;
    let expected_focus = seed_focus_buckets(store.as_ref(), &seed).await;
    let done = Arc::new(AtomicBool::new(false));
    let start_barrier = Arc::new(tokio::sync::Barrier::new(READER_TASKS + WRITER_TASKS));

    // Spawn 8 concurrent readers synchronized with writers to ensure genuine read/write overlap.
    let mut reader_handles = Vec::with_capacity(READER_TASKS);
    for _ in 0..READER_TASKS {
        let reader_store = Arc::clone(&store);
        let reader_done = Arc::clone(&done);
        let barrier = Arc::clone(&start_barrier);
        reader_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut cursor = EventSeq::ZERO;
            let mut reads_during_writes = 0usize;
            while !reader_done.load(Ordering::Acquire) {
                let batch = reader_store.list_events_after(cursor, 64).await.unwrap();
                for event in &batch {
                    assert!(
                        event.seq > cursor,
                        "expected strictly increasing seq > {cursor}, got {}",
                        event.seq
                    );
                    cursor = event.seq;
                }
                let counts = reader_store.focus_counts().await.unwrap();
                assert_eq!(counts, expected_focus);
                if !reader_done.load(Ordering::Acquire) {
                    reads_during_writes += 1;
                }
            }
            reads_during_writes
        }));
    }

    // Spawn concurrent writers funneling 600 event appends through the single-writer actor.
    let mut writer_handles = Vec::with_capacity(WRITER_TASKS);
    for worker in 0..WRITER_TASKS {
        let writer_store = Arc::clone(&store);
        let thread_id = seed.thread.clone();
        let barrier = Arc::clone(&start_barrier);
        writer_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut seqs = Vec::with_capacity(EVENTS_PER_WRITER);
            for i in 0..EVENTS_PER_WRITER {
                let seq = writer_store
                    .append_event(NewEvent {
                        thread_id: thread_id.clone(),
                        turn_id: None,
                        payload: EventPayload::AssistantMessage(AssistantMessageEvent::Completed {
                            item_id: format!("w{worker}_i{i}"),
                            text: format!("worker {worker} idx {i}"),
                            phase: None,
                        }),
                        created_at_ms: 2_000 + i64::try_from(i).unwrap(),
                    })
                    .await
                    .unwrap();
                seqs.push(seq);
            }
            seqs
        }));
    }

    let mut all_seqs = Vec::with_capacity(TOTAL_EVENTS);
    for handle in writer_handles {
        let batch = handle.await.unwrap();
        for pair in batch.windows(2) {
            assert!(pair[0] < pair[1], "per-writer seq must strictly increase");
        }
        all_seqs.extend(batch);
    }
    done.store(true, Ordering::Release);

    let mut total_reads_during_writes = 0usize;
    for handle in reader_handles {
        total_reads_during_writes += handle.await.unwrap();
    }
    assert!(
        total_reads_during_writes > 0,
        "expected concurrent reads to overlap with active writes"
    );

    all_seqs.sort_unstable();
    let expected_seqs: Vec<EventSeq> = (1..=i64::try_from(TOTAL_EVENTS).unwrap())
        .map(EventSeq::new)
        .collect();
    assert_eq!(all_seqs, expected_seqs);
    assert_eq!(
        store.latest_event_seq().await.unwrap(),
        EventSeq::new(i64::try_from(TOTAL_EVENTS).unwrap())
    );

    assert_all_events_paginated(store.as_ref(), TOTAL_EVENTS).await;

    let owned_store = Arc::into_inner(store).expect("all worker Arc clones joined");
    owned_store.close().await.unwrap();
}

#[tokio::test]
async fn lossy_utf8_and_typed_payload_round_trip() {
    let temp = TempDbDir::new("utf8");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    // 1. Raw command bytes sanitized with from_utf8_lossy inside typed ToolResult round-trip cleanly.
    let raw_cmd_output = b"stderr: \xff\x00\n\"quoted\"";
    let sanitized_cmd = String::from_utf8_lossy(raw_cmd_output).into_owned();
    let expected_payload = EventPayload::ToolResult(ToolResultEvent::Completed {
        tool_call_id: "tc_utf8".to_owned(),
        kind: ToolCallKind::CommandExecution,
        status: ToolCallStatus::Completed,
        output: Some(sanitized_cmd),
        exit_code: Some(0),
        duration_ms: Some(12),
        file_changes: Vec::new(),
        input: None,
        auto_review: None,
    });
    let seq1 = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(TurnId::try_new("trn_typed").unwrap()),
            payload: expected_payload.clone(),
            created_at_ms: 3_003,
        })
        .await
        .unwrap();

    assert_eq!(seq1, EventSeq::new(1));

    let events = store.list_events_after(EventSeq::ZERO, 10).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].turn_id,
        Some(TurnId::try_new("trn_typed").unwrap())
    );
    assert_eq!(events[0].kind(), EventKind::ToolResult);
    assert_eq!(events[0].payload, expected_payload);

    // 2. Persisted payload_json violating the EventKind schema fails decoding as CorruptedData.
    let (_db, raw_conn) = open_raw_turso(&db_path).await;
    raw_conn
        .execute(
            "INSERT INTO events (seq, thread_id, turn_id, kind, payload_json, created_at_ms) \
             VALUES (2, ?1, NULL, 'question_asked', '{\"approval_id\":\"apr_1\",\"questions\":[]}', 3004)",
            [seed.thread.as_str()],
        )
        .await
        .unwrap();
    let corrupt_err = store
        .list_events_after(EventSeq::new(1), 10)
        .await
        .unwrap_err();
    assert!(
        matches!(
            corrupt_err,
            StoreError::CorruptedData {
                location: "events.payload_json",
                ..
            }
        ),
        "expected CorruptedData on events.payload_json, got: {corrupt_err:?}"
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
        .transition_thread_status(&seed.thread, &ThreadStatus::Idle, running.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(&seed.thread, &running, needs_decision.clone())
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
    assert_eq!(reopened.list_workspaces(None).await.unwrap().len(), 1);
    assert_eq!(
        reopened
            .list_workspaces(Some(&seed.project))
            .await
            .unwrap()
            .len(),
        1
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

#[tokio::test]
async fn point_lookups_and_provider_quota_persist() {
    let temp = TempDbDir::new("store-dao");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let project = store.get_project(&seed.project).await.unwrap().unwrap();
    assert_eq!(project.name, "harn");
    let missing_prj = ProjectId::try_new("prj_missing").unwrap();
    assert!(store.get_project(&missing_prj).await.unwrap().is_none());

    let ws = store.get_workspace(&seed.workspace).await.unwrap().unwrap();
    assert_eq!(ws.path, "/repos/harn/.worktrees/main");
    let missing_ws = WorkspaceId::try_new("ws_missing").unwrap();
    assert!(store.get_workspace(&missing_ws).await.unwrap().is_none());

    let provider = store
        .get_provider_instance(&seed.provider)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(provider.label, "Codex Primary");
    assert!(provider.quota_snapshot_json.is_none());
    let missing_provider = ProviderInstanceId::try_new("prv_missing").unwrap();
    assert!(
        store
            .get_provider_instance(&missing_provider)
            .await
            .unwrap()
            .is_none()
    );

    let bad_json = store
        .update_provider_quota(&seed.provider, "{not json".to_owned(), 2_000)
        .await;
    assert!(matches!(bad_json, Err(StoreError::Json(_))));
    let missing_upd = store
        .update_provider_quota(&missing_provider, r#"{"buckets":[]}"#.to_owned(), 2_000)
        .await;
    assert!(matches!(missing_upd, Err(StoreError::NotFound { .. })));

    store
        .update_provider_quota(
            &seed.provider,
            r#"{"plan_type":"pro","buckets":[]}"#.to_owned(),
            2_500,
        )
        .await
        .unwrap();
    let updated = store
        .get_provider_instance(&seed.provider)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated.quota_snapshot_json.as_deref(),
        Some(r#"{"plan_type":"pro","buckets":[]}"#)
    );
    assert_eq!(updated.quota_updated_at_ms, Some(2_500));
    store.close().await.unwrap();
}

#[tokio::test]
async fn thread_settings_accept_null_and_reject_blank_values() {
    let temp = TempDbDir::new("store-thread-settings");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let thread = NewThread {
        id: ThreadId::try_new("thr_default").unwrap(),
        workspace_id: seed.workspace,
        parent_thread_id: None,
        provider_instance_id: seed.provider,
        model_id: None,
        permission_mode: None,
        provider_session_id: None,
        title: "Defaults".to_owned(),
        created_at_ms: 1_400,
    };
    for (model, mode) in [(Some(""), None), (None, Some("  "))] {
        let invalid = NewThread {
            model_id: model.map(str::to_owned),
            permission_mode: mode.map(str::to_owned),
            ..thread.clone()
        };
        assert!(matches!(
            store.create_thread(invalid).await,
            Err(StoreError::ConstraintViolation { .. })
        ));
    }
    let created = store.create_thread(thread).await.unwrap();
    let stored = store.get_thread(&created.id).await.unwrap().unwrap();
    assert_eq!((stored.model_id, stored.permission_mode), (None, None));
    store.close().await.unwrap();
}

#[tokio::test]
async fn thread_session_and_token_usage_persist_across_reopen() {
    let temp = TempDbDir::new("store-thr-upd");
    let db_path = temp.db_path();
    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    store
        .update_thread_provider_session(&seed.thread, "codex_session_abc")
        .await
        .unwrap();
    store
        .add_thread_token_usage(&seed.thread, 1_000, 250)
        .await
        .unwrap();
    store
        .add_thread_token_usage(&seed.thread, 500, 125)
        .await
        .unwrap();

    let missing_thr = ThreadId::try_new("thr_missing").unwrap();
    assert!(matches!(
        store
            .update_thread_provider_session(&missing_thr, "sid")
            .await,
        Err(StoreError::NotFound { .. })
    ));
    assert!(matches!(
        store.add_thread_token_usage(&missing_thr, 1, 1).await,
        Err(StoreError::NotFound { .. })
    ));
    store.close().await.unwrap();

    let reopened = TursoStore::open(&db_path).await.unwrap();
    let thr = reopened.get_thread(&seed.thread).await.unwrap().unwrap();
    assert_eq!(
        thr.provider_session_id.as_deref(),
        Some("codex_session_abc")
    );
    assert_eq!(thr.total_input_tokens, 1_500);
    assert_eq!(thr.total_output_tokens, 375);
    reopened.close().await.unwrap();
}

async fn append_text_event(
    store: &TursoStore,
    thread_id: &ThreadId,
    kind: EventKind,
    text: &str,
    created_at_ms: i64,
) -> EventSeq {
    let payload = match kind {
        EventKind::UserMessage => EventPayload::UserMessage(UserMessageEvent {
            text: text.to_owned(),
            context: None,
        }),
        EventKind::AssistantMessage => {
            EventPayload::AssistantMessage(AssistantMessageEvent::Completed {
                item_id: format!("msg_{created_at_ms}"),
                text: text.to_owned(),
                phase: None,
            })
        }
        other => panic!("unsupported test text event kind: {other:?}"),
    };
    store
        .append_event(NewEvent {
            thread_id: thread_id.clone(),
            turn_id: None,
            payload,
            created_at_ms,
        })
        .await
        .expect("event append should succeed")
}

#[tokio::test]
async fn thread_and_workspace_event_queries_filter_correctly() {
    let temp = TempDbDir::new("store-events");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let ws2 = WorkspaceId::try_new("ws_2").unwrap();
    store
        .create_workspace(NewWorkspace {
            id: ws2.clone(),
            project_id: seed.project.clone(),
            parent_workspace_id: None,
            name: "second".to_owned(),
            vcs_kind: VcsKind::GitBranch,
            path: "/repos/harn/second".to_owned(),
            branch_or_change: "local".to_owned(),
            base_ref: "master".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 1,
            created_at_ms: 1_500,
        })
        .await
        .unwrap();
    let thr2 = ThreadId::try_new("thr_2").unwrap();
    store
        .create_thread(NewThread {
            id: thr2.clone(),
            workspace_id: ws2.clone(),
            parent_thread_id: None,
            provider_instance_id: seed.provider.clone(),
            model_id: Some("gpt-5-codex".to_owned()),
            permission_mode: Some("ask".to_owned()),
            provider_session_id: None,
            title: "Second thread".to_owned(),
            created_at_ms: 1_600,
        })
        .await
        .unwrap();

    let s1 = append_text_event(&store, &seed.thread, EventKind::UserMessage, "t1-a", 2_001).await;
    let s2 = append_text_event(&store, &thr2, EventKind::UserMessage, "t2-a", 2_002).await;
    let s3 = append_text_event(
        &store,
        &seed.thread,
        EventKind::AssistantMessage,
        "t1-b",
        2_003,
    )
    .await;

    let t1_all = store
        .list_thread_events(&seed.thread, None, 10)
        .await
        .unwrap();
    assert_eq!(t1_all.len(), 2);
    assert_eq!((t1_all[0].seq, t1_all[1].seq), (s1, s3));

    let t1_after = store
        .list_thread_events(&seed.thread, Some(s1), 10)
        .await
        .unwrap();
    assert_eq!(t1_after.len(), 1);
    assert_eq!(t1_after[0].seq, s3);
    assert_eq!(
        store
            .list_thread_events(&seed.thread, None, 0)
            .await
            .unwrap(),
        Vec::new()
    );

    let all_ws = store
        .list_workspace_events_after(EventSeq::ZERO, None, 10)
        .await
        .unwrap();
    assert_eq!(all_ws.len(), 3);
    assert_eq!(
        (
            &all_ws[0].workspace_id,
            &all_ws[1].workspace_id,
            &all_ws[2].workspace_id
        ),
        (&seed.workspace, &ws2, &seed.workspace)
    );

    let ws2_only = store
        .list_workspace_events_after(EventSeq::ZERO, Some(&ws2), 10)
        .await
        .unwrap();
    assert_eq!(ws2_only.len(), 1);
    assert_eq!(
        (ws2_only[0].event.seq, &ws2_only[0].workspace_id),
        (s2, &ws2)
    );
    store.close().await.unwrap();
}

async fn seed_boot_reconcile_threads(
    store: &TursoStore,
    seed: &SeedFixture,
) -> (ThreadId, ThreadId, ThreadId) {
    let make = |id: &str| NewThread {
        id: ThreadId::try_new(id).expect("static id valid"),
        workspace_id: seed.workspace.clone(),
        parent_thread_id: None,
        provider_instance_id: seed.provider.clone(),
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("ask".to_owned()),
        provider_session_id: None,
        title: format!("Thread {id}"),
        created_at_ms: 1_500,
    };

    let t_run = store
        .create_thread(make("thr_run"))
        .await
        .expect("create thr_run")
        .id;
    let t_dec = store
        .create_thread(make("thr_dec"))
        .await
        .expect("create thr_dec")
        .id;
    let t_ready = store
        .create_thread(make("thr_ready"))
        .await
        .expect("create thr_ready")
        .id;

    let run_status = ThreadStatus::Running {
        turn_id: TurnId::try_new("trn_run").expect("static id valid"),
    };
    store
        .transition_thread_status(&t_run, &ThreadStatus::Idle, run_status)
        .await
        .expect("transition thr_run");

    let trn_dec = TurnId::try_new("trn_dec").expect("static id valid");
    let dec_running = ThreadStatus::Running {
        turn_id: trn_dec.clone(),
    };
    store
        .transition_thread_status(&t_dec, &ThreadStatus::Idle, dec_running.clone())
        .await
        .expect("transition thr_dec running");
    store
        .transition_thread_status(
            &t_dec,
            &dec_running,
            ThreadStatus::NeedsDecision {
                turn_id: trn_dec,
                approval_id: ApprovalId::try_new("apr_dec").expect("static id valid"),
            },
        )
        .await
        .expect("transition thr_dec needs_decision");

    let ready_running = ThreadStatus::Running {
        turn_id: TurnId::try_new("trn_ready").expect("static id valid"),
    };
    store
        .transition_thread_status(&t_ready, &ThreadStatus::Idle, ready_running.clone())
        .await
        .expect("transition thr_ready running");
    store
        .transition_thread_status(&t_ready, &ready_running, ThreadStatus::Ready)
        .await
        .expect("transition thr_ready ready");

    (t_run, t_dec, t_ready)
}

#[tokio::test]
async fn reconcile_interrupted_threads_on_boot_recovers_running_and_needs_decision_only() {
    let temp = TempDbDir::new("boot-reconcile");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let (t_run, t_dec, t_ready) = seed_boot_reconcile_threads(&store, &seed).await;

    let queue = harn_protocol::ThreadQueue {
        revision: 1,
        paused: false,
        items: vec![harn_protocol::QueuedMessage {
            text: "next".into(),
            context: None,
            reasoning_effort: Some("high".into()),
        }],
    };
    store
        .save_thread_queue(&t_run, queue.clone())
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    assert_eq!(
        store.thread_queues(Some(&t_run)).await.unwrap()[&t_run],
        queue
    );
    let reconciled = store
        .reconcile_interrupted_threads_on_boot("daemon_restarted", "daemon restarted mid-turn")
        .await
        .unwrap();
    assert_eq!(
        store.thread_queues(None).await.unwrap()[&t_run],
        harn_protocol::ThreadQueue {
            paused: true,
            revision: 2,
            ..queue
        }
    );
    let reconciled_ids: Vec<&ThreadId> = reconciled.iter().map(|r| &r.thread_id).collect();
    assert_eq!(reconciled_ids.len(), 2);
    assert!(reconciled_ids.contains(&&t_run) && reconciled_ids.contains(&&t_dec));

    for tid in [&t_run, &t_dec] {
        let thr = store.get_thread(tid).await.unwrap().unwrap();
        assert_eq!(
            thr.status,
            ThreadStatus::Error {
                code: "daemon_restarted".to_owned(),
                message: "daemon restarted mid-turn".to_owned(),
            }
        );
        let events = store.list_thread_events(tid, None, 10).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind(), EventKind::Error);
        assert_eq!(
            events[0].payload,
            EventPayload::Error(ErrorEvent {
                code: "daemon_restarted".to_owned(),
                message: "daemon restarted mid-turn".to_owned(),
                transient: false,
                additional_details: None,
                reset_at_ms: None,
                limit_mb: None,
                install_hint: None,
            })
        );
    }

    assert_eq!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .status,
        ThreadStatus::Idle
    );
    assert_eq!(
        store.get_thread(&t_ready).await.unwrap().unwrap().status,
        ThreadStatus::Ready
    );
    assert_eq!(
        store.focus_counts().await.unwrap(),
        FocusCounts {
            needs_decision: 0,
            ready: 1,
            error: 2,
        }
    );
    assert_eq!(
        store
            .reconcile_interrupted_threads_on_boot("daemon_restarted", "daemon restarted mid-turn")
            .await
            .unwrap(),
        Vec::new()
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn atomic_status_and_usage_event_transactions_commit_and_roll_back_cleanly() {
    let temp = TempDbDir::new("atomic-tx");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let turn = TurnId::try_new("trn_atomic_1").unwrap();
    let running = ThreadStatus::Running {
        turn_id: turn.clone(),
    };
    let mk_event = |payload: EventPayload, ts| NewEvent {
        thread_id: seed.thread.clone(),
        turn_id: Some(turn.clone()),
        payload,
        created_at_ms: ts,
    };

    store
        .transition_thread_status(&seed.thread, &ThreadStatus::Idle, running.clone())
        .await
        .unwrap();

    // 1. Mismatched event thread_id must not increment thread totals or advance seq.
    let bad_usage_err = store
        .record_thread_usage_with_event(
            &seed.thread,
            100,
            25,
            NewEvent {
                thread_id: ThreadId::try_new("thr_other").unwrap(),
                turn_id: Some(turn.clone()),
                payload: EventPayload::UsageReported(UsageReportedEvent {
                    provider_session_id: None,
                    usage: UsageReport {
                        scope: UsageScope::Cumulative,
                        input_tokens: Some(100),
                        ..UsageReport::default()
                    },
                    delta_input_tokens: 100,
                    delta_output_tokens: 25,
                }),
                created_at_ms: 1_000,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_usage_err,
        StoreError::ConstraintViolation { .. }
    ));
    let before = store.get_thread(&seed.thread).await.unwrap().unwrap();
    assert_eq!(
        (before.total_input_tokens, before.total_output_tokens),
        (0, 0)
    );
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::ZERO);

    // 2. Successful atomic usage update commits both totals and event in one transaction.
    let usage_seq = store
        .record_thread_usage_with_event(
            &seed.thread,
            150,
            40,
            mk_event(
                EventPayload::UsageReported(UsageReportedEvent {
                    provider_session_id: None,
                    usage: UsageReport {
                        scope: UsageScope::Cumulative,
                        input_tokens: Some(150),
                        ..UsageReport::default()
                    },
                    delta_input_tokens: 150,
                    delta_output_tokens: 40,
                }),
                1_100,
            ),
        )
        .await
        .unwrap();
    assert_eq!(usage_seq, EventSeq::new(1));
    let mid = store.get_thread(&seed.thread).await.unwrap().unwrap();
    assert_eq!((mid.total_input_tokens, mid.total_output_tokens), (150, 40));

    // 3. Mismatched CAS status must not append the terminal event or advance seq.
    let cas_err = store
        .transition_thread_status_with_event(ThreadTransitionCommit {
            thread_id: seed.thread.clone(),
            expected: ThreadStatus::Idle,
            next: ThreadStatus::Ready,
            event: mk_event(
                EventPayload::TurnCompleted(TurnCompletedEvent {
                    turn_id: turn.clone(),
                    duration_ms: None,
                }),
                1_200,
            ),
            queue: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(cas_err, StoreError::InvalidStateTransition { .. }));
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(1));

    // 4. Successful atomic terminal transition commits both Ready status and TurnCompleted event.
    let done_seq = store
        .transition_thread_status_with_event(ThreadTransitionCommit {
            thread_id: seed.thread.clone(),
            expected: running,
            next: ThreadStatus::Ready,
            event: mk_event(
                EventPayload::TurnCompleted(TurnCompletedEvent {
                    turn_id: turn.clone(),
                    duration_ms: None,
                }),
                1_300,
            ),
            queue: None,
        })
        .await
        .unwrap();
    assert_eq!(done_seq, EventSeq::new(2));
    assert_eq!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .status,
        ThreadStatus::Ready
    );
    let events = store
        .list_thread_events(&seed.thread, None, 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind(), EventKind::UsageReported);
    assert_eq!(events[1].kind(), EventKind::TurnCompleted);
    store.close().await.unwrap();
}

#[tokio::test]
async fn delete_project_cascades_parent_child_workspaces_threads_and_events() {
    let dir = TempDbDir::new("delete-project-cascade");
    let store = TursoStore::open(dir.db_path()).await.unwrap();
    store.migrate().await.unwrap();

    let seed = seed_minimal_chain(&store).await;
    let child_ws = WorkspaceId::try_new("ws_child").unwrap();
    let grandchild_ws = WorkspaceId::try_new("ws_grandchild").unwrap();
    let child_thr = ThreadId::try_new("thr_child").unwrap();

    store
        .create_workspace(NewWorkspace {
            id: child_ws.clone(),
            project_id: seed.project.clone(),
            parent_workspace_id: Some(seed.workspace.clone()),
            name: "child".to_owned(),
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
    store
        .create_workspace(NewWorkspace {
            id: grandchild_ws.clone(),
            project_id: seed.project.clone(),
            parent_workspace_id: Some(child_ws.clone()),
            name: "grandchild".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/repos/harn/.worktrees/grandchild".to_owned(),
            branch_or_change: "feat/grandchild".to_owned(),
            base_ref: "feat/child".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 2,
            created_at_ms: 1_500,
        })
        .await
        .unwrap();
    store
        .create_thread(NewThread {
            id: child_thr.clone(),
            workspace_id: child_ws.clone(),
            parent_thread_id: Some(seed.thread.clone()),
            provider_instance_id: seed.provider.clone(),
            model_id: Some("gpt-5-codex".to_owned()),
            permission_mode: Some("ask".to_owned()),
            provider_session_id: None,
            title: "Child thread".to_owned(),
            created_at_ms: 1_550,
        })
        .await
        .unwrap();

    let seq1 = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                text: "parent msg".to_owned(),
                context: None,
            }),
            created_at_ms: 1_600,
        })
        .await
        .unwrap();
    let seq2 = store
        .append_event(NewEvent {
            thread_id: child_thr.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                text: "child msg".to_owned(),
                context: None,
            }),
            created_at_ms: 1_610,
        })
        .await
        .unwrap();
    assert_eq!(seq1, EventSeq::new(1));
    assert_eq!(seq2, EventSeq::new(2));

    // Add a second unrelated project to confirm deletion is strictly scoped.
    let other_proj = ProjectId::try_new("prj_other").unwrap();
    let other_ws = WorkspaceId::try_new("ws_other").unwrap();
    let other_thr = ThreadId::try_new("thr_other").unwrap();
    store
        .create_project(NewProject {
            id: other_proj.clone(),
            environment_id: EnvironmentId::local(),
            name: "other".to_owned(),
            root_path: "/repos/other".to_owned(),
            default_base_ref: "main".to_owned(),
            shared_config_json: "{}".to_owned(),
            created_at_ms: 1_700,
        })
        .await
        .unwrap();
    store
        .create_workspace(NewWorkspace {
            id: other_ws.clone(),
            project_id: other_proj.clone(),
            parent_workspace_id: None,
            name: "main".to_owned(),
            vcs_kind: VcsKind::GitBranch,
            path: "/repos/other".to_owned(),
            branch_or_change: "main".to_owned(),
            base_ref: "main".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 0,
            created_at_ms: 1_710,
        })
        .await
        .unwrap();
    store
        .create_thread(NewThread {
            id: other_thr.clone(),
            workspace_id: other_ws.clone(),
            parent_thread_id: None,
            provider_instance_id: seed.provider.clone(),
            model_id: Some("gpt-5-codex".to_owned()),
            permission_mode: Some("ask".to_owned()),
            provider_session_id: None,
            title: "Other thread".to_owned(),
            created_at_ms: 1_720,
        })
        .await
        .unwrap();

    store.delete_project(&seed.project).await.unwrap();

    // Deleted project and its entire workspace -> thread -> event subtree are gone.
    assert!(store.get_project(&seed.project).await.unwrap().is_none());
    assert!(
        store
            .list_workspaces(Some(&seed.project))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .get_workspace(&seed.workspace)
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.get_workspace(&child_ws).await.unwrap().is_none());
    assert!(store.get_workspace(&grandchild_ws).await.unwrap().is_none());
    assert!(store.get_thread(&seed.thread).await.unwrap().is_none());
    assert!(store.get_thread(&child_thr).await.unwrap().is_none());
    assert!(
        store
            .list_events_after(EventSeq::ZERO, 100)
            .await
            .unwrap()
            .is_empty()
    );

    // Unrelated project and provider instance survive, and event_seq_state never reuses deleted seqs.
    assert!(store.get_project(&other_proj).await.unwrap().is_some());
    assert!(store.get_workspace(&other_ws).await.unwrap().is_some());
    assert!(
        store
            .get_provider_instance(&seed.provider)
            .await
            .unwrap()
            .is_some()
    );
    let seq3 = store
        .append_event(NewEvent {
            thread_id: other_thr,
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                text: "after project delete".to_owned(),
                context: None,
            }),
            created_at_ms: 1_800,
        })
        .await
        .unwrap();
    assert_eq!(seq3, EventSeq::new(3));

    // Deleting a non-existent project returns StoreError::NotFound.
    let err = store.delete_project(&seed.project).await.unwrap_err();
    assert!(matches!(
        err,
        StoreError::NotFound {
            entity: "project",
            ..
        }
    ));

    store.close().await.unwrap();
}

#[tokio::test]
async fn descendant_workspace_query_and_atomic_batch_deletion() {
    let dir = TempDbDir::new("ws-subtree");
    let store = TursoStore::open(dir.db_path()).await.unwrap();
    store.migrate().await.unwrap();

    let seed = seed_minimal_chain(&store).await;
    let sibling = WorkspaceId::try_new("ws_sibling").unwrap();
    let child_a = WorkspaceId::try_new("ws_child_a").unwrap();
    let child_b = WorkspaceId::try_new("ws_child_b").unwrap();
    let grandchild = WorkspaceId::try_new("ws_grandchild").unwrap();

    for (id, parent, path, sort_order) in [
        (&sibling, None, "/repos/harn/wt-sibling", 1),
        (&child_b, Some(&seed.workspace), "/repos/harn/wt-b", 3),
        (&child_a, Some(&seed.workspace), "/repos/harn/wt-a", 2),
        (&grandchild, Some(&child_a), "/repos/harn/wt-gc", 4),
    ] {
        store
            .create_workspace(NewWorkspace {
                id: id.clone(),
                project_id: seed.project.clone(),
                parent_workspace_id: parent.cloned(),
                name: id.to_string(),
                vcs_kind: VcsKind::GitWorktree,
                path: path.to_owned(),
                branch_or_change: id.to_string(),
                base_ref: "master".to_owned(),
                preview_port: None,
                memory_limit_mb: None,
                sort_order,
                created_at_ms: 2_000 + sort_order,
            })
            .await
            .unwrap();
    }

    // Descendants follow deterministic breadth-first lineage ordered by sort_order.
    let descendants = store
        .list_descendant_workspaces(&seed.workspace)
        .await
        .unwrap();
    let desc_ids: Vec<WorkspaceId> = descendants.into_iter().map(|w| w.id).collect();
    assert_eq!(
        desc_ids,
        vec![child_a.clone(), child_b.clone(), grandchild.clone()]
    );
    assert!(
        store
            .list_descendant_workspaces(&sibling)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .list_descendant_workspaces(&child_a)
            .await
            .unwrap()
            .into_iter()
            .map(|w| w.id)
            .collect::<Vec<_>>(),
        vec![grandchild.clone()]
    );

    // Atomic batch deletion rolls back completely if any target ID is missing.
    let missing = WorkspaceId::try_new("ws_missing").unwrap();
    let rollback_err = store
        .delete_workspaces(&[grandchild.clone(), missing])
        .await
        .unwrap_err();
    assert!(matches!(
        rollback_err,
        StoreError::NotFound {
            entity: "workspace",
            ..
        }
    ));
    assert!(store.get_workspace(&grandchild).await.unwrap().is_some());

    // Empty batch is a clean no-op.
    store.delete_workspaces(&[]).await.unwrap();

    // Deleting the subtree leaves-first removes parent + descendants while keeping unrelated sibling.
    store
        .delete_workspaces(&[
            grandchild.clone(),
            child_b.clone(),
            child_a.clone(),
            seed.workspace.clone(),
        ])
        .await
        .unwrap();

    for removed in [&grandchild, &child_b, &child_a, &seed.workspace] {
        assert!(store.get_workspace(removed).await.unwrap().is_none());
    }
    assert!(store.get_workspace(&sibling).await.unwrap().is_some());
    assert!(store.get_thread(&seed.thread).await.unwrap().is_none());

    store.close().await.unwrap();
}

#[tokio::test]
async fn update_annotation_enforces_lifecycle_inside_the_transaction() {
    use AnnotationStatus::{Detached, Open, Resolved, Sent};
    use AnnotationTransitionActor::{Reconcile, UserUpdate};

    let temp = TempDbDir::new("annotation-transitions");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let id = AnnotationId::try_new("ann_lifecycle").unwrap();
    store
        .create_annotation(NewAnnotation {
            id: id.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 1,
            end_line: 2,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: "{}".to_owned(),
            body_md: "Review this".to_owned(),
            created_at_ms: 100,
        })
        .await
        .unwrap();

    let patch = |actor, status| AnnotationPatch {
        actor,
        start_line: None,
        end_line: None,
        hunk_fingerprint: None,
        anchor_json: None,
        body_md: None,
        status,
        updated_at_ms: 200,
    };
    let reject = async |patch| {
        let err = store.update_annotation(&id, patch).await.unwrap_err();
        let StoreError::InvalidStateTransition {
            entity,
            id: rejected,
            ..
        } = err
        else {
            panic!("expected a rejected annotation transition, got {err}");
        };
        assert_eq!(entity, "annotation");
        assert_eq!(rejected, id.as_str());
    };
    reject(patch(UserUpdate, Some(Sent))).await;
    reject(patch(UserUpdate, Some(Detached))).await;

    let shift = AnnotationPatch {
        end_line: Some(3),
        ..patch(Reconcile, None)
    };
    let shifted = store.update_annotation(&id, shift.clone()).await.unwrap();
    assert_eq!((shifted.status, shifted.end_line), (Open, 3));
    let detach = patch(Reconcile, Some(Detached));
    let detached = store.update_annotation(&id, detach.clone()).await.unwrap();
    assert_eq!(detached.status, Detached);
    reject(patch(UserUpdate, Some(Open))).await;
    let reanchored = store
        .update_annotation(
            &id,
            AnnotationPatch {
                start_line: Some(2),
                ..patch(UserUpdate, Some(Open))
            },
        )
        .await
        .unwrap();
    assert_eq!((reanchored.status, reanchored.start_line), (Open, 2));

    let turn = TurnId::try_new("turn_lifecycle").unwrap();
    store
        .mark_annotations_sent(
            &seed.workspace,
            std::slice::from_ref(&id),
            &seed.thread,
            &turn,
            200,
        )
        .await
        .unwrap();
    reject(AnnotationPatch {
        body_md: Some("Edited".to_owned()),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(AnnotationPatch {
        end_line: Some(4),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(AnnotationPatch {
        hunk_fingerprint: Some("new".to_owned()),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(AnnotationPatch {
        anchor_json: Some("{}".to_owned()),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(detach.clone()).await;
    let resolved = store
        .update_annotation(&id, patch(UserUpdate, Some(Resolved)))
        .await
        .unwrap();
    assert_eq!(resolved.status, Resolved);
    assert_eq!(resolved.sent_thread_id, Some(seed.thread));
    assert_eq!(resolved.sent_turn_id, Some(turn));
    reject(detach).await;
    reject(shift).await;
    let reopened = store
        .update_annotation(&id, patch(UserUpdate, Some(Open)))
        .await
        .unwrap();
    assert_eq!(reopened.status, Open);
    assert_eq!(reopened.sent_thread_id, None);
    assert_eq!(reopened.sent_turn_id, None);
    store.close().await.unwrap();
}

#[tokio::test]
async fn diff_annotations_crud_filtering_atomic_batch_send_and_cascades() {
    let temp = TempDbDir::new("annotations-dao");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let ann_a = AnnotationId::try_new("ann_a").unwrap();
    let ann_b = AnnotationId::try_new("ann_b").unwrap();
    let ann_c = AnnotationId::try_new("ann_c").unwrap();

    // Invalid line range and invalid anchor_json are rejected before persisting.
    let bad_range = store
        .create_annotation(NewAnnotation {
            id: ann_a.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 10,
            end_line: 5,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: "{}".to_owned(),
            body_md: "bad range".to_owned(),
            created_at_ms: 1_000,
        })
        .await;
    assert!(matches!(
        bad_range,
        Err(StoreError::ConstraintViolation { .. })
    ));

    let bad_json = store
        .create_annotation(NewAnnotation {
            id: ann_a.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 1,
            end_line: 2,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: "{invalid".to_owned(),
            body_md: "bad json".to_owned(),
            created_at_ms: 1_000,
        })
        .await;
    assert!(matches!(bad_json, Err(StoreError::Json(_))));

    // Create annotations across both `New` and `Old` sides and multiple files.
    let created_a = store
        .create_annotation(NewAnnotation {
            id: ann_a.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/z.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 20,
            end_line: 22,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: r#"{"v":1}"#.to_owned(),
            body_md: "Refactor loop".to_owned(),
            created_at_ms: 1_000,
        })
        .await
        .unwrap();
    assert_eq!(created_a.status, AnnotationStatus::Open);
    assert_eq!(created_a.side, DiffSide::New);
    assert_eq!(created_a.scope, DiffScope::WorkingTree);
    assert_eq!(created_a.sent_thread_id, None);

    let created_b = store
        .create_annotation(NewAnnotation {
            id: ann_b.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/a.rs".to_owned(),
            side: DiffSide::Old,
            scope: DiffScope::AgainstBase,
            start_line: 5,
            end_line: 7,
            hunk_fingerprint: "v1:bbbb".to_owned(),
            anchor_json: r#"{"v":1,"scope":"against_base"}"#.to_owned(),
            body_md: "Restore null check".to_owned(),
            created_at_ms: 1_010,
        })
        .await
        .unwrap();
    assert_eq!(created_b.side, DiffSide::Old);
    assert_eq!(created_b.scope, DiffScope::AgainstBase);

    let _created_c = store
        .create_annotation(NewAnnotation {
            id: ann_c.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/a.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 12,
            end_line: 12,
            hunk_fingerprint: "v1:cccc".to_owned(),
            anchor_json: r#"{"v":1}"#.to_owned(),
            body_md: "Check overflow".to_owned(),
            created_at_ms: 1_020,
        })
        .await
        .unwrap();

    // Deterministic ordering: file_path ASC, start_line ASC, created_at_ms ASC, id ASC.
    let all = store
        .list_annotations(&seed.workspace, None, None)
        .await
        .unwrap();
    let ordered_ids: Vec<&AnnotationId> = all.iter().map(|a| &a.id).collect();
    assert_eq!(ordered_ids, vec![&ann_b, &ann_c, &ann_a]);

    // Partial update (re-anchoring + body edit) & status/path filters.
    let updated_c = store
        .update_annotation(
            &ann_c,
            AnnotationPatch {
                actor: AnnotationTransitionActor::Reconcile,
                start_line: Some(15),
                end_line: Some(16),
                hunk_fingerprint: Some("v1:cccc2".to_owned()),
                anchor_json: Some(r#"{"v":1,"shifted":true}"#.to_owned()),
                body_md: Some("Check saturating add".to_owned()),
                status: Some(AnnotationStatus::Detached),
                updated_at_ms: 2_000,
            },
        )
        .await
        .unwrap();
    assert_eq!(updated_c.start_line, 15);
    assert_eq!(updated_c.end_line, 16);
    assert_eq!(updated_c.status, AnnotationStatus::Detached);
    assert_eq!(updated_c.updated_at_ms, 2_000);

    let open_in_a = store
        .list_annotations(
            &seed.workspace,
            Some(AnnotationStatus::Open),
            Some("src/a.rs"),
        )
        .await
        .unwrap();
    assert_eq!(open_in_a.len(), 1);
    assert_eq!(open_in_a[0].id, ann_b);

    // Atomic batch mark rolls back completely if ANY target annotation is not `open`.
    let sent_turn = TurnId::try_new("trn_ann_batch_1").unwrap();
    let rollback_err = store
        .mark_annotations_sent(
            &seed.workspace,
            &[ann_a.clone(), ann_c.clone()],
            &seed.thread,
            &sent_turn,
            3_000,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        rollback_err,
        StoreError::ConstraintViolation { .. }
    ));
    assert_eq!(
        store.get_annotation(&ann_a).await.unwrap().unwrap().status,
        AnnotationStatus::Open
    );

    // Atomic batch mark succeeds for open annotations and preserves caller order.
    let sent = store
        .mark_annotations_sent(
            &seed.workspace,
            &[ann_a.clone(), ann_b.clone()],
            &seed.thread,
            &sent_turn,
            3_100,
        )
        .await
        .unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].id, ann_a);
    assert_eq!(sent[1].id, ann_b);
    assert_eq!(sent[0].status, AnnotationStatus::Sent);
    assert_eq!(sent[0].sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(sent[0].sent_turn_id.as_ref(), Some(&sent_turn));
    assert_eq!(sent[1].sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(sent[1].sent_turn_id.as_ref(), Some(&sent_turn));

    // Deleting the target thread clears both `sent_thread_id` and `sent_turn_id`.
    store.delete_thread(&seed.thread).await.unwrap();
    let after_thread_del = store.get_annotation(&ann_a).await.unwrap().unwrap();
    assert_eq!(after_thread_del.status, AnnotationStatus::Sent);
    assert_eq!(after_thread_del.sent_thread_id, None);
    assert_eq!(after_thread_del.sent_turn_id, None);

    // Explicit delete and workspace cascade delete.
    store.delete_annotation(&ann_c).await.unwrap();
    assert!(store.get_annotation(&ann_c).await.unwrap().is_none());
    assert!(matches!(
        store.delete_annotation(&ann_c).await,
        Err(StoreError::NotFound {
            entity: "annotation",
            ..
        })
    ));

    store.delete_workspace(&seed.workspace).await.unwrap();
    assert!(store.get_annotation(&ann_a).await.unwrap().is_none());
    assert!(store.get_annotation(&ann_b).await.unwrap().is_none());

    store.close().await.unwrap();
}

#[tokio::test]
async fn sent_turn_backlink_and_event_kinds_persist_across_reopen() {
    let temp = TempDbDir::new("sent-turn-reopen");
    let path = temp.root().join("state.db");

    let store = TursoStore::open(&path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let ann_id = AnnotationId::try_new("ann_reopen_1").unwrap();
    let turn_id = TurnId::try_new("trn_recv_42").unwrap();
    store
        .create_annotation(NewAnnotation {
            id: ann_id.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/auth.rs".to_owned(),
            side: DiffSide::Old,
            scope: DiffScope::WorkingTree,
            start_line: 10,
            end_line: 12,
            hunk_fingerprint: "v1:reopen".to_owned(),
            anchor_json: r#"{"v":1,"scope":"working_tree","target_lines":["let x = 1;"],"before_context":[],"after_context":[]}"#.to_owned(),
            body_md: "Check removed line".to_owned(),
            created_at_ms: 100,
        })
        .await
        .unwrap();

    let marked = store
        .mark_annotations_sent(
            &seed.workspace,
            std::slice::from_ref(&ann_id),
            &seed.thread,
            &turn_id,
            200,
        )
        .await
        .unwrap();
    assert_eq!(marked[0].sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(marked[0].sent_turn_id.as_ref(), Some(&turn_id));

    let plan_seq = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(turn_id.clone()),
            payload: EventPayload::PlanUpdated(PlanUpdatedEvent {
                steps: Vec::new(),
                explanation: None,
            }),
            created_at_ms: 210,
        })
        .await
        .unwrap();
    let activity_seq = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(turn_id.clone()),
            payload: EventPayload::AgentActivity(AgentActivityEvent {
                activity_id: "cmp_1".to_owned(),
                activity: AgentActivity::ContextCompaction {
                    phase: ContextCompactionPhase::Completed,
                },
            }),
            created_at_ms: 220,
        })
        .await
        .unwrap();
    assert_eq!(plan_seq, EventSeq::new(1));
    assert_eq!(activity_seq, EventSeq::new(2));
    store.close().await.unwrap();

    // Reopen database and verify migration idempotency, persisted `sent_turn_id`, and event kinds.
    let reopened = TursoStore::open(&path).await.unwrap();
    reopened.migrate().await.unwrap();
    let loaded = reopened.get_annotation(&ann_id).await.unwrap().unwrap();
    assert_eq!(loaded.status, AnnotationStatus::Sent);
    assert_eq!(loaded.sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(loaded.sent_turn_id.as_ref(), Some(&turn_id));

    let events = reopened
        .list_thread_events(&seed.thread, None, 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind(), EventKind::PlanUpdated);
    assert_eq!(events[1].kind(), EventKind::AgentActivity);

    // Reopening a resolved annotation clears stale delivery lineage.
    reopened
        .update_annotation(
            &ann_id,
            AnnotationPatch {
                actor: AnnotationTransitionActor::UserUpdate,
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
                anchor_json: None,
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                updated_at_ms: 250,
            },
        )
        .await
        .unwrap();
    let still_linked = reopened.get_annotation(&ann_id).await.unwrap().unwrap();
    assert_eq!(still_linked.sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(still_linked.sent_turn_id.as_ref(), Some(&turn_id));

    let reopened_note = reopened
        .update_annotation(
            &ann_id,
            AnnotationPatch {
                actor: AnnotationTransitionActor::UserUpdate,
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
                anchor_json: None,
                body_md: None,
                status: Some(AnnotationStatus::Open),
                updated_at_ms: 300,
            },
        )
        .await
        .unwrap();
    assert_eq!(reopened_note.sent_thread_id, None);
    assert_eq!(reopened_note.sent_turn_id, None);

    reopened.close().await.unwrap();
}
