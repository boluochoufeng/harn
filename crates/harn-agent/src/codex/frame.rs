//! Lenient NDJSON wire framing for `codex app-server --stdio`.
//!
//! Per Spike 1 findings:
//! - Wire frames omit `"jsonrpc": "2.0"` on outbound messages and never require it on inbound ones.
//! - Notifications carry a top-level `"emittedAtMs"` field alongside `"method"` and `"params"`.
//! - Server-initiated requests allocate integer IDs independently (`0, 1, ...`), overlapping with
//!   client request IDs (`1, 2, ...`). Inbound frames are classified strictly by structure.

use std::fmt;
use std::time::Duration;

use harn_protocol::MAX_FRAME_BYTES;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};

use crate::error::DriverError;

/// Request correlation identifier used on Codex wire frames.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CodexWireId {
    /// Signed 64-bit integer request identifier.
    Int(i64),
    /// String request identifier.
    String(String),
}

impl fmt::Display for CodexWireId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(id) => write!(f, "{id}"),
            Self::String(id) => f.write_str(id),
        }
    }
}

impl From<i64> for CodexWireId {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u32> for CodexWireId {
    fn from(value: u32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<String> for CodexWireId {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for CodexWireId {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// JSON-RPC error object returned inside a failed Codex response frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexRpcError {
    /// Numeric JSON-RPC or provider error code.
    pub code: i32,
    /// Human-readable error message.
    pub message: String,
    /// Optional provider diagnostic payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Server-initiated request frame (`method` + `id`), such as an approval or user-input prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexServerRequest {
    /// Server-allocated request identifier (independent from client request IDs).
    pub id: CodexWireId,
    /// RPC method name (for example, `"item/commandExecution/requestApproval"`).
    pub method: String,
    /// Optional structured request parameters.
    pub params: Option<Value>,
}

/// One-way server notification frame (`method` without `id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexServerNotification {
    /// Notification method name (for example, `"turn/started"` or `"item/agentMessage/delta"`).
    pub method: String,
    /// Optional structured notification parameters.
    pub params: Option<Value>,
    /// Optional top-level `"emittedAtMs"` timestamp emitted by `codex app-server`.
    pub emitted_at_ms: Option<i64>,
}

/// Server response frame (`id` + `result` or `error`, without `method`) replying to a client request.
///
/// Modeled as a data-carrying enum so a success response without a non-null `id` is unrepresentable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexRpcResponse {
    /// Successful response carrying a required correlated client request ID and `result`.
    Ok {
        /// Correlated client request identifier.
        id: CodexWireId,
        /// Returned JSON result payload.
        result: Value,
    },
    /// Error response carrying an optional request ID (`None` only for `"id": null`).
    Err {
        /// Correlated client request identifier, if present.
        id: Option<CodexWireId>,
        /// Structured JSON-RPC error object.
        error: CodexRpcError,
    },
}

impl CodexRpcResponse {
    /// Returns the correlated client request identifier, if present.
    #[must_use]
    pub const fn id(&self) -> Option<&CodexWireId> {
        match self {
            Self::Ok { id, .. } => Some(id),
            Self::Err { id, .. } => id.as_ref(),
        }
    }
}

/// Structurally classified inbound (`server_to_client`) frame from `codex app-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CodexInboundFrame {
    /// Server-initiated RPC request requiring a matching client response frame.
    ServerRequest(CodexServerRequest),
    /// One-way server notification.
    ServerNotification(CodexServerNotification),
    /// Response to a previously sent client RPC request.
    ClientResponse(CodexRpcResponse),
}

/// Outbound (`client_to_server`) frame sent to `codex app-server` (without `"jsonrpc"`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CodexOutboundFrame {
    /// Client RPC request expecting a [`CodexInboundFrame::ClientResponse`].
    ClientRequest {
        /// Client-allocated request identifier.
        id: CodexWireId,
        /// RPC method name.
        method: String,
        /// Optional structured parameters.
        params: Option<Value>,
    },
    /// One-way client notification (for example, `"initialized"`).
    ClientNotification {
        /// Notification method name.
        method: String,
        /// Optional structured parameters.
        params: Option<Value>,
    },
    /// Success response replying to a [`CodexServerRequest`].
    ServerRequestResponse {
        /// Server-allocated request identifier being answered.
        id: CodexWireId,
        /// Response result payload.
        result: Value,
    },
    /// Error response replying to a [`CodexServerRequest`].
    ServerRequestError {
        /// Server-allocated request identifier being rejected.
        id: CodexWireId,
        /// Error payload.
        error: CodexRpcError,
    },
}

