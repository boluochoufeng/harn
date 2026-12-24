//! Exercises replay ordering, subscription ownership, and both queue budgets.

use std::sync::Arc;

use harn_protocol::{
    NOTIF_FOCUS_COUNTS_CHANGED, NOTIF_PROJECTION_SNAPSHOT_END, SystemSubscribeEventsParams,
};

use super::*;

fn snapshot_end() -> String {
    encode_ndjson_line(&RpcFrame::Notification(RpcNotification::new(
        NOTIF_PROJECTION_SNAPSHOT_END,
        Some(json!({})),
    )))
    .unwrap()
}

fn ack() -> Value {
    json!({"latest_event_seq":42})
}

#[test]
fn notification_size() {
    let size = size_of::<ServerNotification>();
    assert!(size <= 192, "ServerNotification occupies {size} bytes");
}

#[tokio::test]
async fn handshake_preserves_same_packet_notifications() {
    let socket = TempSocket::new();
    let listener = socket.bind();
    let cfg = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (client, _server) = tokio::join!(DaemonClient::connect(&cfg), async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut reader = BoundedLineReader::new(BufReader::new(&mut stream), MAX_FRAME_BYTES);
        let hello = read_request(&mut reader).await.unwrap();
        let response = encode_ndjson_line(&RpcFrame::Response(RpcResponse::ok(
            hello.id,
            json!(sample_hello()),
        )))
        .unwrap();
        stream
            .write_all((response + &snapshot_end()).as_bytes())
            .await
            .unwrap();
        stream
    });
    let mut client = client.unwrap();
    let mut rx = client.take_notifications().unwrap();
    assert!(matches!(
        time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap(),
        Some(ServerNotification::ProjectionSnapshotEnd(_))
    ));
}

#[tokio::test]
async fn replay_before_ack_preserves_order_and_commits_before_caller_resumes() {
    let (mut client, mut peer) = Peer::connect().await;
    let handle = client.handle();
    let params = SystemSubscribeEventsParams::default();
    assert!(matches!(
        handle.subscribe_events(&params).await,
        Err(ClientError::NotificationsNotTaken)
    ));
    let mut rx = client.take_notifications().unwrap();
    assert!(client.take_notifications().is_none());
    {
        let mut receive = std::pin::pin!(rx.recv());
        poll_pending(receive.as_mut()).await;
    }
    {
        let mut call = std::pin::pin!(handle.subscribe_events(&params));
        poll_pending(call.as_mut()).await;
        let req = peer.request().await;
        assert_eq!(req.id, RequestId::Int(2));
        assert!(matches!(
            handle.subscribe_events(&params).await,
            Err(ClientError::SubscriptionPending)
        ));
        peer.notify(
            "catalog.snapshot",
            Some(json!({"projects":[],"workspaces":[],"threads":[],"provider_instances":[]})),
        )
        .await;
        for i in 0..1024 {
            peer.notify(
                NOTIF_FOCUS_COUNTS_CHANGED,
                Some(json!({"needs_decision":0,"ready":i,"error":0})),
            )
            .await;
        }
        peer.writer
            .write_all(snapshot_end().as_bytes())
            .await
            .unwrap();
        peer.ok(req.id, ack()).await;
        // A subsequent response proves the reader handled the acknowledgment before cancellation.
        let (status, ()) = tokio::join!(handle.status(), async {
            let req = peer.request().await;
            peer.ok(req.id, json!(sample_status(1))).await;
        });
        status.unwrap();
    }
    assert!(matches!(
        handle.subscribe_events(&params).await,
        Err(ClientError::AlreadySubscribed)
    ));
    assert!(matches!(
        rx.recv().await.unwrap(),
        Some(ServerNotification::CatalogSnapshot(_))
    ));
    for i in 0..1024 {
        assert!(
            matches!(rx.recv().await.unwrap(),Some(ServerNotification::FocusCountsChanged(n)) if n.ready==i)
        );
    }
    assert!(matches!(
        rx.recv().await.unwrap(),
        Some(ServerNotification::ProjectionSnapshotEnd(_))
    ));
    drop(rx);
    assert!(matches!(
        handle.status().await.unwrap_err().connection_error(),
        Some(ConnectionError::NotificationReceiverDropped)
    ));
}

#[tokio::test]
async fn rejection_permits_retry_but_bad_acknowledgment_is_uncertain() {
    for malformed in [json!({"latest_event_seq":null}), json!({})] {
        let (mut client, mut peer) = Peer::connect().await;
        let rx = client.take_notifications().unwrap();
        let h = client.handle();
        let p = SystemSubscribeEventsParams::default();
        let (rejected, ()) = tokio::join!(h.subscribe_events(&p), async {
            let req = peer.request().await;
            peer.reject(req.id).await;
        });
        assert!(matches!(rejected, Err(ClientError::Rpc { .. })));
        let (failed, ()) = tokio::join!(h.subscribe_events(&p), async {
            let req = peer.request().await;
            peer.ok(req.id, malformed).await;
        });
        assert!(matches!(failed, Err(ClientError::InvalidPayload { .. })));
        assert!(matches!(
            h.subscribe_events(&p).await,
            Err(ClientError::SubscriptionUncertain)
        ));
        assert!(h.is_open());
        drop(rx);
        assert!(!h.is_open());
    }
}

