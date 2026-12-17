//! Exercises turn commit failures, subscriber visibility, and recovery on the real store.

mod fault_store;
mod thread_delete;
mod worker_teardown;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use harn_daemon::{DaemonConfig, DaemonError, DaemonServer, DriverRegistry};
use harn_protocol::{
    EventAppendedNotification, EventKind, EventPayload, HomeIsolation,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_QUEUE,
    METHOD_THREAD_SEND_MESSAGE, NOTIF_EVENT_APPENDED, NOTIF_THREAD_STATUS_CHANGED, QueueAction,
    QueuedMessage, SystemSubscribeEventsResult, Thread, ThreadCancelTurnParams,
    ThreadCancelTurnResult, ThreadId, ThreadQueue, ThreadQueueParams, ThreadSendMessageParams,
    ThreadStatus, ThreadStatusChangedNotification, TurnId,
};
use harn_store::{Store, StoreError, TursoStore};
use tokio::time::timeout;

use self::fault_store::{Fault, FaultInjectingStore};
use super::scripted_driver::{
    ScriptedFakeDriver, create_thread, seed_project_ws_provider, send_message,
    wait_for_thread_status,
};
use crate::common::{RpcClient, ShortTempDir};

async fn start(
    temp: &ShortTempDir,
    driver: Arc<ScriptedFakeDriver>,
    fault: Fault,
) -> (DaemonServer, Arc<FaultInjectingStore>, RpcClient, Thread) {
    let config = DaemonConfig::from_data_dir(temp.make_dir("h"));
    let inner = TursoStore::open(config.db_path())
        .await
        .expect("fixture directory is writable");
    inner
        .migrate()
        .await
        .expect("fixture uses an empty database");
    let store = Arc::new(FaultInjectingStore {
        inner: Arc::new(inner),
        fault,
    });
    let server = DaemonServer::start_with_shared_store(
        &config,
        store.clone(),
        DriverRegistry::empty().with_driver(driver),
    )
    .await
    .expect("injection leaves daemon startup unaffected");
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws, provider) =
        seed_project_ws_provider(&mut client, &temp.repo_dir(), HomeIsolation::Managed).await;
    let thread = create_thread(&mut client, &ws, &provider.id, None).await;
    (server, store, client, thread)
}

async fn close_store(store: Arc<FaultInjectingStore>) {
    let store = Arc::try_unwrap(store).expect("shutdown releases the runtime's store handle");
    Arc::try_unwrap(store.inner)
        .expect("only the fault injector owns the Turso store")
        .close()
        .await
        .expect("injected faults leave Turso usable");
}

async fn assert_error(store: &dyn Store, id: &ThreadId, turn_id: &TurnId, expected: &str) {
    let thread = store
        .get_thread(id)
        .await
        .expect("thread reads remain available")
        .expect("the seeded thread still exists");
    let ThreadStatus::Error { code, message } = thread.status else {
        panic!("expected durable error, got {:?}", thread.status);
    };
    assert_eq!(code, expected);
    let events = store
        .list_thread_events(id, None, 20)
        .await
        .expect("turn history remains readable");
    assert!(
        events
            .iter()
            .all(|event| event.payload.kind() != EventKind::TurnCompleted)
    );
    let last = events.last().expect("terminal state requires an event");
    assert_eq!(last.turn_id.as_ref(), Some(turn_id));
    assert!(matches!(&last.payload, EventPayload::Error(error)
        if error.code == code && error.message == message && !error.transient));
}

