//! `system.*` lifecycle and status RPC method constants and DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::domain::FocusCounts;
use crate::ids::{DaemonInstanceId, EventSeq, WorkspaceId};

/// JSON-RPC method name for the mandatory first-frame protocol handshake.
pub const METHOD_SYSTEM_HELLO: &str = "system.hello";

/// JSON-RPC method name for querying `harnd` runtime and Focus Bar status.
pub const METHOD_SYSTEM_STATUS: &str = "system.status";

/// Requests idle shutdown over the daemon's Unix socket.
pub const METHOD_SYSTEM_SHUTDOWN: &str = "system.shutdown";

/// JSON-RPC method name for subscribing to replayed and live server push notifications.
pub const METHOD_SYSTEM_SUBSCRIBE_EVENTS: &str = "system.subscribe_events";

/// Kind of client connecting to `harnd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ClientKind {
    /// Native desktop application.
    Desktop,
    /// `harn` command-line interface.
    Cli,
    /// Browser-based web workbench.
    Web,
}

/// Parameters for `system.hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SystemHelloParams {
    /// Wire protocol version spoken by the client (must match [`crate::PROTOCOL_VERSION`]).
    pub protocol_version: u32,
    /// Client kind initiating the connection.
    pub client_kind: ClientKind,
}

/// Identifies the application that launched the daemon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LaunchOrigin {
    /// Started directly by the user or an external supervisor.
    #[default]
    Manual,
    /// Started by the desktop application.
    Desktop,
    /// Started by the command-line client.
    Cli,
}

impl std::fmt::Display for LaunchOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Manual => "manual",
            Self::Desktop => "desktop",
            Self::Cli => "cli",
        })
    }
}

/// Describes the running daemon's log destination and retention policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DaemonLogging {
    /// Writes diagnostics to standard error.
    Stderr,
    /// Rotates a bounded set of private files.
    RollingFile {
        /// Names the active log file.
        path: String,
        /// Limits the size of each file.
        max_bytes: u64,
        /// Counts all retained files including the active file.
        retained_files: u32,
    },
}

impl std::fmt::Display for DaemonLogging {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stderr => f.write_str("stderr"),
            Self::RollingFile {
                path,
                max_bytes,
                retained_files,
            } => write!(
                f,
                "rolling_file {path} ({max_bytes} bytes per file, {retained_files} files)"
            ),
        }
    }
}

/// Describes the daemon process and endpoints for one boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DaemonIdentity {
    /// Distinguishes restarts even when the OS reuses a process ID.
    pub instance_id: DaemonInstanceId,
    /// Identifies the process on the daemon host.
    pub pid: u32,
    /// Reports the running daemon's semantic version.
    pub version: String,
    /// Names the host operating system.
    pub host_os: String,
    /// Names the host CPU architecture.
    pub host_arch: String,
    /// Names the directory holding persistent daemon state.
    pub data_dir: String,
    /// Names the bound Unix socket.
    pub socket_path: String,
    /// Names the executable running this daemon.
    pub executable_path: String,
    /// Reports the actual bound loopback address when WebSocket RPC is enabled.
    pub ws_listen: Option<String>,
    /// Identifies the source of this boot.
    pub launch_origin: LaunchOrigin,
    /// Describes where diagnostics are written.
    pub logging: DaemonLogging,
}

/// Result returned by `harnd` for `system.hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemHelloResult {
    /// Identifies the daemon serving this connection.
    pub daemon: DaemonIdentity,
    /// Latest persisted canonical event sequence cursor.
    pub latest_event_seq: EventSeq,
}

/// Result returned by `harnd` for `system.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemStatusResult {
    /// Aggregated Focus Bar attention counts across threads.
    pub focus_counts: FocusCounts,
    /// Number of currently executing agent turns.
    pub active_turns: u32,
    /// Resident set size of the `harnd` process in bytes, when measurable.
    pub memory_rss_bytes: Option<u64>,
    /// Reports cgroups v2 availability on Linux and `None` on other hosts.
    pub cgroup_available: Option<bool>,
}

/// Identifies the idle daemon that accepted `system.shutdown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemShutdownResult {
    /// Identifies the daemon boot that accepted shutdown.
    pub instance_id: DaemonInstanceId,
    /// Reports the process identifier of the shutting-down daemon.
    pub pid: u32,
}

/// Parameters for `system.subscribe_events`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemSubscribeEventsParams {
    /// Replay all canonical events with `seq > after_seq` before streaming live notifications.
    #[serde(default)]
    pub after_seq: EventSeq,
    /// Limits events and thread projections to one workspace and omits global catalog updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<WorkspaceId>,
}

/// Result returned by `harnd` for `system.subscribe_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemSubscribeEventsResult {
    /// Latest persisted canonical event sequence observed when subscribing.
    pub latest_event_seq: EventSeq,
}
