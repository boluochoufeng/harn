//! Sequential Unix socket NDJSON JSON-RPC 2.0 client transport with explicit close semantics.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_protocol::{
    BoundedLineReader, ClientKind, LineReadError, MAX_FRAME_BYTES, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_STATUS, PROTOCOL_VERSION, ProtocolError, RPC_CODE_INVALID_PARAMS, RequestId,
    RpcErrorData, RpcFrame, RpcRequest, RpcResponse, SystemHelloParams, SystemHelloResult,
    SystemStatusResult, decode_frame, encode_ndjson_line,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time;

use crate::config::ClientConfig;
use crate::error::{ClientError, IoOperation, TimeoutStage};

#[derive(Debug)]
struct ConnectedTransport {
    reader: BoundedLineReader<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
}

enum ExchangeError {
    /// Wire framing remained aligned so the socket may be reused for subsequent requests.
    Reusable(ClientError),
    /// Socket state may be desynchronized or dead; the transport must remain closed.
    Fatal(ClientError),
}

/// Connected Unix socket RPC client for communicating with a local `harnd` instance.
///
/// The client performs the mandatory `system.hello` handshake during [`Self::connect`] and keeps
/// framing bounded to [`MAX_FRAME_BYTES`]. Dropping a client closes the socket synchronously
/// without blocking; call [`Self::close`] for explicit asynchronous shutdown of the outbound half.
#[derive(Debug)]
pub struct DaemonClient {
    socket_path: PathBuf,
    client_kind: ClientKind,
    rpc_timeout: Duration,
    hello: SystemHelloResult,
    next_id: i64,
    transport: Option<ConnectedTransport>,
}

impl DaemonClient {
    /// Connects to `harnd` and completes the `system.hello` handshake using one combined timeout
    /// budget (proceeding without a deadline when the configured duration overflows `Instant`).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] categorized as configuration, connection, timeout, protocol
    /// (including [`ClientError::ProtocolVersionMismatch`]), or server error if connecting or
    /// handshaking fails.
    ///
    /// # Cancel safety
    ///
    /// Cancelling the returned future drops the socket synchronously without leaving background
    /// tasks behind.
    pub async fn connect(config: &ClientConfig) -> Result<Self, ClientError> {
        let client_kind = config.client_kind();

        let connect_timeout = config.connect_timeout();
        let deadline = time::Instant::now().checked_add(connect_timeout);
        let stream = run_before_deadline(deadline, UnixStream::connect(config.socket_path()))
            .await
            .map_err(|_| ClientError::Timeout {
                stage: TimeoutStage::Connect,
                timeout: connect_timeout,
            })?
            .map_err(|source| map_connect_error(config.socket_path(), source))?;

        let (read_half, write_half) = stream.into_split();
        let mut transport = ConnectedTransport {
            reader: BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES),
            writer: write_half,
        };

        let hello_params = SystemHelloParams {
            protocol_version: PROTOCOL_VERSION,
            client_kind,
        };
        let encoded_params =
            serde_json::to_value(&hello_params).map_err(|source| ClientError::InvalidPayload {
                method: METHOD_SYSTEM_HELLO.to_owned(),
                source,
            })?;

        let hello_value = match exchange_at_deadline(
            &mut transport,
            RequestId::Int(1),
            METHOD_SYSTEM_HELLO,
            Some(encoded_params),
            connect_timeout,
            deadline,
        )
        .await
        {
            Ok(value) => value,
            Err(ExchangeError::Reusable(err) | ExchangeError::Fatal(err)) => {
                return Err(map_hello_error(err));
            }
        };

        let hello: SystemHelloResult =
            serde_json::from_value(hello_value).map_err(|source| ClientError::InvalidPayload {
                method: METHOD_SYSTEM_HELLO.to_owned(),
                source,
            })?;