fn strip_single_line_terminator(raw: &str) -> Result<&str, DriverError> {
    let trimmed = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    if trimmed.len() > MAX_FRAME_BYTES {
        return Err(DriverError::protocol(format!(
            "codex frame size {} bytes exceeds maximum {MAX_FRAME_BYTES} bytes",
            trimmed.len()
        )));
    }
    if trimmed.is_empty() {
        return Err(DriverError::protocol("empty codex NDJSON frame"));
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(DriverError::protocol(
            "codex NDJSON frame must not contain embedded line terminators",
        ));
    }
    Ok(trimmed)
}

fn parse_wire_id(value: &Value) -> Result<CodexWireId, DriverError> {
    match value {
        Value::Number(num) => num
            .as_i64()
            .map(CodexWireId::Int)
            .ok_or_else(|| DriverError::protocol("codex frame `id` must be a 64-bit integer")),
        Value::String(s) if !s.is_empty() => Ok(CodexWireId::String(s.clone())),
        Value::String(_) => Err(DriverError::protocol(
            "codex frame string `id` must not be empty",
        )),
        _ => Err(DriverError::protocol(
            "codex frame `id` must be an integer or non-empty string",
        )),
    }
}

fn extract_method(obj: &mut Map<String, Value>) -> Result<Option<String>, DriverError> {
    let Some(val) = obj.remove("method") else {
        return Ok(None);
    };
    match val {
        Value::String(method) if !method.is_empty() => Ok(Some(method)),
        Value::String(_) => Err(DriverError::protocol(
            "codex frame `method` must not be empty",
        )),
        _ => Err(DriverError::protocol(
            "codex frame `method` must be a string",
        )),
    }
}

/// Decodes a single inbound (`server_to_client`) Codex NDJSON line.
///
/// Tolerates omitted `"jsonrpc"`, top-level `"emittedAtMs"`, and unknown fields.
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if the line exceeds [`MAX_FRAME_BYTES`], contains embedded
/// newlines, is invalid JSON, or violates JSON-RPC structural classification rules.
pub fn decode_inbound_line(line: &str) -> Result<CodexInboundFrame, DriverError> {
    let trimmed = strip_single_line_terminator(line)?;
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| DriverError::protocol_json("failed to parse codex inbound JSON", err))?;
    decode_inbound_value(value)
}

/// Decodes an inbound (`server_to_client`) Codex JSON value into a classified [`CodexInboundFrame`].
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if `value` is not a structurally valid request, notification,
/// or response object.
pub fn decode_inbound_value(value: Value) -> Result<CodexInboundFrame, DriverError> {
    let Value::Object(mut obj) = value else {
        return Err(DriverError::protocol(
            "codex inbound frame must be a JSON object",
        ));
    };

    let method = extract_method(&mut obj)?;
    let result = obj.remove("result");
    let error = obj.remove("error");
    let id_val = obj.remove("id");

    if let Some(method) = method {
        if result.is_some() || error.is_some() {
            return Err(DriverError::protocol(
                "codex frame cannot combine `method` with `result` or `error`",
            ));
        }
        let params = obj.remove("params");
        if let Some(raw_id) = id_val {
            let id = parse_wire_id(&raw_id)?;
            return Ok(CodexInboundFrame::ServerRequest(CodexServerRequest {
                id,
                method,
                params,
            }));
        }
        let emitted_at_ms = obj.get("emittedAtMs").and_then(Value::as_i64);
        return Ok(CodexInboundFrame::ServerNotification(
            CodexServerNotification {
                method,
                params,
                emitted_at_ms,
            },
        ));
    }

    match (result, error) {
        (Some(_), Some(_)) => Err(DriverError::protocol(
            "codex response frame cannot contain both `result` and `error`",
        )),
        (Some(result), None) => {
            let raw_id = id_val.ok_or_else(|| {
                DriverError::protocol("codex success response frame requires a non-null `id`")
            })?;
            let id = parse_wire_id(&raw_id)?;
            Ok(CodexInboundFrame::ClientResponse(CodexRpcResponse::Ok {
                id,
                result,
            }))
        }
        (None, Some(raw_error)) => {
            let id = match id_val {
                None | Some(Value::Null) => None,
                Some(raw_id) => Some(parse_wire_id(&raw_id)?),
            };
            let error: CodexRpcError = serde_json::from_value(raw_error).map_err(|err| {
                DriverError::protocol_json("failed to decode codex response `error` object", err)
            })?;
            Ok(CodexInboundFrame::ClientResponse(CodexRpcResponse::Err {
                id,
                error,
            }))
        }
        (None, None) => Err(DriverError::protocol(
            "codex inbound frame must contain `method`, `result`, or `error`",
        )),
    }
}

