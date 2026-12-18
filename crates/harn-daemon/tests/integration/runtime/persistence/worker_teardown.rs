//! Verifies that failed checkout removal still delivers residual assignments to surviving parents.

use super::{Fault, ScriptedFakeDriver, ShortTempDir, close_store, start, wait_for_thread_status};
use harn_protocol::{
    CatalogChangedNotification, DispatchOrigin, EventPayload, METHOD_PROJECT_REMOVE,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_WORKSPACE_REMOVE, NOTIF_CATALOG_CHANGED,
    NOTIF_PROJECTION_SNAPSHOT_END, NOTIF_WORKER_BATCH_CHANGED, ProjectRemoveParams, RemoveMode,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult, ThreadId, ThreadStatus, TurnId,
    VcsKind, WorkerAccess, WorkerBatchChangedNotification, WorkerBatchId, WorkerCancelReason,
    WorkerDeliveryState, WorkerRunId, WorkerRunOutcome, WorkerRunStatus, WorkerWakeMode,
    WorkspaceChildPolicy, WorkspaceId, WorkspaceRemoveParams,
};
use harn_store::{NewWorkerBatch, NewWorkerRun, NewWorkspace, Store, WorkerThreadTarget};
use std::sync::Arc;

#[tokio::test]
async fn failed_disk_removal_publishes_settlements_and_wakes_only_outside_parents() {
    for remove_project in [false, true] {
        let temp = ShortTempDir::new("removechild");
        let (server, store, mut client, parent) = start(
            &temp,
            Arc::new(ScriptedFakeDriver::new()),
            Fault::ReadGate(Arc::default()),
        )
        .await;
        let workspace = store
            .get_workspace(&parent.workspace_id)
            .await
            .unwrap()
            .unwrap();
        let checkout = store
            .create_workspace(NewWorkspace {
                id: WorkspaceId::try_new("ws_workers").unwrap(),
                project_id: workspace.project_id.clone(),
                parent_workspace_id: Some(workspace.id),
                name: "workers".into(),
                vcs_kind: VcsKind::GitWorktree,
                path: temp.make_dir("not-a-worktree").display().to_string(),
                branch_or_change: "workers".into(),
                base_ref: "main".into(),
                preview_port: None,
                memory_limit_mb: None,
                sort_order: 1,
                created_at_ms: 1,
            })
            .await
            .unwrap();
        store
            .set_provider_worker_access(&parent.provider_instance_id, WorkerAccess::Enabled, 1)
            .await
            .unwrap();
        let batch_id = WorkerBatchId::try_new("wbt_removal").unwrap();
        // Leave the reservation without a consumer so only the pre-disk sweep can settle it.
        store
            .dispatch_worker_batch(NewWorkerBatch {
                new_workspaces: vec![],
                batch_id: batch_id.clone(),
                parent_thread_id: parent.id.clone(),
                origin: DispatchOrigin::Explicit,
                wake_mode: WorkerWakeMode::Auto,
                request_key: "cleanup".into(),
                request_hash: "cleanup".into(),
                created_at_ms: 2,
                runs: vec![NewWorkerRun {
                    run_id: WorkerRunId::try_new("wrun_removal").unwrap(),
                    child_turn_id: TurnId::try_new("trn_removal").unwrap(),
                    target: WorkerThreadTarget::NewThread {
                        workspace_id: checkout.id.clone(),
                        thread_id: ThreadId::try_new("thr_worker").unwrap(),
                        provider_instance_id: parent.provider_instance_id,
                        model_id: None,
                        permission_mode: Some("read-only".into()),
                        title: "review".into(),
                    },
                    brief: "review".into(),
                    brief_preview: "review".into(),
                    paths: vec![],
                    workspace: harn_protocol::WorkerRunWorkspace::Isolated {
                        workspace_id: Some(checkout.id.clone()),
                        branch_or_change: checkout.branch_or_change.clone(),
                        base_ref: checkout.base_ref.clone(),
                    },
                    write_access: harn_protocol::WorkerWriteAccess::ReadWrite,
                }],
            })
            .await
            .unwrap();
        let _: SystemSubscribeEventsResult = client
            .call(
                METHOD_SYSTEM_SUBSCRIBE_EVENTS,
                Some(SystemSubscribeEventsParams {
                    workspace_id: (!remove_project).then(|| parent.workspace_id.clone()),
                    ..Default::default()
                }),
            )
            .await;
        while client.next_notification().await.method != NOTIF_PROJECTION_SNAPSHOT_END {}
        if remove_project {
            client
                .call_err(
                    METHOD_PROJECT_REMOVE,
                    Some(ProjectRemoveParams {
                        expected_workspace_ids: vec![
                            parent.workspace_id.clone(),
                            checkout.id.clone(),
                        ],
                        project_id: workspace.project_id,
                        remove_mode: RemoveMode::Force,
                    }),
                )
                .await;
            let hold = client.next_notification().await;
            assert_eq!(hold.method, NOTIF_CATALOG_CHANGED);
            assert!(matches!(
                serde_json::from_value::<CatalogChangedNotification>(hold.params.unwrap()).unwrap(),
                CatalogChangedNotification::ThreadHoldAutoWakeUpdated {
                    thread_id, hold_auto_wake: true, ..
                } if thread_id == parent.id
            ));
        } else {
            client
                .call_err(
                    METHOD_WORKSPACE_REMOVE,
                    Some(WorkspaceRemoveParams {
                        workspace_id: checkout.id.clone(),
                        remove_mode: RemoveMode::Force,
                        child_policy: WorkspaceChildPolicy::KeepChildren,
                    }),
                )
                .await;
        }
        assert!(store.get_workspace(&checkout.id).await.unwrap().is_some());
        let batch = store.get_worker_batch(&batch_id).await.unwrap().unwrap();
        assert!(matches!(
            batch.runs[0].status,
            WorkerRunStatus::Settled {
                outcome: WorkerRunOutcome::Cancelled {
                    reason: WorkerCancelReason::WorkspaceRemoved
                },
                ..
            }
        ));
        let change = client.next_notification().await;
        assert_eq!(change.method, NOTIF_WORKER_BATCH_CHANGED);
        let change: WorkerBatchChangedNotification =
            serde_json::from_value(change.params.unwrap()).unwrap();
        assert_eq!(change.workspace_id, parent.workspace_id);
        assert!(matches!(
            change.batch.runs[0].status,
            WorkerRunStatus::Settled {
                delivery: WorkerDeliveryState::Pending,
                ..
            }
        ));
        if !remove_project {
            wait_for_thread_status(&mut client, &parent.workspace_id, &parent.id, |s| {
                *s == ThreadStatus::Ready
            })
            .await;
        }
        assert_eq!(
            store
                .get_thread(&parent.id)
                .await
                .unwrap()
                .unwrap()
                .hold_auto_wake,
            remove_project
        );
        assert_eq!(
            store
                .list_thread_events(&parent.id, None, 10)
                .await
                .unwrap()
                .iter()
                .any(|e| matches!(e.payload, EventPayload::WorkerWake(_))),
            !remove_project
        );
        drop(client);
        server.shutdown().await.unwrap();
        close_store(store).await;
    }
}
