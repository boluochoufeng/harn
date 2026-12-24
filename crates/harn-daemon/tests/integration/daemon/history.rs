//! Exercises directional history windows and receipts against the socket and real store.

use harn_protocol::{
    METHOD_THREAD_EVENTS, METHOD_THREAD_MARK_READ, MarkReadMode, MarkReadOutcome,
    RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_STATE_TRANSITION, ThreadEventCursor,
    ThreadEventsParams, ThreadEventsResult, ThreadMarkReadParams, ThreadMarkReadResult,
    TurnCompletedEvent,
};

use super::*;
use crate::common::RpcClient;

async fn fixture(temp: &ShortTempDir) -> (DaemonServer, RpcClient, ThreadId) {
    let server = DaemonServer::start(
        &DaemonConfig::from_data_dir(temp.data_dir())
            .expect("short test home fits the Unix socket limit"),
    )
    .await
    .expect("fixture has an isolated writable daemon directory");
    seed_threads_and_events(server.store()).await;
    let client = RpcClient::connect(server.socket_path()).await;
    (
        server,
        client,
        ThreadId::try_new("thr_idle").expect("seeded identifier is valid"),
    )
}

#[tokio::test]
async fn pages_keep_the_nearest_events_in_both_directions() {
    use ThreadEventCursor::*;
    let temp = ShortTempDir::new("page");
    let (server, mut client, id) = fixture(&temp).await;
    let params = |cursor, limit| ThreadEventsParams {
        thread_id: id.clone(),
        cursor,
        limit: Some(limit),
    };
    let error = client
        .call_err(METHOD_THREAD_EVENTS, Some(params(Latest, 0)))
        .await;
    assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
    let mut seqs = vec![EventSeq::new(1), EventSeq::new(2)];
    let append = |size| {
        server.store().append_event(NewEvent {
            thread_id: id.clone(),
            turn_id: None,
            created_at_ms: 1,
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: "x".repeat(size),
                context: None,
            }),
        })
    };
    seqs.push(append(1).await.unwrap());
    let first = After {
        seq: EventSeq::ZERO,
    };
    for (cursor, range, more) in [
        (Latest, 1..3, true),
        (Before { seq: seqs[2] }, 0..2, false),
        (Before { seq: seqs[0] }, 0..0, false),
        (first, 0..2, true),
        (After { seq: seqs[0] }, 1..3, false),
        (After { seq: seqs[2] }, 3..3, false),
    ] {
        let page: ThreadEventsResult = client
            .call(METHOD_THREAD_EVENTS, Some(params(cursor, 2)))
            .await;
        assert_eq!(
            page.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            seqs[range]
        );
        assert_eq!(page.has_more, more);
    }
    // Two half-budget bodies cannot fit together once the DTO metadata is included.
    let half = 6 * 1024 * 1024;
    let a = append(half).await.unwrap();
    let b = append(half).await.unwrap();
    let end = append(1).await.unwrap();
    for (cursor, expected) in [
        (Latest, vec![b, end]),
        (Before { seq: end }, vec![b]),
        (After { seq: seqs[2] }, vec![a]),
    ] {
        let page: ThreadEventsResult = client
            .call(METHOD_THREAD_EVENTS, Some(params(cursor, 10)))
            .await;
        assert!(page.has_more);
        assert_eq!(
            page.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            expected
        );
    }
    let too_large = append(2 * half).await.unwrap();
    for cursor in [Latest, After { seq: end }] {
        let error = client
            .call_err(METHOD_THREAD_EVENTS, Some(params(cursor, 1)))
            .await;
        assert_eq!(error.code, RPC_CODE_INTERNAL_ERROR);
        assert!(error.message.contains(&format!("seq {too_large} exceeds")));
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn receipts_only_clear_the_observed_completion_or_explicit_state() {
    use MarkReadMode::*;
    use MarkReadOutcome::*;
    let temp = ShortTempDir::new("read");
    let (server, mut client, id) = fixture(&temp).await;
    let store = server.store();
    let receipt = |thread_id: &ThreadId, mode| {
        Some(ThreadMarkReadParams {
            thread_id: thread_id.clone(),
            mode,
        })
    };
    let mut observer = RpcClient::connect(server.socket_path()).await;
    let _: harn_protocol::SystemSubscribeEventsResult = observer
        .call(
            harn_protocol::METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(harn_protocol::SystemSubscribeEventsParams {
                after_seq: store.latest_event_seq().await.unwrap(),
                workspace_id: None,
            }),
        )
        .await;
    while observer.next_notification().await.method != harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END
    {
    }
    let complete = |turn_id: TurnId| {
        store.append_event(NewEvent {
            thread_id: id.clone(),
            turn_id: Some(turn_id.clone()),
            created_at_ms: 1,
            payload: EventPayload::TurnCompleted(TurnCompletedEvent {
                turn_id,
                duration_ms: None,
            }),
        })
    };
    let a = TurnId::try_new("turn_a").unwrap();
    let b = TurnId::try_new("turn_b").unwrap();
    transition_via_running(store, &id, &a, ThreadStatus::Ready).await;
    let old = VisibleCompletion {
        completed_seq: complete(a).await.unwrap(),
    };
    let running = ThreadStatus::Running { turn_id: b.clone() };
    store
        .transition_thread_status(None, &id, &ThreadStatus::Ready, running.clone())
        .await
        .unwrap();
    let decision = ThreadId::try_new("thr_dec").unwrap();
    let error = ThreadId::try_new("thr_err").unwrap();
    for target in [&id, &decision, &error] {
        let before = store.get_thread(target).await.unwrap().unwrap();
        let result: ThreadMarkReadResult = client
            .call(METHOD_THREAD_MARK_READ, receipt(target, old))
            .await;
        assert_eq!(result.outcome, Superseded);
        assert_eq!(store.get_thread(target).await.unwrap().unwrap(), before);
        if target != &error {
            let err = client
                .call_err(METHOD_THREAD_MARK_READ, receipt(target, Explicit))
                .await;
            assert_eq!(err.code, RPC_CODE_INVALID_STATE_TRANSITION);
        }
    }
    let current = VisibleCompletion {
        completed_seq: complete(b).await.unwrap(),
    };
    store
        .transition_thread_status(None, &id, &running, ThreadStatus::Ready)
        .await
        .unwrap();
    let stale: ThreadMarkReadResult = client
        .call(METHOD_THREAD_MARK_READ, receipt(&id, old))
        .await;
    assert_eq!(stale.outcome, Superseded);
    assert_eq!(
        store.get_thread(&id).await.unwrap().unwrap().status,
        ThreadStatus::Ready
    );
    for (target, mode, outcome) in [
        (&id, current, MarkedRead),
        (&id, current, AlreadyIdle),
        (&id, Explicit, AlreadyIdle),
        (&error, Explicit, MarkedRead),
    ] {
        let result: ThreadMarkReadResult = client
            .call(METHOD_THREAD_MARK_READ, receipt(target, mode))
            .await;
        assert_eq!(result.outcome, outcome);
    }
    for target in [&id, &error] {
        let notif = observer.next_notification().await;
        assert_eq!(notif.method, harn_protocol::NOTIF_THREAD_STATUS_CHANGED);
        assert_eq!(notif.params.unwrap()["thread_id"], target.as_str());
        assert_eq!(
            observer.next_notification().await.method,
            harn_protocol::NOTIF_FOCUS_COUNTS_CHANGED
        );
    }
    server.shutdown().await.unwrap();
    assert!(observer.next_notification_or_eof().await.is_none());
}
