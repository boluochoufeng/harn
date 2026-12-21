//! Integration tests for [`harn_client::DaemonClient`] against mock Unix domain sockets.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use harn_client::{ClientConfig, ClientError, ClientErrorCategory, DaemonClient, TimeoutStage};
use harn_protocol::{
    BoundedLineReader, ClientKind, EventSeq, FocusCounts, MAX_FRAME_BYTES, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_STATUS, PROTOCOL_VERSION, RequestId, RpcErrorData, RpcErrorKind, RpcErrorObject,
    RpcFrame, RpcNotification, RpcRequest, RpcResponse, SystemHelloResult, SystemStatusResult,
    decode_frame, encode_ndjson_line,
};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;
use tokio::time;

static SOCKET_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempSocket {
    path: PathBuf,
}

impl TempSocket {
    fn new() -> Self {
        let seq = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        // Keep the socket path short to stay well under macOS's 104-byte SUN_LEN limit.
        let path = std::env::temp_dir().join(format!("hc-{pid}-{seq}.sock"));
        let _ = fs::remove_file(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn bind(&self) -> UnixListener {
        UnixListener::bind(&self.path).expect("test temp socket path should be bindable")
    }
}

impl Drop for TempSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn sample_hello() -> SystemHelloResult {
    SystemHelloResult {
        harnd_version: "0.1.0-test".to_owned(),
        host_arch: "aarch64".to_owned(),
        host_os: "macos".to_owned(),
        latest_event_seq: EventSeq::new(42),
    }
}

fn sample_status(active_turns: u32) -> SystemStatusResult {
    SystemStatusResult {
        focus_counts: FocusCounts {
            needs_decision: 1,
            ready: 2,
            error: 3,
        },
        active_turns,
        memory_rss_bytes: 12_345_678,
        cgroup_available: false,
    }
}

async fn read_request(
    reader: &mut BoundedLineReader<BufReader<tokio::net::unix::ReadHalf<'_>>>,
) -> Option<RpcRequest> {
    let line = reader
        .next_line()
        .await
        .expect("mock server should read client frame")?;
    match decode_frame(&line).expect("client should emit valid json-rpc frame") {
        RpcFrame::Request(req) => Some(req),
        other => panic!("expected rpc request frame, got {other:?}"),
    }
}

async fn write_frame(writer: &mut tokio::net::unix::WriteHalf<'_>, frame: &RpcFrame) {
    let line = encode_ndjson_line(frame).expect("mock server frame should encode");
    writer
        .write_all(line.as_bytes())
        .await
        .expect("mock server should write frame bytes");
    writer
        .flush()
        .await
        .expect("mock server should flush frame bytes");
}

async fn accept_and_handshake(listener: &UnixListener, expected_kind: ClientKind) -> UnixStream {
    let (mut stream, _) = listener
        .accept()
        .await
        .expect("mock server should accept client connection");
    let (read_half, mut write_half) = stream.split();
    let mut reader = BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES);
    let req = read_request(&mut reader)
        .await
        .expect("client should send system.hello before closing");
    assert_eq!(req.method, METHOD_SYSTEM_HELLO);
    let params = req
        .params
        .expect("system.hello request should include params");
    assert_eq!(params["protocol_version"], json!(PROTOCOL_VERSION));
    assert_eq!(
        params["client_kind"],
        serde_json::to_value(expected_kind).expect("client kind should serialize")
    );
    assert!(params.get("bootstrap_token").is_none());
    write_frame(
        &mut write_half,
        &RpcFrame::Response(RpcResponse::ok(
            req.id,
            serde_json::to_value(sample_hello()).expect("sample hello should serialize"),
        )),
    )
    .await;
    stream
}

#[tokio::test]
async fn connects_reuses_connection_ignores_notifications_and_closes_cleanly() {
    for kind in [ClientKind::Desktop, ClientKind::Cli, ClientKind::Web] {
        let sock = TempSocket::new();
        let listener = sock.bind();
        let (eof_tx, eof_rx) = oneshot::channel();

        let server = tokio::spawn(async move {
            let mut stream = accept_and_handshake(&listener, kind).await;
            let (read_half, mut write_half) = stream.split();
            let mut reader = BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES);

            let req1 = read_request(&mut reader).await.unwrap();
            assert_eq!(req1.id, RequestId::Int(2));
            assert_eq!(req1.method, METHOD_SYSTEM_STATUS);
            assert!(req1.params.is_none());

            // Emit an interleaved notification before the matching response.
            write_frame(
                &mut write_half,
                &RpcFrame::Notification(RpcNotification::new(
                    "focus_counts.changed",
                    Some(json!({})),
                )),
            )
            .await;
            write_frame(
                &mut write_half,
                &RpcFrame::Response(RpcResponse::ok(
                    req1.id,
                    serde_json::to_value(sample_status(2)).unwrap(),
                )),
            )
            .await;

            let req2 = read_request(&mut reader).await.unwrap();
            assert_eq!(req2.id, RequestId::Int(3));
            assert_eq!(req2.method, METHOD_SYSTEM_STATUS);
            write_frame(
                &mut write_half,
                &RpcFrame::Response(RpcResponse::ok(
                    req2.id,
                    serde_json::to_value(sample_status(5)).unwrap(),
                )),
            )
            .await;

            let next = reader.next_line().await.unwrap();
            let _ = eof_tx.send(next.is_none());
        });

        let cfg = ClientConfig::new(sock.path(), kind);
        let mut client = DaemonClient::connect(&cfg).await.unwrap();
        assert_eq!(client.socket_path(), sock.path());
        assert_eq!(client.client_kind(), kind);
        assert_eq!(client.hello(), &sample_hello());
        assert!(client.is_open());

        assert_eq!(client.status().await.unwrap(), sample_status(2));
        assert_eq!(client.status().await.unwrap(), sample_status(5));
        assert!(client.is_open());

        client.close().await.unwrap();
        assert!(
            time::timeout(Duration::from_secs(2), eof_rx)
                .await
                .unwrap()
                .unwrap()
        );
        server.await.unwrap();
    }
}

