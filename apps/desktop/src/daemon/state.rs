//! Pure daemon connection state machine, error projection, and display formatting helpers.

mod history;
mod reconnect;

pub(super) use reconnect::ErrorDisposition;
use reconnect::Reconnect;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::timeline::{HistoryCoverage, StreamChunk, ThreadTimelineStore};
use harn_client::{ClientConfig, ClientError, ClientErrorCategory, ConnectionError, TimeoutStage};
use harn_protocol::{
    EventAppendedNotification, EventPayload, EventSeq, SystemHelloResult, SystemStatusResult,
    ThreadEventCursor, ThreadEventsResult, ThreadId, ThreadStreamSnapshotNotification,
    ToolCallInput, ToolCallKind, WorkspaceId,
};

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
    #[cfg(any(debug_assertions, test))]
    Disabled,
    /// Dials an existing endpoint without launching.
    ConnectOnly(ClientConfig),
    /// Allows the initial dial to launch a local daemon.
    EnsureLocal {
        config: ClientConfig,
        launch_env: crate::env::LaunchEnvMode,
    },
    /// Waits for an explicit connection request.
    Manual(ClientConfig),
    /// Presents a resolution failure without starting a runtime.
    ConfigurationError(DaemonErrorReport),
}

/// Latest handshake and runtime status snapshot fetched from a connected `harnd` instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonSnapshot {
    /// Handshake metadata returned by `system.hello`.
    pub(crate) hello: Box<SystemHelloResult>,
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
    /// Determines whether a failed transport can be retried automatically.
    pub(super) disposition: ErrorDisposition,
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
            disposition: ErrorDisposition::classify(err),
            category: err.category(),
            detail: err.to_string(),
            headline: String::new(),
            version_mismatch: None,
            rpc_code: err.rpc_error().map(|error| error.code),
        };
        report.headline = match err {
            ClientError::DaemonExecutable(_) => "Daemon installation error",
            ClientError::DaemonLaunch{..} => "Daemon launch failed",
            ClientError::ShutdownTimeout{..} => "Daemon shutdown timed out",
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
            ClientError::Rpc { error,.. } => {
                if let Some(harn_protocol::RpcErrorKind::DaemonBusy { active_turns,active_operations }) = error.kind() {
                    report.detail = format!(
                        "active_turns={active_turns} · active_operations={active_operations}. Wait for work to finish and try again."
                    );
                    "Daemon busy"
                } else { "Daemon returned an RPC error" }
            },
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
            disposition: ErrorDisposition::Configuration,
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
    Snapshot {
        catalog: Box<CatalogState>,
        events: Vec<EventAppendedNotification>,
        streams: Vec<ThreadStreamSnapshotNotification>,
        tail: Vec<StreamChunk>,
    },
    /// Retires unfinished items using durable milestones.
    Appended(Box<EventAppendedNotification>),
    /// Replaces a single turn after stream lag.
    StreamSnapshot(ThreadStreamSnapshotNotification),
    /// Holds the session's ordinary tick permit until reduction finishes.
    StreamDeltaBatch(Vec<StreamChunk>, tokio::sync::OwnedSemaphorePermit),
    /// Delivers preceding fragments and a causal boundary in one UI update.
    Ordered(Vec<StreamChunk>, Box<Event>),
    /// Applies a single incremental push.
    Update(Update),
    /// Releases a typed result only after preceding UI updates.
    RpcCompleted(DaemonOpId, Box<dyn FnOnce() + Send>),
    /// Describes the resolved environment even when the subsequent dial fails.
    LaunchEnv(crate::env::LaunchEnvSource),
    /// Preserves a healthy session when shutdown is rejected.
    StopRejected(DaemonErrorReport),
    /// Reports release of the requested local endpoint.
    Stopped,
    /// Confirms an explicit socket close.
    Disconnected,
    /// Terminates the session and releases outstanding operations.
    Failed(DaemonErrorReport),
}

/// Distinguishes successive catalog snapshots on one socket.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProjectionGen(u64);
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryRequestId(u64);

/// Selects how far a directional page request may continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryMode {
    Automatic,
    Earlier,
    Search,
    Recovery,
}

/// Binds one thread page to a transport, a committed snapshot and a unique request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryRequest {
    session: SessionGen,
    projection: ProjectionGen,
    request: HistoryRequestId,
    target: EventSeq,
    /// Distinguishes selection-bound pagination from background recovery.
    pub(super) mode: HistoryMode,
    /// Identifies the thread whose cursor can advance.
    pub(super) thread: ThreadId,
    /// Identifies the boundary the response must extend.
    pub(super) cursor: ThreadEventCursor,
}

