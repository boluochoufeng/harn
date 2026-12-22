//! Pure daemon connection state machine, error projection, and display formatting helpers.

use std::path::{Path, PathBuf};

use harn_client::{ClientConfig, ClientError, ClientErrorCategory, ConnectionError, TimeoutStage};
use harn_protocol::{SystemHelloResult, SystemStatusResult};

use crate::catalog::{CatalogState, DaemonOpId, NavigationState, RemovalLocks, Update};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

/// Identifies one connection attempt and invalidates late socket events.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionGen(u64);

/// Startup configuration controlling whether the workbench connects to a local `harnd` daemon.
#[derive(Debug)]
pub(crate) enum DaemonBootstrap {
    /// Disables the background bridge and socket I/O for offline fixture sessions.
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
    pub(crate) status: Option<SystemStatusResult>,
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
        let mut report = Self {
            category: err.category(),
            detail: err.to_string(),
            headline: String::new(),
            version_mismatch: None,
            rpc_code: err.rpc_error().map(|error| error.code),
        };
        report.headline = match err {
            ClientError::SocketPath(_) => "Socket configuration error",
            ClientError::SocketNotFound { .. } => "Daemon socket not found",
            ClientError::ConnectionRefused { .. } => "Daemon connection refused",
            ClientError::Connect { .. } => "Failed to connect to daemon",
            ClientError::Closed => "Daemon connection closed",
            ClientError::Io { .. } => "Socket I/O error",
            ClientError::Timeout { stage: TimeoutStage::Connect, .. } => "Daemon connection timed out",
            ClientError::Timeout { .. } => "Daemon request timed out",
            ClientError::ProtocolVersionMismatch {client_version,server_version,message} => {
                report.detail = format!(
                    "Client protocol v{client_version} != server protocol v{server_version}: {message}"
                );
                report.version_mismatch = Some(ProtocolVersionMismatchInfo {
                    client_version: *client_version,
                    server_version: *server_version,
                });
                "Protocol version mismatch"
            }
            ClientError::Connection(cause) => match cause.as_ref() {
                ConnectionError::UnexpectedEof => "Daemon closed connection unexpectedly (EOF)",
                ConnectionError::Io { .. } => "Socket I/O error",
                ConnectionError::NotificationOverflow { .. } => "Notification queue full. Reconnect to refresh the snapshot",
                ConnectionError::NotificationReceiverDropped => "Notification stream lost. Reconnect to resume updates",
                ConnectionError::TaskTerminated => "Daemon I/O task stopped unexpectedly",
                ConnectionError::UncorrelatedRpcError { .. } => "Daemon returned an RPC error",
                _ => "Protocol error",
            },
            ClientError::InvalidPayload { .. } | ClientError::Encode { .. } => "Protocol error",
            ClientError::Rpc { .. } => "Daemon returned an RPC error",
            ClientError::NotificationsNotTaken | ClientError::NotificationsUnavailable
            | ClientError::SubscriptionPending | ClientError::AlreadySubscribed
            | ClientError::SubscriptionUncertain => "Daemon subscription error",
            _ => "Daemon client error",
        }.to_owned();
        report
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
    /// Connecting, performing `system.hello`.
    Connecting,
    /// Handshake succeeded and global synchronization has started.
    Connected {
        /// Latest snapshot received from `harnd`.
        snapshot: DaemonSnapshot,
        /// Whether a follow-up status refresh is currently running.
        sync: ConnectedSyncState,
    },
    /// The connection or projection failed.
    Error(DaemonErrorReport),
}

/// Tags every event, including terminal failures, with its owning session.
pub(super) struct DaemonEvent(pub(super) SessionGen, pub(super) Event);

/// Carries an ordered change from the single socket consumer.
pub(super) enum Event {
    /// Installs handshake metadata before the subscription is ready.
    Connected(DaemonSnapshot),
    /// Completes an independent diagnostic query.
    Status(DaemonOpId, Result<SystemStatusResult, DaemonErrorReport>),
    /// Freezes writes while a replacement snapshot is being staged.
    Resyncing,
    /// Commits a coordinated projection.
    Snapshot(Box<CatalogState>),
    /// Applies a single incremental push.
    Update(Update),
    /// Releases a typed result only after preceding UI updates.
    RpcCompleted(DaemonOpId, Box<dyn FnOnce() + Send>),
    /// Confirms an explicit socket close.
    Disconnected,
    /// Terminates the session and releases outstanding operations.
    Failed(DaemonErrorReport),
}

