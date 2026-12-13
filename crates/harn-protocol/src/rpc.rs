//! NDJSON JSON-RPC 2.0 wire framing, envelopes, and encode/decode helpers.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use ts_rs::TS;

use crate::error::{
    ProtocolError, RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS, RPC_CODE_INVALID_REQUEST,
    RPC_CODE_METHOD_NOT_FOUND, RPC_CODE_PARSE_ERROR, RpcErrorKind,
};

/// Current Harn wire protocol version negotiated during `system.hello`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum UTF-8 byte length of a single NDJSON frame payload (16 MiB), per protocol spec §4.1.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Required JSON-RPC protocol version string on every wire frame.
pub const JSONRPC_VERSION: &str = "2.0";

/// JSON-RPC 2.0 request correlation identifier.
///
/// Harn requires a non-null `RequestId` on requests and success responses; `id: null` is only
/// permitted on error responses when the request identifier could not be parsed. Clients crossing
/// JavaScript (`JSON.parse`) should use strings or safe integer counters (`|n| <= 2^53 - 1`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(untagged)]
pub enum RequestId {
    /// Signed 64-bit integer request identifier.
    Int(i64),
    /// String request identifier.
    String(String),
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(id) => write!(f, "{id}"),
            Self::String(id) => f.write_str(id),
        }
    }
}

impl From<i64> for RequestId {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u32> for RequestId {
    fn from(value: u32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<String> for RequestId {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for RequestId {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// Error detail payload carried in [`RpcErrorObject::data`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(untagged)]
pub enum RpcErrorData {
    /// Structured Harn §4.4 application error payload.
    Structured(RpcErrorKind),
    /// Unstructured or forward-compatible JSON diagnostic payload.
    Raw(Value),
}

/// JSON-RPC 2.0 error object returned in failed responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RpcErrorObject {
    /// Numeric JSON-RPC 2.0 or Harn §4.4 application error code.
    pub code: i32,
    /// Human-readable error summary.
    pub message: String,
    /// Optional structured (§4.4) or raw diagnostic payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<RpcErrorData>,
}

impl RpcErrorObject {
    /// Creates a JSON-RPC error object without structured `data`.
    #[must_use]
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Creates a JSON-RPC error object from a typed §4.4 [`RpcErrorKind`], keeping `code` in sync.
    #[must_use]
    pub fn from_kind(kind: RpcErrorKind, message: impl Into<String>) -> Self {
        Self {
            code: kind.code(),
            message: message.into(),
            data: Some(RpcErrorData::Structured(kind)),
        }
    }

    /// Creates a standard `-32700` parse error.
    #[must_use]
    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(RPC_CODE_PARSE_ERROR, message)
    }

    /// Creates a standard `-32600` invalid request error.
    #[must_use]
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(RPC_CODE_INVALID_REQUEST, message)
    }

    /// Creates a standard `-32601` method-not-found error.
    #[must_use]
    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            RPC_CODE_METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )
    }

    /// Creates a standard `-32602` invalid params error.
    #[must_use]
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(RPC_CODE_INVALID_PARAMS, message)
    }

    /// Creates a standard `-32603` internal error.
    #[must_use]
    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(RPC_CODE_INTERNAL_ERROR, message)
    }

    /// Returns the typed §4.4 error kind when `data` holds a recognized kind matching `self.code`.
    #[must_use]
    pub fn kind(&self) -> Option<&RpcErrorKind> {
        match &self.data {
            Some(RpcErrorData::Structured(kind)) if kind.code() == self.code => Some(kind),
            _ => None,
        }
    }
}

/// Wire shape helper used for TypeScript declaration of [`RpcRequest`].
#[derive(TS)]
#[expect(dead_code, reason = "ts-rs wire schema helper for #[ts(as = ...)]")]
struct WireRpcRequest {
    #[ts(type = "\"2.0\"")]
    jsonrpc: &'static str,
    id: RequestId,
    method: String,
    #[ts(optional, type = "{ [key in string]: JsonValue } | Array<JsonValue>")]
    params: Option<Value>,
    #[ts(optional, type = "never")]
    result: Option<()>,
    #[ts(optional, type = "never")]
    error: Option<()>,
}

/// JSON-RPC 2.0 request frame expecting a matching [`RpcResponse`].
#[derive(Debug, Clone, PartialEq, Eq, TS)]
#[ts(as = "WireRpcRequest")]
pub struct RpcRequest {
    /// Request correlation identifier echoed in the response.
    pub id: RequestId,
    /// Target RPC method name (for example, `"system.hello"`).
    pub method: String,
    /// Optional structured method parameters (JSON object or array).
    pub params: Option<Value>,
}