        Ok(Self {
            socket_path: config.socket_path().to_path_buf(),
            client_kind,
            rpc_timeout: config.rpc_timeout(),
            hello,
            next_id: 2,
            transport: Some(transport),
        })
    }

    /// Returns the socket path this client connected to.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the client kind sent in `system.hello`.
    #[must_use]
    pub const fn client_kind(&self) -> ClientKind {
        self.client_kind
    }

    /// Returns the server handshake metadata received from `system.hello`.
    #[must_use]
    pub const fn hello(&self) -> &SystemHelloResult {
        &self.hello
    }

    /// Returns the default per-request timeout used for post-handshake RPC calls.
    #[must_use]
    pub const fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Returns `true` while the underlying Unix socket remains open and frame-aligned.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.transport.is_some()
    }

    /// Queries `system.status` from the connected `harnd` instance.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the connection is already closed, the request times out, the
    /// peer closes unexpectedly, the frame is invalid or oversized, response ID correlation fails,
    /// the payload cannot be decoded, or `harnd` returns a JSON-RPC error. Server business errors
    /// with a matching request ID and payload decode errors keep the connection open; all other
    /// failures close the socket immediately so subsequent calls fail with [`ClientError::Closed`].
    ///
    /// # Cancel safety
    ///
    /// Dropping the returned future before completion closes the underlying socket immediately
    /// (because a half-completed sequential exchange cannot be safely resynchronized), leaving
    /// [`Self::is_open`] equal to `false` and delivering EOF to `harnd`.
    pub async fn status(&mut self) -> Result<SystemStatusResult, ClientError> {
        self.call_no_params(METHOD_SYSTEM_STATUS, self.rpc_timeout)
            .await
    }

    /// Gracefully shuts down the outbound half of the Unix socket and releases the connection.
    ///
    /// Peer-already-closed errors (`NotConnected`, `BrokenPipe`, `ConnectionReset`) are treated
    /// as a clean close so macOS `ENOTCONN` on shutdown does not surface as a spurious failure.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Io`] with [`IoOperation::Close`] if shutting down the socket fails
    /// with an unexpected OS error.
    ///
    /// # Cancel safety
    ///
    /// Cancelling the returned future drops the socket synchronously without blocking.
    pub async fn close(mut self) -> Result<(), ClientError> {
        let Some(mut transport) = self.transport.take() else {
            return Ok(());
        };
        match transport.writer.shutdown().await {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotConnected
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                ) =>
            {
                Ok(())
            }
            Err(source) => Err(ClientError::Io {
                operation: IoOperation::Close,
                source,
            }),
        }
    }

    async fn call_no_params<R: DeserializeOwned>(
        &mut self,
        method: &str,
        timeout: Duration,
    ) -> Result<R, ClientError> {
        let value = self.call_value(method, None, timeout).await?;
        serde_json::from_value(value).map_err(|source| ClientError::InvalidPayload {
            method: method.to_owned(),
            source,
        })
    }

    #[expect(
        dead_code,
        reason = "shared parameterized helper ready for upcoming typed RPC methods"
    )]
    async fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> Result<R, ClientError> {
        let params_val =
            serde_json::to_value(params).map_err(|source| ClientError::InvalidPayload {
                method: method.to_owned(),
                source,
            })?;
        let value = self.call_value(method, Some(params_val), timeout).await?;
        serde_json::from_value(value).map_err(|source| ClientError::InvalidPayload {
            method: method.to_owned(),
            source,
        })
    }

    async fn call_value(
        &mut self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        // Take ownership before any await point so cancellation drops the socket instead of
        // leaving a partially completed exchange open for future calls.
        let mut transport = self.transport.take().ok_or(ClientError::Closed)?;
        let Some(next_id) = self.next_id.checked_add(1) else {
            return Err(ClientError::Closed);
        };
        let request_id = RequestId::Int(self.next_id);
        self.next_id = next_id;

        let deadline = time::Instant::now().checked_add(timeout);
        match exchange_at_deadline(
            &mut transport,
            request_id,
            method,
            params,
            timeout,
            deadline,
        )
        .await
        {
            Ok(result) => {
                self.transport = Some(transport);
                Ok(result)
            }
            Err(ExchangeError::Reusable(err)) => {
                self.transport = Some(transport);
                Err(err)
            }
            Err(ExchangeError::Fatal(err)) => Err(err),
        }
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        if self.transport.take().is_some() {
            tracing::trace!(
                socket = %self.socket_path.display(),
                client_kind = ?self.client_kind,
                "dropping daemon client without explicit close"
            );
        }
    }
}

