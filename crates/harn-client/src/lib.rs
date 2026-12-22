//! Shared Unix socket client configuration, path resolution, and typed `harnd` RPC transport.

mod config;
mod error;
mod transport;

pub use config::{
    ClientConfig, DEFAULT_CONNECT_TIMEOUT, DEFAULT_EXTENDED_RPC_TIMEOUT, DEFAULT_RPC_TIMEOUT,
    ENV_HARN_HOME, ENV_HARN_SOCKET, resolve_socket_path, resolve_socket_path_with_env,
};
pub use error::{
    ClientError, ClientErrorCategory, ConnectionError, IoOperation, SocketPathError, TimeoutStage,
};
pub use transport::{ClientHandle, DaemonClient, NotificationReceiver, ServerNotification};