impl RpcRequest {
    /// Creates a new JSON-RPC 2.0 request frame.
    #[must_use]
    pub fn new(id: RequestId, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            id,
            method: method.into(),
            params,
        }
    }
}

#[derive(Serialize)]
struct WireRpcRequestRef<'a> {
    jsonrpc: &'static str,
    id: &'a RequestId,
    method: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<&'a Value>,
}

impl Serialize for RpcRequest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        WireRpcRequestRef {
            jsonrpc: JSONRPC_VERSION,
            id: &self.id,
            method: &self.method,
            params: self.params.as_ref(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RpcRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match decode_value(value).map_err(serde::de::Error::custom)? {
            RpcFrame::Request(req) => Ok(req),
            _ => Err(serde::de::Error::custom("expected json-rpc request frame")),
        }
    }
}

/// Wire shape helper used for TypeScript declaration of [`RpcResponse`].
#[derive(TS)]
#[ts(untagged)]
#[expect(dead_code, reason = "ts-rs wire schema helper for #[ts(as = ...)]")]
enum WireRpcResponse {
    Ok {
        #[ts(type = "\"2.0\"")]
        jsonrpc: &'static str,
        id: RequestId,
        #[ts(optional, type = "never")]
        method: Option<()>,
        #[ts(optional, type = "never")]
        params: Option<()>,
        result: Value,
        #[ts(optional, type = "never")]
        error: Option<()>,
    },
    Err {
        #[ts(type = "\"2.0\"")]
        jsonrpc: &'static str,
        id: Option<RequestId>,
        #[ts(optional, type = "never")]
        method: Option<()>,
        #[ts(optional, type = "never")]
        params: Option<()>,
        #[ts(optional, type = "never")]
        result: Option<()>,
        error: RpcErrorObject,
    },
}

/// JSON-RPC 2.0 response frame carrying either a `result` or an `error`, never both.
///
/// Success responses always require a non-null [`RequestId`]; only error responses may carry
/// `id: None` (for example, parse errors where the request identifier could not be read).
#[derive(Debug, Clone, PartialEq, Eq, TS)]
#[ts(as = "WireRpcResponse")]
pub enum RpcResponse {
    /// Successful method response paired with a request identifier.
    Ok {
        /// Request correlation identifier echoed from the request.
        id: RequestId,
        /// Method return payload.
        result: Value,
    },
    /// Error response carrying a structured JSON-RPC error object.
    Err {
        /// Request correlation identifier, or `None` when the request ID could not be parsed.
        id: Option<RequestId>,
        /// Structured JSON-RPC error object.
        error: RpcErrorObject,
    },
}

impl RpcResponse {
    /// Creates a successful JSON-RPC 2.0 response frame.
    #[must_use]
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self::Ok { id, result }
    }

    /// Creates an error JSON-RPC 2.0 response frame.
    #[must_use]
    pub fn err(id: Option<RequestId>, error: RpcErrorObject) -> Self {
        Self::Err { id, error }
    }

    /// Returns the echoed request identifier, if present.
    #[must_use]
    pub fn id(&self) -> Option<&RequestId> {
        match self {
            Self::Ok { id, .. } => Some(id),
            Self::Err { id, .. } => id.as_ref(),
        }
    }
}

#[derive(Serialize)]
struct WireRpcResponseOkRef<'a> {
    jsonrpc: &'static str,
    id: &'a RequestId,
    result: &'a Value,
}

#[derive(Serialize)]
struct WireRpcResponseErrRef<'a> {
    jsonrpc: &'static str,
    id: Option<&'a RequestId>,
    error: &'a RpcErrorObject,
}

impl Serialize for RpcResponse {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Ok { id, result } => WireRpcResponseOkRef {
                jsonrpc: JSONRPC_VERSION,
                id,
                result,
            }
            .serialize(serializer),
            Self::Err { id, error } => WireRpcResponseErrRef {
                jsonrpc: JSONRPC_VERSION,
                id: id.as_ref(),
                error,
            }
            .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for RpcResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match decode_value(value).map_err(serde::de::Error::custom)? {
            RpcFrame::Response(resp) => Ok(resp),
            _ => Err(serde::de::Error::custom("expected json-rpc response frame")),
        }
    }
}

/// Wire shape helper used for TypeScript declaration of [`RpcNotification`].
#[derive(TS)]
#[expect(dead_code, reason = "ts-rs wire schema helper for #[ts(as = ...)]")]
struct WireRpcNotification {
    #[ts(type = "\"2.0\"")]
    jsonrpc: &'static str,
    #[ts(optional, type = "never")]
    id: Option<()>,
    method: String,
    #[ts(optional, type = "{ [key in string]: JsonValue } | Array<JsonValue>")]
    params: Option<Value>,
    #[ts(optional, type = "never")]
    result: Option<()>,
    #[ts(optional, type = "never")]
    error: Option<()>,
}