async fn run_before_deadline<F: std::future::Future>(
    deadline: Option<time::Instant>,
    fut: F,
) -> Result<F::Output, time::error::Elapsed> {
    match deadline {
        Some(deadline) => time::timeout_at(deadline, fut).await,
        None => Ok(fut.await),
    }
}

async fn exchange_at_deadline(
    transport: &mut ConnectedTransport,
    request_id: RequestId,
    method: &str,
    params: Option<Value>,
    timeout: Duration,
    deadline: Option<time::Instant>,
) -> Result<Value, ExchangeError> {
    let frame = RpcFrame::Request(RpcRequest::new(request_id.clone(), method, params));
    let encoded = encode_ndjson_line(&frame)
        .map_err(|source| ExchangeError::Fatal(map_protocol_error(method, source)))?;

    let write_res = run_before_deadline(deadline, async {
        transport.writer.write_all(encoded.as_bytes()).await?;
        transport.writer.flush().await
    })
    .await
    .map_err(|_| {
        ExchangeError::Fatal(ClientError::Timeout {
            stage: TimeoutStage::Rpc {
                method: method.to_owned(),
            },
            timeout,
        })
    })?;

    if let Err(source) = write_res {
        return Err(ExchangeError::Fatal(ClientError::Io {
            operation: IoOperation::Write,
            source,
        }));
    }

    loop {
        let line = run_before_deadline(deadline, transport.reader.next_line())
            .await
            .map_err(|_| {
                ExchangeError::Fatal(ClientError::Timeout {
                    stage: TimeoutStage::Rpc {
                        method: method.to_owned(),
                    },
                    timeout,
                })
            })?
            .map_err(|err| ExchangeError::Fatal(map_line_read_error(err)))?
            .ok_or_else(|| {
                ExchangeError::Fatal(ClientError::UnexpectedEof {
                    method: method.to_owned(),
                })
            })?;

        match decode_frame(&line)
            .map_err(|source| ExchangeError::Fatal(map_protocol_error(method, source)))?
        {
            RpcFrame::Notification(notif) => {
                tracing::debug!(
                    notification_method = %notif.method,
                    awaiting_method = method,
                    "ignoring notification frame while awaiting rpc response"
                );
            }
            RpcFrame::Request(req) => {
                return Err(ExchangeError::Fatal(ClientError::UnexpectedServerRequest {
                    method: method.to_owned(),
                    server_method: req.method,
                }));
            }
            RpcFrame::Response(RpcResponse::Ok { id, result }) => {
                if id != request_id {
                    return Err(ExchangeError::Fatal(ClientError::ResponseIdMismatch {
                        method: method.to_owned(),
                        expected: request_id,
                        actual: id,
                    }));
                }
                return Ok(result);
            }
            RpcFrame::Response(RpcResponse::Err {
                id: Some(actual),
                error,
            }) => {
                if actual != request_id {
                    return Err(ExchangeError::Fatal(ClientError::ResponseIdMismatch {
                        method: method.to_owned(),
                        expected: request_id,
                        actual,
                    }));
                }
                return Err(ExchangeError::Reusable(ClientError::Rpc {
                    method: method.to_owned(),
                    error: Box::new(error),
                }));
            }
            RpcFrame::Response(RpcResponse::Err { id: None, error }) => {
                return Err(ExchangeError::Fatal(ClientError::Rpc {
                    method: method.to_owned(),
                    error: Box::new(error),
                }));
            }
        }
    }
}