#[tokio::test]
async fn distinguishes_missing_and_stale_sockets() {
    let missing = TempSocket::new();
    let err = DaemonClient::connect(&ClientConfig::new(missing.path(), ClientKind::Desktop))
        .await
        .unwrap_err();
    assert_eq!(err.category(), ClientErrorCategory::Connection);
    assert!(matches!(err, ClientError::SocketNotFound { .. }));

    let stale = TempSocket::new();
    let listener = stale.bind();
    drop(listener);
    let err = DaemonClient::connect(&ClientConfig::new(stale.path(), ClientKind::Desktop))
        .await
        .unwrap_err();
    assert_eq!(err.category(), ClientErrorCategory::Connection);
    assert!(matches!(err, ClientError::ConnectionRefused { .. }));
}

#[tokio::test]
async fn distinguishes_protocol_version_mismatch_from_plain_invalid_params() {
    let sock = TempSocket::new();
    let listener = sock.bind();

    let server = tokio::spawn(async move {
        // First connection returns version mismatch payload.
        let (mut s1, _) = listener.accept().await.unwrap();
        let (r1, mut w1) = s1.split();
        let mut br1 = BoundedLineReader::new(BufReader::new(r1), MAX_FRAME_BYTES);
        let req1 = read_request(&mut br1).await.unwrap();
        let mut version_err = RpcErrorObject::invalid_params("unsupported protocol_version 1");
        version_err.data = Some(RpcErrorData::Raw(json!({
            "expected_protocol_version": 2,
            "actual_protocol_version": 1
        })));
        write_frame(
            &mut w1,
            &RpcFrame::Response(RpcResponse::err(Some(req1.id), version_err)),
        )
        .await;

        // Second connection returns plain -32602 without version metadata.
        let (mut s2, _) = listener.accept().await.unwrap();
        let (r2, mut w2) = s2.split();
        let mut br2 = BoundedLineReader::new(BufReader::new(r2), MAX_FRAME_BYTES);
        let req2 = read_request(&mut br2).await.unwrap();
        write_frame(
            &mut w2,
            &RpcFrame::Response(RpcResponse::err(
                Some(req2.id),
                RpcErrorObject::invalid_params("missing system.hello params"),
            )),
        )
        .await;
    });

    let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop);
    let err1 = DaemonClient::connect(&cfg).await.unwrap_err();
    assert_eq!(err1.category(), ClientErrorCategory::Protocol);
    assert!(matches!(
        err1,
        ClientError::ProtocolVersionMismatch {
            client_version: 1,
            server_version: 2,
            ..
        }
    ));

    let err2 = DaemonClient::connect(&cfg).await.unwrap_err();
    assert_eq!(err2.category(), ClientErrorCategory::Server);
    assert!(err2.rpc_error().is_some());

    server.await.unwrap();
}

