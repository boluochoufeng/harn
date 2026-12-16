//! Harn background daemon (`harnd`) Unix socket RPC server, driver orchestration, and lifecycle.

mod annotations;
mod config;
mod drivers;
mod error;
mod events;
mod framing;
mod fs_browse;
mod ids;
mod mcp_bridge;
mod rpc;
mod runtime;
mod server;
mod system_probe;
mod workspace;
mod ws;

pub use config::{DaemonConfig, ENV_HARN_HOME, ENV_HARN_SOCKET, ENV_HARN_WS_LISTEN};
pub use drivers::DriverRegistry;
pub use error::DaemonError;
pub use framing::{BoundedLineReader, FramingError, map_protocol_error, read_ndjson_line_bounded};
pub use mcp_bridge::run_worker_bridge;
pub use runtime::{map_driver_error, map_store_error};
pub use server::DaemonServer;
pub use workspace::map_vcs_error;