fn map_connect_error(path: &Path, source: io::Error) -> ClientError {
    let path = path.to_path_buf();
    match source.kind() {
        io::ErrorKind::NotFound => ClientError::SocketNotFound { path, source },
        io::ErrorKind::ConnectionRefused => ClientError::ConnectionRefused { path, source },
        _ => ClientError::Connect { path, source },
    }
}

fn map_line_read_error(err: LineReadError) -> ClientError {
    match err {
        LineReadError::FrameTooLarge { max } => ClientError::FrameTooLarge { max },
        LineReadError::InvalidUtf8(utf8) => ClientError::InvalidUtf8(utf8),
        LineReadError::Io(source) => ClientError::Io {
            operation: IoOperation::Read,
            source,
        },
        other => ClientError::Io {
            operation: IoOperation::Read,
            source: io::Error::other(other.to_string()),
        },
    }
}

fn map_protocol_error(method: &str, source: ProtocolError) -> ClientError {
    match source {
        ProtocolError::FrameTooLarge { max, .. } => ClientError::FrameTooLarge { max },
        other => ClientError::Protocol {
            method: method.to_owned(),
            source: other,
        },
    }
}

fn map_hello_error(err: ClientError) -> ClientError {
    match err {
        ClientError::Rpc { method, error }
            if method == METHOD_SYSTEM_HELLO && error.code == RPC_CODE_INVALID_PARAMS =>
        {
            if let Some(RpcErrorData::Raw(Value::Object(map))) = &error.data
                && let Some(server_version) = map
                    .get("expected_protocol_version")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
            {
                let client_version = map
                    .get("actual_protocol_version")
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(PROTOCOL_VERSION);
                return ClientError::ProtocolVersionMismatch {
                    client_version,
                    server_version,
                    message: error.message,
                };
            }
            ClientError::Rpc { method, error }
        }
        other => other,
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ClientConfig>();
    assert_send_sync::<DaemonClient>();
};

#[cfg(test)]
mod tests {
    use harn_protocol::RpcErrorObject;

    use super::*;

    #[test]
    fn client_futures_implement_send() {
        fn assert_send<F: std::future::Future + Send>(_: F) {}

        fn check(config: &ClientConfig, client: &mut DaemonClient, owned: DaemonClient) {
            assert_send(DaemonClient::connect(config));
            assert_send(client.status());
            assert_send(owned.close());
        }

        let _ = check;
    }

    #[test]
    fn extracts_protocol_version_mismatch_only_when_expected_version_is_valid_u32() {
        let mut mismatch_obj = RpcErrorObject::invalid_params("unsupported protocol_version 1");
        mismatch_obj.data = Some(RpcErrorData::Raw(serde_json::json!({
            "expected_protocol_version": 2,
            "actual_protocol_version": 1
        })));
        let mapped = map_hello_error(ClientError::Rpc {
            method: METHOD_SYSTEM_HELLO.to_owned(),
            error: Box::new(mismatch_obj),
        });
        assert!(matches!(
            mapped,
            ClientError::ProtocolVersionMismatch {
                client_version: 1,
                server_version: 2,
                ..
            }
        ));

        let mut bad_actual = RpcErrorObject::invalid_params("unsupported protocol_version");
        bad_actual.data = Some(RpcErrorData::Raw(serde_json::json!({
            "expected_protocol_version": 3,
            "actual_protocol_version": "invalid"
        })));
        let mapped_fallback = map_hello_error(ClientError::Rpc {
            method: METHOD_SYSTEM_HELLO.to_owned(),
            error: Box::new(bad_actual),
        });
        assert!(matches!(
            mapped_fallback,
            ClientError::ProtocolVersionMismatch {
                client_version: PROTOCOL_VERSION,
                server_version: 3,
                ..
            }
        ));

        let plain = RpcErrorObject::invalid_params("missing system.hello params");
        let mapped_plain = map_hello_error(ClientError::Rpc {
            method: METHOD_SYSTEM_HELLO.to_owned(),
            error: Box::new(plain),
        });
        assert!(matches!(mapped_plain, ClientError::Rpc { .. }));
    }
}