/// Tracks the connection and the last complete projection visible to the workbench.
pub(crate) struct DaemonStatusModel {
    target_socket: Option<PathBuf>,
    connection: DaemonConnectionState,
    /// Rejects events from retired sockets.
    pub(crate) session: SessionGen,
    /// Allocates IDs shared by diagnostics and lifecycle calls.
    pub(super) ops: DaemonOpId,
    status_request: Option<DaemonOpId>,
    disconnecting: bool,
    /// Reports a diagnostic failure without discarding a healthy subscription.
    pub(crate) status_error: Option<DaemonErrorReport>,
    /// Retains the last complete catalog during reconnects and lag recovery.
    pub(crate) catalog: Option<Box<CatalogState>>,
    /// Tracks selection without loading conversation history.
    pub(crate) navigation: NavigationState,
    /// Indicates that the visible catalog belongs to the active subscription.
    pub(crate) synced: bool,
    /// Keeps deletion locks until response or connection teardown.
    pub(crate) locks: RemovalLocks,
}

impl DaemonStatusModel {
    /// Creates a disconnected model without starting I/O.
    pub(super) fn new_with_target(
        target_socket: Option<PathBuf>,
        connection: DaemonConnectionState,
    ) -> Self {
        Self {
            target_socket,
            connection,
            session: SessionGen::default(),
            ops: DaemonOpId::default(),
            status_request: None,
            disconnecting: false,
            status_error: None,
            catalog: None,
            navigation: NavigationState::default(),
            synced: false,
            locks: RemovalLocks::default(),
        }
    }

    /// Returns the resolved socket path for diagnostics.
    pub(crate) fn target_socket(&self) -> Option<&Path> {
        self.target_socket.as_deref()
    }

    /// Returns the current connection state.
    pub(crate) const fn connection(&self) -> &DaemonConnectionState {
        &self.connection
    }

    /// Reports pending transport or diagnostic activity.
    pub(crate) const fn is_busy(&self) -> bool {
        self.disconnecting
            || self.status_request.is_some()
            || matches!(self.connection, DaemonConnectionState::Connecting)
    }

    fn invalidate(&mut self) {
        self.session.0 += 1;
        self.synced = false;
        self.disconnecting = false;
        self.status_error = None;
        self.status_request = None;
        self.locks = RemovalLocks::default();
    }

    /// Retires the old session before scheduling a new handshake.
    pub(super) fn begin_connect(&mut self) -> (SessionGen, DaemonOpId) {
        self.invalidate();
        self.connection = DaemonConnectionState::Connecting;
        let op = self.ops.next();
        self.status_request = Some(op);
        (self.session, op)
    }

    /// Keeps the subscription live while requesting new diagnostic counters.
    pub(super) fn begin_refresh(&mut self) -> Option<DaemonOpId> {
        let DaemonConnectionState::Connected { sync, .. } = &mut self.connection else {
            return None;
        };
        if self.status_request.is_some() {
            return None;
        }
        *sync = ConnectedSyncState::Refreshing;
        self.status_request = Some(self.ops.next());
        self.status_request
    }

    /// Makes outstanding events stale immediately while waiting for socket close.
    pub(super) fn begin_disconnect(&mut self) -> SessionGen {
        self.invalidate();
        self.disconnecting = true;
        self.connection = DaemonConnectionState::Disconnected;
        self.session
    }

