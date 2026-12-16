//! `system.*` handshake and status RPC method constants and DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::domain::FocusCounts;
use crate::ids::{EventSeq, WorkspaceId};

/// JSON-RPC method name for the mandatory first-frame protocol handshake.
pub const METHOD_SYSTEM_HELLO: &str = "system.hello";

/// JSON-RPC method name for querying `harnd` runtime and Focus Bar status.
pub const METHOD_SYSTEM_STATUS: &str = "system.status";

/// JSON-RPC method name for subscribing to replayed and live server push notifications.
pub const METHOD_SYSTEM_SUBSCRIBE_EVENTS: &str = "system.subscribe_events";

/// Kind of client connecting to `harnd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ClientKind {
    /// Tauri desktop application.
    Desktop,
    /// `harn` command-line interface.
    Cli,
    /// Connects a worker tool bridge for one agent session.
    WorkerBridge,
}

/// Parameters for `system.hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemHelloParams {
    /// Wire protocol version spoken by the client (must match [`crate::PROTOCOL_VERSION`]).
    pub protocol_version: u32,
    /// Client kind initiating the connection.
    pub client_kind: ClientKind,
    /// Authenticates a worker bridge on its first frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub bootstrap_token: Option<String>,
}

/// Result returned by `harnd` for `system.hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SystemHelloResult {
    /// Running `harnd` semantic version string.
    pub harnd_version: String,
    /// Host CPU architecture (for example, `"x86_64"` or `"aarch64"`).
    pub host_arch: String,
    /// Host operating system (for example, `"linux"` or `"macos"`).
    pub host_os: String,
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
    /// Resident set size of the `harnd` process in bytes.
    pub memory_rss_bytes: u64,
    /// Whether Linux `cgroups v2` process scoping is available on this host.
    pub cgroup_available: bool,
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
    /// Confirms that event notifications are active on the current connection.
    pub subscribed: bool,
    /// Latest persisted canonical event sequence observed when subscribing.
    pub latest_event_seq: EventSeq,
}