#[tokio::test]
async fn server_business_error_with_matching_id_keeps_connection_open() {
    let sock = TempSocket::new();
    let listener = sock.bind();

    let server = tokio::spawn(async move {
        let mut stream = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (read_half, mut write_half) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES);

        let req1 = read_request(&mut reader).await.unwrap();
        write_frame(
            &mut write_half,
            &RpcFrame::Response(RpcResponse::err(
                Some(req1.id),
                RpcErrorObject::from_kind(RpcErrorKind::NotFound, "missing status source"),
            )),
        )
        .await;

        let req2 = read_request(&mut reader).await.unwrap();
        write_frame(
            &mut write_half,
            &RpcFrame::Response(RpcResponse::ok(
                req2.id,
                serde_json::to_value(sample_status(1)).unwrap(),
            )),
        )
        .await;
    });

    let mut client = DaemonClient::connect(&ClientConfig::new(sock.path(), ClientKind::Desktop))
        .await
        .unwrap();
    let err = client.status().await.unwrap_err();
    assert_eq!(err.category(), ClientErrorCategory::Server);
    assert_eq!(
        err.rpc_error().and_then(RpcErrorObject::kind),
        Some(&RpcErrorKind::NotFound)
    );
    assert!(client.is_open());

    assert_eq!(client.status().await.unwrap(), sample_status(1));
    client.close().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn handshake_and_status_timeouts_fail_and_close_connection() {
    let sock = TempSocket::new();
    let listener = sock.bind();
    let (release_tx, release_rx) = oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        // Stall handshake response until released.
        let (s1, _) = listener.accept().await.unwrap();
        let _keep_s1 = s1;

        // Complete handshake then stall status response.
        let mut s2 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r2, _) = s2.split();
        let mut br2 = BoundedLineReader::new(BufReader::new(r2), MAX_FRAME_BYTES);
        let _ = read_request(&mut br2).await.unwrap();
        let _ = release_rx.await;
    });

    let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop)
        .with_connect_timeout(Duration::from_millis(60))
        .with_rpc_timeout(Duration::from_millis(60));

    let err = DaemonClient::connect(&cfg).await.unwrap_err();
    assert_eq!(err.category(), ClientErrorCategory::Timeout);
    assert!(matches!(
        err,
        ClientError::Timeout {
            stage: TimeoutStage::Rpc { ref method },
            ..
        } if method == METHOD_SYSTEM_HELLO
    ));

    let mut client = DaemonClient::connect(&cfg).await.unwrap();
    let status_err = client.status().await.unwrap_err();
    assert_eq!(status_err.category(), ClientErrorCategory::Timeout);
    assert!(matches!(
        status_err,
        ClientError::Timeout {
            stage: TimeoutStage::Rpc { ref method },
            ..
        } if method == METHOD_SYSTEM_STATUS
    ));
    assert!(!client.is_open());
    assert!(matches!(
        client.status().await.unwrap_err(),
        ClientError::Closed
    ));

    let _ = release_tx.send(());
    server.await.unwrap();
}

