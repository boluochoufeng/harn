//! Typed error hierarchy and coarse failure classification for [`crate::DaemonClient`].

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::string::FromUtf8Error;
use std::time::Duration;

use harn_protocol::{ProtocolError, RequestId, RpcErrorObject};

/// Failure encountered while resolving the `harnd` Unix socket path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SocketPathError {
    /// Caller passed an explicitly empty socket override path.
    #[error("daemon socket path override must not be empty")]
    EmptyOverride,
    /// Neither `HARN_SOCKET`, `HARN_HOME`, nor `HOME` supplied a non-empty socket location.
    #[error(
        "cannot determine default harnd socket path: neither HARN_SOCKET, HARN_HOME, nor HOME is set"
    )]
    Unresolved,
}

/// High-level failure category suitable for UI status presentation and retry policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClientErrorCategory {
    /// Invalid client configuration or unresolved socket path.
    Configuration,
    /// Socket connection, EOF, closed-handle, or underlying I/O failure.
    Connection,
    /// Connect, handshake, or RPC deadline elapsed.
    Timeout,
    /// Wire framing, UTF-8, version mismatch, ID correlation, or payload decode failure.
    Protocol,
    /// JSON-RPC error returned by `harnd`.
    Server,
}

/// Socket I/O phase associated with [`ClientError::Io`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum IoOperation {
    /// Reading bytes from the Unix socket.
    Read,
    /// Writing or flushing bytes to the Unix socket.
    Write,
    /// Shutting down the outbound half of the Unix socket.
    Close,
}

impl fmt::Display for IoOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read => f.write_str("read"),
            Self::Write => f.write_str("write"),
            Self::Close => f.write_str("close"),
        }
    }
}

/// Operation stage associated with [`ClientError::Timeout`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TimeoutStage {
    /// Establishing the Unix domain socket connection.
    Connect,
    /// Completing a handshake or post-handshake RPC exchange.
    Rpc {
        /// RPC method name whose deadline elapsed.
        method: String,
    },
}

impl fmt::Display for TimeoutStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect => f.write_str("connect"),
            Self::Rpc { method } => write!(f, "rpc {method}"),
        }
    }
}