/// Decodes a single outbound (`client_to_server`) Codex NDJSON line (useful for fixture replay).
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if the line is invalid JSON or structurally malformed.
pub fn decode_outbound_line(line: &str) -> Result<CodexOutboundFrame, DriverError> {
    let trimmed = strip_single_line_terminator(line)?;
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| DriverError::protocol_json("failed to parse codex outbound JSON", err))?;
    decode_outbound_value(value)
}

/// Decodes an outbound (`client_to_server`) Codex JSON value into a [`CodexOutboundFrame`].
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if `value` is not a structurally valid client request,
/// client notification, or server-request response.
pub fn decode_outbound_value(value: Value) -> Result<CodexOutboundFrame, DriverError> {
    let Value::Object(mut obj) = value else {
        return Err(DriverError::protocol(
            "codex outbound frame must be a JSON object",
        ));
    };

    let method = extract_method(&mut obj)?;
    let result = obj.remove("result");
    let error = obj.remove("error");
    let id_val = obj.remove("id");

    if let Some(method) = method {
        if result.is_some() || error.is_some() {
            return Err(DriverError::protocol(
                "codex outbound frame cannot combine `method` with `result` or `error`",
            ));
        }
        let params = obj.remove("params");
        if let Some(raw_id) = id_val {
            let id = parse_wire_id(&raw_id)?;
            return Ok(CodexOutboundFrame::ClientRequest { id, method, params });
        }
        return Ok(CodexOutboundFrame::ClientNotification { method, params });
    }

    match (result, error) {
        (Some(_), Some(_)) => Err(DriverError::protocol(
            "codex outbound response cannot contain both `result` and `error`",
        )),
        (Some(result), None) => {
            let raw_id = id_val.ok_or_else(|| {
                DriverError::protocol("codex outbound response frame requires a non-null `id`")
            })?;
            let id = parse_wire_id(&raw_id)?;
            Ok(CodexOutboundFrame::ServerRequestResponse { id, result })
        }
        (None, Some(raw_error)) => {
            let raw_id = id_val.ok_or_else(|| {
                DriverError::protocol("codex outbound response frame requires a non-null `id`")
            })?;
            let id = parse_wire_id(&raw_id)?;
            let error: CodexRpcError = serde_json::from_value(raw_error).map_err(|err| {
                DriverError::protocol_json("failed to decode codex outbound `error` object", err)
            })?;
            Ok(CodexOutboundFrame::ServerRequestError { id, error })
        }
        (None, None) => Err(DriverError::protocol(
            "codex outbound frame must contain `method`, `result`, or `error`",
        )),
    }
}