#[tokio::test]
async fn dropped_receiver_before_and_during_subscription() {
    let (mut client, _peer) = Peer::connect().await;
    let p = SystemSubscribeEventsParams::default();
    drop(client.take_notifications());
    assert!(matches!(
        client.handle().subscribe_events(&p).await,
        Err(ClientError::NotificationsUnavailable)
    ));
    assert!(client.is_open());

    let (mut client, mut peer) = Peer::connect().await;
    let rx = client.take_notifications().unwrap();
    let handle = client.handle();
    let (result, ()) = tokio::join!(handle.subscribe_events(&p), async {
        peer.request().await;
        drop(rx);
    });
    assert!(matches!(
        result.unwrap_err().connection_error(),
        Some(ConnectionError::NotificationReceiverDropped)
    ));
}

#[tokio::test]
async fn abandoned_subscription_remains_uncertain_after_late_success() {
    let (mut client, mut peer) = Peer::connect().await;
    let _rx = client.take_notifications().unwrap();
    let p = SystemSubscribeEventsParams::default();
    let h = client.handle();
    let id = {
        let mut call = std::pin::pin!(h.subscribe_events(&p));
        poll_pending(call.as_mut()).await;
        peer.request().await.id
    };
    peer.ok(id, ack()).await;
    let (status, ()) = tokio::join!(h.status(), async {
        let req = peer.request().await;
        peer.ok(req.id, json!(sample_status(1))).await;
    });
    status.unwrap();
    assert!(matches!(
        h.subscribe_events(&p).await,
        Err(ClientError::SubscriptionUncertain)
    ));
}

#[tokio::test]
async fn malformed_known_push_follows_valid_unknown_and_ends_stream_once() {
    for bad in [None, Some(json!({"error":"invalid"}))] {
        let (mut client, mut peer) = Peer::connect().await;
        let mut rx = client.take_notifications().unwrap();
        peer.notify("future.event", Some(json!([1, 2]))).await;
        peer.notify(NOTIF_FOCUS_COUNTS_CHANGED, bad).await;
        assert!(
            matches!(rx.recv().await.unwrap(),Some(ServerNotification::Unknown(n)) if n.params==Some(json!([1,2])))
        );
        assert!(
            matches!(rx.recv().await.unwrap_err().connection_error(),Some(ConnectionError::InvalidNotification {method,..}) if method==NOTIF_FOCUS_COUNTS_CHANGED)
        );
        assert!(rx.recv().await.unwrap().is_none());
    }
}

async fn overflow(len: usize, count: usize) {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let h = client.handle();
    let (error, ()) = tokio::join!(h.status(), async {
        peer.request().await;
        let mut bytes = snapshot_end().into_bytes();
        bytes.pop();
        bytes.resize(len, b' ');
        bytes.push(b'\n');
        for _ in 0..count {
            peer.writer.write_all(&bytes).await.unwrap();
        }
        peer.writer
            .write_all(snapshot_end().as_bytes())
            .await
            .unwrap();
    });
    let fatal = cause(error.unwrap_err());
    assert!(matches!(
        *fatal,
        ConnectionError::NotificationOverflow {
            max_frames: 4096,
            max_bytes: 67_108_864
        }
    ));
    client.close().await.unwrap();
    for _ in 0..count {
        assert!(matches!(
            rx.recv().await.unwrap(),
            Some(ServerNotification::ProjectionSnapshotEnd(_))
        ));
    }
    assert!(Arc::ptr_eq(&fatal, &cause(rx.recv().await.unwrap_err())));
    assert!(rx.recv().await.unwrap().is_none());
}

#[tokio::test]
async fn count_overflow_drains_all_valid_notifications() {
    overflow(snapshot_end().len() - 1, 4096).await;
}

#[tokio::test]
async fn byte_overflow_counts_raw_wire_length() {
    overflow(MAX_FRAME_BYTES, 4).await;
}

#[tokio::test]
async fn current_thread_consumer_keeps_up_beyond_queue_capacity() {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let burst = snapshot_end().repeat(10_000);
    time::timeout(Duration::from_secs(5), async {
        let (sent, ()) = tokio::join!(peer.writer.write_all(burst.as_bytes()), async {
            for _ in 0..10_000 {
                assert!(matches!(
                    rx.recv().await.unwrap(),
                    Some(ServerNotification::ProjectionSnapshotEnd(_))
                ));
            }
        });
        sent.unwrap();
    })
    .await
    .unwrap();
    assert!(client.is_open());
}

#[tokio::test]
async fn writer_releases_expired_attempt_before_its_caller_resumes() {
    let (mut client, mut peer) = Peer::connect().await;
    let _rx = client.take_notifications().unwrap();
    let h = client.handle();
    let params = SystemSubscribeEventsParams::default();
    let mut expired = std::pin::pin!(h.subscribe_events(&params));
    time::pause();
    poll_pending(expired.as_mut()).await;
    time::advance(Duration::from_secs(61)).await;
    time::resume();

    let (status, ()) = tokio::join!(h.status(), async {
        let req = peer.request().await;
        assert_eq!(req.method, METHOD_SYSTEM_STATUS);
        peer.ok(req.id, json!(sample_status(1))).await;
    });
    status.unwrap();
    let mut retry = std::pin::pin!(h.subscribe_events(&params));
    poll_pending(retry.as_mut()).await;
    assert!(matches!(expired.await, Err(ClientError::Timeout { .. })));
    let req = peer.request().await;
    peer.ok(req.id, ack()).await;
    assert_eq!(
        retry.await.unwrap().latest_event_seq,
        harn_protocol::EventSeq::new(42)
    );
}