    /// Applies only matching events on the UI thread, in bridge delivery order.
    pub(super) fn apply_event(&mut self, DaemonEvent(session, event): DaemonEvent) -> bool {
        if self.session != session {
            return false;
        }
        let preferred = self
            .catalog
            .as_ref()
            .and_then(|c| c.workspace(self.navigation.active_workspace.as_ref()?))
            .map(|w| w.project_id.clone());
        match event {
            Event::Connected(snapshot)
                if matches!(self.connection, DaemonConnectionState::Connecting) =>
            {
                self.connection = DaemonConnectionState::Connected {
                    snapshot,
                    sync: ConnectedSyncState::Refreshing,
                };
            }
            Event::Disconnected if self.disconnecting => self.disconnecting = false,
            Event::Failed(error) if !self.disconnecting => {
                self.invalidate();
                self.connection = DaemonConnectionState::Error(error);
            }
            _ if !matches!(self.connection, DaemonConnectionState::Connected { .. }) => {
                return false;
            }
            Event::Status(id, status) if Some(id) == self.status_request => {
                self.status_request = None;
                if let DaemonConnectionState::Connected { snapshot, sync } = &mut self.connection {
                    *sync = ConnectedSyncState::Idle;
                    match status {
                        Ok(result) => {
                            snapshot.status = Some(result);
                            self.status_error = None;
                        }
                        Err(report) => self.status_error = Some(report),
                    }
                }
            }
            Event::Snapshot(next) => {
                let removed = self
                    .catalog
                    .as_ref()
                    .map(|old| old.removed_by(&next))
                    .unwrap_or_default();
                self.navigation
                    .reconcile(&next, &removed, preferred.as_ref());
                self.catalog = Some(next);
                self.synced = true;
            }
            Event::Resyncing => self.synced = false,
            Event::Update(update) if self.synced => {
                let catalog = self
                    .catalog
                    .as_mut()
                    .expect("a synchronized session owns a complete projection");
                let membership = matches!(update, Update::Catalog(_));
                let removed = catalog.apply(update);
                if membership {
                    self.navigation
                        .reconcile(catalog, &removed, preferred.as_ref());
                }
            }
            Event::RpcCompleted(id, deliver) => {
                self.locks.release(id);
                deliver();
            }
            _ => return false,
        }
        true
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
            status: Some(SystemStatusResult {
                focus_counts: FocusCounts {
                    needs_decision: 1,
                    ready: 2,
                    error: 0,
                },
                active_turns,
                memory_rss_bytes: 12 * MIB + MIB / 2,
                cgroup_available: false,
            }),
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

        let (old, _) = model.begin_connect();
        let (session, op) = model.begin_connect();
        assert!(!model.apply_event(DaemonEvent(old, Event::Connected(sample_snapshot(9)))));
        assert!(model.apply_event(DaemonEvent(session, Event::Connected(sample_snapshot(1)))));
        assert!(model.apply_event(DaemonEvent(
            session,
            Event::Status(op, Ok(sample_snapshot(2).status.unwrap()))
        )));
        assert!(!model.is_busy());
        let refresh = model.begin_refresh().unwrap();
        assert!(!model.apply_event(DaemonEvent(
            session,
            Event::Status(op, Ok(sample_snapshot(4).status.unwrap()))
        )));
        assert!(model.apply_event(DaemonEvent(
            session,
            Event::Status(refresh, Ok(sample_snapshot(3).status.unwrap()))
        )));
        assert_eq!(
            model.connection(),
            &DaemonConnectionState::Connected {
                snapshot: sample_snapshot(3),
                sync: ConnectedSyncState::Idle
            }
        );
        let closing = model.begin_disconnect();
        assert!(!model.apply_event(DaemonEvent(
            session,
            Event::Failed(DaemonErrorReport::configuration("stale", "stale"))
        )));
        assert!(!model.apply_event(DaemonEvent(session, Event::Snapshot(Box::default()))));
        assert!(model.apply_event(DaemonEvent(closing, Event::Disconnected)));
        assert!(!model.is_busy());
        assert!(!model.apply_event(DaemonEvent(closing, Event::Disconnected)));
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
                method: "system.status",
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
            method: "system.status",
            error: Box::new(RpcErrorObject::internal_error("boom")),
        });
        assert_eq!(rpc_err.category, ClientErrorCategory::Server);
        assert_eq!(rpc_err.rpc_code, Some(-32603));
        assert!(rpc_err.detail.contains("boom"));
    }

    #[test]
    fn shared_connection_errors_preserve_headlines_and_recovery_details() {
        let report = |cause: ConnectionError| DaemonErrorReport::from_client_error(&cause.into());
        let eof = report(ConnectionError::UnexpectedEof);
        assert_eq!(eof.headline, "Daemon closed connection unexpectedly (EOF)");
        assert_eq!(eof.category, ClientErrorCategory::Connection);

        let rpc = report(ConnectionError::UncorrelatedRpcError {
            error: Box::new(RpcErrorObject::parse_error("bad frame")),
        });
        assert_eq!(rpc.category, ClientErrorCategory::Server);
        assert_eq!(rpc.rpc_code, Some(harn_protocol::RPC_CODE_PARSE_ERROR));
        assert_eq!(rpc.headline, "Daemon returned an RPC error");
        assert!(rpc.detail.contains("bad frame"));

        let protocol = report(ConnectionError::FrameTooLarge {
            max: harn_protocol::MAX_FRAME_BYTES,
        });
        assert_eq!(protocol.headline, "Protocol error");
        assert_eq!(protocol.category, ClientErrorCategory::Protocol);
        for cause in [
            ConnectionError::NotificationOverflow {
                max_frames: 4096,
                max_bytes: 64 * 1024 * 1024,
            },
            ConnectionError::NotificationReceiverDropped,
        ] {
            assert!(report(cause).headline.contains("Reconnect"));
        }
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