#[tokio::test]
async fn reports_unexpected_eof_during_handshake_and_status() {
    let sock = TempSocket::new();
    let listener = sock.bind();

    let server = tokio::spawn(async move {
        // Close immediately on handshake.
        let (mut s1, _) = listener.accept().await.unwrap();
        let (r1, _) = s1.split();
        let mut br1 = BoundedLineReader::new(BufReader::new(r1), MAX_FRAME_BYTES);
        let _ = read_request(&mut br1).await.unwrap();
        drop(s1);

        // Close after receiving status request.
        let mut s2 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r2, _) = s2.split();
        let mut br2 = BoundedLineReader::new(BufReader::new(r2), MAX_FRAME_BYTES);
        let _ = read_request(&mut br2).await.unwrap();
        drop(s2);
    });

    let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop);
    let err = DaemonClient::connect(&cfg).await.unwrap_err();
    assert_eq!(err.category(), ClientErrorCategory::Connection);
    assert!(matches!(
        err,
        ClientError::UnexpectedEof { ref method } if method == METHOD_SYSTEM_HELLO
    ));

    let mut client = DaemonClient::connect(&cfg).await.unwrap();
    let err = client.status().await.unwrap_err();
    assert_eq!(err.category(), ClientErrorCategory::Connection);
    assert!(matches!(
        err,
        ClientError::UnexpectedEof { ref method } if method == METHOD_SYSTEM_STATUS
    ));
    assert!(!client.is_open());

    server.await.unwrap();
}

#[tokio::test]
async fn rejects_oversized_invalid_utf8_malformed_and_server_request_frames() {
    let sock = TempSocket::new();
    let listener = sock.bind();

    let server = tokio::spawn(async move {
        // Case 1: oversized frame (> MAX_FRAME_BYTES).
        let mut s1 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r1, mut w1) = s1.split();
        let mut br1 = BoundedLineReader::new(BufReader::new(r1), MAX_FRAME_BYTES);
        let _ = read_request(&mut br1).await.unwrap();
        let oversized = vec![b'a'; MAX_FRAME_BYTES + 1];
        let _ = w1.write_all(&oversized).await;
        drop(s1);

        // Case 2: invalid UTF-8 bytes.
        let mut s2 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r2, mut w2) = s2.split();
        let mut br2 = BoundedLineReader::new(BufReader::new(r2), MAX_FRAME_BYTES);
        let _ = read_request(&mut br2).await.unwrap();
        w2.write_all(b"\xff\xfe\n").await.unwrap();
        w2.flush().await.unwrap();

        // Case 3: malformed JSON-RPC frame.
        let mut s3 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r3, mut w3) = s3.split();
        let mut br3 = BoundedLineReader::new(BufReader::new(r3), MAX_FRAME_BYTES);
        let _ = read_request(&mut br3).await.unwrap();
        w3.write_all(b"{\"jsonrpc\":\"1.0\",\"id\":2,\"result\":{}}\n")
            .await
            .unwrap();
        w3.flush().await.unwrap();

        // Case 4: unexpected server request.
        let mut s4 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r4, mut w4) = s4.split();
        let mut br4 = BoundedLineReader::new(BufReader::new(r4), MAX_FRAME_BYTES);
        let _ = read_request(&mut br4).await.unwrap();
        write_frame(
            &mut w4,
            &RpcFrame::Request(RpcRequest::new(RequestId::Int(9), "server.ping", None)),
        )
        .await;
    });

    let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop);

    let mut c1 = DaemonClient::connect(&cfg).await.unwrap();
    let e1 = c1.status().await.unwrap_err();
    assert_eq!(e1.category(), ClientErrorCategory::Protocol);
    assert!(matches!(
        e1,
        ClientError::FrameTooLarge {
            max: MAX_FRAME_BYTES
        }
    ));
    assert!(!c1.is_open());

    let mut c2 = DaemonClient::connect(&cfg).await.unwrap();
    let e2 = c2.status().await.unwrap_err();
    assert_eq!(e2.category(), ClientErrorCategory::Protocol);
    assert!(matches!(e2, ClientError::InvalidUtf8(_)));
    assert!(!c2.is_open());

    let mut c3 = DaemonClient::connect(&cfg).await.unwrap();
    let e3 = c3.status().await.unwrap_err();
    assert_eq!(e3.category(), ClientErrorCategory::Protocol);
    assert!(matches!(e3, ClientError::Protocol { .. }));
    assert!(!c3.is_open());

    let mut c4 = DaemonClient::connect(&cfg).await.unwrap();
    let e4 = c4.status().await.unwrap_err();
    assert_eq!(e4.category(), ClientErrorCategory::Protocol);
    assert!(matches!(
        e4,
        ClientError::UnexpectedServerRequest { ref server_method, .. }
        if server_method == "server.ping"
    ));
    assert!(!c4.is_open());

    server.await.unwrap();
}

