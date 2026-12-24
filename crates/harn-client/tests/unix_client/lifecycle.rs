//! Verifies shutdown, worker failure fan-out, and socket ownership during cancellation.

use std::sync::Arc;

use tokio::io::AsyncReadExt as _;

use super::*;

async fn termination() {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let handle = client.handle();
    let mut calls = Vec::new();
    for _ in 0..65 {
        let mut call = Box::pin(handle.status());
        poll_pending(call.as_mut()).await;
        if calls.len() < 64 {
            peer.request().await;
        }
        calls.push(call);
    }
    peer.writer.shutdown().await.unwrap();
    let fatal = cause(rx.recv().await.unwrap_err());
    assert!(matches!(*fatal, ConnectionError::UnexpectedEof));
    for call in calls {
        assert!(Arc::ptr_eq(&fatal, &cause(call.await.unwrap_err())));
    }
    assert!(!handle.is_open());
    client.close().await.unwrap();
    assert!(rx.recv().await.unwrap().is_none());

    let (client, mut peer) = Peer::connect().await;
    let handle = client.handle();
    let mut call = std::pin::pin!(handle.status());
    poll_pending(call.as_mut()).await;
    peer.request().await;
    drop(client);
    assert!(!handle.is_open());
    assert!(matches!(call.await, Err(ClientError::Closed)));
    assert!(matches!(handle.status().await, Err(ClientError::Closed)));
    assert_eq!(peer.reader.read(&mut [0]).await.unwrap(), 0);
}

#[tokio::test]
async fn termination_reaches_admission_and_pending_waiters() {
    time::timeout(Duration::from_secs(5), termination())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn termination_on_two_threads() {
    time::timeout(Duration::from_secs(5), termination())
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelling_close_aborts_workers_even_with_live_handle() {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let handle = client.handle();
    {
        let mut close = std::pin::pin!(client.close());
        poll_pending(close.as_mut()).await;
    }
    assert!(matches!(handle.status().await, Err(ClientError::Closed)));
    assert!(rx.recv().await.unwrap().is_none());
    let eof = time::timeout(Duration::from_secs(1), peer.reader.read(&mut [0]))
        .await
        .unwrap();
    assert_eq!(eof.unwrap(), 0);
}

#[tokio::test]
async fn close_interrupts_blocked_write_and_wakes_queued_and_waiting_calls() {
    let (client, mut peer) = Peer::connect().await;
    let handle = client.handle();
    let params = harn_protocol::ProjectAddParams {
        root_path: "a".repeat(2 * 1024 * 1024),
        name: None,
        default_base_ref: None,
    };
    let mut writing = std::pin::pin!(handle.project_add(&params));
    poll_pending(writing.as_mut()).await;
    peer.readable().await;
    let mut queued = Vec::new();
    for _ in 0..10 {
        let mut call = Box::pin(handle.status());
        poll_pending(call.as_mut()).await;
        queued.push(call);
    }
    time::timeout(Duration::from_secs(1), client.close())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(writing.await, Err(ClientError::Closed)));
    for call in queued {
        assert!(matches!(call.await, Err(ClientError::Closed)));
    }
}

#[tokio::test]
async fn close_with_full_notification_queue_still_drains_cleanly() {
    let (mut client, mut peer) = Peer::connect().await;
    let mut rx = client.take_notifications().unwrap();
    let line = encode_ndjson_line(&RpcFrame::Notification(RpcNotification::new(
        "test.push",
        None,
    )))
    .unwrap();
    let handle = client.handle();
    let (status, ()) = tokio::join!(handle.status(), async {
        let req = peer.request().await;
        peer.writer
            .write_all(line.repeat(4096).as_bytes())
            .await
            .unwrap();
        peer.ok(req.id, json!(sample_status(1))).await;
    });
    status.unwrap();
    time::timeout(Duration::from_secs(1), client.close())
        .await
        .unwrap()
        .unwrap();
    for _ in 0..4096 {
        assert!(rx.recv().await.unwrap().is_some());
    }
    assert!(rx.recv().await.unwrap().is_none());
}

#[tokio::test]
async fn cancelling_hello_leaves_no_background_socket_owner() {
    let socket = TempSocket::new();
    let listener = socket.bind();
    let cfg = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let mut peer = {
        let mut connect = std::pin::pin!(DaemonClient::connect(&cfg));
        tokio::select! {
            result = &mut connect => panic!("unexpected connection result {result:?}"),
            peer = async {
                let (stream,_) = listener.accept().await.unwrap();
                let mut reader = BoundedLineReader::new(BufReader::new(stream),MAX_FRAME_BYTES);
                assert_eq!(read_request(&mut reader).await.unwrap().method,METHOD_SYSTEM_HELLO);
                reader
            } => peer
        }
    };
    assert!(
        time::timeout(Duration::from_secs(1), peer.next_line())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
}
