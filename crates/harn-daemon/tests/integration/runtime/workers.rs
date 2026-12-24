//! Exercises dispatch, scheduling, settlement and recovery over the daemon socket.

mod bridge;
mod isolated;

use super::scripted_driver::{
    ScriptedFakeDriver, create_thread, seed_project_ws_provider, send_message,
    wait_for_thread_status,
};
use crate::common::{RpcClient, ShortTempDir};
use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::*;
use harn_store::{
    NewEvent, NewWorkerBatch, NewWorkerRun, ThreadTransitionCommit, WakeClaimMode,
    WorkerCommitEffect, WorkerThreadTarget,
};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::time;

async fn setup(temp: &ShortTempDir) -> (DaemonServer, Arc<ScriptedFakeDriver>, RpcClient, Thread) {
    setup_with_config(
        temp,
        DaemonConfig::from_data_dir(temp.data_dir())
            .expect("short test home fits the Unix socket limit"),
    )
    .await
}

async fn setup_with_config(
    temp: &ShortTempDir,
    config: DaemonConfig,
) -> (DaemonServer, Arc<ScriptedFakeDriver>, RpcClient, Thread) {
    let driver = Arc::new(ScriptedFakeDriver::new());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(driver.clone()),
    )
    .await
    .expect("fixture has an unused socket and database");
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws, provider) =
        seed_project_ws_provider(&mut client, &temp.repo_dir(), HomeIsolation::HostDefault).await;
    let parent = create_thread(&mut client, &ws, &provider.id, None).await;
    access(&mut client, &parent, WorkerAccess::Enabled).await;
    (server, driver, client, parent)
}

async fn access(client: &mut RpcClient, parent: &Thread, access: WorkerAccess) {
    let accounts: Vec<ProviderInstance> = client
        .call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    let account = accounts
        .into_iter()
        .find(|p| p.id == parent.provider_instance_id)
        .expect("the parent references a registered provider");
    let _: ProviderInstance = client
        .call(
            METHOD_PROVIDER_UPDATE_INSTANCE,
            Some(ProviderUpdateInstanceParams {
                instance_id: account.id,
                expected_revision: account.revision,
                settings: ProviderSettings {
                    worker_access: access,
                    ..account.settings
                },
            }),
        )
        .await;
}

/// Prepares a dispatch request for a parent and a list of fresh worker briefs.
pub(super) fn request(
    parent: &Thread,
    mode: WorkerWakeMode,
    briefs: &[&str],
) -> WorkerDispatchParams {
    WorkerDispatchParams {
        parent_thread_id: parent.id.clone(),
        wake_mode: mode,
        idempotency_key: None,
        tasks: briefs
            .iter()
            .map(|brief| WorkerTaskSpec {
                target: WorkerTaskTarget::NewThread {
                    workspace: harn_protocol::WorkerWorkspaceMode::Inherit {},
                    provider_instance_id: parent.provider_instance_id.clone(),
                    model_id: None,
                },
                brief: (*brief).into(),
                paths: vec![],
                reasoning_effort: None,
            })
            .collect(),
    }
}

/// Returns the batch committed by a successful dispatch.
pub(super) async fn dispatch(
    client: &mut RpcClient,
    params: &WorkerDispatchParams,
) -> WorkerBatchSummary {
    client
        .call::<_, WorkerDispatchResult>(METHOD_WORKER_DISPATCH, Some(params))
        .await
        .batch
}

/// Identifies a freshly reserved worker by task position.
pub(super) fn child(batch: &WorkerBatchSummary, i: usize) -> &ThreadId {
    batch.runs[i]
        .worker_thread_id
        .as_ref()
        .expect("fresh dispatch retains the child link")
}

/// Waits for a thread in the parent workspace to reach the expected status.
pub(super) async fn wait_status(
    client: &mut RpcClient,
    parent: &Thread,
    id: &ThreadId,
    status: ThreadStatus,
) -> Thread {
    wait_for_thread_status(client, &parent.workspace_id, id, |s| *s == status).await
}

async fn status(client: &mut RpcClient, batch: &WorkerBatchSummary) -> WorkerBatchSummary {
    let result: WorkerStatusResult = client
        .call(
            METHOD_WORKER_STATUS,
            Some(WorkerStatusParams {
                parent_thread_id: batch.parent_thread_id.clone(),
                batch_id: Some(batch.batch_id.clone()),
            }),
        )
        .await;
    result
        .batches
        .into_iter()
        .next()
        .expect("an owned batch query returns exactly one projection")
}

fn wake(parent: &Thread) -> WorkerWakeNowParams {
    WorkerWakeNowParams {
        parent_thread_id: parent.id.clone(),
        batch_id: None,
        retry_parent_turn_id: None,
    }
}

async fn history(server: &DaemonServer, parent: &ThreadId) -> Vec<EventPayload> {
    server
        .store()
        .list_thread_events(parent, None, 100)
        .await
        .expect("the parent history remains available")
        .into_iter()
        .map(|e| e.payload)
        .collect()
}

async fn wakes(server: &DaemonServer, parent: &Thread) -> Vec<Vec<WorkerWakeItem>> {
    history(server, &parent.id)
        .await
        .into_iter()
        .filter_map(|e| {
            if let EventPayload::WorkerWake(w) = e {
                Some(w.runs)
            } else {
                None
            }
        })
        .collect()
}

async fn queue(
    client: &mut RpcClient,
    parent: &Thread,
    revision: u64,
    action: QueueAction,
) -> ThreadQueue {
    client
        .call(
            METHOD_THREAD_QUEUE,
            Some(ThreadQueueParams {
                thread_id: parent.id.clone(),
                revision,
                action,
            }),
        )
        .await
}

async fn enqueue(client: &mut RpcClient, parent: &Thread) {
    let sent = send_message(client, &parent.id, "wait_complete").await;
    queue(
        client,
        parent,
        0,
        QueueAction::Enqueue {
            client_request_id: None,
            turn_id: sent.turn_id,
            message: QueuedMessage {
                text: "queued".into(),
                context: None,
                reasoning_effort: None,
            },
        },
    )
    .await;
}

/// Bounds the wait for a scripted driver or scheduler checkpoint.
const CHECKPOINT_TIMEOUT: Duration = Duration::from_secs(5);

