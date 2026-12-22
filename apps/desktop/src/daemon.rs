//! Daemon connection state model and dedicated background Unix socket I/O bridge.

mod bridge;
mod state;

pub(crate) use bridge::DaemonBridge;
#[cfg(test)]
pub(crate) use state::ProtocolVersionMismatchInfo;
pub(crate) use state::{
    ConnectedSyncState, DaemonBootstrap, DaemonConnectionState, DaemonErrorReport, DaemonEvent,
    DaemonStatusModel, format_memory_rss,
};
