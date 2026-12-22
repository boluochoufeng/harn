//! Pure daemon connection state machine, error projection, and display formatting helpers.

use std::path::{Path, PathBuf};

use harn_client::{ClientConfig, ClientError, ClientErrorCategory, TimeoutStage};
use harn_protocol::{SystemHelloResult, SystemStatusResult};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

/// Monotonic identifier correlating asynchronous daemon bridge commands and events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct DaemonOpId(u64);

impl DaemonOpId {
    /// Wraps a raw numeric operation identifier.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the next monotonic operation identifier, saturating at `u64::MAX`.
    #[must_use]
    pub(crate) const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Startup configuration controlling whether the workbench connects to a local `harnd` daemon.
#[derive(Debug)]
pub(crate) enum DaemonBootstrap {
    /// Disables the background bridge and socket I/O completely for offline UI tests.
    #[cfg(test)]
    Disabled,
    /// Spawns the background bridge and immediately initiates a connection using the resolved
    /// configuration (or surfaces the resolution error immediately).
    AutoConnect(Result<ClientConfig, ClientError>),
    /// Spawns the background bridge without dialing until the user requests a connection.
    #[cfg(test)]
    Manual(Result<ClientConfig, ClientError>),
}

/// Latest handshake and runtime status snapshot fetched from a connected `harnd` instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonSnapshot {
    /// Unix socket path used for the active connection.
    pub(crate) socket_path: PathBuf,
    /// Handshake metadata returned by `system.hello`.
    pub(crate) hello: SystemHelloResult,
    /// Runtime counters returned by `system.status`.
    pub(crate) status: SystemStatusResult,
}

/// In-flight refresh state while maintaining an established `harnd` connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ConnectedSyncState {
    /// No status refresh is currently running.
    Idle,
    /// A `system.status` refresh request is currently in flight.
    Refreshing,
}

/// Expected and actual wire protocol versions reported during handshake rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ProtocolVersionMismatchInfo {
    /// Wire protocol version spoken by the desktop client.
    pub(crate) client_version: u32,
    /// Wire protocol version required by `harnd`.
    pub(crate) server_version: u32,
}

/// Cloneable, UI-ready projection of a daemon connection, protocol, timeout, or server error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonErrorReport {
    /// High-level failure category suitable for status badges and triage.
    pub(crate) category: ClientErrorCategory,
    /// Short summary headline displayed in the sidebar card and error banner.
    pub(crate) headline: String,
    /// Detailed error description including socket path, timeout stage, or server message.
    pub(crate) detail: String,
    /// Present when `system.hello` failed due to an incompatible protocol version.
    pub(crate) version_mismatch: Option<ProtocolVersionMismatchInfo>,
    /// JSON-RPC error code when the failure came from a server error response.
    pub(crate) rpc_code: Option<i32>,
}

