//! Exercises response correlation, backpressure and cancellation on live Unix sockets.

use std::sync::Arc;

use super::*;

async fn multiplex() {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let handle = client.handle();
    let mut calls = tokio::task::JoinSet::new();
    for i in 0..4 {
        let h = handle.clone();
        calls.spawn(async move { (i, h.status().await) });
        assert_eq!(peer.request().await.id, RequestId::Int(i + 2));
    }
    peer.ok(RequestId::Int(5), json!(sample_status(5))).await;
    peer.notify("future.one", Some(json!({"n":1}))).await;
    peer.reject(RequestId::Int(4)).await;
    peer.ok(RequestId::Int(3), json!({})).await;
    peer.notify("future.two", None).await;
    peer.ok(RequestId::Int(2), json!(sample_status(2))).await;
    while let Some(result) = calls.join_next().await {
        match result.unwrap() {
            (0, Ok(status)) => assert_eq!(status, sample_status(2)),
            (1, Err(ClientError::InvalidPayload { .. })) | (2, Err(ClientError::Rpc { .. })) => {}
            (3, Ok(status)) => assert_eq!(status, sample_status(5)),
            other => panic!("wrong routing {other:?}"),
        }
    }
    for name in ["future.one", "future.two"] {
        assert!(
            matches!(rx.recv().await.unwrap(),Some(ServerNotification::Unknown(n)) if n.method == name)
        );
    }
    assert!(handle.is_open());
    client.close().await.unwrap();
    assert!(rx.recv().await.unwrap().is_none());
}

