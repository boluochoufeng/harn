//! Harn background daemon (`harnd`) Unix socket RPC server, driver orchestration, and lifecycle.

mod config;
mod diff_annotations;
mod drivers;
mod error;
mod events;
mod framing;
mod fs_browse;
mod ids;
mod rpc;
mod runtime;
mod server;
mod system_probe;
mod workspace_lifecycle;
mod ws;

pub use config::{DaemonConfig, ENV_HARN_HOME, ENV_HARN_SOCKET, ENV_HARN_WS_LISTEN};
pub use drivers::DriverRegistry;
pub use error::DaemonError;
pub use framing::{BoundedLineReader, FramingError, map_protocol_error, read_ndjson_line_bounded};
pub use runtime::{map_driver_error, map_store_error};
pub use server::DaemonServer;
pub use workspace_lifecycle::map_vcs_error;
