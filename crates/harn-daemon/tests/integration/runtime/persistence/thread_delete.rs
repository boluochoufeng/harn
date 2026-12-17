//! Interleaves deletion with reads of an older worker projection or dispatch target.

use super::super::workers::{child, dispatch, request, wait_status};
use super::{
    Arc, DaemonServer, Duration, Fault, RpcClient, ScriptedFakeDriver, ShortTempDir, Store,
    close_store, fault_store::ReadGate, start, timeout,
};
use harn_protocol::*;

async fn subscriber(server: &DaemonServer, workspace_id: Option<WorkspaceId>) -> RpcClient {
    let mut client = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = client
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id,
            }),
        )
        .await;
    while client.next_notification().await.method != NOTIF_PROJECTION_SNAPSHOT_END {}
    client
}

#[tokio::test]
async fn delete_serializes_with_settlement_and_publishes_detached_batch() {
    for (delete_parent, mode) in [
        (false, WorkerWakeMode::Manual),
        (true, WorkerWakeMode::Manual),
        (true, WorkerWakeMode::Auto),
    ] {
        let temp = ShortTempDir::new("settledel");
        let driver = Arc::new(ScriptedFakeDriver::new());
        let gates = Arc::new(super::fault_store::ReadGates::default());
        let (server, store, mut client, parent) =
            start(&temp, driver.clone(), Fault::ReadGate(gates.clone())).await;
        store
            .set_provider_worker_access(&parent.provider_instance_id, WorkerAccess::Enabled, 1)
            .await
            .unwrap();
        let (entered, release) = driver.pause_next_start();
        let batch = dispatch(&mut client, &request(&parent, mode, &["wait_complete"])).await;
        entered.notified().await;
        let child = child(&batch, 0);
        let error = client
            .call_err(
                METHOD_THREAD_DELETE,
                Some(ThreadDeleteParams {
                    thread_id: parent.id.clone(),
                }),
            )
            .await;
        assert!(error.message.contains("running worker"), "{error:?}");
        if mode == WorkerWakeMode::Auto {
            store
                .set_thread_hold_auto_wake(&parent.id, AutoWakeHold::Hold, 2)
                .await
                .unwrap();
        }
        release.notify_one();
        let mut global = subscriber(&server, None).await;
        let mut filtered = subscriber(&server, Some(parent.workspace_id.clone())).await;
        let gate = ReadGate::default();
        let (read, resume) = (gate.entered.clone(), gate.release.clone());
        *gates.batch_gate.lock().unwrap() = Some(gate);
        driver.telemetry().finish.notify_one();
        timeout(Duration::from_secs(5), read.notified())
            .await
            .unwrap();
        let target = if delete_parent { &parent.id } else { child };
        let gate = ReadGate::default();
        let (started, allow) = (gate.entered.clone(), gate.release.clone());
        *gates.thread_gate.lock().unwrap() = Some((target.clone(), gate));
        let (result, ()) = tokio::join!(
            client.call::<_, ThreadDeleteResult>(
                METHOD_THREAD_DELETE,
                Some(ThreadDeleteParams {
                    thread_id: target.clone()
                })
            ),
            async {
                timeout(Duration::from_secs(5), started.notified())
                    .await
                    .unwrap();
                allow.notify_one();
                resume.notify_one();
            }
        );
        assert_eq!(&result.thread_id, target);
        if delete_parent {
            assert_eq!(result.detached_child_ids, std::slice::from_ref(child));
            assert!(
                store
                    .get_worker_batch(&batch.batch_id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                store
                    .get_thread(child)
                    .await
                    .unwrap()
                    .unwrap()
                    .parent_thread_id
                    .is_none()
            );
        } else {
            for (client, global) in [(&mut global, true), (&mut filtered, false)] {
                let mut removed = false;
                let mut cleared = false;
                let mut old = false;
                loop {
                    let n = client.next_notification().await;
                    match n.method.as_str() {
                        NOTIF_CATALOG_CHANGED => {
                            assert!(global && old && !cleared);
                            let change: CatalogChangedNotification =
                                serde_json::from_value(n.params.unwrap()).unwrap();
                            assert!(
                                matches!(change,CatalogChangedNotification::ThreadRemoved{thread_id,..} if thread_id==*child)
                            );
                            removed = true;
                        }
                        NOTIF_WORKER_BATCH_CHANGED => {
                            let update: WorkerBatchChangedNotification =
                                serde_json::from_value(n.params.unwrap()).unwrap();
                            assert_eq!(update.batch.batch_id, batch.batch_id);
                            if update.batch.runs[0].worker_thread_id.is_none() {
                                assert_eq!(removed, global);
                                assert!(old);
                                cleared = true;
                            } else {
                                assert!(!removed && !cleared);
                                old = matches!(
                                    update.batch.runs[0].status,
                                    WorkerRunStatus::Settled { .. }
                                );
                            }
                        }
                        NOTIF_FOCUS_COUNTS_CHANGED if cleared => {
                            let counts: FocusCountsChangedNotification =
                                serde_json::from_value(n.params.unwrap()).unwrap();
                            assert_eq!(FocusCounts::from(counts), FocusCounts::default());
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        server.shutdown().await.unwrap();
        close_store(store).await;
    }
}

#[tokio::test]
async fn delete_after_reuse_preflight_prevents_worker_reservation() {
    let temp = ShortTempDir::new("reusedel");
    let gates = Arc::new(super::fault_store::ReadGates::default());
    let (server, store, mut client, parent) = start(
        &temp,
        Arc::new(ScriptedFakeDriver::new()),
        Fault::ReadGate(gates.clone()),
    )
    .await;
    store
        .set_provider_worker_access(&parent.provider_instance_id, WorkerAccess::Enabled, 1)
        .await
        .unwrap();
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Manual, &["review"]),
    )
    .await;
    let child = child(&batch, 0);
    wait_status(&mut client, &parent, child, ThreadStatus::Ready).await;
    let mut reuse = request(&parent, WorkerWakeMode::Manual, &["followup"]);
    reuse.tasks[0].target = WorkerTaskTarget::ExistingWorker {
        worker_thread_id: child.clone(),
    };
    let gate = ReadGate::default();
    let (read, resume) = (gate.entered.clone(), gate.release.clone());
    *gates.thread_gate.lock().unwrap() = Some((child.clone(), gate));
    let mut other = RpcClient::connect(server.socket_path()).await;
    let (err, ()) = tokio::join!(
        client.call_err(METHOD_WORKER_DISPATCH, Some(reuse)),
        async {
            timeout(Duration::from_secs(5), read.notified())
                .await
                .unwrap();
            let _: ThreadDeleteResult = other
                .call(
                    METHOD_THREAD_DELETE,
                    Some(ThreadDeleteParams {
                        thread_id: child.clone(),
                    }),
                )
                .await;
            resume.notify_one();
        }
    );
    assert!(matches!(
        err.code,
        RPC_CODE_INVALID_STATE_TRANSITION | RPC_CODE_NOT_FOUND
    ));
    let batches = store
        .list_worker_batches(Some(&parent.id), None)
        .await
        .unwrap();
    assert_eq!(batches.len(), 1);
    assert!(batches[0].runs[0].worker_thread_id.is_none());
    server.shutdown().await.unwrap();
    close_store(store).await;
}