#[tokio::test]
async fn reverse_order_and_interleaved_notifications() {
    multiplex().await;
    late_responses().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reverse_order_and_cancellation_on_two_threads() {
    multiplex().await;
    late_responses().await;
}

async fn late_responses() {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let handle = client.handle();
    for i in 2..=3 {
        {
            let mut abandoned = std::pin::pin!(handle.status());
            poll_pending(abandoned.as_mut()).await;
            assert_eq!(peer.request().await.id, RequestId::Int(i));
        }
        if i == 2 {
            peer.ok(i.into(), json!(sample_status(1))).await;
        } else {
            peer.reject(i.into()).await;
        }
    }
    let (status, ()) = tokio::join!(handle.status(), async {
        let next = peer.request().await;
        peer.ok(next.id, json!(sample_status(4))).await;
    });
    assert_eq!(status.unwrap(), sample_status(4));
    let (error, ()) = tokio::join!(handle.status(), async {
        peer.request().await;
        peer.reject(RequestId::Int(3)).await;
    });
    let fatal = cause(error.unwrap_err());
    assert!(matches!(
        *fatal,
        ConnectionError::UnexpectedResponseId {
            actual: RequestId::Int(3)
        }
    ));
    assert!(Arc::ptr_eq(&fatal, &cause(rx.recv().await.unwrap_err())));
    client.close().await.unwrap();
}

#[tokio::test]
async fn timed_out_requests_hold_slots_until_first_late_response() {
    let (client, mut peer) = Peer::connect().await;
    let handle = client.handle();
    let mut calls = Vec::new();
    for i in 2..=65 {
        let mut call = Box::pin(handle.status());
        poll_pending(call.as_mut()).await;
        assert_eq!(peer.request().await.id, RequestId::Int(i));
        calls.push(call);
    }
    time::pause();
    time::advance(Duration::from_secs(11)).await;
    for call in calls {
        assert!(matches!(call.await, Err(ClientError::Timeout { .. })));
    }
    assert!(matches!(
        handle.status().await,
        Err(ClientError::Timeout { .. })
    ));
    time::resume();
    let mut next = std::pin::pin!(handle.status());
    poll_pending(next.as_mut()).await;
    assert!(
        time::timeout(Duration::from_millis(20), peer.readable())
            .await
            .is_err()
    );
    peer.reject(RequestId::Int(2)).await;
    let (result, ()) = tokio::join!(next, async {
        let req = peer.request().await;
        assert_eq!(req.id, RequestId::Int(66));
        peer.ok(req.id, json!(sample_status(7))).await;
    });
    assert_eq!(result.unwrap(), sample_status(7));
    client.close().await.unwrap();
}

fn large_message(len: usize) -> harn_protocol::ThreadSendMessageParams {
    harn_protocol::ThreadSendMessageParams {
        client_request_id: None,
        thread_id: "thread".parse().unwrap(),
        text: "x".repeat(len),
        context: None,
        reasoning_effort: None,
    }
}

#[tokio::test]
async fn oversized_outbound_is_reusable_without_writing_bytes() {
    let (client, mut peer) = Peer::connect().await;
    let handle = client.handle();
    assert!(matches!(
        handle
            .thread_send_message(&large_message(MAX_FRAME_BYTES))
            .await,
        Err(ClientError::Encode {
            source: harn_protocol::ProtocolError::FrameTooLarge { .. },
            ..
        })
    ));
    let (status, ()) = tokio::join!(handle.status(), async {
        let req = peer.request().await;
        assert_eq!(req.method, METHOD_SYSTEM_STATUS);
        peer.ok(req.id, json!(sample_status(9))).await;
    });
    assert_eq!(status.unwrap(), sample_status(9));
}

#[tokio::test]
async fn bidirectional_pressure_preserves_committed_frame_and_skips_cancelled_queue_entries() {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let handle = client.handle();
    let message = large_message(2 * 1024 * 1024);
    {
        let mut call = std::pin::pin!(handle.thread_send_message(&message));
        poll_pending(call.as_mut()).await;
        peer.readable().await;
    }
    let params = harn_protocol::SystemSubscribeEventsParams::default();
    {
        let mut skipped = std::pin::pin!(handle.subscribe_events(&params));
        poll_pending(skipped.as_mut()).await;
    }
    let mut retry = std::pin::pin!(handle.subscribe_events(&params));
    poll_pending(retry.as_mut()).await;
    time::timeout(Duration::from_secs(5), async {
        peer.notify("large",Some(json!({"body": message.text}))).await;
        assert!(matches!(rx.recv().await.unwrap(),Some(ServerNotification::Unknown(n)) if n.method=="large"));
    }).await.unwrap();
    let req = peer.request().await;
    assert_eq!(req.params.unwrap()["text"], message.text);
    peer.reject(req.id).await;
    let req = peer.request().await;
    assert_eq!(req.id, RequestId::Int(3));
    assert_eq!(req.method, harn_protocol::METHOD_SYSTEM_SUBSCRIBE_EVENTS);
    peer.ok(req.id, json!({"latest_event_seq":1})).await;
    assert_eq!(
        retry.await.unwrap().latest_event_seq,
        harn_protocol::EventSeq::new(1)
    );
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clients_on_one_listener_isolate_subscriptions_requests_and_failures() {
    use harn_protocol::{METHOD_SYSTEM_SUBSCRIBE_EVENTS, NOTIF_FOCUS_COUNTS_CHANGED};

    let socket = TempSocket::new();
    let listener = socket.bind();
    let config = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (subscriber, caller, (mut a, mut b)) = tokio::join!(
        DaemonClient::connect(&config),
        DaemonClient::connect(&config),
        async { (Peer::accept(&listener).await, Peer::accept(&listener).await) }
    );
    let mut subscriber = subscriber.unwrap();
    let mut caller = caller.unwrap();
    let mut rx = subscriber.take_notifications().unwrap();
    let events = subscriber.handle();
    let rpc = caller.handle();
    let params = harn_protocol::SystemSubscribeEventsParams::default();

    // Either connection can reach the listener first. Both start with the same RPC ID.
    let mut subscription = std::pin::pin!(events.subscribe_events(&params));
    let mut first = std::pin::pin!(rpc.status());
    let mut second = std::pin::pin!(rpc.status());
    poll_pending(subscription.as_mut()).await;
    poll_pending(first.as_mut()).await;
    poll_pending(second.as_mut()).await;
    let (req_a, req_b) = tokio::join!(a.request(), b.request());
    let (mut pushes, sub, mut replies, status) = if req_a.method == METHOD_SYSTEM_SUBSCRIBE_EVENTS {
        (a, req_a, b, req_b)
    } else {
        (b, req_b, a, req_a)
    };
    assert_eq!(sub.method, METHOD_SYSTEM_SUBSCRIBE_EVENTS);
    assert_eq!(status.method, METHOD_SYSTEM_STATUS);
    assert_eq!(sub.id, RequestId::Int(2));
    assert_eq!(status.id, sub.id);
    let next = replies.request().await;
    assert_eq!(next.id, RequestId::Int(3));

    replies.ok(next.id.clone(), json!(sample_status(3))).await;
    pushes
        .notify(
            NOTIF_FOCUS_COUNTS_CHANGED,
            Some(json!(sample_status(1).focus_counts)),
        )
        .await;
    pushes.ok(sub.id, json!({"latest_event_seq": 42})).await;
    replies.ok(status.id, json!(sample_status(2))).await;
    assert_eq!(
        subscription.await.unwrap().latest_event_seq,
        harn_protocol::EventSeq::new(42)
    );
    assert_eq!(first.await.unwrap(), sample_status(2));
    assert_eq!(second.await.unwrap(), sample_status(3));
    assert!(matches!(
        rx.recv().await.unwrap(),
        Some(ServerNotification::FocusCountsChanged(_))
    ));

    replies.reject(next.id).await;
    let failure = caller
        .take_notifications()
        .unwrap()
        .recv()
        .await
        .unwrap_err();
    assert!(matches!(
        failure.connection_error(),
        Some(ConnectionError::UnexpectedResponseId { .. })
    ));
    caller.close().await.unwrap();
    assert!(!rpc.is_open());

    pushes.notify("future.live", None).await;
    assert!(
        matches!(rx.recv().await.unwrap(), Some(ServerNotification::Unknown(n)) if n.method == "future.live")
    );
    let (result, ()) = tokio::join!(events.status(), async {
        let request = pushes.request().await;
        assert_eq!(request.id, RequestId::Int(3));
        pushes.ok(request.id, json!(sample_status(4))).await;
    });
    assert_eq!(result.unwrap(), sample_status(4));
    subscriber.close().await.unwrap();
    assert!(rx.recv().await.unwrap().is_none());
}