async fn wait_for_queue_completion(client: &mut RpcClient, parent: &Thread) {
    time::timeout(CHECKPOINT_TIMEOUT, async {
        loop {
            if queue(client, parent, 0, QueueAction::Get)
                .await
                .items
                .is_empty()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the unpaused queue must drain after the summary");
    wait_status(client, parent, &parent.id, ThreadStatus::Ready).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_races_direct_send_and_worker_dispatch_without_partial_claims() {
    use harn_store::{Store, TursoStore};
    for method in [METHOD_THREAD_SEND_MESSAGE, METHOD_WORKER_DISPATCH] {
        let temp = ShortTempDir::new("stoprace");
        let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
        let (server, _driver, mut work, parent) = setup_with_config(&temp, config.clone()).await;
        let mut stop = RpcClient::connect(server.socket_path()).await;
        let params = if method == METHOD_THREAD_SEND_MESSAGE {
            serde_json::json!({"thread_id":parent.id, "text":"hold_open"})
        } else {
            serde_json::to_value(request(&parent, WorkerWakeMode::Manual, &["hold_open"])).unwrap()
        };
        let barrier = tokio::sync::Barrier::new(2);
        let (sent, shutdown) = tokio::join!(
            async {
                barrier.wait().await;
                work.try_send_request(42_i64.into(), method, Some(params))
                    .await
            },
            async {
                barrier.wait().await;
                stop.call_raw(METHOD_SYSTEM_SHUTDOWN, None::<()>).await
            },
        );
        let response = match sent {
            Ok(()) => work.recv_frame_or_eof().await,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                None
            }
            Err(err) => panic!("work request failed: {err}"),
        };
        let accepted = match shutdown {
            RpcResponse::Ok { .. } => {
                if let Some(frame) = response {
                    assert!(
                        matches!(frame, RpcFrame::Response(RpcResponse::Err {error, ..})
                        if error.message == "daemon is shutting down")
                    );
                }
                false
            }
            RpcResponse::Err { error, .. } => {
                assert!(matches!(
                    error.kind(),
                    Some(RpcErrorKind::DaemonBusy { .. })
                ));
                assert!(matches!(
                    response,
                    Some(RpcFrame::Response(RpcResponse::Ok { .. }))
                ));
                true
            }
        };
        drop((work, stop));
        server.shutdown().await.unwrap();
        let store = TursoStore::open(config.db_path()).await.unwrap();
        let batches = store
            .list_worker_batches(Some(&parent.id), None)
            .await
            .unwrap();
        let events = store
            .list_thread_events(&parent.id, None, 100)
            .await
            .unwrap();
        assert_eq!(
            batches.len(),
            usize::from(accepted && method == METHOD_WORKER_DISPATCH)
        );
        assert_eq!(
            events
                .iter()
                .any(|e| matches!(e.payload, EventPayload::UserMessage(_))),
            accepted && method == METHOD_THREAD_SEND_MESSAGE
        );
        if !accepted {
            assert!(events.is_empty());
            assert_eq!(
                store.get_thread(&parent.id).await.unwrap().unwrap().status,
                ThreadStatus::Idle
            );
            assert_eq!(
                store
                    .list_threads(Some(&parent.workspace_id))
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn shutdown_is_busy_from_child_launch_through_parent_wake() {
    let temp = ShortTempDir::new("wkstop");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let (launching, start) = driver.pause_next_start();
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["wait_complete"]),
    )
    .await;
    time::timeout(CHECKPOINT_TIMEOUT, launching.notified())
        .await
        .unwrap();
    let busy = client.call_err(METHOD_SYSTEM_SHUTDOWN, None::<()>).await;
    assert!(matches!(
        busy.kind(),
        Some(RpcErrorKind::DaemonBusy {
            active_turns: 1,
            active_operations: 1..
        })
    ));
    start.notify_one();
    let (waking, wake) = driver.pause_next_start();
    driver.telemetry().finish.notify_one();
    time::timeout(CHECKPOINT_TIMEOUT, async {
        let ready = waking.notified();
        tokio::pin!(ready);
        loop {
            tokio::select! {
                () = &mut ready => break,
                error = client.call_err(METHOD_SYSTEM_SHUTDOWN, None::<()>) => {
                    assert!(matches!(error.kind(), Some(RpcErrorKind::DaemonBusy { .. })));
                }
            }
        }
    })
    .await
    .unwrap();
    let mut observer = RpcClient::connect(server.socket_path()).await;
    let busy = observer.call_err(METHOD_SYSTEM_SHUTDOWN, None::<()>).await;
    assert!(matches!(
        busy.kind(),
        Some(RpcErrorKind::DaemonBusy {
            active_turns: 1,
            active_operations: 1..
        })
    ));
    assert_eq!(wakes(&server, &parent).await[0][0].batch_id, batch.batch_id);
    wake.notify_one();
    wait_status(&mut observer, &parent, &parent.id, ThreadStatus::Ready).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn parallel_auto_is_ordered_scoped_and_merged_before_queue() {
    let temp = ShortTempDir::new("merged");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let targets: WorkerListTargetsResult =
        client.call(METHOD_WORKER_LIST_TARGETS, None::<()>).await;
    assert_eq!(
        driver_descriptor(targets.targets[0].driver_kind)
            .worker_protection
            .read_only,
        "Sandboxed read-only (prompts on escalation)"
    );
    assert_eq!(targets.targets[0].models.len(), 1);
    enqueue(&mut client, &parent).await;
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["fast", "deny_approval"]),
    )
    .await;
    let slow = child(&batch, 1);
    let decision = wait_for_thread_status(&mut client, &parent.workspace_id, slow, |s| {
        matches!(s, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    let ThreadStatus::NeedsDecision { approval_id, .. } = decision.status else {
        unreachable!()
    };
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Idle).await;
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert_eq!(
        server.store().focus_counts().await.unwrap().needs_decision,
        1
    );
    assert!(wakes(&server, &parent).await.is_empty());
    let paused = queue(&mut client, &parent, 1, QueueAction::Pause).await;
    let resumed = queue(&mut client, &parent, paused.revision, QueueAction::Resume).await;
    assert!(!resumed.paused && resumed.items.len() == 1);

    let mut sub = RpcClient::connect(server.socket_path()).await;
    for workspace in [
        WorkspaceId::try_new("ws_other").unwrap(),
        parent.workspace_id.clone(),
    ] {
        let _: SystemSubscribeEventsResult = sub
            .call(
                METHOD_SYSTEM_SUBSCRIBE_EVENTS,
                Some(SystemSubscribeEventsParams {
                    after_seq: EventSeq::ZERO,
                    workspace_id: Some(workspace.clone()),
                }),
            )
            .await;
        let mut seen = Vec::new();
        loop {
            let n = sub.next_notification().await;
            match n.method.as_str() {
                NOTIF_CATALOG_SNAPSHOT => panic!("filtered subscription received the catalog"),
                NOTIF_WORKER_BATCH_CHANGED => {
                    let event: WorkerBatchChangedNotification =
                        serde_json::from_value(n.params.unwrap()).unwrap();
                    assert_eq!(event.workspace_id, workspace);
                    seen.push(event.batch.batch_id);
                }
                NOTIF_PROJECTION_SNAPSHOT_END => break,
                _ => {}
            }
        }
        assert_eq!(
            seen,
            if workspace == parent.workspace_id {
                vec![batch.batch_id.clone()]
            } else {
                vec![]
            }
        );
    }
    let _: ThreadResolveApprovalResult = client
        .call(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: slow.clone(),
                approval_id,
                decision: ApprovalDecision::Deny { reason: None },
            }),
        )
        .await;
    loop {
        let n = sub.next_notification().await;
        if n.method == NOTIF_WORKER_BATCH_CHANGED {
            let event: WorkerBatchChangedNotification =
                serde_json::from_value(n.params.unwrap()).unwrap();
            assert_eq!(event.batch.batch_id, batch.batch_id);
            assert_eq!(event.parent_thread_id, parent.id);
            if matches!(
                event.batch.runs[1].status,
                WorkerRunStatus::Settled {
                    delivery: WorkerDeliveryState::Submitted { .. },
                    ..
                }
            ) {
                break;
            }
        }
    }
    wait_for_queue_completion(&mut client, &parent).await;
    let merged = wakes(&server, &parent).await;
    assert_eq!(merged.len(), 1);
    assert!(
        merged[0]
            .iter()
            .map(|r| &r.run_id)
            .eq(batch.runs.iter().map(|r| &r.run_id))
    );
    let events = history(&server, &parent.id).await;
    let prompts: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            EventPayload::UserMessage(m) => Some(m.text.as_str()),
            EventPayload::WorkerWake(_) => Some("wake"),
            _ => None,
        })
        .collect();
    assert_eq!(prompts, ["wait_complete", "wake", "queued"]);
    assert_eq!(server.store().focus_counts().await.unwrap().ready, 1);
    assert!(matches!(
        history(&server, slow).await.as_slice(),
        [
            EventPayload::WorkerBrief(_),
            EventPayload::TurnStarted(_),
            ..
        ]
    ));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn partial_wake_leaves_sibling_for_a_later_automatic_turn() {
    let temp = ShortTempDir::new("partial");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["fast", "wait_complete"]),
    )
    .await;
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Idle).await;
    let _: WorkerWakeNowResult = client
        .call(METHOD_WORKER_WAKE_NOW, Some(wake(&parent)))
        .await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let results = wakes(&server, &parent).await;
    assert_eq!(results.len(), 2);
    for (i, runs) in results.iter().enumerate() {
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, batch.runs[i].run_id);
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_reuse_replays_before_busy_and_access_checks_and_cancels_exact_turn() {
    let temp = ShortTempDir::new("reuse");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let first = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Manual, &["first"]),
    )
    .await;
    let worker = wait_status(&mut client, &parent, child(&first, 0), ThreadStatus::Ready).await;
    assert!(worker.provider_session_id.is_some());
    assert_eq!(
        client
            .call_err(
                METHOD_WORKER_DISPATCH,
                Some(request(&worker, WorkerWakeMode::Auto, &["nested"]))
            )
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    let mut params = request(&parent, WorkerWakeMode::Manual, &["wait_cancel"]);
    params.tasks[0].target = WorkerTaskTarget::ExistingWorker {
        worker_thread_id: worker.id.clone(),
    };
    params.idempotency_key = Some("review".into());
    let second = dispatch(&mut client, &params).await;
    assert_ne!(first.runs[0].child_turn_id, second.runs[0].child_turn_id);
    let mut busy = params.clone();
    busy.idempotency_key = None;
    assert_eq!(
        client
            .call_err(METHOD_WORKER_DISPATCH, Some(busy))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    access(&mut client, &parent, WorkerAccess::Disabled).await;
    assert_eq!(dispatch(&mut client, &params).await, second);
    params.tasks[0].brief = "changed".into();
    assert_eq!(
        client
            .call_err(METHOD_WORKER_DISPATCH, Some(params))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    let cancel = WorkerCancelParams {
        parent_thread_id: parent.id.clone(),
        run_id: second.runs[0].run_id.clone(),
    };
    let _: WorkerCancelResult = client.call(METHOD_WORKER_CANCEL, Some(&cancel)).await;
    let finished = wait_status(&mut client, &parent, &worker.id, ThreadStatus::Idle).await;
    assert_eq!(finished.provider_session_id, worker.provider_session_id);
    let cancelled: WorkerCancelResult = client.call(METHOD_WORKER_CANCEL, Some(&cancel)).await;
    assert!(matches!(
        cancelled.run.status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Cancelled {
                reason: WorkerCancelReason::WorkerCancel
            },
            ..
        }
    ));
    assert_eq!(driver.telemetry().start_specs.lock().unwrap().len(), 1);
    assert!(wakes(&server, &parent).await.is_empty());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_all_holds_idle_parent_and_pauses_queue_even_during_child_launch() {
    let temp = ShortTempDir::new("stop");
    let (server, driver, mut client, parent) = setup(&temp).await;
    enqueue(&mut client, &parent).await;
    let (entered, release) = driver.pause_next_start();
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["wait_cancel"]),
    )
    .await;
    entered.notified().await;
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert_delete_blocked(&mut client, child(&batch, 0)).await;
    let stopped: WorkerStopAllResult = client
        .call(
            METHOD_WORKER_STOP_ALL,
            Some(WorkerStopAllParams {
                parent_thread_id: parent.id.clone(),
            }),
        )
        .await;
    assert_eq!(stopped.run_ids, [batch.runs[0].run_id.clone()]);
    assert_delete_blocked(&mut client, child(&batch, 0)).await;
    release.notify_one();
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Idle).await;
    let paused = queue(&mut client, &parent, 0, QueueAction::Get).await;
    assert!(paused.paused);
    let held = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert!(held.hold_auto_wake);
    let run = status(&mut client, &batch).await.runs.remove(0);
    assert!(matches!(
        run.status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Cancelled {
                reason: WorkerCancelReason::UserStopAll
            },
            delivery: WorkerDeliveryState::Pending,
            ..
        }
    ));
    send_message(&mut client, &parent.id, "direct").await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    let resumed = queue(&mut client, &parent, paused.revision, QueueAction::Resume).await;
    assert!(resumed.items.is_empty() && !resumed.paused);
    let held = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert!(held.hold_auto_wake);
    assert_eq!(status(&mut client, &batch).await.runs[0], run);
    assert!(wakes(&server, &parent).await.is_empty());
    assert_eq!(
        driver.telemetry().sent_prompts.lock().unwrap().as_slice(),
        ["wait_complete", "direct", "queued"]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_results_do_not_block_queue_and_require_named_wake() {
    let temp = ShortTempDir::new("manual");
    let (server, driver, mut client, parent) = setup(&temp).await;
    enqueue(&mut client, &parent).await;
    let batch = dispatch(
        &mut client,
        &request(
            &parent,
            WorkerWakeMode::Manual,
            &[
                "wait_cancel",
                "worker_usage",
                "worker_acp",
                "worker_denied",
                "usage_boot1",
                "worker_eof",
                "stream_rate_limit_err",
            ],
        ),
    )
    .await;
    driver.telemetry().finish.notify_one();
    wait_for_queue_completion(&mut client, &parent).await;
    for i in 1..5 {
        wait_status(&mut client, &parent, child(&batch, i), ThreadStatus::Ready).await;
    }
    for i in 5..7 {
        wait_for_thread_status(&mut client, &parent.workspace_id, child(&batch, i), |s| {
            matches!(s, ThreadStatus::Error { .. })
        })
        .await;
    }
    let runs = status(&mut client, &batch).await.runs;
    assert!(matches!(runs[0].status, WorkerRunStatus::Running));
    let completed = |i: usize| {
        let WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Completed { summary, usage, .. },
            ..
        } = &runs[i].status
        else {
            panic!("worker {i} did not complete")
        };
        (summary, usage)
    };
    assert_eq!(
        completed(1),
        (
            &WorkerResultSummary::Text {
                text: "All tests passed.".into(),
                truncated: false
            },
            &Some(WorkerTurnUsage {
                input_tokens: 150,
                output_tokens: 50
            })
        )
    );
    assert_eq!(
        completed(2).0,
        &WorkerResultSummary::Text {
            text: "ACP result".into(),
            truncated: false
        }
    );
    assert_eq!(
        completed(3).0,
        &WorkerResultSummary::EmptyAfterDenial {
            denied_tool_count: 1
        }
    );
    assert_eq!(completed(4).0, &WorkerResultSummary::Empty);
    assert!(runs[5..].iter().all(|r| matches!(
        r.status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Failed { .. },
            ..
        }
    )));
    assert!(wakes(&server, &parent).await.is_empty());
    let mut params = wake(&parent);
    assert_eq!(
        client
            .call_err(METHOD_WORKER_WAKE_NOW, Some(&params))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    params.batch_id = Some(batch.batch_id.clone());
    let _: WorkerWakeNowResult = client.call(METHOD_WORKER_WAKE_NOW, Some(params)).await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    assert_eq!(wakes(&server, &parent).await[0].len(), 6);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn wake_send_failure_quarantines_reused_session_until_explicit_retry() {
    let temp = ShortTempDir::new("uncertain");
    let (server, driver, mut client, parent) = setup(&temp).await;
    send_message(&mut client, &parent.id, "warm session").await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["wait_complete"]),
    )
    .await;
    time::timeout(CHECKPOINT_TIMEOUT, async {
        while driver.telemetry().sent_prompts.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    driver
        .telemetry()
        .fail_next_send
        .store(true, Ordering::SeqCst);
    driver.telemetry().finish.notify_one();
    let failed = wait_for_thread_status(&mut client, &parent.workspace_id, &parent.id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    assert!(failed.hold_auto_wake);
    assert_eq!(driver.telemetry().sent_prompts.lock().unwrap().len(), 3);
    let WorkerRunStatus::Settled {
        delivery: WorkerDeliveryState::UncertainDelivery { parent_turn_id },
        ..
    } = status(&mut client, &batch).await.runs.remove(0).status
    else {
        panic!("send failure must retain the uncertain attempt")
    };
    let mut params = wake(&parent);
    assert_eq!(
        client
            .call_err(METHOD_WORKER_WAKE_NOW, Some(&params))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    params.retry_parent_turn_id = Some(parent_turn_id);
    let retried: WorkerWakeNowResult = client.call(METHOD_WORKER_WAKE_NOW, Some(params)).await;
    let ready = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    assert!(!ready.hold_auto_wake);
    let WorkerRunStatus::Settled { delivery, .. } =
        status(&mut client, &batch).await.runs.remove(0).status
    else {
        panic!("replay preserves settlement")
    };
    assert_eq!(
        delivery,
        WorkerDeliveryState::Submitted {
            parent_turn_id: retried.parent_turn_id
        }
    );
    assert_eq!(driver.telemetry().sent_prompts.lock().unwrap().len(), 4);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_wake_before_submission_releases_claim_and_holds_parent() {
    let temp = ShortTempDir::new("unsent");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Manual, &["result"]),
    )
    .await;
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Ready).await;
    let (entered, release) = driver.pause_next_start();
    let mut second = RpcClient::connect(server.socket_path()).await;
    let mut params = wake(&parent);
    params.batch_id = Some(batch.batch_id.clone());
    let (error, ()) = tokio::join!(
        second.call_err(METHOD_WORKER_WAKE_NOW, Some(params)),
        async {
            entered.notified().await;
            assert_delete_blocked(&mut client, &parent.id).await;
            let _: ThreadCancelTurnResult = client
                .call(
                    METHOD_THREAD_CANCEL_TURN,
                    Some(ThreadCancelTurnParams {
                        target: harn_protocol::CancelTarget::ActiveTurn,
                        thread_id: parent.id.clone(),
                    }),
                )
                .await;
            release.notify_one();
        }
    );
    assert_eq!(error.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert!(
        wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle)
            .await
            .hold_auto_wake
    );
    assert!(matches!(
        status(&mut client, &batch).await.runs[0].status,
        WorkerRunStatus::Settled {
            delivery: WorkerDeliveryState::Pending,
            ..
        }
    ));
    assert_eq!(driver.telemetry().sent_prompts.lock().unwrap().len(), 1);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_fails_orphaned_workers_and_quarantines_abandoned_claims() {
    let temp = ShortTempDir::new("workerboot");
    let (server, _driver, mut client, parent) = setup(&temp).await;
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["result", "hold_open"]),
    )
    .await;
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Idle).await;
    let run = &batch.runs[0];
    // Persist exactly the crash boundary between claiming a partial wake and sending it.
    let attempt = TurnId::try_new("trn_abandoned").unwrap();
    server
        .store()
        .transition_thread_status_with_event(ThreadTransitionCommit {
            thread_id: parent.id.clone(),
            expected: ThreadStatus::Idle,
            next: ThreadStatus::Running {
                turn_id: attempt.clone(),
            },
            worker_effect: Some(WorkerCommitEffect::ClaimWake {
                mode: WakeClaimMode::PendingOnly,
                run_ids: vec![run.run_id.clone()],
            }),
            event: NewEvent {
                thread_id: parent.id.clone(),
                turn_id: Some(attempt.clone()),
                created_at_ms: batch.created_at_ms,
                payload: EventPayload::WorkerWake(WorkerWakeEvent {
                    runs: vec![WorkerWakeItem {
                        workspace: run.workspace.clone(),
                        changes: harn_protocol::WorkerChangeReport::NotTracked,
                        batch_id: batch.batch_id.clone(),
                        run_id: run.run_id.clone(),
                        worker_thread_id: run.worker_thread_id.clone(),
                        child_turn_id: run.child_turn_id.clone(),
                        outcome_kind: WorkerOutcomeKind::Completed,
                        summary: "result".into(),
                    }],
                }),
            },
            queue: None,
        })
        .await
        .unwrap();
    drop(client);
    server.shutdown().await.unwrap();
    let driver = Arc::new(ScriptedFakeDriver::new());
    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir())
            .expect("short test home fits the Unix socket limit"),
        DriverRegistry::empty().with_driver(driver.clone()),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let runs = status(&mut client, &batch).await.runs;
    let WorkerRunStatus::Settled { delivery, .. } = &runs[0].status else {
        panic!("the claimed run remains settled")
    };
    assert_eq!(
        *delivery,
        WorkerDeliveryState::UncertainDelivery {
            parent_turn_id: attempt.clone()
        }
    );
    let WorkerRunStatus::Settled {
        outcome: WorkerRunOutcome::Failed { code, .. },
        delivery: WorkerDeliveryState::Pending,
        ..
    } = &runs[1].status
    else {
        panic!("the interrupted turn must fail and remain pending")
    };
    assert_eq!(code, "daemon_restarted");
    let recovered = server
        .store()
        .get_thread(&parent.id)
        .await
        .unwrap()
        .unwrap();
    assert!(recovered.hold_auto_wake);
    assert!(driver.telemetry().sent_prompts.lock().unwrap().is_empty());
    assert_eq!(wakes(&server, &parent).await.len(), 1);

    let mut params = wake(&parent);
    params.retry_parent_turn_id = Some(TurnId::try_new("trn_wrong").unwrap());
    assert_eq!(
        client
            .call_err(METHOD_WORKER_WAKE_NOW, Some(&params))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    assert_eq!(status(&mut client, &batch).await.runs, runs);
    params.retry_parent_turn_id = Some(attempt);
    let _: WorkerWakeNowResult = client.call(METHOD_WORKER_WAKE_NOW, Some(params)).await;
    let ready = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    assert!(!ready.hold_auto_wake);
    let merged = wakes(&server, &parent).await;
    assert_eq!(merged.len(), 2);
    assert!(
        merged[1]
            .iter()
            .map(|run| &run.run_id)
            .eq(runs.iter().map(|run| &run.run_id))
    );
    assert_eq!(driver.telemetry().sent_prompts.lock().unwrap().len(), 1);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn removing_parent_workspace_reclaims_batch_and_stops_workers() {
    let temp = ShortTempDir::new("removegroup");
    let (server, _, mut client, parent) = setup(&temp).await;
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["wait_cancel"]),
    )
    .await;
    let project_id = server
        .store()
        .get_workspace(&parent.workspace_id)
        .await
        .unwrap()
        .unwrap()
        .project_id;
    let _: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id,
                expected_workspace_ids: vec![parent.workspace_id],
                remove_mode: RemoveMode::Force,
            }),
        )
        .await;
    assert!(
        server
            .store()
            .get_worker_batch(&batch.batch_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        server
            .store()
            .get_thread(child(&batch, 0))
            .await
            .unwrap()
            .is_none()
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn parent_completion_merges_ready_batches_oldest_first_and_keeps_usage_per_turn() {
    let temp = ShortTempDir::new("mergeorder");
    let (server, driver, mut client, parent) = setup(&temp).await;
    send_message(&mut client, &parent.id, "wait_complete").await;
    let first = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["usage_boot1"]),
    )
    .await;
    let worker = child(&first, 0);
    wait_status(&mut client, &parent, worker, ThreadStatus::Idle).await;
    let mut second = request(&parent, WorkerWakeMode::Auto, &["usage_boot2"]);
    second.tasks[0].target = WorkerTaskTarget::ExistingWorker {
        worker_thread_id: worker.clone(),
    };
    let second = dispatch(&mut client, &second).await;
    wait_status(&mut client, &parent, worker, ThreadStatus::Idle).await;
    let run = status(&mut client, &second).await.runs.remove(0);
    assert!(matches!(
        run.status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Completed {
                usage: Some(WorkerTurnUsage {
                    input_tokens: 18_449,
                    output_tokens: 11
                }),
                ..
            },
            delivery: WorkerDeliveryState::Pending,
            ..
        }
    ));
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let merged = wakes(&server, &parent).await;
    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged[0].iter().map(|r| &r.batch_id).collect::<Vec<_>>(),
        [&first.batch_id, &second.batch_id]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn dispatch_rejects_invalid_input_without_reserving_children() {
    let temp = ShortTempDir::new("badworker");
    let (server, _, mut client, parent) = setup(&temp).await;
    let mut params = request(&parent, WorkerWakeMode::Auto, &["review"]);
    params.tasks[0].paths = vec!["../other".into()];
    assert_eq!(
        client
            .call_err(METHOD_WORKER_DISPATCH, Some(&params))
            .await
            .code,
        RPC_CODE_INVALID_PARAMS
    );
    params.tasks.clear();
    assert_eq!(
        client
            .call_err(METHOD_WORKER_DISPATCH, Some(params))
            .await
            .code,
        RPC_CODE_INVALID_PARAMS
    );
    assert!(
        server
            .store()
            .list_worker_batches(None, None)
            .await
            .unwrap()
            .is_empty()
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_worker_send_settles_and_wakes_parent() {
    let temp = ShortTempDir::new("brieferror");
    let (server, driver, mut client, parent) = setup(&temp).await;
    driver
        .telemetry()
        .fail_next_send
        .store(true, Ordering::SeqCst);
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &["fail before streaming"]),
    )
    .await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    assert!(matches!(
        status(&mut client, &batch).await.runs[0].status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Failed { .. },
            delivery: WorkerDeliveryState::Submitted { .. },
            ..
        }
    ));
    assert_eq!(
        wakes(&server, &parent).await[0][0].outcome_kind,
        WorkerOutcomeKind::Failed
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_wake_and_partial_auto_wake_preserve_other_stopped_results() {
    let temp = ShortTempDir::new("manualhold");
    let (server, _, mut client, parent) = setup(&temp).await;
    let auto = request(&parent, WorkerWakeMode::Auto, &["wait_cancel"]);
    let first = dispatch(&mut client, &auto).await;
    let second = dispatch(&mut client, &auto).await;
    let stopped: WorkerStopAllResult = client
        .call(
            METHOD_WORKER_STOP_ALL,
            Some(WorkerStopAllParams {
                parent_thread_id: parent.id.clone(),
            }),
        )
        .await;
    assert_eq!(stopped.run_ids.len(), 2);
    for batch in [&first, &second] {
        wait_status(&mut client, &parent, child(batch, 0), ThreadStatus::Idle).await;
    }
    let manual = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Manual, &["result"]),
    )
    .await;
    wait_status(&mut client, &parent, child(&manual, 0), ThreadStatus::Ready).await;
    for batch in [&manual, &first] {
        let mut params = wake(&parent);
        params.batch_id = Some(batch.batch_id.clone());
        let _: WorkerWakeNowResult = client.call(METHOD_WORKER_WAKE_NOW, Some(params)).await;
        let held = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
        assert!(held.hold_auto_wake);
        assert!(matches!(
            status(&mut client, &second).await.runs[0].status,
            WorkerRunStatus::Settled {
                delivery: WorkerDeliveryState::Pending,
                ..
            }
        ));
    }
    let _: WorkerWakeNowResult = client
        .call(METHOD_WORKER_WAKE_NOW, Some(wake(&parent)))
        .await;
    let ready = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    assert!(!ready.hold_auto_wake);
    let deliveries = wakes(&server, &parent).await;
    assert!(deliveries.iter().map(|runs| &runs[0].batch_id).eq([
        &manual.batch_id,
        &first.batch_id,
        &second.batch_id
    ]));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_all_attempts_every_child_after_parent_and_child_cancel_errors() {
    let temp = ShortTempDir::new("stoperrors");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let prompt = "wait_cancel_in_approval";
    let sent = send_message(&mut client, &parent.id, prompt).await;
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Auto, &[prompt, prompt]),
    )
    .await;
    for id in [&parent.id, child(&batch, 0), child(&batch, 1)] {
        wait_for_thread_status(&mut client, &parent.workspace_id, id, |s| {
            matches!(s, ThreadStatus::NeedsDecision { .. })
        })
        .await;
    }
    driver
        .telemetry()
        .cancel_errors_remaining
        .store(2, Ordering::SeqCst);
    client
        .call_err(
            METHOD_WORKER_STOP_ALL,
            Some(WorkerStopAllParams {
                parent_thread_id: parent.id.clone(),
            }),
        )
        .await;
    let cancelled = driver.telemetry().cancelled_turns.lock().unwrap().clone();
    assert_eq!(cancelled[0], sent.turn_id);
    assert_eq!(cancelled.len(), 3);
    for run in &batch.runs {
        assert!(cancelled.contains(&run.child_turn_id));
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn dispatch_normalizes_replay_and_launch_fields_but_preserves_brief() {
    let temp = ShortTempDir::new("normalized");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let brief = "  verbatim  ";
    let params = |key: &str, model: &str, effort: &str, path: &str| {
        let mut params = request(&parent, WorkerWakeMode::Manual, &[brief]);
        params.idempotency_key = Some(key.into());
        params.tasks[0].target = WorkerTaskTarget::NewThread {
            workspace: harn_protocol::WorkerWorkspaceMode::Inherit {},
            provider_instance_id: parent.provider_instance_id.clone(),
            model_id: Some(model.into()),
        };
        params.tasks[0].reasoning_effort = Some(effort.into());
        params.tasks[0].paths = vec![path.into()];
        params
    };
    let batch = dispatch(
        &mut client,
        &params(" key ", " model ", " high ", " src/lib.rs "),
    )
    .await;
    let worker = wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Ready).await;
    assert_eq!(worker.model_id.as_deref(), Some("model"));
    let replay = dispatch(&mut client, &params("key", "model", "high", "src/lib.rs")).await;
    assert_eq!(replay.batch_id, batch.batch_id);
    assert_eq!(
        driver.telemetry().sent_efforts.lock().unwrap().as_slice(),
        [Some("high".into())]
    );
    assert!(
        history(&server, &worker.id)
            .await
            .iter()
            .any(|event| matches!(event,
                EventPayload::WorkerBrief(b) if b.brief == brief && b.paths == ["src/lib.rs"]
            ))
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn failure_after_cancel_retires_the_session_before_idle() {
    let temp = ShortTempDir::new("cancel-failure");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let telemetry = driver.telemetry();
    telemetry
        .restart_after_interrupt
        .store(true, Ordering::Release);
    let (entered, release) = driver.pause_next_close();
    let sent = send_message(&mut client, &parent.id, "rate_limit_after_cancel").await;
    let _: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: parent.id.clone(),
            }),
        )
        .await;
    time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("the cancelled failure must initiate session close");
    wait_status(
        &mut client,
        &parent,
        &parent.id,
        ThreadStatus::Running {
            turn_id: sent.turn_id,
        },
    )
    .await;
    release.notify_one();
    let idle = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
    assert!(idle.provider_session_id.is_some());

    // The same failure without cancellation must still reach the normal error path.
    send_message(&mut client, &parent.id, "rate_limit").await;
    wait_status(
        &mut client,
        &parent,
        &parent.id,
        ThreadStatus::Error {
            code: "rate_limited".into(),
            message: "usage limit exceeded".into(),
        },
    )
    .await;
    {
        let specs = telemetry.start_specs.lock().unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[1].existing_session_id, idle.provider_session_id);
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn interrupted_parent_closes_before_idle_and_wake_resumes_fresh_session() {
    let temp = ShortTempDir::new("wake-resume");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let telemetry = driver.telemetry();
    telemetry
        .restart_after_interrupt
        .store(true, Ordering::Release);
    let (entered, release) = driver.pause_next_close();
    let sent = send_message(&mut client, &parent.id, "wait_cancel").await;
    let cancel = ThreadCancelTurnParams {
        target: harn_protocol::CancelTarget::ActiveTurn,
        thread_id: parent.id.clone(),
    };
    let _: ThreadCancelTurnResult = client.call(METHOD_THREAD_CANCEL_TURN, Some(&cancel)).await;
    time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    let _: ThreadCancelTurnResult = client.call(METHOD_THREAD_CANCEL_TURN, Some(&cancel)).await;
    wait_status(
        &mut client,
        &parent,
        &parent.id,
        ThreadStatus::Running {
            turn_id: sent.turn_id,
        },
    )
    .await;
    release.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
    assert_eq!(
        history(&server, &parent.id)
            .await
            .iter()
            .filter(|e| matches!(e, EventPayload::TurnCancelled(_)))
            .count(),
        1
    );
    let batch = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Manual, &["result"]),
    )
    .await;
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Ready).await;
    let mut params = wake(&parent);
    params.batch_id = Some(batch.batch_id);
    let _: WorkerWakeNowResult = client.call(METHOD_WORKER_WAKE_NOW, Some(params)).await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    assert_eq!(wakes(&server, &parent).await.len(), 1);
    {
        let specs = telemetry.start_specs.lock().unwrap();
        let mut sessions = specs.iter().filter(|spec| spec.thread_id == parent.id);
        assert_eq!(sessions.next().unwrap().existing_session_id, None);
        assert_eq!(
            sessions.next().unwrap().existing_session_id.as_deref(),
            Some("fake_codex_session_1")
        );
        assert!(sessions.next().is_none());
    }

    // A provider completion buffered after cancellation must retire this generation too.
    send_message(&mut client, &parent.id, "wait_complete").await;
    let _: ThreadCancelTurnResult = client.call(METHOD_THREAD_CANCEL_TURN, Some(cancel)).await;
    telemetry.finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    send_message(&mut client, &parent.id, "resume").await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    assert_eq!(
        telemetry
            .start_specs
            .lock()
            .unwrap()
            .iter()
            .filter(|spec| spec.thread_id == parent.id
                && spec.existing_session_id.as_deref() == Some("fake_codex_session_1"))
            .count(),
        2
    );
    server.shutdown().await.unwrap();
}