/// Tracks the connection and the last complete projection visible to the workbench.
pub(crate) struct DaemonStatusModel {
    /// Owns durable history and ephemeral overlays on the UI thread.
    pub(crate) timeline: ThreadTimelineStore,
    /// Scopes discovery and history to the committed snapshot.
    pub(super) projection: ProjectionGen,
    request: HistoryRequestId,
    pending: HashMap<ThreadId, HistoryRequest>,
    recovery: HashMap<ThreadId, ThreadEventCursor>,
    target: EventSeq,
    observed: Option<EventSeq>,
    errors: HashMap<ThreadId, String>,
    target_socket: Option<PathBuf>,
    connection: DaemonConnectionState,
    reconnect: Reconnect,
    /// Rejects events from retired sockets.
    pub(crate) session: SessionGen,
    /// Allocates IDs shared by diagnostics and lifecycle calls.
    pub(super) ops: DaemonOpId,
    status_request: Option<DaemonOpId>,
    disconnecting: bool,
    /// Identifies the last environment selected for local startup.
    pub(crate) launch_source: Option<crate::env::LaunchEnvSource>,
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
    /// Workspaces whose live diff caches were invalidated by committed thread/tool events.
    dirty_diff_workspaces: HashSet<WorkspaceId>,
}

impl DaemonStatusModel {
    /// Creates a disconnected model for unit tests without widening production constructors.
    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        Self::new_with_target(None, DaemonConnectionState::Disconnected)
    }

    /// Creates a disconnected model without starting I/O.
    pub(super) fn new_with_target(
        target_socket: Option<PathBuf>,
        connection: DaemonConnectionState,
    ) -> Self {
        Self {
            timeline: ThreadTimelineStore::default(),
            projection: ProjectionGen::default(),
            request: HistoryRequestId::default(),
            pending: HashMap::new(),
            recovery: HashMap::new(),
            target: EventSeq::ZERO,
            observed: None,
            errors: HashMap::new(),
            target_socket,
            connection,
            reconnect: Reconnect::default(),
            session: SessionGen::default(),
            ops: DaemonOpId::default(),
            status_request: None,
            disconnecting: false,
            launch_source: None,
            status_error: None,
            catalog: None,
            navigation: NavigationState::default(),
            synced: false,
            locks: RemovalLocks::default(),
            dirty_diff_workspaces: HashSet::new(),
        }
    }

    /// Drains workspaces invalidated by committed turn or file-change events since the last poll.
    pub(super) fn take_dirty_diff_workspaces(&mut self) -> Vec<WorkspaceId> {
        self.dirty_diff_workspaces.drain().collect()
    }

    /// Returns the resolved socket path for diagnostics.
    pub(crate) fn target_socket(&self) -> Option<&Path> {
        self.target_socket.as_deref()
    }

    /// Returns the current connection state.
    pub(crate) const fn connection(&self) -> &DaemonConnectionState {
        &self.connection
    }

    /// Returns the latest sequence observed on this subscription.
    pub(crate) fn event_cursor(&self) -> Option<EventSeq> {
        self.observed
    }

    /// Reports pending transport or diagnostic activity.
    pub(crate) const fn is_busy(&self) -> bool {
        self.disconnecting
            || self.status_request.is_some()
            || matches!(self.connection, DaemonConnectionState::Connecting)
    }

    /// Returns a local page failure without affecting other conversations.
    pub(crate) fn history_error(&self, id: &ThreadId) -> Option<&str> {
        self.errors.get(id).map(String::as_str)
    }

    /// Allows the user to repeat a failed page request.
    pub(super) fn retry(&mut self, id: &ThreadId) {
        self.errors.remove(id);
    }

    fn append(&mut self, n: EventAppendedNotification) {
        let id = n.thread_id.clone();
        if let Err(e) = self.timeline.appended(n) {
            self.errors.insert(id, format!("History conflict: {e:?}"));
        }
    }

    fn deltas(&mut self, chunks: Vec<StreamChunk>) -> bool {
        let Some(catalog) = self.catalog.as_ref() else {
            return false;
        };
        let changed = self
            .timeline
            .deltas(|id| catalog.thread(id).map(|t| &t.status), chunks);
        self.navigation
            .active_thread()
            .is_some_and(|id| changed.contains(id))
    }

    fn invalidate(&mut self) {
        self.timeline.end_session();
        self.pending.clear();
        self.recovery.clear();
        self.observed = None;
        self.session.0 += 1;
        self.synced = false;
        self.disconnecting = false;
        self.status_error = None;
        self.status_request = None;
        self.locks = RemovalLocks::default();
        self.dirty_diff_workspaces.clear();
    }

    /// Retires the old session before scheduling a new handshake.
    pub(super) fn begin_connect(&mut self) -> (SessionGen, DaemonOpId) {
        self.reconnect.manual_disconnect = false;
        self.reconnect.attempt = 0;
        self.dial()
    }

    /// Keeps the attempt budget until a full snapshot commits.
    pub(super) fn dial(&mut self) -> (SessionGen, DaemonOpId) {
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

    /// Suppresses retry after loss during a requested shutdown.
    pub(super) fn suppress_reconnect(&mut self) {
        self.reconnect.manual_disconnect = true;
        self.reconnect.attempt = 0;
    }

    /// Makes outstanding events stale immediately while waiting for socket close.
    pub(super) fn begin_disconnect(&mut self) -> SessionGen {
        self.invalidate();
        self.reconnect.ever_connected = false;
        self.suppress_reconnect();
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
                self.reconnect.ever_connected = true;
                self.connection = DaemonConnectionState::Connected {
                    snapshot,
                    sync: ConnectedSyncState::Refreshing,
                };
            }
            Event::LaunchEnv(source) => self.launch_source = Some(source),
            Event::Stopped => {
                self.begin_disconnect();
                self.disconnecting = false;
            }
            Event::StopRejected(report) => self.status_error = Some(report),
            Event::Disconnected if self.disconnecting => self.disconnecting = false,
            Event::Failed(error) if !self.disconnecting => {
                self.invalidate();
                self.reconnect.failed(error.disposition);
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
            Event::Ordered(chunks, barrier) => {
                let changed = self.deltas(chunks);
                return self.apply_event(DaemonEvent(session, *barrier)) || changed;
            }
            Event::StreamDeltaBatch(chunks, _permit) if self.synced => return self.deltas(chunks),
            Event::Appended(n) if self.synced => {
                // Lag replay can precede the catalog boundary on the live wire.
                self.observe_seq(n.seq);
                let Some(workspace_id) = self
                    .catalog
                    .as_ref()
                    .and_then(|c| c.thread(&n.thread_id))
                    .map(|t| t.workspace_id.clone())
                else {
                    return false;
                };
                // Track diff invalidation across all threads in the workspace (including non-active
                // sibling threads) before early-returning for non-active timeline updates.
                let marks_diff_dirty = match &n.payload {
                    EventPayload::TurnCompleted(_) => true,
                    EventPayload::ToolResult(result) => {
                        !result.file_changes.is_empty()
                            || result.kind == ToolCallKind::FileChange
                            || matches!(
                                result.input.as_deref(),
                                Some(ToolCallInput::FileChange { changes }) if !changes.is_empty()
                            )
                    }
                    _ => false,
                };
                let dirty_added =
                    marks_diff_dirty && self.dirty_diff_workspaces.insert(workspace_id);
                let changed = self.navigation.active_thread() == Some(&n.thread_id);
                self.append(*n);
                return changed || dirty_added;
            }
            Event::StreamSnapshot(n) if self.synced => {
                let Some(t) = self.catalog.as_ref().and_then(|c| c.thread(&n.thread_id)) else {
                    return false;
                };
                self.timeline.snapshot(&t.status, n);
                return self.navigation.active_thread() == Some(&t.id);
            }
            Event::Snapshot {
                catalog: next,
                events,
                streams,
                tail,
            } => {
                self.reconnect.attempt = 0;
                self.projection.0 += 1;
                self.pending.clear();
                self.errors.clear();
                self.dirty_diff_workspaces.clear();
                let statuses = next
                    .threads
                    .iter()
                    .map(|t| (t.id.clone(), t.status.clone()))
                    .collect::<HashMap<_, _>>();
                self.plan_recovery(&statuses, &events);
                for event in events {
                    if statuses.contains_key(&event.thread_id) {
                        self.append(event);
                    }
                }
                self.timeline.replace_streams(&statuses, streams);
                let removed = self
                    .catalog
                    .as_ref()
                    .map(|old| old.removed_by(&next))
                    .unwrap_or_default();
                self.navigation
                    .reconcile(&next, &removed, preferred.as_ref());
                self.catalog = Some(next);
                self.deltas(tail);
                self.synced = true;
            }
            Event::Resyncing => {
                self.synced = false;
                self.pending.clear();
                self.recovery.clear();
                self.dirty_diff_workspaces.clear();
            }
            Event::Update(update) if self.synced => {
                let catalog = self
                    .catalog
                    .as_mut()
                    .expect("a synchronized session owns a complete projection");
                let membership = matches!(update, Update::Catalog(_));
                if let Update::Status(n) = &update {
                    self.timeline.status_changed(&n.thread_id, &n.status);
                }
                let removed = catalog.apply(update);
                if membership {
                    self.pending.retain(|id, _| !removed.threads.contains(id));
                    self.recovery.retain(|id, _| !removed.threads.contains(id));
                    self.timeline
                        .prune_threads(|id| !removed.threads.contains(id));
                    self.errors.retain(|id, _| !removed.threads.contains(id));
                    for thread in &catalog.threads {
                        self.timeline.status_changed(&thread.id, &thread.status);
                    }
                    self.navigation
                        .reconcile(catalog, &removed, preferred.as_ref());
                    self.cancel_stale();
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
pub(crate) fn format_memory_rss(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "Unavailable".to_owned();
    };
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

    use harn_protocol::{EventSeq, FocusCounts, RpcErrorObject};

    use super::*;

    fn running_catalog() -> Event {
        let mut catalog = Box::<CatalogState>::default();
        for id in ["a", "b"] {
            catalog.threads.push(
                serde_json::from_value(serde_json::json!({
                    "id":id,"workspace_id":"ws","title":id,"provider_instance_id":"account",
                    "hold_auto_wake":false,"role":{"kind":"user"},
                    "status":{"state":"running","turn_id":"turn"},"total_input_tokens":0,
                    "total_output_tokens":0,"created_at_ms":1,"updated_at_ms":1
                }))
                .unwrap(),
            );
        }
        Event::Snapshot {
            catalog,
            events: vec![],
            streams: vec![],
            tail: vec![],
        }
    }

    fn connected() -> DaemonStatusModel {
        let mut model =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, _) = model.begin_connect();
        assert!(model.apply_event(DaemonEvent(session, Event::Connected(sample_snapshot(2)))));
        assert!(model.apply_event(DaemonEvent(session, running_catalog())));
        model
            .navigation
            .select_thread(&model.catalog.as_ref().unwrap().threads[0]);
        model
    }

    fn tick(thread: &str) -> Event {
        let delta = harn_protocol::ThreadStreamDeltaNotification {
            thread_id: thread.parse().unwrap(),
            workspace_id: "ws".parse().unwrap(),
            turn_id: "turn".parse().unwrap(),
            created_at_ms: 3,
            delta: harn_protocol::StreamDelta::AssistantMessage {
                item_id: "m".into(),
                delta: "x".into(),
                phase: None,
            },
        };
        let permit = std::sync::Arc::new(tokio::sync::Semaphore::new(1))
            .try_acquire_owned()
            .unwrap();
        Event::StreamDeltaBatch(vec![delta.into()], permit)
    }

    #[test]
    fn only_active_stream_changes_repaint_and_disconnect_keeps_history() {
        let mut m = connected();
        let session = m.session;
        let tag = m.begin_history().unwrap();
        assert!(m.finish_history(
            tag,
            Ok(ThreadEventsResult {
                events: vec![],
                has_more: false
            })
        ));
        assert!(!m.apply_event(DaemonEvent(session, tick("b"))));
        assert!(m.apply_event(DaemonEvent(session, tick("a"))));
        let streamed = |m: &DaemonStatusModel, id: &str| {
            let id = id.parse().unwrap();
            let status = &m.catalog.as_ref().unwrap().thread(&id).unwrap().status;
            m.timeline
                .get(&id)
                .unwrap()
                .active(status)
                .unwrap()
                .stream
                .is_some()
        };
        assert!(streamed(&m, "a") && streamed(&m, "b"));
        let replacement=serde_json::from_value(serde_json::json!({"thread_id":"b","turn_id":"turn","workspace_id":"ws","updated_at_ms":4,"items":[]})).unwrap();
        assert!(!m.apply_event(DaemonEvent(session, Event::StreamSnapshot(replacement))));
        assert!(streamed(&m, "a") && !streamed(&m, "b"));
        assert!(m.apply_event(DaemonEvent(session, running_catalog())));
        assert!(!streamed(&m, "a"));
        m.navigation
            .select_thread(&m.catalog.as_ref().unwrap().threads[0]);
        assert!(m.apply_event(DaemonEvent(session, tick("a"))));
        m.begin_disconnect();
        assert!(!streamed(&m, "a"));
        assert!(matches!(
            m.timeline.get(&"a".parse().unwrap()).unwrap().coverage(),
            HistoryCoverage::Loaded { .. }
        ));
        assert!(!m.apply_event(DaemonEvent(session, tick("a"))));
    }

    #[test]
    fn history_tags_reject_round_trip_selection_resync_and_retired_session() {
        let mut m = connected();
        let request = m.begin_history().unwrap();
        m.navigation
            .select_thread(&m.catalog.as_ref().unwrap().threads[1]);
        let other = m.begin_history().unwrap();
        m.navigation
            .select_thread(&m.catalog.as_ref().unwrap().threads[0]);
        let fresh = m.begin_history().unwrap();
        assert_eq!(request.thread, fresh.thread);
        assert_ne!(request.request, fresh.request);
        for old in [request, other] {
            assert!(!m.finish_history(old, Err("late".into())));
        }
        assert!(m.loading());
        assert!(m.apply_event(DaemonEvent(m.session, running_catalog())));
        m.navigation
            .select_thread(&m.catalog.as_ref().unwrap().threads[0]);
        let after = m.begin_history().unwrap();
        assert_ne!(fresh.projection, after.projection);
        assert!(!m.finish_history(fresh, Err("late".into())));
        m.begin_disconnect();
        assert!(!m.finish_history(after, Err("late".into())));
        assert!(!m.loading() && m.errors.is_empty());
    }

    fn sample_snapshot(active_turns: u32) -> DaemonSnapshot {
        DaemonSnapshot {
            hello: Box::new(SystemHelloResult {
                daemon: crate::daemon::test_identity("0.1.0"),
                latest_event_seq: EventSeq::new(7),
            }),
            status: Some(SystemStatusResult {
                focus_counts: FocusCounts {
                    needs_decision: 1,
                    ready: 2,
                    error: 0,
                },
                active_turns,
                memory_rss_bytes: Some(12 * MIB + MIB / 2),
                cgroup_available: Some(false),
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
        assert!(!model.apply_event(DaemonEvent(
            session,
            Event::Snapshot {
                catalog: Box::default(),
                events: vec![],
                streams: vec![],
                tail: vec![]
            }
        )));
        assert!(model.apply_event(DaemonEvent(closing, Event::Disconnected)));
        assert!(!model.is_busy());
        assert!(!model.apply_event(DaemonEvent(closing, Event::Disconnected)));
    }

    fn configuration_error() -> ClientError {
        harn_client::ClientConfig::resolve(
            Some(std::path::Path::new("")),
            harn_protocol::ClientKind::Desktop,
        )
        .unwrap_err()
    }

    #[test]
    fn projects_all_error_categories_and_protocol_details() {
        let cfg = DaemonErrorReport::from_client_error(&configuration_error());
        assert_eq!(cfg.disposition, ErrorDisposition::Configuration);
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
        assert_eq!(missing.disposition, ErrorDisposition::DaemonUnavailable);
        assert_eq!(missing.category, ClientErrorCategory::Connection);
        assert_eq!(missing.headline, "Daemon socket not found");
        assert!(missing.detail.contains("/missing.sock"));

        let connect_timeout = DaemonErrorReport::from_client_error(&ClientError::Timeout {
            stage: TimeoutStage::Connect,
            timeout: Duration::from_millis(250),
        });
        assert_eq!(
            connect_timeout.disposition,
            ErrorDisposition::ConnectionLost
        );
        assert_eq!(connect_timeout.category, ClientErrorCategory::Timeout);
        assert_eq!(connect_timeout.headline, "Daemon connection timed out");

        let rpc_timeout = DaemonErrorReport::from_client_error(&ClientError::Timeout {
            stage: TimeoutStage::Rpc {
                method: "system.status",
            },
            timeout: Duration::from_millis(250),
        });
        assert_eq!(rpc_timeout.disposition, ErrorDisposition::ConnectionLost);
        assert_eq!(rpc_timeout.category, ClientErrorCategory::Timeout);
        assert_eq!(rpc_timeout.headline, "Daemon request timed out");

        let mismatch =
            DaemonErrorReport::from_client_error(&ClientError::ProtocolVersionMismatch {
                client_version: 1,
                server_version: 4,
                message: "upgrade required".to_owned(),
            });
        assert_eq!(mismatch.disposition, ErrorDisposition::ProtocolIncompatible);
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
        assert_eq!(rpc_err.disposition, ErrorDisposition::Server);
        assert_eq!(rpc_err.category, ClientErrorCategory::Server);
        assert_eq!(rpc_err.rpc_code, Some(-32603));
        assert!(rpc_err.detail.contains("boom"));
    }

    #[test]
    fn shared_connection_errors_preserve_headlines_and_recovery_details() {
        let report = |cause: ConnectionError| DaemonErrorReport::from_client_error(&cause.into());
        let eof = report(ConnectionError::UnexpectedEof);
        assert_eq!(eof.headline, "Daemon closed connection unexpectedly (EOF)");
        assert_eq!(eof.disposition, ErrorDisposition::ConnectionLost);
        assert_eq!(eof.category, ClientErrorCategory::Connection);

        let rpc = report(ConnectionError::UncorrelatedRpcError {
            error: Box::new(RpcErrorObject::parse_error("bad frame")),
        });
        assert_eq!(rpc.disposition, ErrorDisposition::Server);
        assert_eq!(rpc.category, ClientErrorCategory::Server);
        assert_eq!(rpc.rpc_code, Some(harn_protocol::RPC_CODE_PARSE_ERROR));
        assert_eq!(rpc.headline, "Daemon returned an RPC error");
        assert!(rpc.detail.contains("bad frame"));

        let protocol = report(ConnectionError::FrameTooLarge {
            max: harn_protocol::MAX_FRAME_BYTES,
        });
        assert_eq!(protocol.headline, "Protocol error");
        assert_eq!(protocol.disposition, ErrorDisposition::ProtocolIncompatible);
        assert_eq!(protocol.category, ClientErrorCategory::Protocol);
        for cause in [
            ConnectionError::NotificationOverflow {
                max_frames: 4096,
                max_bytes: 64 * 1024 * 1024,
            },
            ConnectionError::NotificationReceiverDropped,
        ] {
            let report = report(cause);
            assert_eq!(report.disposition, ErrorDisposition::ConnectionLost);
            assert!(report.headline.contains("Reconnect"));
        }
    }

    #[test]
    fn socket_io_and_corrupt_payloads_have_distinct_retry_policies() {
        use harn_client::IoOperation;
        for error in [
            ClientError::Io {
                operation: IoOperation::Write,
                source: io::ErrorKind::BrokenPipe.into(),
            },
            ConnectionError::Io {
                operation: IoOperation::Read,
                source: io::ErrorKind::ConnectionReset.into(),
            }
            .into(),
            ConnectionError::TaskTerminated.into(),
            ClientError::Closed,
        ] {
            assert_eq!(
                DaemonErrorReport::from_client_error(&error).disposition,
                ErrorDisposition::ConnectionLost
            );
        }
        for error in [
            ClientError::InvalidPayload {
                method: "thread.events",
                source: serde_json::from_str::<serde_json::Value>("{").unwrap_err(),
            },
            ConnectionError::InvalidUtf8(String::from_utf8(vec![0xff]).unwrap_err()).into(),
        ] {
            assert_eq!(
                DaemonErrorReport::from_client_error(&error).disposition,
                ErrorDisposition::ProtocolIncompatible
            );
        }
    }

    fn fail(m: &mut DaemonStatusModel, error: ClientError) {
        let report = DaemonErrorReport::from_client_error(&error);
        assert!(m.apply_event(DaemonEvent(m.session, Event::Failed(report))));
        assert!(matches!(m.connection(), DaemonConnectionState::Error(_)));
    }

    #[test]
    fn bounded_retry_budget_requires_a_live_transport_and_resets_only_on_sync_or_user_action() {
        let mut m = connected();
        for (i, seconds) in [1, 2, 4, 8, 16].into_iter().enumerate() {
            fail(&mut m, ClientError::Closed);
            assert_eq!(m.reconnect_delay(), Some(Duration::from_secs(seconds)));
            assert_eq!(
                m.retry_label().unwrap(),
                format!("Reconnecting ({}/5)…", i + 1)
            );
            let (session, _) = m.dial();
            m.apply_event(DaemonEvent(session, Event::Connected(sample_snapshot(0))));
        }
        fail(&mut m, ConnectionError::TaskTerminated.into());
        assert_eq!(m.reconnect_delay(), None);
        m.begin_connect();
        fail(&mut m, ClientError::Closed);
        assert_eq!(m.reconnect_delay(), Some(Duration::from_secs(1)));
        let (s, _) = m.dial();
        m.apply_event(DaemonEvent(s, Event::Connected(sample_snapshot(0))));
        m.apply_event(DaemonEvent(s, running_catalog()));
        assert!(m.retry_label().is_none());
        fail(&mut m, ClientError::Closed);
        assert_eq!(m.reconnect_delay(), Some(Duration::from_secs(1)));
        m.begin_connect();
        assert!(m.retry_label().is_none());
        let session = m.begin_disconnect();
        assert!(m.reconnect.manual_disconnect && !m.reconnect.ever_connected);
        m.apply_event(DaemonEvent(session, Event::Disconnected));
        m.begin_connect();
        fail(&mut m, ClientError::Closed);
        assert_eq!(m.reconnect_delay(), None);
    }

    #[test]
    fn unreachable_and_incompatible_peers_stop_a_retry_immediately() {
        for error in [
            ClientError::ConnectionRefused {
                path: "/socket".into(),
                source: io::ErrorKind::ConnectionRefused.into(),
            },
            ClientError::Connect {
                path: "/socket".into(),
                source: io::ErrorKind::PermissionDenied.into(),
            },
            ClientError::ProtocolVersionMismatch {
                client_version: 1,
                server_version: 2,
                message: String::new(),
            },
            configuration_error(),
            ConnectionError::UncorrelatedRpcError {
                error: Box::new(RpcErrorObject::internal_error("error")),
            }
            .into(),
        ] {
            let mut m = connected();
            fail(&mut m, ClientError::Closed);
            assert!(m.reconnect_delay().is_some());
            m.dial();
            fail(&mut m, error);
            assert!(m.reconnect_delay().is_none());
        }
    }

    fn loaded(m: &mut DaemonStatusModel, id: &str, high: i64) {
        m.timeline
            .page(
                &id.parse().unwrap(),
                ThreadEventCursor::Latest,
                EventSeq::new(high),
                ThreadEventsResult {
                    events: vec![],
                    has_more: false,
                },
            )
            .unwrap();
    }
    fn select(m: &mut DaemonStatusModel, id: &str) {
        m.navigation.select_thread(
            m.catalog
                .as_ref()
                .unwrap()
                .thread(&id.parse().unwrap())
                .unwrap(),
        );
    }
    fn appended(seq: i64) -> serde_json::Value {
        serde_json::json!({"thread_id":"a","workspace_id":"ws","turn_id":"turn","created_at_ms":seq,"seq":seq,"kind":"user_message","payload":{"text":"prompt"}})
    }

    #[test]
    fn resync_pins_catch_up_to_replayed_watermark_across_pages_errors_and_live_events() {
        let mut m = connected();
        let id = "a".parse().unwrap();
        loaded(&mut m, "a", 7);
        let s = m.session;
        m.apply_event(DaemonEvent(s, Event::Resyncing));
        let mut snapshot = running_catalog();
        let Event::Snapshot { events, .. } = &mut snapshot else {
            unreachable!()
        };
        events.push(serde_json::from_value(appended(12)).unwrap());
        m.apply_event(DaemonEvent(s, snapshot));
        select(&mut m, "a");
        let first = m.begin_history().unwrap();
        assert_eq!(first.target, EventSeq::new(12));
        assert_eq!(
            first.cursor,
            ThreadEventCursor::After {
                seq: EventSeq::new(7)
            }
        );
        assert!(m.is_recovering(&id));
        assert!(m.background_pages().is_empty());
        m.apply_event(DaemonEvent(
            s,
            Event::Appended(serde_json::from_value(appended(20)).unwrap()),
        ));
        let page = |seq| {
            Ok(ThreadEventsResult {
                events: vec![serde_json::from_value(appended(seq)).unwrap()],
                has_more: true,
            })
        };
        assert!(m.finish_history(first, page(9)));
        let next = m.begin_history().unwrap();
        assert_eq!(next.target, EventSeq::new(12));
        assert_eq!(
            next.cursor,
            ThreadEventCursor::After {
                seq: EventSeq::new(9)
            }
        );
        assert!(m.finish_history(next.clone(), Err("interrupted".into())));
        assert!(m.begin_history().is_none() && m.is_recovering(&id));
        m.retry(&id);
        let retry = m.begin_history().unwrap();
        assert_eq!(retry.cursor, next.cursor);
        assert!(!m.finish_history(next, page(12)));
        assert!(m.finish_history(retry, page(12)));
        assert!(!m.is_recovering(&id));
        assert!(
            matches!(m.timeline.get(&id).unwrap().coverage(), HistoryCoverage::Loaded{confirmed_through,..} if confirmed_through==EventSeq::new(12))
        );
    }

    #[test]
    fn regression_reloads_only_regressed_history_and_retires_its_receipts() {
        let mut m = connected();
        loaded(&mut m, "a", 10);
        loaded(&mut m, "b", 7);
        let (s, _) = m.begin_connect();
        m.apply_event(DaemonEvent(s, Event::Connected(sample_snapshot(0))));
        let seq = EventSeq::new(6);
        let a = "a".parse().unwrap();
        let b = "b".parse().unwrap();
        assert!(m.timeline.receipts.begin(&a, seq) && m.timeline.receipts.begin(&b, seq));
        m.apply_event(DaemonEvent(s, running_catalog()));
        assert_eq!(
            m.timeline.get(&a).unwrap().coverage(),
            HistoryCoverage::Unloaded
        );
        assert!(m.timeline.receipts.begin(&a, seq));
        assert!(!m.timeline.receipts.begin(&b, seq));
        select(&mut m, "a");
        assert_eq!(m.begin_history().unwrap().cursor, ThreadEventCursor::Latest);
        assert!(m.background_pages().is_empty());
    }

    #[test]
    fn active_and_attention_threads_precede_idle_history_without_duplicate_reads() {
        let mut m = connected();
        let mut snapshot = running_catalog();
        let Event::Snapshot { catalog, .. } = &mut snapshot else {
            unreachable!()
        };
        for id in ["c", "d", "e", "f"] {
            let mut t = catalog.threads[0].clone();
            t.id = id.parse().unwrap();
            t.status = if matches!(id, "d" | "e") {
                harn_protocol::ThreadStatus::Ready
            } else {
                harn_protocol::ThreadStatus::Idle
            };
            catalog.threads.push(t);
        }
        for id in ["a", "c", "d", "e", "f"] {
            loaded(&mut m, id, 5);
        }
        m.apply_event(DaemonEvent(m.session, snapshot));
        select(&mut m, "f");
        let first = m.begin_history().unwrap();
        assert_eq!(first.thread, "f".parse().unwrap());
        let bg = m.background_pages();
        assert_eq!(
            bg.iter().map(|t| t.thread.to_string()).collect::<Vec<_>>(),
            ["a", "d"]
        );
        assert!(m.background_pages().is_empty());
        select(&mut m, "d");
        assert!(m.begin_history().is_none() && m.owns_page(&bg[1]));
        select(&mut m, "c");
        assert_eq!(m.begin_history().unwrap().thread, "c".parse().unwrap());
        assert_eq!(m.pending.len(), 3);
        assert!(!m.owns_page(&first));
        assert!(!m.is_recovering(&"b".parse().unwrap()));
    }

    #[test]
    fn idle_return_thread_precedes_other_idle_conversations() {
        let mut m = connected();
        let mut snapshot = running_catalog();
        let Event::Snapshot { catalog, .. } = &mut snapshot else {
            unreachable!()
        };
        for id in ["c", "z"] {
            let mut thread = catalog.threads[0].clone();
            thread.id = id.parse().unwrap();
            thread.status = harn_protocol::ThreadStatus::Idle;
            catalog.threads.push(thread);
        }
        for id in ["c", "z", "b"] {
            loaded(&mut m, id, 3);
        }
        m.apply_event(DaemonEvent(m.session, snapshot));
        select(&mut m, "z");
        m.navigation
            .set_return_priority(m.navigation.active_thread().cloned());
        m.navigation
            .select_thread(&m.catalog.as_ref().unwrap().threads[0]);
        let bg = m.background_pages();
        assert_eq!(
            bg.iter().map(|r| r.thread.as_str()).collect::<Vec<_>>(),
            ["b", "z"]
        );
    }

    #[test]
    fn formats_memory_rss_with_integer_binary_units() {
        assert_eq!(format_memory_rss(None), "Unavailable");
        assert_eq!(format_memory_rss(Some(0)), "0 B");
        assert_eq!(format_memory_rss(Some(512)), "512 B");
        assert_eq!(format_memory_rss(Some(KIB)), "1.0 KiB");
        assert_eq!(format_memory_rss(Some(1536)), "1.5 KiB");
        assert_eq!(format_memory_rss(Some(12 * MIB + MIB / 2)), "12.5 MiB");
        assert_eq!(format_memory_rss(Some(2 * GIB + GIB / 4)), "2.2 GiB");
        assert_eq!(format_memory_rss(Some(u64::MAX)), "1717986918.3 GiB");
    }
}