async fn failed_turn(fault: Fault, prompt: &str) {
    let temp = ShortTempDir::new("fault");
    let log = temp.path("daemon.log");
    let writer = fs::File::create(&log).expect("fixture directory is writable");
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(writer)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = driver.telemetry();
    let close_gate = matches!(fault, Fault::Append(_)).then(|| driver.pause_next_close());
    let (server, store, mut client, thread) = start(&temp, driver, fault.clone()).await;
    let id = thread.id;
    let _: SystemSubscribeEventsResult = client
        .call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>)
        .await;
    let turn = send_message(&mut client, &id, prompt).await.turn_id;
    let queued: ThreadQueue = client
        .call(
            METHOD_THREAD_QUEUE,
            Some(ThreadQueueParams {
                thread_id: id.clone(),
                revision: 0,
                action: QueueAction::Enqueue {
                    turn_id: turn.clone(),
                    message: QueuedMessage {
                        text: "private queued message".into(),
                        context: None,
                        reasoning_effort: None,
                    },
                },
            }),
        )
        .await;
    assert!(!queued.paused);
    telemetry.finish.notify_one();
    if let Some((entered, release)) = close_gate {
        timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("a failed milestone evicts the session");
        let retry = client
            .call_err(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    thread_id: id.clone(),
                    text: "retry during close".into(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        assert_eq!(retry.code, harn_protocol::RPC_CODE_INVALID_STATE_TRANSITION);
        release.notify_one();
    }

    let mut error_status = false;
    let mut error_event = false;
    while let Some(notification) = client.next_notification_or_eof().await {
        match notification.method.as_str() {
            NOTIF_THREAD_STATUS_CHANGED => {
                let change: ThreadStatusChangedNotification = serde_json::from_value(
                    notification
                        .params
                        .expect("status notifications have parameters"),
                )
                .expect("status notifications match the protocol");
                assert_ne!(change.status, ThreadStatus::Ready);
                if let ThreadStatus::Error { code, .. } = change.status {
                    assert_eq!(code, "store_error");
                    error_status = true;
                }
            }
            NOTIF_EVENT_APPENDED => {
                let event: EventAppendedNotification = serde_json::from_value(
                    notification
                        .params
                        .expect("event notifications have parameters"),
                )
                .expect("event notifications match the protocol");
                assert_ne!(event.kind(), EventKind::TurnCompleted);
                if let EventPayload::Error(error) = event.payload {
                    assert_eq!(error.code, "store_error");
                    assert_eq!(event.turn_id.as_ref(), Some(&turn));
                    if matches!(fault, Fault::Append(_)) {
                        assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
                    }
                    error_event = true;
                    break;
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        (error_status, error_event),
        if fault == Fault::Outage {
            (false, false)
        } else {
            (true, true)
        }
    );
    let queue = &store
        .thread_queues(Some(&id))
        .await
        .expect("queue reads remain available")[&id];
    assert_eq!(queue.items, queued.items);
    assert_eq!(
        telemetry
            .sent_prompts
            .lock()
            .expect("fake driver records prompts without panicking")
            .as_slice(),
        [prompt]
    );
    if fault == Fault::Outage {
        assert_eq!(
            store
                .get_thread(&id)
                .await
                .expect("thread reads remain available")
                .expect("the seeded thread still exists")
                .status
                .active_turn_id(),
            Some(&turn)
        );
        let result = timeout(
            Duration::from_secs(5),
            server.run_until(std::future::pending()),
        )
        .await
        .expect("internal shutdown wakes the accept loop");
        assert!(
            matches!(result, Err(DaemonError::Store(StoreError::Database(message))) if message == "injected terminal failure")
        );
        assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
        close_store(store).await;

        let recovered = DaemonServer::start(&DaemonConfig::from_data_dir(temp.data_dir()))
            .await
            .expect("the recovered store can be reopened");
        assert_error(recovered.store(), &id, &turn, "daemon_restarted").await;
        let queue = &recovered
            .store()
            .thread_queues(Some(&id))
            .await
            .expect("the recovered queue is readable")[&id];
        assert!(queue.paused);
        assert_eq!(queue.items, queued.items);
        recovered
            .shutdown()
            .await
            .expect("the recovered daemon drains cleanly");
    } else {
        assert!(queue.paused);
        assert_error(store.as_ref(), &id, &turn, "store_error").await;
        server
            .shutdown()
            .await
            .expect("a recoverable error leaves shutdown available");
        close_store(store).await;
    }

    let log = fs::read_to_string(log).expect("the diagnostic file is readable");
    assert!(
        !log.contains(prompt)
            && !log.contains("private question")
            && !log.contains("private queued message"),
        "{log}"
    );
    let failures = match fault {
        Fault::Append(kind) => vec![format!("event_kind={kind}")],
        Fault::Completion => vec!["injected completion failure".into()],
        Fault::Outage => vec![
            "injected completion failure".into(),
            "injected terminal failure".into(),
        ],
        Fault::ReadGate(_)
        | Fault::UsageDelta(_)
        | Fault::RequireDecisionCompletion
        | Fault::SeparateWorkerCheckout => {
            unreachable!()
        }
    };
    for diagnostic in failures {
        assert!(
            log.lines().any(|line| line.contains("ERROR")
                && line.contains(&format!("thread_id={id}"))
                && line.contains(&format!("turn_id={turn}"))
                && line.contains("error=database error: injected")
                && line.contains(&diagnostic)),
            "{log}"
        );
    }
}

#[tokio::test]
async fn content_append_failure_stops_stream_and_evicts_session() {
    failed_turn(Fault::Append(EventKind::AssistantMessage), "wait_complete").await;
    failed_turn(Fault::Append(EventKind::QuestionAsked), "wait_question").await;
}

#[tokio::test]
async fn failed_completion_commits_error_and_pauses_queue() {
    failed_turn(Fault::Completion, "wait_complete").await;
}

#[tokio::test]
async fn terminal_outage_disconnects_subscriber_then_recovers_on_restart() {
    failed_turn(Fault::Outage, "wait_complete").await;
}

#[tokio::test]
async fn failed_usage_write_leaves_baseline_for_next_cumulative_report() {
    let temp = ShortTempDir::new("usage");
    let (server, store, mut client, thread) = start(
        &temp,
        Arc::new(ScriptedFakeDriver::new()),
        Fault::UsageDelta(18_381),
    )
    .await;
    send_message(&mut client, &thread.id, "usage_boot2").await;
    let ready = wait_for_thread_status(&mut client, &thread.workspace_id, &thread.id, |s| {
        *s == ThreadStatus::Ready
    })
    .await;
    assert_eq!(
        (ready.total_input_tokens, ready.total_output_tokens),
        (36_830, 56)
    );
    let events = store
        .list_thread_events(&thread.id, None, 20)
        .await
        .unwrap();
    let deltas: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::UsageReported(usage) => Some(usage.delta_input_tokens),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, [36_830]);
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn startup_event_failure_has_a_canonical_error() {
    let temp = ShortTempDir::new("startup");
    let (server, store, mut client, thread) = start(
        &temp,
        Arc::new(ScriptedFakeDriver::new()),
        Fault::Append(EventKind::TurnStarted),
    )
    .await;
    client
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thread.id.clone(),
                text: "prompt".into(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    let events = store
        .list_thread_events(&thread.id, None, 20)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_error(
        store.as_ref(),
        &thread.id,
        events[0].turn_id.as_ref().unwrap(),
        "store_error",
    )
    .await;
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn completion_commits_directly_from_needs_decision() {
    let temp = ShortTempDir::new("direct");
    let (server, store, mut client, thread) = start(
        &temp,
        Arc::new(ScriptedFakeDriver::new()),
        Fault::RequireDecisionCompletion,
    )
    .await;
    send_message(&mut client, &thread.id, "complete_in_approval").await;
    wait_for_thread_status(&mut client, &thread.workspace_id, &thread.id, |s| {
        *s == ThreadStatus::Ready
    })
    .await;
    let events = store
        .list_thread_events(&thread.id, None, 20)
        .await
        .unwrap();
    assert!(
        matches!(events.as_slice(), [.., request, done] if request.payload.kind() == EventKind::ApprovalRequested && done.payload.kind() == EventKind::TurnCompleted)
    );
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn caller_cancels_orphans_even_when_cached_session_accepts_or_does_not_know_turn() {
    let temp = ShortTempDir::new("orphan");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()),
        DriverRegistry::empty().with_driver(driver),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws, provider) =
        seed_project_ws_provider(&mut client, &temp.repo_dir(), HomeIsolation::Managed).await;
    let id = create_thread(&mut client, &ws, &provider.id, None).await.id;
    send_message(&mut client, &id, "warm up").await;
    wait_for_thread_status(&mut client, &ws, &id, |s| *s == ThreadStatus::Ready).await;
    for (initial, name) in [
        (ThreadStatus::Ready, "trn_orphan_ok"),
        (ThreadStatus::Idle, "trn_orphan_unknown"),
    ] {
        let turn_id = TurnId::try_new(name).unwrap();
        server
            .store()
            .transition_thread_status(
                &id,
                &initial,
                ThreadStatus::Running {
                    turn_id: turn_id.clone(),
                },
            )
            .await
            .unwrap();
        let _: ThreadCancelTurnResult = client
            .call(
                METHOD_THREAD_CANCEL_TURN,
                Some(ThreadCancelTurnParams {
                    thread_id: id.clone(),
                }),
            )
            .await;
        assert_eq!(
            server
                .store()
                .get_thread(&id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ThreadStatus::Idle
        );
        let events = server
            .store()
            .list_thread_events(&id, None, 20)
            .await
            .unwrap();
        assert!(
            matches!(&events.last().unwrap().payload, EventPayload::TurnCancelled(event) if event.turn_id == turn_id)
        );
        assert_eq!(
            telemetry.cancelled_turns.lock().unwrap().last(),
            Some(&turn_id)
        );
    }
    server.shutdown().await.unwrap();
}