async fn assert_delete_blocked(client: &mut RpcClient, id: &ThreadId) -> String {
    let error = client
        .call_err(
            METHOD_THREAD_DELETE,
            Some(ThreadDeleteParams {
                thread_id: id.clone(),
            }),
        )
        .await;
    assert_eq!(error.code, RPC_CODE_INVALID_STATE_TRANSITION);
    error.message
}

#[tokio::test]
async fn delete_rejects_launch_stream_approval_and_interrupt_retirement() {
    let temp = ShortTempDir::new("delactive");
    let (server, driver, mut client, parent) = setup(&temp).await;
    driver
        .telemetry()
        .restart_after_interrupt
        .store(true, Ordering::Release);
    let (entered, start) = driver.pause_next_start();
    let (closing, release) = driver.pause_next_close();
    let mut sender = RpcClient::connect(server.socket_path()).await;
    let (_, ()) = tokio::join!(
        send_message(&mut sender, &parent.id, "wait_cancel"),
        async {
            entered.notified().await;
            assert!(
                assert_delete_blocked(&mut client, &parent.id)
                    .await
                    .contains("active")
            );
            start.notify_one();
        }
    );
    assert_delete_blocked(&mut client, &parent.id).await;
    let cancel = ThreadCancelTurnParams {
        target: harn_protocol::CancelTarget::ActiveTurn,
        thread_id: parent.id.clone(),
    };
    let _: ThreadCancelTurnResult = client.call(METHOD_THREAD_CANCEL_TURN, Some(&cancel)).await;
    time::timeout(CHECKPOINT_TIMEOUT, closing.notified())
        .await
        .unwrap();
    assert_delete_blocked(&mut client, &parent.id).await;
    release.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    send_message(&mut client, &parent.id, "wait_cancel_in_approval").await;
    wait_for_thread_status(&mut client, &parent.workspace_id, &parent.id, |s| {
        matches!(s, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    assert_delete_blocked(&mut client, &parent.id).await;
    let _: ThreadCancelTurnResult = client.call(METHOD_THREAD_CANCEL_TURN, Some(cancel)).await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    let _: ThreadDeleteResult = client
        .call(
            METHOD_THREAD_DELETE,
            Some(ThreadDeleteParams {
                thread_id: parent.id,
            }),
        )
        .await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_deletes_have_one_commit_and_refresh_error_focus() {
    let temp = ShortTempDir::new("deldouble");
    let (server, _, mut client, parent) = setup(&temp).await;
    assert_eq!(
        client.call_err(METHOD_THREAD_DELETE, None::<()>).await.code,
        RPC_CODE_INVALID_PARAMS
    );
    send_message(&mut client, &parent.id, "rate_limit").await;
    wait_for_thread_status(&mut client, &parent.workspace_id, &parent.id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    assert_eq!(server.store().focus_counts().await.unwrap().error, 1);
    let mut second = RpcClient::connect(server.socket_path()).await;
    let params = ThreadDeleteParams {
        thread_id: parent.id,
    };
    let (a, b) = tokio::join!(
        client.call_raw(METHOD_THREAD_DELETE, Some(&params)),
        second.call_raw(METHOD_THREAD_DELETE, Some(&params))
    );
    let (RpcResponse::Ok { result, .. }, RpcResponse::Err { error, .. }) =
        (if matches!(a, RpcResponse::Ok { .. }) {
            (a, b)
        } else {
            (b, a)
        })
    else {
        panic!("only one delete can commit")
    };
    assert_eq!(error.code, RPC_CODE_NOT_FOUND);
    let deleted: ThreadDeleteResult = serde_json::from_value(result).unwrap();
    assert_eq!(deleted.thread_id, params.thread_id);
    assert_eq!(deleted.workspace_id, parent.workspace_id);
    assert_eq!(
        server.store().focus_counts().await.unwrap(),
        FocusCounts::default()
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn caller_orphan_cancel_settles_worker_run_after_restarted_session_close() {
    let temp = ShortTempDir::new("orphan-worker");
    let (server, driver, mut client, parent) = setup(&temp).await;
    driver
        .telemetry()
        .restart_after_interrupt
        .store(true, Ordering::Release);
    let (close_entered, release_close) = driver.pause_next_close();
    let initial = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Manual, &["warm up"]),
    )
    .await;
    let worker_id = child(&initial, 0).clone();
    wait_status(&mut client, &parent, &worker_id, ThreadStatus::Ready).await;

    let batch_id = WorkerBatchId::try_new("wb_orphan_close").unwrap();
    let run_id = WorkerRunId::try_new("wr_orphan_close").unwrap();
    let turn_id = TurnId::try_new("trn_orphan_worker").unwrap();
    server
        .store()
        .dispatch_worker_batch(NewWorkerBatch {
            new_workspaces: vec![],
            batch_id: batch_id.clone(),
            parent_thread_id: parent.id.clone(),
            origin: DispatchOrigin::Explicit,
            wake_mode: WorkerWakeMode::Manual,
            request_key: "orphan-worker-close".into(),
            request_hash: "orphan-worker-close".into(),
            runs: vec![NewWorkerRun {
                run_id: run_id.clone(),
                child_turn_id: turn_id.clone(),
                target: WorkerThreadTarget::ExistingWorker(worker_id.clone()),
                brief: "orphan".into(),
                brief_preview: "orphan".into(),
                paths: vec![],
                workspace: harn_protocol::WorkerRunWorkspace::Inherit,
                write_access: harn_protocol::WorkerWriteAccess::ReadOnly,
            }],
            created_at_ms: 1,
        })
        .await
        .unwrap();

    let socket_path = server.socket_path().to_path_buf();
    let cancel_worker = worker_id.clone();
    let first_cancel = tokio::spawn(async move {
        let mut caller = RpcClient::connect(&socket_path).await;
        caller
            .call::<_, ThreadCancelTurnResult>(
                METHOD_THREAD_CANCEL_TURN,
                Some(ThreadCancelTurnParams {
                    target: harn_protocol::CancelTarget::ActiveTurn,
                    thread_id: cancel_worker,
                }),
            )
            .await
    });
    time::timeout(CHECKPOINT_TIMEOUT, close_entered.notified())
        .await
        .expect("worker orphan cancel must initiate session close");

    let stop_all: WorkerStopAllResult = time::timeout(
        CHECKPOINT_TIMEOUT,
        client.call(
            METHOD_WORKER_STOP_ALL,
            Some(WorkerStopAllParams {
                parent_thread_id: parent.id.clone(),
            }),
        ),
    )
    .await
    .expect("worker stop_all must not block on the closing worker session");
    assert_eq!(stop_all.run_ids, vec![run_id.clone()]);
    assert_eq!(
        server
            .store()
            .get_thread(&worker_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        ThreadStatus::Running { turn_id }
    );

    release_close.notify_one();
    assert!(
        time::timeout(CHECKPOINT_TIMEOUT, first_cancel)
            .await
            .unwrap()
            .unwrap()
            .ok
    );
    wait_status(&mut client, &parent, &worker_id, ThreadStatus::Idle).await;
    let batch = server
        .store()
        .list_worker_batches(Some(&parent.id), None)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.batch_id == batch_id)
        .expect("orphan worker batch must remain persisted");
    assert!(matches!(
        &batch.runs[0].status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Cancelled {
                reason: WorkerCancelReason::UserStopAll,
            },
            ..
        }
    ));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn removed_account_stays_in_historical_worker_snapshot() {
    let temp = ShortTempDir::new("history");
    let (server, _, mut client, parent) = setup(&temp).await;
    let account: ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                isolation: HomeIsolation::Managed,
                settings: ProviderSettings {
                    label: "Reviewer".into(),
                    worker_access: WorkerAccess::Enabled,
                    system_prompt: None,
                },
            }),
        )
        .await;
    let mut params = request(&parent, WorkerWakeMode::Auto, &["review"]);
    params.tasks[0].target = WorkerTaskTarget::NewThread {
        workspace: WorkerWorkspaceMode::Inherit {},
        provider_instance_id: account.id.clone(),
        model_id: None,
    };
    let batch = dispatch(&mut client, &params).await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let impact: ProviderRemovalImpact = client
        .call(
            METHOD_PROVIDER_REMOVAL_IMPACT,
            Some(ProviderRemovalImpactParams {
                instance_id: account.id.clone(),
            }),
        )
        .await;
    assert_eq!(impact.referencing_threads.len(), 1);
    assert!(matches!(
        impact.referencing_threads[0].role,
        ThreadRole::Worker { .. }
    ));
    let _: ThreadDeleteResult = client
        .call(
            METHOD_THREAD_DELETE,
            Some(ThreadDeleteParams {
                thread_id: child(&batch, 0).clone(),
            }),
        )
        .await;
    let removed: ProviderRemoveInstanceResult = client
        .call(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                instance_id: account.id.clone(),
                expected_revision: impact.revision,
            }),
        )
        .await;
    assert!(removed.retained_home.is_some());
    assert_eq!(removed.retained_home, impact.retained_home);
    let history = status(&mut client, &batch).await;
    assert_eq!(history.runs[0].provider, batch.runs[0].provider);
    assert_eq!(history.runs[0].provider.instance_id, account.id);
    drop(client);
    server.shutdown().await.expect("the parent wake completed");
}