impl DaemonErrorReport {
    /// Projects a [`ClientError`] into a cloneable [`DaemonErrorReport`] preserving category,
    /// protocol version mismatch details, and JSON-RPC error codes.
    #[must_use]
    pub(crate) fn from_client_error(err: &ClientError) -> Self {
        let category = err.category();
        let detail = err.to_string();
        match err {
            ClientError::SocketPath(_) => Self {
                category,
                headline: "Socket configuration error".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::SocketNotFound { .. } => Self {
                category,
                headline: "Daemon socket not found".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::ConnectionRefused { .. } => Self {
                category,
                headline: "Daemon connection refused".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::Connect { .. } => Self {
                category,
                headline: "Failed to connect to daemon".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::UnexpectedEof { .. } => Self {
                category,
                headline: "Daemon closed connection unexpectedly (EOF)".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::Closed => Self {
                category,
                headline: "Daemon connection closed".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::Io { .. } => Self {
                category,
                headline: "Socket I/O error".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::Timeout {
                stage: TimeoutStage::Connect,
                ..
            } => Self {
                category,
                headline: "Daemon connection timed out".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::Timeout { .. } => Self {
                category,
                headline: "Daemon request timed out".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::ProtocolVersionMismatch {
                client_version,
                server_version,
                message,
            } => Self {
                category,
                headline: "Protocol version mismatch".to_owned(),
                detail: format!(
                    "Client protocol v{client_version} != server protocol v{server_version}: {message}"
                ),
                version_mismatch: Some(ProtocolVersionMismatchInfo {
                    client_version: *client_version,
                    server_version: *server_version,
                }),
                rpc_code: None,
            },
            ClientError::FrameTooLarge { .. }
            | ClientError::InvalidUtf8(_)
            | ClientError::Protocol { .. }
            | ClientError::UnexpectedServerRequest { .. }
            | ClientError::ResponseIdMismatch { .. }
            | ClientError::InvalidPayload { .. } => Self {
                category,
                headline: "Protocol error".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
            ClientError::Rpc { error, .. } => Self {
                category,
                headline: "Daemon returned an RPC error".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: Some(error.code),
            },
            _ => Self {
                category,
                headline: "Daemon client error".to_owned(),
                detail,
                version_mismatch: None,
                rpc_code: None,
            },
        }
    }

    /// Constructs a configuration error report outside [`ClientError`], such as background bridge
    /// startup failures.
    #[must_use]
    pub(crate) fn configuration(headline: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            category: ClientErrorCategory::Configuration,
            headline: headline.into(),
            detail: detail.into(),
            version_mismatch: None,
            rpc_code: None,
        }
    }

    /// Returns a concise display label for `category`.
    #[must_use]
    pub(crate) const fn category_label(category: ClientErrorCategory) -> &'static str {
        match category {
            ClientErrorCategory::Configuration => "Configuration",
            ClientErrorCategory::Connection => "Connection",
            ClientErrorCategory::Timeout => "Timeout",
            ClientErrorCategory::Protocol => "Protocol",
            ClientErrorCategory::Server => "Server",
            _ => "Unknown",
        }
    }
}

/// Lifecycle state of the desktop application's connection to local `harnd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DaemonConnectionState {
    /// No active connection and no pending attempt.
    Disconnected,
    /// Connecting, performing `system.hello`, or fetching the initial `system.status`.
    Connecting,
    /// Handshake and at least one status query succeeded.
    Connected {
        /// Latest snapshot received from `harnd`.
        snapshot: DaemonSnapshot,
        /// Whether a follow-up status refresh is currently running.
        sync: ConnectedSyncState,
    },
    /// The most recent connect or refresh attempt failed.
    Error(DaemonErrorReport),
}

/// Asynchronous event emitted from the background Tokio bridge back to the GPUI view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DaemonEvent {
    /// A connection attempt completed handshake and initial `system.status`.
    Connected {
        /// Operation identifier assigned when the connect or reconnect command was issued.
        op_id: DaemonOpId,
        /// Fresh handshake and status snapshot.
        snapshot: DaemonSnapshot,
    },
    /// A `system.status` refresh completed over an open connection.
    StatusUpdated {
        /// Operation identifier assigned when the refresh command was issued.
        op_id: DaemonOpId,
        /// Updated runtime status counters.
        status: SystemStatusResult,
    },
    /// An explicit disconnect completed and closed any active socket.
    Disconnected {
        /// Operation identifier assigned when the disconnect command was issued.
        op_id: DaemonOpId,
    },
    /// A connect or refresh operation failed.
    Failed {
        /// Operation identifier of the failing command.
        op_id: DaemonOpId,
        /// Structured error report ready for UI display.
        error: DaemonErrorReport,
    },
}

/// Pure UI state machine tracking the target daemon socket, active operation ID, and latest state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonStatusModel {
    target_socket: Option<PathBuf>,
    connection: DaemonConnectionState,
    latest_op_id: DaemonOpId,
    active_op_id: Option<DaemonOpId>,
}

impl DaemonStatusModel {
    /// Creates a disconnected model with no target socket (used when daemon integration is disabled).
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn new_disabled() -> Self {
        Self {
            target_socket: None,
            connection: DaemonConnectionState::Disconnected,
            latest_op_id: DaemonOpId(0),
            active_op_id: None,
        }
    }

    /// Creates a model initialized with `target_socket` and `initial` connection state.
    #[must_use]
    pub(crate) fn new_with_target(
        target_socket: Option<PathBuf>,
        initial: DaemonConnectionState,
    ) -> Self {
        Self {
            target_socket,
            connection: initial,
            latest_op_id: DaemonOpId(0),
            active_op_id: None,
        }
    }

    /// Returns the configured target Unix socket path, if resolved.
    #[must_use]
    pub(crate) fn target_socket(&self) -> Option<&Path> {
        self.target_socket.as_deref()
    }

    /// Returns the current connection state.
    #[must_use]
    pub(crate) const fn connection(&self) -> &DaemonConnectionState {
        &self.connection
    }

    /// Returns `true` while a connect, refresh, or disconnect operation is in flight.
    #[must_use]
    pub(crate) const fn is_busy(&self) -> bool {
        self.active_op_id.is_some()
            || matches!(
                self.connection,
                DaemonConnectionState::Connecting
                    | DaemonConnectionState::Connected {
                        sync: ConnectedSyncState::Refreshing,
                        ..
                    }
            )
    }

    /// Returns the most recently allocated operation identifier.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn latest_op_id(&self) -> DaemonOpId {
        self.latest_op_id
    }

    /// Returns the currently executing operation identifier, if any.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn active_op_id(&self) -> Option<DaemonOpId> {
        self.active_op_id
    }

    /// Advances the operation counter and transitions into [`DaemonConnectionState::Connecting`].
    pub(crate) fn begin_connect(&mut self) -> DaemonOpId {
        let op_id = self.advance_op_id();
        self.connection = DaemonConnectionState::Connecting;
        op_id
    }

    /// Advances the operation counter and marks either an in-place refresh or a reconnect attempt.
    pub(crate) fn begin_refresh(&mut self) -> DaemonOpId {
        let op_id = self.advance_op_id();
        match &mut self.connection {
            DaemonConnectionState::Connected { sync, .. } => {
                *sync = ConnectedSyncState::Refreshing;
            }
            DaemonConnectionState::Disconnected
            | DaemonConnectionState::Connecting
            | DaemonConnectionState::Error(_) => {
                self.connection = DaemonConnectionState::Connecting;
            }
        }
        op_id
    }

    /// Advances the operation counter and transitions immediately into
    /// [`DaemonConnectionState::Disconnected`].
    pub(crate) fn begin_disconnect(&mut self) -> DaemonOpId {
        let op_id = self.advance_op_id();
        self.connection = DaemonConnectionState::Disconnected;
        op_id
    }

    /// Applies an asynchronous [`DaemonEvent`] only when its operation identifier matches the active
    /// operation identifier, ignoring stale or unsolicited events. Returns `true` when visible
    /// state changed.
    pub(crate) fn apply_event(&mut self, event: DaemonEvent) -> bool {
        let event_op_id = match &event {
            DaemonEvent::Connected { op_id, .. }
            | DaemonEvent::StatusUpdated { op_id, .. }
            | DaemonEvent::Disconnected { op_id }
            | DaemonEvent::Failed { op_id, .. } => *op_id,
        };
        if self.active_op_id != Some(event_op_id) {
            return false;
        }
        self.active_op_id = None;
        match event {
            DaemonEvent::Connected { snapshot, .. } => {
                self.target_socket = Some(snapshot.socket_path.clone());
                self.connection = DaemonConnectionState::Connected {
                    snapshot,
                    sync: ConnectedSyncState::Idle,
                };
                true
            }
            DaemonEvent::StatusUpdated { status, .. } => match &mut self.connection {
                DaemonConnectionState::Connected { snapshot, sync } => {
                    snapshot.status = status;
                    *sync = ConnectedSyncState::Idle;
                    true
                }
                DaemonConnectionState::Disconnected
                | DaemonConnectionState::Connecting
                | DaemonConnectionState::Error(_) => false,
            },
            DaemonEvent::Disconnected { .. } => {
                self.connection = DaemonConnectionState::Disconnected;
                true
            }
            DaemonEvent::Failed { error, .. } => {
                self.connection = DaemonConnectionState::Error(error);
                true
            }
        }
    }

    fn advance_op_id(&mut self) -> DaemonOpId {
        self.latest_op_id = self.latest_op_id.next();
        self.active_op_id = Some(self.latest_op_id);
        self.latest_op_id
    }
}

/// Formats resident set size memory using integer binary-unit arithmetic matching the CLI formatter.
#[must_use]
pub(crate) fn format_memory_rss(bytes: u64) -> String {
    if bytes == 0 {
        return "Unavailable".to_owned();
    }
    if bytes >= GIB {
        let tenths = bytes.saturating_mul(10) / GIB;
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    } else if bytes >= MIB {
        let tenths = bytes.saturating_mul(10) / MIB;
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    } else if bytes >= KIB {
        let tenths = bytes.saturating_mul(10) / KIB;
        format!("{}.{} KiB", tenths / 10, tenths % 10)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use harn_client::SocketPathError;
    use harn_protocol::{EventSeq, FocusCounts, RpcErrorObject};

    use super::*;

    fn sample_snapshot(active_turns: u32) -> DaemonSnapshot {
        DaemonSnapshot {
            socket_path: PathBuf::from("/tmp/harnd.sock"),
            hello: SystemHelloResult {
                harnd_version: "0.1.0".to_owned(),
                host_arch: "aarch64".to_owned(),
                host_os: "macos".to_owned(),
                latest_event_seq: EventSeq::new(7),
            },
            status: SystemStatusResult {
                focus_counts: FocusCounts {
                    needs_decision: 1,
                    ready: 2,
                    error: 0,
                },
                active_turns,
                memory_rss_bytes: 12 * MIB + MIB / 2,
                cgroup_available: false,
            },
        }
    }

    #[test]
    fn transitions_and_ignores_stale_operation_events() {
        let mut model = DaemonStatusModel::new_with_target(
            Some(PathBuf::from("/tmp/harnd.sock")),
            DaemonConnectionState::Disconnected,
        );
        assert_eq!(model.connection(), &DaemonConnectionState::Disconnected);
        assert!(!model.is_busy());

        let op1 = model.begin_connect();
        assert_eq!(model.connection(), &DaemonConnectionState::Connecting);
        assert!(model.is_busy());
        assert_eq!(model.active_op_id(), Some(op1));

        let op2 = model.begin_connect();
        assert!(op2 > op1);
        assert_eq!(model.latest_op_id(), op2);

        // Stale event from op1 must be ignored.
        assert!(!model.apply_event(DaemonEvent::Connected {
            op_id: op1,
            snapshot: sample_snapshot(9),
        }));
        assert_eq!(model.connection(), &DaemonConnectionState::Connecting);
        assert!(model.is_busy());

        assert!(model.apply_event(DaemonEvent::Connected {
            op_id: op2,
            snapshot: sample_snapshot(1),
        }));
        assert!(!model.is_busy());
        assert_eq!(
            model.connection(),
            &DaemonConnectionState::Connected {
                snapshot: sample_snapshot(1),
                sync: ConnectedSyncState::Idle,
            }
        );

        let op3 = model.begin_refresh();
        assert!(matches!(
            model.connection(),
            DaemonConnectionState::Connected {
                sync: ConnectedSyncState::Refreshing,
                ..
            }
        ));
        assert!(model.is_busy());

        let mut updated = sample_snapshot(3).status;
        updated.focus_counts.error = 1;
        assert!(model.apply_event(DaemonEvent::StatusUpdated {
            op_id: op3,
            status: updated.clone(),
        }));
        assert!(!model.is_busy());
        match model.connection() {
            DaemonConnectionState::Connected { snapshot, sync } => {
                assert_eq!(*sync, ConnectedSyncState::Idle);
                assert_eq!(snapshot.status, updated);
            }
            other => panic!("expected connected state, got {other:?}"),
        }

        let op4 = model.begin_disconnect();
        assert_eq!(model.connection(), &DaemonConnectionState::Disconnected);
        assert!(!model.apply_event(DaemonEvent::Failed {
            op_id: op3,
            error: DaemonErrorReport::configuration("stale", "stale"),
        }));
        assert!(model.apply_event(DaemonEvent::Disconnected { op_id: op4 }));
        assert!(!model.is_busy());
        assert_eq!(model.connection(), &DaemonConnectionState::Disconnected);

        // Duplicate completions, zero op_id on an idle model, and out-of-range future op_ids must
        // all be ignored once `active_op_id` is `None`.
        for ignored_op in [DaemonOpId::new(0), op4, op4.next()] {
            assert!(!model.apply_event(DaemonEvent::Connected {
                op_id: ignored_op,
                snapshot: sample_snapshot(9),
            }));
            assert_eq!(model.connection(), &DaemonConnectionState::Disconnected);
            assert!(model.active_op_id().is_none());
        }
    }

    #[test]
    fn projects_all_error_categories_and_protocol_details() {
        let cfg = DaemonErrorReport::from_client_error(&ClientError::SocketPath(
            SocketPathError::Unresolved,
        ));
        assert_eq!(cfg.category, ClientErrorCategory::Configuration);
        assert_eq!(
            DaemonErrorReport::category_label(cfg.category),
            "Configuration"
        );
        assert!(cfg.version_mismatch.is_none());
        assert!(cfg.rpc_code.is_none());

        let missing = DaemonErrorReport::from_client_error(&ClientError::SocketNotFound {
            path: PathBuf::from("/missing.sock"),
            source: io::Error::from(io::ErrorKind::NotFound),
        });
        assert_eq!(missing.category, ClientErrorCategory::Connection);
        assert_eq!(missing.headline, "Daemon socket not found");
        assert!(missing.detail.contains("/missing.sock"));

        let connect_timeout = DaemonErrorReport::from_client_error(&ClientError::Timeout {
            stage: TimeoutStage::Connect,
            timeout: Duration::from_millis(250),
        });
        assert_eq!(connect_timeout.category, ClientErrorCategory::Timeout);
        assert_eq!(connect_timeout.headline, "Daemon connection timed out");

        let rpc_timeout = DaemonErrorReport::from_client_error(&ClientError::Timeout {
            stage: TimeoutStage::Rpc {
                method: "system.status".to_owned(),
            },
            timeout: Duration::from_millis(250),
        });
        assert_eq!(rpc_timeout.category, ClientErrorCategory::Timeout);
        assert_eq!(rpc_timeout.headline, "Daemon request timed out");

        let mismatch =
            DaemonErrorReport::from_client_error(&ClientError::ProtocolVersionMismatch {
                client_version: 1,
                server_version: 4,
                message: "upgrade required".to_owned(),
            });
        assert_eq!(mismatch.category, ClientErrorCategory::Protocol);
        assert_eq!(mismatch.headline, "Protocol version mismatch");
        assert_eq!(
            mismatch.version_mismatch,
            Some(ProtocolVersionMismatchInfo {
                client_version: 1,
                server_version: 4,
            })
        );
        assert!(mismatch.detail.contains("v1"));
        assert!(mismatch.detail.contains("v4"));

        let rpc_err = DaemonErrorReport::from_client_error(&ClientError::Rpc {
            method: "system.status".to_owned(),
            error: Box::new(RpcErrorObject::internal_error("boom")),
        });
        assert_eq!(rpc_err.category, ClientErrorCategory::Server);
        assert_eq!(rpc_err.rpc_code, Some(-32603));
        assert!(rpc_err.detail.contains("boom"));
    }

    #[test]
    fn formats_memory_rss_with_integer_binary_units() {
        assert_eq!(format_memory_rss(0), "Unavailable");
        assert_eq!(format_memory_rss(512), "512 B");
        assert_eq!(format_memory_rss(KIB), "1.0 KiB");
        assert_eq!(format_memory_rss(1536), "1.5 KiB");
        assert_eq!(format_memory_rss(12 * MIB + MIB / 2), "12.5 MiB");
        assert_eq!(format_memory_rss(2 * GIB + GIB / 4), "2.2 GiB");
        assert_eq!(format_memory_rss(u64::MAX), "1717986918.3 GiB");
    }
}