/// Converts a [`CodexOutboundFrame`] into a JSON [`Value`] omitting `"jsonrpc"`.
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if a request or notification has an empty method or an empty
/// string ID.
pub fn outbound_frame_to_value(frame: &CodexOutboundFrame) -> Result<Value, DriverError> {
    let mut map = Map::new();
    match frame {
        CodexOutboundFrame::ClientRequest { id, method, params } => {
            if method.is_empty() {
                return Err(DriverError::protocol(
                    "codex client request `method` must not be empty",
                ));
            }
            if matches!(id, CodexWireId::String(s) if s.is_empty()) {
                return Err(DriverError::protocol(
                    "codex client request string `id` must not be empty",
                ));
            }
            map.insert(
                "id".to_owned(),
                serde_json::to_value(id).map_err(|err| {
                    DriverError::protocol_json("failed to serialize codex wire id", err)
                })?,
            );
            map.insert("method".to_owned(), Value::String(method.clone()));
            if let Some(params) = params {
                map.insert("params".to_owned(), params.clone());
            }
        }
        CodexOutboundFrame::ClientNotification { method, params } => {
            if method.is_empty() {
                return Err(DriverError::protocol(
                    "codex client notification `method` must not be empty",
                ));
            }
            map.insert("method".to_owned(), Value::String(method.clone()));
            if let Some(params) = params {
                map.insert("params".to_owned(), params.clone());
            }
        }
        CodexOutboundFrame::ServerRequestResponse { id, result } => {
            if matches!(id, CodexWireId::String(s) if s.is_empty()) {
                return Err(DriverError::protocol(
                    "codex response string `id` must not be empty",
                ));
            }
            map.insert(
                "id".to_owned(),
                serde_json::to_value(id).map_err(|err| {
                    DriverError::protocol_json("failed to serialize codex wire id", err)
                })?,
            );
            map.insert("result".to_owned(), result.clone());
        }
        CodexOutboundFrame::ServerRequestError { id, error } => {
            if matches!(id, CodexWireId::String(s) if s.is_empty()) {
                return Err(DriverError::protocol(
                    "codex error response string `id` must not be empty",
                ));
            }
            map.insert(
                "id".to_owned(),
                serde_json::to_value(id).map_err(|err| {
                    DriverError::protocol_json("failed to serialize codex wire id", err)
                })?,
            );
            map.insert(
                "error".to_owned(),
                serde_json::to_value(error).map_err(|err| {
                    DriverError::protocol_json("failed to serialize codex error object", err)
                })?,
            );
        }
    }
    Ok(Value::Object(map))
}

/// Encodes a [`CodexOutboundFrame`] as a compact single-line JSON string (without `"jsonrpc"`).
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if the frame is structurally invalid or exceeds
/// [`MAX_FRAME_BYTES`].
pub fn encode_outbound_frame(frame: &CodexOutboundFrame) -> Result<String, DriverError> {
    let value = outbound_frame_to_value(frame)?;
    let encoded = serde_json::to_string(&value)
        .map_err(|err| DriverError::protocol_json("failed to serialize codex frame", err))?;
    if encoded.len() > MAX_FRAME_BYTES {
        return Err(DriverError::protocol(format!(
            "encoded codex frame size {} bytes exceeds maximum {MAX_FRAME_BYTES} bytes",
            encoded.len()
        )));
    }
    Ok(encoded)
}

/// Encodes a [`CodexOutboundFrame`] as a `\n`-terminated NDJSON line (without `"jsonrpc"`).
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if the frame is structurally invalid or exceeds
/// [`MAX_FRAME_BYTES`].
pub fn encode_outbound_line(frame: &CodexOutboundFrame) -> Result<String, DriverError> {
    let mut encoded = encode_outbound_frame(frame)?;
    encoded.push('\n');
    Ok(encoded)
}

/// Encodes and flushes a single [`CodexOutboundFrame`] line to an async writer within `timeout`.
pub(super) async fn write_outbound_frame_with_timeout<W>(
    writer: &mut W,
    frame: &CodexOutboundFrame,
    timeout: Duration,
) -> Result<(), DriverError>
where
    W: AsyncWrite + Unpin,
{
    let line = encode_outbound_line(frame)?;
    let write_fut = async {
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|err| DriverError::Runtime {
                message: format!("failed to write frame to codex stdin: {err}"),
            })?;
        writer.flush().await.map_err(|err| DriverError::Runtime {
            message: format!("failed to flush codex stdin: {err}"),
        })
    };
    tokio::time::timeout(timeout, write_fut)
        .await
        .map_err(|_| DriverError::Runtime {
            message: format!("timed out writing frame to codex stdin after {timeout:?}"),
        })?
}
