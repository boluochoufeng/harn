//! Shared Unix socket client configuration, path resolution, and typed `harnd` RPC transport.

mod config;
mod error;
mod transport;

pub use config::{
    ClientConfig, DEFAULT_CONNECT_TIMEOUT, DEFAULT_EXTENDED_RPC_TIMEOUT, DEFAULT_RPC_TIMEOUT,
};
pub use error::{ClientError, ClientErrorCategory, ConnectionError, IoOperation, TimeoutStage};
pub use transport::{ClientHandle, DaemonClient, NotificationReceiver, ServerNotification};
