//! Daemon connection state model, background Tokio bridge, lifecycle controller, and status page.

mod bridge;
mod controller;
mod state;
mod view;

pub(crate) use controller::DaemonController;
pub(crate) use state::{ConnectedSyncState, DaemonBootstrap, DaemonConnectionState};
#[cfg(test)]
pub(crate) use state::{DaemonStatusModel, ProtocolVersionMismatchInfo};
pub(crate) use view::{DaemonPageAction, DaemonPageChrome, render_status_page};
