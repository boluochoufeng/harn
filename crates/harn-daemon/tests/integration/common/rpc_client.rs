//! JSON-RPC 2.0 Unix-socket test client shared across daemon integration tests.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::Duration;

use harn_daemon::{BoundedLineReader, FramingError};
use harn_protocol::{
    ClientKind, MAX_FRAME_BYTES, METHOD_SYSTEM_HELLO, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    NOTIF_FOCUS_COUNTS_CHANGED, PROTOCOL_VERSION, RequestId, RpcErrorObject, RpcFrame,
    RpcNotification, RpcRequest, RpcResponse, SystemHelloParams, SystemHelloResult,
    SystemSubscribeEventsResult, decode_frame, encode_ndjson_line,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time;

pub(crate) struct RpcClient {
    reader: BoundedLineReader<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    next_id: i64,
    buffered_notifications: Vec<RpcNotification>,
}

impl RpcClient {
    /// Opens the socket before selecting a handshake identity.
    pub(crate) async fn open(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path)
            .await
            .expect("client should connect to harnd socket");
        let (read_half, write_half) = stream.into_split();
        Self {
            reader: BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES),
            writer: write_half,
            next_id: 1,
            buffered_notifications: Vec::new(),
        }
    }

    pub(crate) async fn connect(socket_path: &Path) -> Self {
        let mut client = Self::open(socket_path).await;
        let hello: SystemHelloResult = client
            .call(
                METHOD_SYSTEM_HELLO,
                Some(SystemHelloParams {
                    protocol_version: PROTOCOL_VERSION,
                    client_kind: ClientKind::Cli,
                }),
            )
            .await;
        assert_eq!(hello.daemon.version, env!("CARGO_PKG_VERSION"));
        client
    }

    pub(crate) async fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Option<P>,
    ) -> R {
        match self.call_raw(method, params).await {
            RpcResponse::Ok { result, .. } => {
                serde_json::from_value(result).expect("rpc result should deserialize")
            }
            RpcResponse::Err { error, .. } => {
                panic!("unexpected rpc error calling {method}: {error:?}")
            }
        }
    }

    pub(crate) async fn subscribe_catalog(&mut self) {
        let _: SystemSubscribeEventsResult =
            self.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
        assert_eq!(
            self.next_notification().await.method,
            harn_protocol::NOTIF_CATALOG_SNAPSHOT
        );
        assert_eq!(
            self.next_notification().await.method,
            NOTIF_FOCUS_COUNTS_CHANGED
        );
        loop {
            let method = self.next_notification().await.method;
            if method == harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END {
                break;
            }
            assert_eq!(method, harn_protocol::NOTIF_QUOTA_UPDATED);
        }
    }

    pub(crate) async fn catalog_mutation(
        &mut self,
        sibling: &mut Self,
        method: &str,
        params: Value,
        kind: &str,
    ) -> Value {
        let result: Value = self.call(method, Some(params)).await;
        let mut expected = if kind == "provider_instance_upserted" {
            json!({"instance":result})
        } else {
            result.clone()
        };
        if method == harn_protocol::METHOD_PROJECT_ADD {
            expected = json!({"project": result["project"]});
        }
        expected["kind"] = json!(kind);
        let change = RpcNotification::new(harn_protocol::NOTIF_CATALOG_CHANGED, Some(expected));
        // call_raw buffers only frames read before the matching response.
        assert_eq!(
            self.buffered_notifications.first(),
            Some(&change),
            "{method}"
        );
        self.buffered_notifications.remove(0);
        assert_eq!(sibling.next_notification().await, change, "{method}");
        if method == harn_protocol::METHOD_PROVIDER_ADD_INSTANCE {
            let initial = self.buffered_notifications.remove(0);
            assert_eq!(initial.method, harn_protocol::NOTIF_QUOTA_UPDATED);
            assert_eq!(sibling.next_notification().await, initial);
        }
        if method == harn_protocol::METHOD_PROJECT_ADD {
            let root = RpcNotification::new(
                harn_protocol::NOTIF_CATALOG_CHANGED,
                Some(json!({"kind": "workspace_upserted", "workspace": result["workspace"]})),
            );
            assert_eq!(self.buffered_notifications.remove(0), root);
            assert_eq!(sibling.next_notification().await, root);
        }
        result
    }

    pub(crate) async fn call_err<P: Serialize>(
        &mut self,
        method: &str,
        params: Option<P>,
    ) -> RpcErrorObject {
        match self.call_raw(method, params).await {
            RpcResponse::Err { error, .. } => error,
            RpcResponse::Ok { result, .. } => {
                panic!("expected rpc error calling {method}, got ok: {result}")
            }
        }
    }

    /// Writes a complete request when the connection must remain open.
    pub(crate) async fn send_request<P: Serialize>(
        &mut self,
        id: RequestId,
        method: &str,
        params: Option<P>,
    ) {
        self.try_send_request(id, method, params)
            .await
            .expect("request write should succeed");
    }

    /// Sends a request whose write may race peer shutdown.
    ///
    /// # Errors
    ///
    /// Returns socket write or flush failures.
    pub(crate) async fn try_send_request<P: Serialize>(
        &mut self,
        id: RequestId,
        method: &str,
        params: Option<P>,
    ) -> io::Result<()> {
        let params_val = params.map(|p| serde_json::to_value(p).expect("params should serialize"));
        let line = encode_ndjson_line(&RpcFrame::Request(RpcRequest::new(id, method, params_val)))
            .expect("request frame should encode");
        self.writer.write_all(line.as_bytes()).await?;
        self.writer.flush().await
    }

    pub(crate) async fn call_raw<P: Serialize>(
        &mut self,
        method: &str,
        params: Option<P>,
    ) -> RpcResponse {
        let id = RequestId::Int(self.next_id);
        self.next_id += 1;
        self.send_request(id.clone(), method, params).await;

        loop {
            let frame = self.recv_frame().await;
            match frame {
                RpcFrame::Response(resp) => {
                    assert_eq!(resp.id(), Some(&id));
                    return resp;
                }
                RpcFrame::Notification(notif) => {
                    self.buffered_notifications.push(notif);
                }
                RpcFrame::Request(req) => panic!("unexpected server request: {req:?}"),
            }
        }
    }

    pub(crate) async fn recv_frame(&mut self) -> RpcFrame {
        self.recv_frame_or_eof()
            .await
            .expect("unexpected EOF while waiting for frame")
    }

    /// Reads an optional response when shutdown may close a racing request.
    pub(crate) async fn recv_frame_or_eof(&mut self) -> Option<RpcFrame> {
        let line = match time::timeout(Duration::from_secs(5), self.reader.next_line())
            .await
            .expect("reading frame timed out")
        {
            Ok(line) => line?,
            // Linux can reset a Unix socket when shutdown leaves unread request bytes.
            Err(FramingError::Io(err))
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof
                ) =>
            {
                return None;
            }
            Err(err) => panic!("frame read failed: {err}"),
        };
        Some(decode_frame(&line).expect("server frame must be valid JSON-RPC"))
    }

    pub(crate) async fn next_notification(&mut self) -> RpcNotification {
        self.next_notification_or_eof()
            .await
            .expect("unexpected EOF while waiting for notification")
    }

    /// Drains buffered and live notifications through the server's orderly disconnect.
    pub(crate) async fn next_notification_or_eof(&mut self) -> Option<RpcNotification> {
        if !self.buffered_notifications.is_empty() {
            return Some(self.buffered_notifications.remove(0));
        }
        match self.recv_frame_or_eof().await? {
            RpcFrame::Notification(notif) => Some(notif),
            other => panic!("expected notification, got {other:?}"),
        }
    }
}
