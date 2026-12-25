//! Daemon connection state model, background Tokio bridge, and lifecycle controller.

mod bridge;
mod coalesce;
mod controller;
mod state;

pub(crate) use controller::{Brief, DaemonController, DriverDiscoveryState, QuotaRefreshState};
#[cfg(test)]
pub(crate) use state::ProtocolVersionMismatchInfo;
pub(crate) use state::{ConnectedSyncState, DaemonBootstrap, DaemonConnectionState};
pub(crate) use state::{DaemonErrorReport, format_memory_rss};
pub(crate) use state::{DaemonStatusModel, HistoryMode, ProjectionGen, SessionGen};

/// Describes cancellation and locking for an operation on the subscription socket.
pub(crate) enum Operation {
    /// Cancels the task when its result receiver is dropped.
    Query,
    /// Keeps a submitted change alive until completion or session teardown.
    Write,
    /// Acquires the reviewed scope before submitting a destructive request.
    Remove(crate::catalog::RemovalScope),
}

/// Supplies consistent host metadata for desktop handshake fixtures.
#[cfg(test)]
pub(crate) fn test_identity(version: &str) -> harn_protocol::DaemonIdentity {
    harn_protocol::DaemonIdentity {
        instance_id: harn_protocol::DaemonInstanceId::try_new("dmon_test").unwrap(),
        version: version.into(),
        host_arch: "aarch64".into(),
        host_os: "macos".into(),
        pid: 123,
        data_dir: "/tmp/harn".into(),
        socket_path: "/tmp/harnd.sock".into(),
        executable_path: "/bin/harnd".into(),
        ws_listen: None,
        launch_origin: harn_protocol::LaunchOrigin::Manual,
        logging: harn_protocol::DaemonLogging::Stderr,
    }
}
