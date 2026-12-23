//! Daemon connection state model, background Tokio bridge, lifecycle controller, and status page.

mod bridge;
mod coalesce;
mod controller;
mod state;
mod view;

pub(crate) use controller::{Brief, DaemonController};
#[cfg(test)]
pub(crate) use state::ProtocolVersionMismatchInfo;
pub(crate) use state::{ConnectedSyncState, DaemonBootstrap, DaemonConnectionState};
pub(crate) use state::{DaemonStatusModel, HistoryMode, ProjectionGen, SessionGen};
pub(crate) use view::{DaemonPageAction, DaemonPageChrome, render_status_page};

/// Describes cancellation and locking for an operation on the subscription socket.
pub(crate) enum Operation {
    /// Cancels the task when its result receiver is dropped.
    Query,
    /// Keeps a submitted change alive until completion or session teardown.
    Write,
    /// Acquires the reviewed scope before submitting a destructive request.
    Remove(crate::catalog::RemovalScope),
}
