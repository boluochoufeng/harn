//! Typed error hierarchy and coarse failure classification for [`crate::DaemonClient`].

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::string::FromUtf8Error;
use std::sync::Arc;
use std::time::Duration;

use harn_paths::PathResolutionError;
use harn_protocol::{ProtocolError, RequestId, RpcErrorObject};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TimeoutStage {
    /// Establishing the Unix domain socket connection.
    Connect,
    /// Completing a handshake or post-handshake RPC exchange.
    Rpc {
        /// RPC method name whose deadline elapsed.
        method: &'static str,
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
    SocketPath(#[from] PathResolutionError),

    /// Reports an invalid or missing local daemon installation.
    #[error("{0}")]
    DaemonExecutable(#[from] harn_paths::DaemonBinaryError),
    /// Records startup diagnostics for the selected binary.
    #[error("could not start {executable}: {detail} (log: {log_path})")]
    DaemonLaunch {
        /// Identifies the attempted executable.
        executable: PathBuf,
        /// Locates the daemon's startup diagnostics.
        log_path: PathBuf,
        /// Records a numeric exit code when available.
        exit_status: Option<i32>,
        /// Explains the spawn, exit or readiness failure.
        detail: String,
    },
    /// Reports an accepted shutdown whose endpoint stayed active.
    #[error("harnd accepted shutdown but {path} is still listening after {timeout:?}")]
    ShutdownTimeout {
        /// Identifies the original endpoint.
        path: PathBuf,
        /// Records the release budget.
        timeout: Duration,
    },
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

    /// Carries the first fatal failure shared by all callers on the connection.
    #[error("{0}")]
    Connection(#[source] Arc<ConnectionError>),

    /// Requires taking the notification stream before sending a subscription.
    #[error("take the notification receiver before subscribing")]
    NotificationsNotTaken,
    /// The sole notification receiver has already been dropped.
    #[error("notification receiver is no longer available")]
    NotificationsUnavailable,
    /// A subscription attempt is already in progress.
    #[error("subscription is already pending")]
    SubscriptionPending,
    /// The connection already has an active subscription.
    #[error("connection is already subscribed")]
    AlreadySubscribed,
    /// A previous attempt may have taken effect on the server.
    #[error("subscription outcome is unknown, reconnect before subscribing again")]
    SubscriptionUncertain,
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

    /// Request encoding failed before any bytes reached the wire.
    #[error("cannot encode {method}: {source}")]
    Encode {
        /// Identifies the rejected request.
        method: &'static str,
        /// Describes the framing or size violation.
        #[source]
        source: ProtocolError,
    },

    /// Encoding request parameters or decoding a successful response payload failed.
    #[error("invalid {method} payload: {source}")]
    InvalidPayload {
        /// RPC method whose payload failed to serialize or deserialize.
        method: &'static str,
        /// Underlying JSON codec error.
        #[source]
        source: serde_json::Error,
    },

    /// Server returned a JSON-RPC error response.
    #[error("rpc error for {method} ({}): {}", error.code, error.message)]
    Rpc {
        /// RPC method that produced the error.
        method: &'static str,
        /// Structured JSON-RPC error object returned by `harnd`.
        error: Box<RpcErrorObject>,
    },
}

/// Describes the first failure that made a session unusable.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConnectionError {
    /// The peer closed its write half.
    #[error("daemon closed connection unexpectedly")]
    UnexpectedEof,
    /// A socket operation failed during the session.
    #[error("socket {operation} failed: {source}")]
    Io {
        /// Identifies the failing socket half.
        operation: IoOperation,
        /// Preserves the OS error.
        #[source]
        source: io::Error,
    },
    /// An inbound line exceeded the protocol limit.
    #[error("ndjson frame exceeds maximum size of {max} bytes")]
    FrameTooLarge {
        /// Gives the maximum frame payload length in bytes.
        max: usize,
    },
    /// An inbound line contained invalid UTF-8.
    #[error("incoming frame is not valid utf-8: {0}")]
    InvalidUtf8(#[from] FromUtf8Error),
    /// An inbound frame violated JSON-RPC framing rules.
    #[error("invalid protocol frame: {source}")]
    Protocol {
        /// Describes the framing violation.
        #[source]
        source: ProtocolError,
    },
    /// A known notification could not be decoded.
    #[error("invalid notification {method}: {source}")]
    InvalidNotification {
        /// Identifies the malformed notification.
        method: String,
        /// Describes the payload violation.
        #[source]
        source: serde_json::Error,
    },
    /// The daemon attempted to call the client.
    #[error("unexpected server request {server_method:?}")]
    UnexpectedServerRequest {
        /// Identifies the unsupported request.
        server_method: String,
    },
    /// No outstanding request matches the response.
    #[error("unexpected response id {actual}")]
    UnexpectedResponseId {
        /// Identifies the duplicate or unknown response.
        actual: RequestId,
    },
    /// The request counter cannot advance without reusing an identifier.
    #[error("request identifiers exhausted")]
    RequestIdExhausted,
    /// The daemon reported an error with a null request ID.
    #[error("uncorrelated rpc error ({}): {}", error.code, error.message)]
    UncorrelatedRpcError {
        /// Preserves the daemon's error code and details.
        error: Box<RpcErrorObject>,
    },
    /// The ordered stream could no longer buffer an incoming notification.
    #[error("notification queue exceeded {max_frames} frames or {max_bytes} bytes")]
    NotificationOverflow {
        /// Bounds the number of queued notifications.
        max_frames: usize,
        /// Bounds their combined wire payload size.
        max_bytes: usize,
    },
    /// A possible or active subscription lost its consumer.
    #[error("notification receiver dropped while subscribed or subscribing")]
    NotificationReceiverDropped,
    /// A transport worker exited without completing its shutdown protocol.
    #[error("daemon I/O task terminated unexpectedly")]
    TaskTerminated,
}

impl From<ConnectionError> for ClientError {
    fn from(error: ConnectionError) -> Self {
        Self::Connection(Arc::new(error))
    }
}

impl ClientError {
    /// Returns the high-level failure category for this error.
    #[must_use]
    pub fn category(&self) -> ClientErrorCategory {
        use ClientErrorCategory as Category;
        match self {
            Self::SocketPath(_)
            | Self::DaemonExecutable(_)
            | Self::NotificationsNotTaken
            | Self::NotificationsUnavailable
            | Self::SubscriptionPending
            | Self::AlreadySubscribed
            | Self::SubscriptionUncertain => Category::Configuration,
            Self::SocketNotFound { .. }
            | Self::DaemonLaunch { .. }
            | Self::ConnectionRefused { .. }
            | Self::Connect { .. }
            | Self::Closed
            | Self::Io { .. } => Category::Connection,
            Self::Timeout { .. } | Self::ShutdownTimeout { .. } => Category::Timeout,
            Self::ProtocolVersionMismatch { .. }
            | Self::Encode { .. }
            | Self::InvalidPayload { .. } => Category::Protocol,
            Self::Rpc { .. } => Category::Server,
            Self::Connection(cause) => match cause.as_ref() {
                ConnectionError::UncorrelatedRpcError { .. } => Category::Server,
                ConnectionError::UnexpectedEof
                | ConnectionError::Io { .. }
                | ConnectionError::NotificationOverflow { .. }
                | ConnectionError::NotificationReceiverDropped
                | ConnectionError::TaskTerminated => Category::Connection,
                ConnectionError::FrameTooLarge { .. }
                | ConnectionError::InvalidUtf8(_)
                | ConnectionError::Protocol { .. }
                | ConnectionError::InvalidNotification { .. }
                | ConnectionError::UnexpectedServerRequest { .. }
                | ConnectionError::UnexpectedResponseId { .. }
                | ConnectionError::RequestIdExhausted => Category::Protocol,
            },
        }
    }

    /// Returns the fatal session error, if any.
    #[must_use]
    pub fn connection_error(&self) -> Option<&ConnectionError> {
        match self {
            Self::Connection(cause) => Some(cause),
            _ => None,
        }
    }

    /// Returns the daemon error object, including errors without a request ID.
    #[must_use]
    pub fn rpc_error(&self) -> Option<&RpcErrorObject> {
        if let Self::Rpc { error, .. } = self {
            Some(error)
        } else if let Some(ConnectionError::UncorrelatedRpcError { error }) =
            self.connection_error()
        {
            Some(error)
        } else {
            None
        }
    }
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<PathResolutionError>();
    assert_error_bounds::<ClientError>();
    assert_error_bounds::<ConnectionError>();
};

#[cfg(test)]
mod tests {
    use harn_protocol::RpcErrorObject;

    use super::*;

    #[test]
    fn categorizes_all_error_groups_and_exposes_rpc_error() {
        let cfg = ClientError::SocketPath(PathResolutionError::MissingHomeDir);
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

        let eof = ClientError::from(ConnectionError::UnexpectedEof);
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
            method: "system.status",
            error: Box::new(rpc_obj.clone()),
        };
        assert_eq!(rpc.category(), ClientErrorCategory::Server);
        assert_eq!(rpc.rpc_error(), Some(&rpc_obj));
    }
}