#[tokio::test]
async fn handles_mismatched_ids_null_error_id_and_invalid_payload() {
    let sock = TempSocket::new();
    let listener = sock.bind();

    let server = tokio::spawn(async move {
        // Case 1: Ok response with wrong ID.
        let mut s1 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r1, mut w1) = s1.split();
        let mut br1 = BoundedLineReader::new(BufReader::new(r1), MAX_FRAME_BYTES);
        let _ = read_request(&mut br1).await.unwrap();
        write_frame(
            &mut w1,
            &RpcFrame::Response(RpcResponse::ok(RequestId::Int(999), json!({}))),
        )
        .await;

        // Case 2: Err response with wrong ID.
        let mut s2 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r2, mut w2) = s2.split();
        let mut br2 = BoundedLineReader::new(BufReader::new(r2), MAX_FRAME_BYTES);
        let _ = read_request(&mut br2).await.unwrap();
        write_frame(
            &mut w2,
            &RpcFrame::Response(RpcResponse::err(
                Some(RequestId::Int(888)),
                RpcErrorObject::internal_error("wrong id"),
            )),
        )
        .await;

        // Case 3: Err response with null ID closes client connection.
        let mut s3 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r3, mut w3) = s3.split();
        let mut br3 = BoundedLineReader::new(BufReader::new(r3), MAX_FRAME_BYTES);
        let _ = read_request(&mut br3).await.unwrap();
        write_frame(
            &mut w3,
            &RpcFrame::Response(RpcResponse::err(
                None,
                RpcErrorObject::parse_error("bad json"),
            )),
        )
        .await;

        // Case 4: Invalid status result JSON keeps connection open for follow-up status.
        let mut s4 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r4, mut w4) = s4.split();
        let mut br4 = BoundedLineReader::new(BufReader::new(r4), MAX_FRAME_BYTES);
        let req1 = read_request(&mut br4).await.unwrap();
        write_frame(
            &mut w4,
            &RpcFrame::Response(RpcResponse::ok(
                req1.id,
                json!({"wrong": Value::Bool(true)}),
            )),
        )
        .await;
        let req2 = read_request(&mut br4).await.unwrap();
        write_frame(
            &mut w4,
            &RpcFrame::Response(RpcResponse::ok(
                req2.id,
                serde_json::to_value(sample_status(3)).unwrap(),
            )),
        )
        .await;
    });

    let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop);

    let mut c1 = DaemonClient::connect(&cfg).await.unwrap();
    let e1 = c1.status().await.unwrap_err();
    assert_eq!(e1.category(), ClientErrorCategory::Protocol);
    assert!(matches!(
        e1,
        ClientError::ResponseIdMismatch {
            expected: RequestId::Int(2),
            actual: RequestId::Int(999),
            ..
        }
    ));
    assert!(!c1.is_open());

    let mut c2 = DaemonClient::connect(&cfg).await.unwrap();
    let e2 = c2.status().await.unwrap_err();
    assert_eq!(e2.category(), ClientErrorCategory::Protocol);
    assert!(matches!(
        e2,
        ClientError::ResponseIdMismatch {
            expected: RequestId::Int(2),
            actual: RequestId::Int(888),
            ..
        }
    ));
    assert!(!c2.is_open());

    let mut c3 = DaemonClient::connect(&cfg).await.unwrap();
    let e3 = c3.status().await.unwrap_err();
    assert_eq!(e3.category(), ClientErrorCategory::Server);
    assert!(!c3.is_open());

    let mut c4 = DaemonClient::connect(&cfg).await.unwrap();
    let e4 = c4.status().await.unwrap_err();
    assert_eq!(e4.category(), ClientErrorCategory::Protocol);
    assert!(matches!(e4, ClientError::InvalidPayload { .. }));
    assert!(c4.is_open());
    assert_eq!(c4.status().await.unwrap(), sample_status(3));
    c4.close().await.unwrap();

    server.await.unwrap();
}