/// Typed error returned by [`crate::ClientConfig`] and [`crate::DaemonClient`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    /// Socket path resolution failed.
    #[error("{0}")]
    SocketPath(#[from] SocketPathError),

    /// Target Unix socket path does not exist on disk.
    #[error("daemon socket not found at {}: {source}", path.display())]
    SocketNotFound {
        /// Missing socket path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// Target socket exists but no daemon is actively accepting connections on it.
    #[error("daemon connection refused at {}: {source}", path.display())]
    ConnectionRefused {
        /// Socket path that refused the connection.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// Connecting to the Unix socket failed for a reason other than missing file or refused connect.
    #[error("failed to connect to daemon socket at {}: {source}", path.display())]
    Connect {
        /// Socket path attempted.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// Deadline elapsed while connecting, handshaking, or waiting for an RPC response.
    #[error("{stage} timed out after {timeout:?}")]
    Timeout {
        /// Stage that timed out.
        stage: TimeoutStage,
        /// Configured timeout budget applied to the stage.
        timeout: Duration,
    },

    /// Peer closed the connection before sending a matching response.
    #[error("daemon closed connection before responding to {method}")]
    UnexpectedEof {
        /// RPC method awaiting a response.
        method: String,
    },

    /// Attempted to issue an RPC on a client whose connection is already closed or invalidated.
    #[error("daemon client connection is closed")]
    Closed,

    /// Underlying Unix socket I/O error outside initial `connect`.
    #[error("socket {operation} failed: {source}")]
    Io {
        /// Failing socket operation.
        operation: IoOperation,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// `harnd` rejected `system.hello` due to an incompatible wire protocol version.
    #[error(
        "protocol version mismatch (client {client_version}, server {server_version}): {message}"
    )]
    ProtocolVersionMismatch {
        /// Wire protocol version spoken by the client.
        client_version: u32,
        /// Wire protocol version required by `harnd`.
        server_version: u32,
        /// Human-readable server rejection message.
        message: String,
    },

    /// Incoming or outgoing NDJSON frame exceeded [`harn_protocol::MAX_FRAME_BYTES`].
    #[error("ndjson frame exceeds maximum size of {max} bytes")]
    FrameTooLarge {
        /// Configured maximum frame payload length in bytes.
        max: usize,
    },

    /// Incoming NDJSON frame bytes were not valid UTF-8.
    #[error("incoming frame is not valid utf-8: {0}")]
    InvalidUtf8(#[from] FromUtf8Error),

    /// Wire frame violated JSON-RPC 2.0 or NDJSON framing rules.
    #[error("invalid protocol frame for {method}: {source}")]
    Protocol {
        /// RPC method associated with the failing exchange.
        method: String,
        /// Underlying protocol error.
        #[source]
        source: ProtocolError,
    },

    /// Server sent an unexpected JSON-RPC request frame while the client awaited a response.
    #[error("unexpected server request {server_method:?} while awaiting {method}")]
    UnexpectedServerRequest {
        /// Client RPC method currently awaiting a response.
        method: String,
        /// Method name carried by the unexpected server request.
        server_method: String,
    },

    /// Server response carried a request identifier that did not match the in-flight request.
    #[error("mismatched response id for {method}: expected {expected}, got {actual}")]
    ResponseIdMismatch {
        /// Client RPC method currently awaiting a response.
        method: String,
        /// Request ID sent by the client.
        expected: RequestId,
        /// Request ID echoed by the server.
        actual: RequestId,
    },

    /// Encoding request parameters or decoding a successful response payload failed.
    #[error("invalid {method} payload: {source}")]
    InvalidPayload {
        /// RPC method whose payload failed to serialize or deserialize.
        method: String,
        /// Underlying JSON codec error.
        #[source]
        source: serde_json::Error,
    },

    /// Server returned a JSON-RPC error response.
    #[error("rpc error for {method} ({}): {}", error.code, error.message)]
    Rpc {
        /// RPC method that produced the error.
        method: String,
        /// Structured JSON-RPC error object returned by `harnd`.
        error: Box<RpcErrorObject>,
    },
}

impl ClientError {
    /// Returns the high-level failure category for this error.
    #[must_use]
    pub const fn category(&self) -> ClientErrorCategory {
        match self {
            Self::SocketPath(_) => ClientErrorCategory::Configuration,
            Self::SocketNotFound { .. }
            | Self::ConnectionRefused { .. }
            | Self::Connect { .. }
            | Self::UnexpectedEof { .. }
            | Self::Closed
            | Self::Io { .. } => ClientErrorCategory::Connection,
            Self::Timeout { .. } => ClientErrorCategory::Timeout,
            Self::ProtocolVersionMismatch { .. }
            | Self::FrameTooLarge { .. }
            | Self::InvalidUtf8(_)
            | Self::Protocol { .. }
            | Self::UnexpectedServerRequest { .. }
            | Self::ResponseIdMismatch { .. }
            | Self::InvalidPayload { .. } => ClientErrorCategory::Protocol,
            Self::Rpc { .. } => ClientErrorCategory::Server,
        }
    }

    /// Returns the underlying JSON-RPC error object when `self` is [`Self::Rpc`].
    #[must_use]
    pub fn rpc_error(&self) -> Option<&RpcErrorObject> {
        match self {
            Self::Rpc { error, .. } => Some(error.as_ref()),
            _ => None,
        }
    }
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<SocketPathError>();
    assert_error_bounds::<ClientError>();
};

#[cfg(test)]
mod tests {
    use harn_protocol::RpcErrorObject;

    use super::*;

    #[test]
    fn categorizes_all_error_groups_and_exposes_rpc_error() {
        let cfg = ClientError::SocketPath(SocketPathError::Unresolved);
        assert_eq!(cfg.category(), ClientErrorCategory::Configuration);
        assert!(cfg.rpc_error().is_none());

        let missing = ClientError::SocketNotFound {
            path: PathBuf::from("/missing.sock"),
            source: io::Error::from(io::ErrorKind::NotFound),
        };
        assert_eq!(missing.category(), ClientErrorCategory::Connection);

        let refused = ClientError::ConnectionRefused {
            path: PathBuf::from("/stale.sock"),
            source: io::Error::from(io::ErrorKind::ConnectionRefused),
        };
        assert_eq!(refused.category(), ClientErrorCategory::Connection);

        let eof = ClientError::UnexpectedEof {
            method: "system.status".to_owned(),
        };
        assert_eq!(eof.category(), ClientErrorCategory::Connection);
        assert_eq!(
            ClientError::Closed.category(),
            ClientErrorCategory::Connection
        );

        let timeout = ClientError::Timeout {
            stage: TimeoutStage::Connect,
            timeout: Duration::from_millis(50),
        };
        assert_eq!(timeout.category(), ClientErrorCategory::Timeout);

        let mismatch = ClientError::ProtocolVersionMismatch {
            client_version: 1,
            server_version: 2,
            message: "upgrade required".to_owned(),
        };
        assert_eq!(mismatch.category(), ClientErrorCategory::Protocol);

        let rpc_obj = RpcErrorObject::invalid_params("bad params");
        let rpc = ClientError::Rpc {
            method: "system.status".to_owned(),
            error: Box::new(rpc_obj.clone()),
        };
        assert_eq!(rpc.category(), ClientErrorCategory::Server);
        assert_eq!(rpc.rpc_error(), Some(&rpc_obj));
    }
}
