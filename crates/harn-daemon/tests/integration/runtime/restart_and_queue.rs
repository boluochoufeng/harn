//! Daemon restart reconciliation and persistent per-thread message queue tests.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    AssistantMessageEvent, EventPayload, HomeIsolation, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_EVENTS, METHOD_THREAD_LIST, NOTIF_THREAD_STREAM_DELTA,
    StreamDelta, SystemSubscribeEventsParams, SystemSubscribeEventsResult, ThreadCancelTurnParams,
    ThreadCancelTurnResult, ThreadEventsParams, ThreadEventsResult, ThreadListParams,
    ThreadListResult, ThreadStatus, ThreadStreamDeltaNotification,
};

use super::scripted_driver::*;
use crate::common::{RpcClient, ShortTempDir};

async fn run_restart_boot1(
    config: &DaemonConfig,
    repo_dir: &Path,
) -> (
    harn_protocol::WorkspaceId,
    harn_protocol::ThreadId,
    harn_protocol::ThreadId,
    String,
) {
    let driver1 = Arc::new(ScriptedFakeDriver::new());
    let telemetry1 = driver1.telemetry();
    let server1 =
        DaemonServer::start_with_drivers(config, DriverRegistry::empty().with_driver(driver1))
            .await
            .expect("boot 1 server should start");
    let mut c1 = RpcClient::connect(server1.socket_path()).await;

    let (_project_id, ws_id, prov) =
        seed_project_ws_provider(&mut c1, repo_dir, HomeIsolation::Managed).await;
    let thread_a = create_thread(&mut c1, &ws_id, &prov.id, Some("Thread A")).await;
    let thread_b = create_thread(&mut c1, &ws_id, &prov.id, Some("Thread B")).await;

    let _ = send_message(&mut c1, &thread_a.id, "turn one").await;
    let ready_a = wait_for_thread_status(&mut c1, &ws_id, &thread_a.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let saved_session_id = ready_a
        .provider_session_id
        .expect("provider_session_id must be persisted after first turn");

    let _: SystemSubscribeEventsResult = c1.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    for (thread, prompt, expected) in [
        (&thread_a, "wait_cancel", "Working..."),
        (&thread_b, "hold_open", "holding"),
    ] {
        let sent = send_message(&mut c1, &thread.id, prompt).await;
        loop {
            let notif = c1.next_notification().await;
            if notif.method == NOTIF_THREAD_STREAM_DELTA {
                let update: ThreadStreamDeltaNotification =
                    serde_json::from_value(notif.params.expect("stream updates carry a payload"))
                        .expect("thread.stream_delta must deserialize");
                assert_eq!(update.turn_id, sent.turn_id);
                assert!(
                    matches!(update.delta, StreamDelta::AssistantMessage { delta, .. } if delta == expected)
                );
                break;
            }
        }
        if thread.id == thread_a.id {
            let _: ThreadCancelTurnResult = c1
                .call(
                    METHOD_THREAD_CANCEL_TURN,
                    Some(ThreadCancelTurnParams {
                        target: harn_protocol::CancelTarget::ActiveTurn,
                        thread_id: thread.id.clone(),
                    }),
                )
                .await;
            wait_for_thread_status(&mut c1, &ws_id, &thread.id, |s| {
                matches!(s, ThreadStatus::Idle)
            })
            .await;
        }
    }

    drop(c1);
    server1
        .shutdown()
        .await
        .expect("boot 1 shutdown should succeed");
    assert_eq!(telemetry1.closed_sessions.load(Ordering::Acquire), 2);
    (ws_id, thread_a.id, thread_b.id, saved_session_id)
}

#[tokio::test]
async fn restart_preserves_history_reconciles_interrupted_and_resumes_provider_session() {
    let temp = ShortTempDir::new("restart");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();

    let (ws_id, resumed_thread_id, interrupted_thread_id, saved_session_id) =
        run_restart_boot1(&config, &repo_dir).await;

    // Boot 2: restart daemon on the same data_dir with a fresh FakeAgentDriver.
    let driver2 = Arc::new(ScriptedFakeDriver::new());
    let telemetry2 = driver2.telemetry();
    let server2 =
        DaemonServer::start_with_drivers(&config, DriverRegistry::empty().with_driver(driver2))
            .await
            .unwrap();
    let mut c2 = RpcClient::connect(server2.socket_path()).await;

    // 1. Thread A's history is preserved intact across restart.
    let history_a: ThreadEventsResult = c2
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: resumed_thread_id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: Some(100),
            }),
        )
        .await;
    assert!(
        history_a.events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::AssistantMessage(AssistantMessageEvent { text, .. })
                if text == "Echo: turn one"
        )),
        "history must preserve turn one output"
    );

    assert!(
        matches!(history_a.events.as_slice(), [.., partial, cancelled]
        if matches!(&partial.payload, EventPayload::AssistantMessage(msg) if msg.incomplete && msg.text == "Working...")
            && matches!(cancelled.payload, EventPayload::TurnCancelled(_)))
    );
    let history_b: ThreadEventsResult = c2
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: interrupted_thread_id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: None,
            }),
        )
        .await;
    assert!(history_b.events.iter().any(|event| matches!(&event.payload, EventPayload::AssistantMessage(msg) if msg.incomplete && msg.text == "holding")));

    // 2. Thread B was reconciled on boot from Running -> Error so it isn't permanently wedged.
    let listed: ThreadListResult = c2
        .call(
            METHOD_THREAD_LIST,
            Some(ThreadListParams {
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;
    let b_after_boot = listed
        .threads
        .iter()
        .find(|t| t.id == interrupted_thread_id)
        .unwrap();
    assert!(
        matches!(
            &b_after_boot.status,
            ThreadStatus::Error { code, .. } if code == "daemon_restarted"
        ),
        "interrupted thread B must reconcile to Error on boot, got {:?}",
        b_after_boot.status
    );

    // 3. Sending turn 2 on Thread A passes `existing_session_id == Some(saved_session_id)` to resume!
    let _ = send_message(&mut c2, &resumed_thread_id, "turn two resumed").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &resumed_thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    {
        let specs = telemetry2.start_specs.lock().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs[0].existing_session_id.as_deref(),
            Some(saved_session_id.as_str()),
            "resumed turn must carry persisted provider_session_id"
        );
    }

    // 4. Reconciled Thread B can accept a new message and recover cleanly.
    let _ = send_message(&mut c2, &interrupted_thread_id, "retry after restart").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &interrupted_thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    drop(c2);
    server2.shutdown().await.unwrap();
    assert_eq!(telemetry2.closed_sessions.load(Ordering::Acquire), 2);
}

#[tokio::test]
async fn thread_queue_survives_disconnect_and_pauses_on_failure_and_stop() {
    use harn_protocol::{
        METHOD_THREAD_QUEUE, NOTIF_THREAD_QUEUE_CHANGED, QueueAction, QueuedMessage, ThreadQueue,
        ThreadQueueChangedNotification, ThreadQueueParams,
    };

    async fn next_queue(client: &mut RpcClient) -> ThreadQueue {
        loop {
            let notif = client.next_notification().await;
            if notif.method == NOTIF_THREAD_QUEUE_CHANGED {
                let changed: ThreadQueueChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                return changed.queue;
            }
        }
    }

    let temp = ShortTempDir::new("queue");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        DriverRegistry::empty().with_driver(driver),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws, provider) =
        seed_project_ws_provider(&mut client, &temp.make_dir("repo"), HomeIsolation::Managed).await;
    let id = create_thread(&mut client, &ws, &provider.id, None).await.id;
    let turn = send_message(&mut client, &id, "wait_complete").await;
    let params = |revision, action| {
        Some(ThreadQueueParams {
            thread_id: id.clone(),
            revision,
            action,
        })
    };
    let enqueue = |text: &str| QueueAction::Enqueue {
        client_request_id: None,
        turn_id: turn.turn_id.clone(),
        message: QueuedMessage {
            text: text.into(),
            context: None,
            reasoning_effort: Some("high".into()),
        },
    };
    let mut queue = ThreadQueue::default();
    for action in [
        enqueue("rate_limit"),
        enqueue("draft"),
        enqueue("remove"),
        enqueue("wait_cancel"),
        enqueue("last"),
        QueueAction::Remove { index: 2 },
        QueueAction::Edit {
            context: None,
            index: 1,
            text: "edited".into(),
        },
        QueueAction::Move { index: 1, to: 0 },
        QueueAction::Pause,
        QueueAction::Resume,
    ] {
        queue = client
            .call(METHOD_THREAD_QUEUE, params(queue.revision, action))
            .await;
    }
    client
        .call_err(
            METHOD_THREAD_QUEUE,
            params(1, QueueAction::Remove { index: 0 }),
        )
        .await;
    drop(client);
    telemetry.finish.notify_one();
    let mut client = RpcClient::connect(server.socket_path()).await;
    wait_for_thread_status(&mut client, &ws, &id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    queue = client
        .call(METHOD_THREAD_QUEUE, params(0, QueueAction::Get))
        .await;
    let _: SystemSubscribeEventsResult = client
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: turn.event_seq,
                workspace_id: Some(ws.clone()),
            }),
        )
        .await;
    assert_eq!(next_queue(&mut client).await, queue);
    assert!(queue.paused);
    assert_eq!(queue.items.len(), 2);
    assert_eq!(
        telemetry.sent_prompts.lock().unwrap().as_slice(),
        ["wait_complete", "edited", "rate_limit"]
    );
    assert_eq!(
        telemetry.sent_efforts.lock().unwrap()[1].as_deref(),
        Some("high")
    );
    let resumed: ThreadQueue = client
        .call(
            METHOD_THREAD_QUEUE,
            params(queue.revision, QueueAction::Resume),
        )
        .await;
    assert_eq!(next_queue(&mut client).await, resumed);
    let _: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: id.clone(),
            }),
        )
        .await;
    wait_for_thread_status(&mut client, &ws, &id, |s| *s == ThreadStatus::Idle).await;
    queue = client
        .call(METHOD_THREAD_QUEUE, params(0, QueueAction::Get))
        .await;
    assert!(queue.paused);
    assert_eq!(queue.items[0].text, "last");
    let _: ThreadQueue = client
        .call(
            METHOD_THREAD_QUEUE,
            params(queue.revision, QueueAction::Resume),
        )
        .await;
    wait_for_thread_status(&mut client, &ws, &id, |s| *s == ThreadStatus::Ready).await;
    let events: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: None,
            }),
        )
        .await;
    let prompts: Vec<_> = events
        .events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::UserMessage(msg) => Some(msg.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        prompts,
        [
            "wait_complete",
            "edited",
            "rate_limit",
            "wait_cancel",
            "last"
        ]
    );
    assert_eq!(*telemetry.sent_prompts.lock().unwrap(), prompts);
    drop(client);
    server.shutdown().await.unwrap();
}
