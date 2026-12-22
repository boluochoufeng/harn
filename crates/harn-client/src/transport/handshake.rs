//! Negotiates the first frame under the same absolute deadline as Unix socket connection.

use std::io;
use std::path::Path;

use harn_protocol::{
    BoundedLineReader, MAX_FRAME_BYTES, METHOD_SYSTEM_HELLO, PROTOCOL_VERSION,
    RPC_CODE_INVALID_PARAMS, RequestId, RpcErrorData, RpcFrame, RpcRequest, SystemHelloParams,
    SystemHelloResult, encode_ndjson_line,
};
use serde_json::Value;
use tokio::io::BufReader;
use tokio::net::{UnixStream, unix::OwnedWriteHalf};
use tokio::time::Instant;

use super::{HELLO_ID, Shared, before_deadline, pending, reader, writer};
use crate::{ClientConfig, ClientError, ConnectionError, TimeoutStage};

/// Returns the original buffered socket halves only after a successful hello.
pub(super) async fn connect(
    config: &ClientConfig,
    shared: &Shared,
) -> Result<(SystemHelloResult, reader::Reader, OwnedWriteHalf), ClientError> {
    let timeout = config.connect_timeout();
    let deadline = Instant::now().checked_add(timeout);
    let path = config.socket_path();
    let stream = before_deadline(deadline, timeout, TimeoutStage::Connect, async {
        UnixStream::connect(path)
            .await
            .map_err(|source| map_connect_error(path, source))
    })
    .await?;
    let (read, mut write) = stream.into_split();
    let mut read = BoundedLineReader::new(BufReader::new(read), MAX_FRAME_BYTES);
    let method = METHOD_SYSTEM_HELLO;
    before_deadline(deadline, timeout, TimeoutStage::Rpc { method }, async {
        let params = serde_json::to_value(SystemHelloParams {
            protocol_version: PROTOCOL_VERSION,
            client_kind: config.client_kind(),
        })
        .map_err(|source| ClientError::InvalidPayload { method, source })?;
        let request = RpcRequest::new(RequestId::Int(HELLO_ID), method, Some(params));
        let line = encode_ndjson_line(&RpcFrame::Request(request))
            .map_err(|source| ClientError::Encode { method, source })?;
        writer::write(&mut write, &line).await?;
        loop {
            let (Some(response), _) = reader::next(&mut read, shared).await? else {
                continue;
            };
            let (actual, result) = pending::split_response(response)?;
            if actual != RequestId::Int(HELLO_ID) {
                return Err(ConnectionError::UnexpectedResponseId { actual }.into());
            }
            let value = result.map_err(|error| {
                map_hello_error(ClientError::Rpc {
                    method,
                    error: Box::new(error),
                })
            })?;
            let hello = serde_json::from_value(value)
                .map_err(|source| ClientError::InvalidPayload { method, source })?;
            return Ok((hello, read, write));
        }
    })
    .await
}

fn map_connect_error(path: &Path, source: io::Error) -> ClientError {
    let path = path.to_path_buf();
    match source.kind() {
        io::ErrorKind::NotFound => ClientError::SocketNotFound { path, source },
        io::ErrorKind::ConnectionRefused => ClientError::ConnectionRefused { path, source },
        _ => ClientError::Connect { path, source },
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

#[cfg(test)]
mod tests {
    use harn_protocol::RpcErrorObject;

    use super::*;

    #[test]
    fn extracts_protocol_version_mismatch_only_when_expected_version_is_valid_u32() {
        let mut mismatch_obj = RpcErrorObject::invalid_params("unsupported protocol_version 1");
        mismatch_obj.data = Some(RpcErrorData::Raw(serde_json::json!({
            "expected_protocol_version": 2,
            "actual_protocol_version": 1
        })));
        let mapped = map_hello_error(ClientError::Rpc {
            method: METHOD_SYSTEM_HELLO,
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
            method: METHOD_SYSTEM_HELLO,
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
            method: METHOD_SYSTEM_HELLO,
            error: Box::new(plain),
        });
        assert!(matches!(mapped_plain, ClientError::Rpc { .. }));
    }
}
