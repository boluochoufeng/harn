//! Typed errors returned by `harn-daemon`.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use harn_protocol::ProtocolError;
use harn_store::StoreError;

/// Errors returned while configuring, starting, running, or shutting down [`crate::DaemonServer`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DaemonError {
    /// Daemon home or socket resolution failed.
    #[error(transparent)]
    Paths(#[from] harn_paths::PathResolutionError),

    /// Another daemon owns the persistent state directory.
    #[error("daemon data directory is already in use: {}", path.display())]
    DataDirInUse {
        /// Names the directory protected by the conflicting lock.
        path: PathBuf,
    },

    /// Configured WebSocket listen address could not be parsed as a socket address.
    #[error("invalid websocket listen address `{value}`: {reason}")]
    InvalidWsListenAddr {
        /// Raw configured address string.
        value: String,
        /// Parse or encoding failure detail.
        reason: String,
    },

    /// Configured WebSocket listen address is not a loopback address.
    #[error("websocket listen address must be loopback, refusing `{addr}`")]
    NonLoopbackWsListenAddr {
        /// Rejected non-loopback socket address.
        addr: SocketAddr,
    },

    /// Target Unix socket is already actively served by a running daemon.
    #[error("daemon socket is already in use by a live process: {}", path.display())]
    SocketInUse {
        /// Conflicting Unix socket path.
        path: PathBuf,
    },

    /// Target socket path exists on disk but is not a Unix domain socket.
    #[error("socket path exists and is not a unix domain socket: {}", path.display())]
    SocketPathOccupied {
        /// Conflicting non-socket filesystem path.
        path: PathBuf,
    },

    /// Background daemon task panicked or was cancelled unexpectedly.
    #[error("daemon background task failed: {0}")]
    TaskJoin(String),

    /// Runtime-owned operations did not finish within the shutdown drain window and were aborted.
    #[error("shutdown timed out while draining {remaining} runtime-owned operation(s)")]
    OwnedOperationsDrainTimeout {
        /// Number of runtime-owned operations aborted after the drain budget elapsed.
        remaining: usize,
    },

    /// Store handle could not be uniquely reclaimed during shutdown.
    #[error("cannot close store during shutdown: {active_refs} active references remain")]
    StoreShutdownPending {
        /// Observed strong reference count preventing exclusive close.
        active_refs: usize,
    },

    /// Underlying persistent store error.
    #[error("store error: {0}")]
    Store(#[from] StoreError),

    /// Wire framing or protocol encoding error.
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),

    /// Filesystem or socket I/O error with operation context.
    #[error("{context}{}: {source}", format_optional_path(path.as_ref()))]
    Io {
        /// Short lowercase description of the failing I/O step.
        context: &'static str,
        /// Optional filesystem path involved in the operation.
        path: Option<PathBuf>,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
}

impl DaemonError {
    pub(crate) fn io(context: &'static str, path: Option<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            context,
            path,
            source,
        }
    }
}

fn format_optional_path(path: Option<&PathBuf>) -> String {
    match path {
        Some(path) => format!(" ({})", path.display()),
        None => String::new(),
    }
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<DaemonError>();
};
