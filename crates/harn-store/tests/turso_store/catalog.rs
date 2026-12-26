//! Point lookups, provider quotas, and project/descendant workspace cascade deletion tests.

use harn_protocol::{
    EnvironmentId, EventPayload, EventSeq, ProjectId, ProviderInstanceId, ThreadId,
    UserMessageEvent, WorkspaceId,
};
use harn_store::{
    NewEvent, NewProject, NewThread, NewWorkspace, Store, StoreError, TursoStore, VcsKind,
};

use crate::common::*;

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
    assert!(store.list_provider_quotas().await.unwrap().is_empty());
    let missing_provider = ProviderInstanceId::try_new("prv_missing").unwrap();
    assert!(
        store
            .get_provider_instance(&missing_provider)
            .await
            .unwrap()
            .is_none()
    );

    let row = harn_store::ProviderQuotaRecord {
        instance_id: seed.provider.clone(),
        snapshot_json: Some(r#"{"plan_type":"pro","buckets":[]}"#.into()),
        snapshot_at_ms: Some(2500),
        limited_at_ms: Some(2600),
        limit_reset_at_ms: Some(3000),
    };
    assert!(matches!(
        store
            .upsert_provider_quota(harn_store::ProviderQuotaRecord {
                snapshot_json: Some("{bad".into()),
                ..row.clone()
            })
            .await,
        Err(StoreError::Json(_))
    ));
    assert!(matches!(
        store
            .upsert_provider_quota(harn_store::ProviderQuotaRecord {
                instance_id: missing_provider,
                ..row.clone()
            })
            .await,
        Err(StoreError::ConstraintViolation { .. })
    ));
    store.upsert_provider_quota(row.clone()).await.unwrap();
    assert_eq!(store.list_provider_quotas().await.unwrap(), vec![row]);
    assert_eq!(
        store
            .get_provider_instance(&seed.provider)
            .await
            .unwrap()
            .unwrap(),
        provider
    );
    store.delete_provider_quota(&seed.provider).await.unwrap();
    assert!(store.list_provider_quotas().await.unwrap().is_empty());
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
        .create_thread(
            None,
            NewThread {
                role: harn_protocol::ThreadRole::User,
                id: child_thr.clone(),
                workspace_id: child_ws.clone(),
                parent_thread_id: Some(seed.thread.clone()),
                provider_instance_id: seed.provider.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                provider_session_id: None,
                title: "Child thread".to_owned(),
                created_at_ms: 1_550,
            },
        )
        .await
        .unwrap();

    let seq1 = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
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
                client_request_id: None,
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
        .create_project_with_root_workspace(
            NewProject {
                id: other_proj.clone(),
                environment_id: EnvironmentId::local(),
                name: "other".to_owned(),
                root_path: "/repos/other".to_owned(),
                default_base_ref: "main".to_owned(),
                shared_config_json: "{}".to_owned(),
                created_at_ms: 1_700,
            },
            harn_store::NewRootWorkspace {
                id: other_ws.clone(),
                kind: harn_store::RootWorkspaceKind::GitRepository,
                branch_or_change: "main".into(),
            },
        )
        .await
        .unwrap();
    store
        .create_thread(
            None,
            NewThread {
                role: harn_protocol::ThreadRole::User,
                id: other_thr.clone(),
                workspace_id: other_ws.clone(),
                parent_thread_id: None,
                provider_instance_id: seed.provider.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                provider_session_id: None,
                title: "Other thread".to_owned(),
                created_at_ms: 1_720,
            },
        )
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
                client_request_id: None,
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
async fn project_root_is_atomic_unique_protected_and_required() {
    let temp = TempDbDir::new("store-roots");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let second = NewProject {
        id: ProjectId::try_new("prj_second").unwrap(),
        environment_id: EnvironmentId::local(),
        name: "other".into(),
        root_path: "/second".into(),
        default_base_ref: "main".into(),
        shared_config_json: "{}".into(),
        created_at_ms: 2000,
    };
    let root = |id| harn_store::NewRootWorkspace {
        id,
        kind: harn_store::RootWorkspaceKind::GitRepository,
        branch_or_change: "local".into(),
    };
    assert!(matches!(
        store
            .create_project_with_root_workspace(second.clone(), root(seed.workspace.clone()))
            .await,
        Err(StoreError::ConstraintViolation { .. })
    ));
    assert!(store.get_project(&second.id).await.unwrap().is_none());
    let (project, ws) = store
        .create_project_with_root_workspace(
            second,
            root(WorkspaceId::try_new("ws_second").unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(ws.id, project.root_workspace_id);
    assert_eq!(ws.vcs_kind, VcsKind::ProjectFolder);
    assert_eq!(ws.path, project.root_path);
    assert_eq!(ws.parent_workspace_id, None);
    assert_eq!(
        store.get_project(&project.id).await.unwrap(),
        Some(project.clone())
    );
    assert_eq!(
        store
            .list_projects(Some(&EnvironmentId::local()))
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        store
            .list_projects(Some(&EnvironmentId::try_new("env_other").unwrap()))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        store.delete_workspace(&ws.id).await,
        Err(StoreError::ConstraintViolation { .. })
    ));
    assert!(matches!(
        store
            .delete_workspaces(&[seed.workspace.clone(), ws.id.clone()])
            .await,
        Err(StoreError::ConstraintViolation { .. })
    ));
    assert!(
        store
            .get_workspace(&seed.workspace)
            .await
            .unwrap()
            .is_some()
    );
    let (_db, conn) = open_raw_turso(&temp.db_path()).await;
    assert!(
        conn.execute(
            "UPDATE workspaces SET parent_workspace_id='ws_1' WHERE id='ws_root'",
            ()
        )
        .await
        .is_err()
    );
    assert!(
        conn.execute(
            "UPDATE workspaces SET vcs_kind='project_folder' WHERE id='ws_1'",
            ()
        )
        .await
        .is_err()
    );
    conn.execute("DELETE FROM workspaces WHERE id='ws_second'", ())
        .await
        .unwrap();
    assert!(matches!(
        store.get_project(&project.id).await,
        Err(StoreError::CorruptedData { .. })
    ));
    assert!(matches!(
        store.list_projects(None).await,
        Err(StoreError::CorruptedData { .. })
    ));
    store.close().await.unwrap();
}