/// JSON-RPC 2.0 one-way push notification frame without an `id`.
#[derive(Debug, Clone, PartialEq, Eq, TS)]
#[ts(as = "WireRpcNotification")]
pub struct RpcNotification {
    /// Notification method name (for example, `"event.appended"`).
    pub method: String,
    /// Optional structured notification payload (JSON object or array).
    pub params: Option<Value>,
}

impl RpcNotification {
    /// Creates a new JSON-RPC 2.0 push notification frame.
    #[must_use]
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }
}

#[derive(Serialize)]
struct WireRpcNotificationRef<'a> {
    jsonrpc: &'static str,
    method: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<&'a Value>,
}

impl Serialize for RpcNotification {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        WireRpcNotificationRef {
            jsonrpc: JSONRPC_VERSION,
            method: &self.method,
            params: self.params.as_ref(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RpcNotification {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match decode_value(value).map_err(serde::de::Error::custom)? {
            RpcFrame::Notification(notif) => Ok(notif),
            _ => Err(serde::de::Error::custom(
                "expected json-rpc notification frame",
            )),
        }
    }
}

/// Unified JSON-RPC 2.0 wire frame transmitted over NDJSON.
#[derive(Debug, Clone, PartialEq, Eq, TS)]
#[ts(untagged)]
pub enum RpcFrame {
    /// Request expecting a matching response.
    Request(RpcRequest),
    /// Response matched to a prior request.
    Response(RpcResponse),
    /// One-way push notification without an `id`.
    Notification(RpcNotification),
}

impl From<RpcRequest> for RpcFrame {
    fn from(value: RpcRequest) -> Self {
        Self::Request(value)
    }
}

impl From<RpcResponse> for RpcFrame {
    fn from(value: RpcResponse) -> Self {
        Self::Response(value)
    }
}

impl From<RpcNotification> for RpcFrame {
    fn from(value: RpcNotification) -> Self {
        Self::Notification(value)
    }
}

impl Serialize for RpcFrame {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Request(req) => req.serialize(serializer),
            Self::Response(resp) => resp.serialize(serializer),
            Self::Notification(notif) => notif.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for RpcFrame {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        decode_value(value).map_err(serde::de::Error::custom)
    }
}

/// Encodes a JSON-RPC 2.0 frame into a single-line JSON string (without trailing `\n`).
///
/// # Errors
///
/// Returns [`ProtocolError::InvalidFrame`] if the frame violates JSON-RPC 2.0 invariants
/// (such as an empty method name or non-structured `params`),
/// [`ProtocolError::FrameTooLarge`] if the encoded payload exceeds [`MAX_FRAME_BYTES`],
/// or [`ProtocolError::Json`] if serialization fails.
pub fn encode_frame(frame: &RpcFrame) -> Result<String, ProtocolError> {
    validate_outgoing_frame(frame)?;
    let encoded = serde_json::to_string(frame)?;
    if encoded.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            actual: encoded.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    Ok(encoded)
}

/// Encodes a JSON-RPC 2.0 frame into an NDJSON line terminated by `\n`.
///
/// # Errors
///
/// Returns the same errors as [`encode_frame`].
pub fn encode_ndjson_line(frame: &RpcFrame) -> Result<String, ProtocolError> {
    let mut line = encode_frame(frame)?;
    line.push('\n');
    Ok(line)
}

/// Decodes a single NDJSON line into a validated JSON-RPC 2.0 [`RpcFrame`].
///
/// Accepts either a bare single-line JSON frame or a line ending with a single `\n` (or `\r\n`).
/// Returns [`ProtocolError::Json`] only for JSON syntax errors (`-32700`); all envelope and field
/// shape violations return [`ProtocolError::InvalidJsonRpcVersion`] or
/// [`ProtocolError::InvalidFrame`] (`-32600`).
///
/// # Errors
///
/// Returns [`ProtocolError::FrameTooLarge`], [`ProtocolError::EmbeddedNewline`],
/// [`ProtocolError::Json`], [`ProtocolError::InvalidJsonRpcVersion`], or
/// [`ProtocolError::InvalidFrame`].
pub fn decode_frame(line: &str) -> Result<RpcFrame, ProtocolError> {
    let payload = strip_single_trailing_newline(line);
    if payload.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            actual: payload.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    if payload.contains(['\n', '\r']) {
        return Err(ProtocolError::EmbeddedNewline);
    }
    let value: Value = serde_json::from_str(payload)?;
    decode_value(value)
}

fn strip_single_trailing_newline(line: &str) -> &str {
    match line.strip_suffix('\n') {
        Some(rest) => rest.strip_suffix('\r').unwrap_or(rest),
        None => line,
    }
}

fn validate_params(params: Option<&Value>) -> Result<(), ProtocolError> {
    if let Some(value) = params
        && !value.is_object()
        && !value.is_array()
    {
        return Err(ProtocolError::InvalidFrame {
            reason: "params must be a json object or array",
        });
    }
    Ok(())
}

fn validate_outgoing_frame(frame: &RpcFrame) -> Result<(), ProtocolError> {
    match frame {
        RpcFrame::Request(req) => {
            if req.method.is_empty() {
                return Err(ProtocolError::InvalidFrame {
                    reason: "method must be a non-empty string",
                });
            }
            validate_params(req.params.as_ref())
        }
        RpcFrame::Notification(notif) => {
            if notif.method.is_empty() {
                return Err(ProtocolError::InvalidFrame {
                    reason: "method must be a non-empty string",
                });
            }
            validate_params(notif.params.as_ref())
        }
        RpcFrame::Response(_) => Ok(()),
    }
}

fn parse_request_id(value: Value) -> Result<RequestId, ProtocolError> {
    serde_json::from_value(value).map_err(|_| ProtocolError::InvalidFrame {
        reason: "request id must be a string or 64-bit integer",
    })
}

fn check_jsonrpc_version(map: &mut serde_json::Map<String, Value>) -> Result<(), ProtocolError> {
    match map.remove("jsonrpc") {
        Some(Value::String(version)) if version == JSONRPC_VERSION => Ok(()),
        Some(Value::String(other)) => Err(ProtocolError::InvalidJsonRpcVersion {
            actual: Some(other),
        }),
        Some(other) => Err(ProtocolError::InvalidJsonRpcVersion {
            actual: Some(other.to_string()),
        }),
        None => Err(ProtocolError::InvalidJsonRpcVersion { actual: None }),
    }
}

fn decode_value(value: Value) -> Result<RpcFrame, ProtocolError> {
    let Value::Object(mut map) = value else {
        return Err(ProtocolError::InvalidFrame {
            reason: "frame must be a json object",
        });
    };

    check_jsonrpc_version(&mut map)?;

    let method = map.remove("method");
    let id = map.remove("id");
    let params = map.remove("params");
    let result = map.remove("result");
    let error = map.remove("error");

    match (method, id, result, error) {
        (Some(method_val), id_opt, None, None) => {
            let Value::String(method) = method_val else {
                return Err(ProtocolError::InvalidFrame {
                    reason: "method must be a string",
                });
            };
            if method.is_empty() {
                return Err(ProtocolError::InvalidFrame {
                    reason: "method must be a non-empty string",
                });
            }
            validate_params(params.as_ref())?;
            match id_opt {
                None => Ok(RpcFrame::Notification(RpcNotification { method, params })),
                Some(Value::Null) => Err(ProtocolError::InvalidFrame {
                    reason: "request id must not be null",
                }),
                Some(id_val) => Ok(RpcFrame::Request(RpcRequest {
                    id: parse_request_id(id_val)?,
                    method,
                    params,
                })),
            }
        }
        (Some(_), _, _, _) => Err(ProtocolError::InvalidFrame {
            reason: "request or notification must not contain result or error",
        }),
        (None, Some(id_val), Some(result_val), None) => {
            if params.is_some() {
                return Err(ProtocolError::InvalidFrame {
                    reason: "response must not contain params",
                });
            }
            if id_val.is_null() {
                return Err(ProtocolError::InvalidFrame {
                    reason: "success response id must not be null",
                });
            }
            Ok(RpcFrame::Response(RpcResponse::ok(
                parse_request_id(id_val)?,
                result_val,
            )))
        }
        (None, Some(id_val), None, Some(error_val)) => {
            if params.is_some() {
                return Err(ProtocolError::InvalidFrame {
                    reason: "response must not contain params",
                });
            }
            if !error_val.is_object() {
                return Err(ProtocolError::InvalidFrame {
                    reason: "error must be a json object",
                });
            }
            let id = if id_val.is_null() {
                None
            } else {
                Some(parse_request_id(id_val)?)
            };
            let error: RpcErrorObject =
                serde_json::from_value(error_val).map_err(|_| ProtocolError::InvalidFrame {
                    reason: "invalid json-rpc error object",
                })?;
            Ok(RpcFrame::Response(RpcResponse::err(id, error)))
        }
        (None, Some(_), Some(_), Some(_)) => Err(ProtocolError::InvalidFrame {
            reason: "response must not contain both result and error",
        }),
        (None, None, Some(_), _) | (None, None, _, Some(_)) => Err(ProtocolError::InvalidFrame {
            reason: "response must contain id",
        }),
        (None, _, None, None) => Err(ProtocolError::InvalidFrame {
            reason: "frame must contain method, result, or error",
        }),
    }
}