#[tokio::test]
async fn close_after_peer_disconnect_drop_and_cancel_deliver_eof() {
    let sock = TempSocket::new();
    let listener = sock.bind();
    let (peer_closed_tx, peer_closed_rx) = oneshot::channel();
    let (drop_eof_tx, drop_eof_rx) = oneshot::channel();
    let (cancel_eof_tx, cancel_eof_rx) = oneshot::channel();
    let (status_seen_tx, status_seen_rx) = oneshot::channel();

    let server = tokio::spawn(async move {
        // Case 1: peer closes before client calls close().
        let s1 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        drop(s1);
        let _ = peer_closed_tx.send(());

        // Case 2: client drops without explicit close().
        let mut s2 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r2, _) = s2.split();
        let mut br2 = BoundedLineReader::new(BufReader::new(r2), MAX_FRAME_BYTES);
        let _ = drop_eof_tx.send(br2.next_line().await.unwrap().is_none());

        // Case 3: in-flight status() future is cancelled mid-wait.
        let mut s3 = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (r3, _) = s3.split();
        let mut br3 = BoundedLineReader::new(BufReader::new(r3), MAX_FRAME_BYTES);
        let _ = read_request(&mut br3).await.unwrap();
        let _ = status_seen_tx.send(());
        let _ = cancel_eof_tx.send(br3.next_line().await.unwrap().is_none());
    });

    let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop);

    let c1 = DaemonClient::connect(&cfg).await.unwrap();
    peer_closed_rx.await.unwrap();
    c1.close().await.unwrap();

    let c2 = DaemonClient::connect(&cfg).await.unwrap();
    drop(c2);
    assert!(
        time::timeout(Duration::from_secs(2), drop_eof_rx)
            .await
            .unwrap()
            .unwrap()
    );

    let mut c3 = DaemonClient::connect(&cfg).await.unwrap();
    {
        let status_fut = c3.status();
        tokio::pin!(status_fut);
        tokio::select! {
            biased;
            res = &mut status_fut => panic!("expected cancellation before response, got {res:?}"),
            _ = status_seen_rx => {}
        }
    }
    assert!(!c3.is_open());
    assert!(
        time::timeout(Duration::from_secs(2), cancel_eof_rx)
            .await
            .unwrap()
            .unwrap()
    );

    server.await.unwrap();
}

#[tokio::test]
async fn max_duration_timeouts_proceed_without_deadline_overflow_panic() {
    let sock = TempSocket::new();
    let listener = sock.bind();

    let server = tokio::spawn(async move {
        let mut stream = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let (read_half, mut write_half) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES);
        let req = read_request(&mut reader).await.unwrap();
        assert_eq!(req.method, METHOD_SYSTEM_STATUS);
        write_frame(
            &mut write_half,
            &RpcFrame::Response(RpcResponse::ok(
                req.id,
                serde_json::to_value(sample_status(1)).unwrap(),
            )),
        )
        .await;
    });

    let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop)
        .with_connect_timeout(Duration::MAX)
        .with_rpc_timeout(Duration::MAX);

    time::timeout(Duration::from_secs(2), async {
        let mut client = DaemonClient::connect(&cfg).await.unwrap();
        assert_eq!(client.status().await.unwrap(), sample_status(1));
        assert!(client.is_open());
        client.close().await.unwrap();
    })
    .await
    .unwrap();

    server.await.unwrap();
}
