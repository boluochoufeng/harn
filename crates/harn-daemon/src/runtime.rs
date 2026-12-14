//! Daemon runtime coordinating drivers, deterministic thread state machine, ledger, and events.

mod health_cache;
mod queue;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, DirBuilder};
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::join_all;
use harn_agent::{
    AgentSession, DriverError, DriverEvent, DriverProbeSpec, EventStream, SandboxLaunchPolicy,
    SessionStartSpec, TurnFailure, TurnFailureKind, TurnRequest,
};
use harn_ledger::{AccountHomes, QuotaAvailability, QuotaTracker, UsageLedger, UsageTotals};
use harn_protocol::{
    ApprovalId, AuthStatus, CatalogChangedNotification, CatalogSnapshotNotification, DriverKind,
    EventAppendedNotification, EventKind, EventSeq, FocusCountsChangedNotification, HomeIsolation,
    McpServerSpec, ProbeFreshness, Project, ProjectId, ProviderAddInstanceParams,
    ProviderAddInstanceResult, ProviderHealthStatus, ProviderInstance, ProviderInstanceHealth,
    ProviderInstanceId, ProviderListInstancesResult, ProviderProbeHealthParams,
    ProviderProbeHealthResult, ProviderQuotaEntry, ProviderRefreshQuotaParams,
    ProviderRefreshQuotaResult, ProviderSetSystemPromptParams, QueuedMessage, QuotaSnapshot,
    QuotaUpdatedNotification, RpcErrorKind, RpcErrorObject, Thread, ThreadAnswerQuestionParams,
    ThreadAnswerQuestionResult, ThreadCancelTurnParams, ThreadCancelTurnResult, ThreadCreateParams,
    ThreadCreateResult, ThreadEvent, ThreadEventsParams, ThreadEventsResult, ThreadId,
    ThreadListParams, ThreadListResult, ThreadMarkReadParams, ThreadMarkReadResult,
    ThreadModelChangedNotification, ThreadQueue, ThreadQueueChangedNotification,
    ThreadResolveApprovalParams, ThreadResolveApprovalResult, ThreadSendMessageParams,
    ThreadSendMessageResult, ThreadStatus, ThreadStatusChangedNotification, TurnId, UsageReport,
    UsageScope, Workspace, WorkspaceId,
};
use harn_store::{
    NewEvent, NewProviderInstance, NewThread, ProjectRecord, ProviderInstanceRecord, Store,
    StoreError, StoredEvent, ThreadRecord, TursoStore, WorkspaceRecord,
};
use harn_vcs::WorkspaceVcs;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{
    Mutex as AsyncMutex, MutexGuard, Notify, OwnedMutexGuard, RwLock, RwLockReadGuard, broadcast,
    oneshot, watch,
};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time;

use crate::drivers::DriverRegistry;
use crate::error::DaemonError;
use crate::events::{BroadcastEnvelope, BroadcastMessage, EventBus};
use crate::ids::{next_provider_instance_id, next_thread_id, next_turn_id, now_unix_ms};
use crate::runtime::health_cache::{HealthProbeCache, ProbeCacheKey, ProbeFlightToken};

/// Default maximum event count returned by `thread.events` when `limit` is omitted.
const DEFAULT_THREAD_EVENTS_LIMIT: usize = 100;

/// Hard upper bound on event count returned by a single `thread.events` request.
const MAX_THREAD_EVENTS_LIMIT: usize = 1_000;

/// Maximum serialized payload byte budget for a single `thread.events` response so the encoded
/// JSON-RPC envelope stays comfortably below [`harn_protocol::MAX_FRAME_BYTES`] (16 MiB).
const MAX_THREAD_EVENTS_RESPONSE_BYTES: usize = 12 * 1024 * 1024;

/// Maximum time waited for active `AgentSession::close()` calls during daemon shutdown or
/// workspace/project teardown. Exceeds `CodexDriverConfig::DEFAULT_SHUTDOWN_TIMEOUT` (5s) so
/// graceful exit + SIGKILL reaping completes cleanly before timing out.
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(6);

/// Maximum time waited for best-effort `AgentSession::cancel_turn()` notification before closing a
/// session during workspace or project removal.
const SESSION_CANCEL_BEFORE_CLOSE_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum time waited for background turn stream tasks to finish after sessions close.
const TURN_TASK_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum time waited for accepted runtime-owned operations (`workspace.create` / `remove`,
/// lock-guarded mutations) to finish during daemon shutdown before aborting. Matches the CLI's
/// 60s VCS RPC budget; returns immediately when no operations are active.
const OWNED_OPS_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(60);

/// Batch size used when scanning persisted thread events to restore a resumed session's cumulative
/// token usage baseline.
const USAGE_BASELINE_SCAN_BATCH: usize = 256;

/// Error code persisted when a thread is reconciled after an abnormal daemon restart.
const BOOT_RECONCILE_ERROR_CODE: &str = "daemon_restarted";

/// Human-readable message persisted when a thread is reconciled on daemon boot.
const BOOT_RECONCILE_ERROR_MESSAGE: &str = "daemon restarted while turn was active";

/// Whether a quota update replaces the snapshot (full probe) or sparse-merges onto cached state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuotaUpdateMode {
    Replace,
    SparseMerge,
}

/// Ordering guard preventing slow in-flight quota fetches from rolling back newer snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuotaCommitOrder {
    /// Request-initiated fetch (`probe_health` or `refresh_quota`) ordered by its start ticket.
    RequestTicket(u64),
    /// Live turn-stream update that monotonically advances the per-account accepted ticket.
    LiveStreamPush,
}

struct OwnedOpsState {
    shutting_down: bool,
    tasks: JoinSet<()>,
}

impl OwnedOpsState {
    fn new() -> Self {
        Self {
            shutting_down: false,
            tasks: JoinSet::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct PendingDecisionItem {
    approval_id: ApprovalId,
    secret_ids: HashSet<String>,
    event_kind: EventKind,
    event_payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnPhase {
    /// `thread.send_message` claimed the thread and is launching/resuming the session or calling
    /// `send_turn`. Only the launcher owns finalization while in this phase.
    Launching,
    /// `EventStream` is established and owned by the spawned consumer task.
    Streaming,
}

#[derive(Debug)]
struct ActiveTurnState {
    turn_id: TurnId,
    phase: TurnPhase,
    cancel_requested: bool,
    /// Notified once a `Launching` turn either transitions to `Streaming` (with its task recorded
    /// in `turn_tasks`) or terminates and leaves `active_turns`.
    launch_done: Arc<Notify>,
    /// FIFO queue of pending blocking decisions. The front entry is always the one currently
    /// mirrored in persisted `ThreadStatus::NeedsDecision`.
    pending_decisions: VecDeque<PendingDecisionItem>,
    resolved_approvals: HashSet<ApprovalId>,
}

/// Non-blocking RAII guard marking a set of workspaces as actively undergoing teardown so
/// concurrent `thread.create` / `thread.send_message` calls cannot spawn new agent sessions inside
/// directories about to be removed.
pub(crate) struct RemovingWorkspacesGuard<'a> {
    set: &'a Mutex<HashSet<WorkspaceId>>,
    ids: Vec<WorkspaceId>,
}

impl Drop for RemovingWorkspacesGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.set.lock().expect("removing workspaces mutex poisoned");
        for id in &self.ids {
            guard.remove(id);
        }
    }
}

struct ActiveTurnCountGuard {
    counter: Arc<AtomicU32>,
}

impl Drop for ActiveTurnCountGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

struct SessionRecord {
    generation: u64,
    session: Box<dyn AgentSession>,
}

type SessionSlot = Arc<RwLock<Option<SessionRecord>>>;

/// Shared runtime state owned by a running [`crate::DaemonServer`].
pub(crate) struct DaemonRuntime {
    pub(crate) store: Arc<TursoStore>,
    drivers: DriverRegistry,
    pub(crate) vcs: Arc<dyn WorkspaceVcs>,
    account_homes: AccountHomes,
    pub(crate) worktrees_dir: PathBuf,
    quota_tracker: Mutex<QuotaTracker>,
    /// Monotonic counter allocating start tickets for quota fetches and live stream pushes.
    next_quota_ticket: AtomicU64,
    /// Serializes `quota_tracker` merge + DB write + `quota.updated` broadcast and stores the
    /// highest accepted quota ticket per account so stale probes cannot overwrite newer snapshots.
    quota_update_lock: AsyncMutex<HashMap<ProviderInstanceId, u64>>,
    /// In-memory TTL cache and singleflight coordinator for `provider.probe_health`.
    health_cache: HealthProbeCache,
    /// Runtime-owned side-effecting operations that survive client disconnects and are drained on
    /// daemon shutdown before closing sessions and reclaiming the store.
    owned_ops: Mutex<OwnedOpsState>,
    usage_ledger: Mutex<UsageLedger>,
    /// Per-project async mutexes serializing project/workspace VCS mutations and DB writes so
    /// concurrent `workspace.create`, `workspace.remove`, and `project.remove` calls cannot
    /// interleave Git state and store rows.
    project_locks: AsyncMutex<HashMap<ProjectId, Arc<AsyncMutex<()>>>>,
    /// Workspaces currently tearing down sessions and directories; prevents concurrent launches.
    removing_workspaces: Mutex<HashSet<WorkspaceId>>,
    /// Per-thread async mutexes serializing DB status transitions, decision queues, and
    /// status/event publication without blocking across slow driver startup I/O.
    thread_locks: AsyncMutex<HashMap<ThreadId, Arc<AsyncMutex<()>>>>,
    /// Per-workspace async mutexes serializing `annotation.*` read-validate-mutate and
    /// dispatch-then-mark flows without blocking unrelated workspaces or `project_locks`.
    /// Lock ordering: always acquired before `thread_locks`, never while holding `thread_locks`.
    annotation_locks: AsyncMutex<HashMap<WorkspaceId, Arc<AsyncMutex<()>>>>,
    sessions: AsyncMutex<HashMap<ThreadId, SessionSlot>>,
    next_session_generation: AtomicU64,
    active_turns: AsyncMutex<HashMap<ThreadId, ActiveTurnState>>,
    turn_tasks: AsyncMutex<HashMap<TurnId, (ThreadId, JoinHandle<()>)>>,
    active_turn_count: Arc<AtomicU32>,
    /// Serializes `store.append_event` + `event_bus.publish_event` so subscribers always observe
    /// `EventAppended` notifications in strictly increasing global `EventSeq` order.
    event_append_lock: AsyncMutex<()>,
    /// Serializes `store.focus_counts` + `event_bus.publish_focus_counts` so Focus Bar aggregates
    /// are never published in reverse order.
    focus_publish_lock: AsyncMutex<()>,
    /// Keeps catalog deltas in commit order when the store wakes concurrent RPC handlers.
    catalog_publish_lock: AsyncMutex<()>,
    /// Linearizes non-event projection mutations (`.read()`) against subscriber resync snapshots
    /// (`.write()`) so each snapshot pairs cleanly with an exact `EventBus::current_seq()` cut.
    projection_barrier: RwLock<()>,
    /// Broadcasts committed events and projections to subscribed connections.
    pub(crate) event_bus: EventBus,
    shutdown_rx: watch::Receiver<bool>,
    cgroup_available: bool,
}

impl DaemonRuntime {
    /// Initializes runtime state, reconciles interrupted threads from prior crashes, and hydrates
    /// [`QuotaTracker`] from persisted provider account instances.
    pub(crate) async fn initialize(
        store: Arc<TursoStore>,
        drivers: DriverRegistry,
        vcs: Arc<dyn WorkspaceVcs>,
        account_homes: AccountHomes,
        worktrees_dir: PathBuf,
        shutdown_rx: watch::Receiver<bool>,
        cgroup_available: bool,
    ) -> Result<Arc<Self>, DaemonError> {
        let reconciled = store
            .reconcile_interrupted_threads_on_boot(
                BOOT_RECONCILE_ERROR_CODE,
                BOOT_RECONCILE_ERROR_MESSAGE,
            )
            .await?;
        if !reconciled.is_empty() {
            tracing::info!(
                count = reconciled.len(),
                "reconciled interrupted threads to error state on boot"
            );
        }

        let instances = store.list_provider_instances().await?;
        let mut tracker = QuotaTracker::new();
        for inst in instances {
            tracker.register_account(inst.id.clone(), inst.driver_kind);
            if let Some(raw_json) = inst.quota_snapshot_json.as_deref() {
                match serde_json::from_str::<QuotaSnapshot>(raw_json) {
                    Ok(snapshot) => {
                        let ts = inst.quota_updated_at_ms.unwrap_or(inst.updated_at_ms);
                        tracker.replace_snapshot(inst.id, inst.driver_kind, snapshot, ts);
                    }
                    Err(err) => {
                        tracing::warn!(
                            instance_id = %inst.id,
                            error = %err,
                            "ignoring malformed persisted quota_snapshot_json on boot"
                        );
                    }
                }
            }
        }

        Ok(Arc::new(Self {
            store,
            drivers,
            vcs,
            account_homes,
            worktrees_dir,
            quota_tracker: Mutex::new(tracker),
            next_quota_ticket: AtomicU64::new(1),
            quota_update_lock: AsyncMutex::new(HashMap::new()),
            health_cache: HealthProbeCache::new(),
            owned_ops: Mutex::new(OwnedOpsState::new()),
            usage_ledger: Mutex::new(UsageLedger::new()),
            project_locks: AsyncMutex::new(HashMap::new()),
            removing_workspaces: Mutex::new(HashSet::new()),
            thread_locks: AsyncMutex::new(HashMap::new()),
            annotation_locks: AsyncMutex::new(HashMap::new()),
            sessions: AsyncMutex::new(HashMap::new()),
            next_session_generation: AtomicU64::new(1),
            active_turns: AsyncMutex::new(HashMap::new()),
            turn_tasks: AsyncMutex::new(HashMap::new()),
            active_turn_count: Arc::new(AtomicU32::new(0)),
            event_append_lock: AsyncMutex::new(()),
            focus_publish_lock: AsyncMutex::new(()),
            catalog_publish_lock: AsyncMutex::new(()),
            projection_barrier: RwLock::new(()),
            event_bus: EventBus::new(),
            shutdown_rx,
            cgroup_available,
        }))
    }

    #[must_use]
    pub(crate) fn store(&self) -> &dyn Store {
        self.store.as_ref()
    }

    #[must_use]
    pub(crate) const fn cgroup_available(&self) -> bool {
        self.cgroup_available
    }

    #[must_use]
    pub(crate) fn active_turn_count(&self) -> u32 {
        self.active_turn_count.load(Ordering::Acquire)
    }

    #[must_use]
    pub(crate) fn subscribe_broadcast(&self) -> broadcast::Receiver<BroadcastEnvelope> {
        self.event_bus.subscribe()
    }

    #[must_use]
    pub(crate) fn quota_availability(&self, instance_id: &ProviderInstanceId) -> QuotaAvailability {
        let tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        tracker.availability(instance_id, now_unix_ms())
    }

    /// Captures all applicable projections and the last bus sequence they supersede.
    pub(crate) async fn snapshot_projections_at_boundary(
        &self,
        workspace_filter: Option<&WorkspaceId>,
    ) -> Result<(u64, Vec<BroadcastMessage>), StoreError> {
        let _barrier = self.projection_barrier.write().await;
        let mut out = Vec::new();
        let threads = self.store.list_threads(workspace_filter).await?;
        let mut queues = self.store.thread_queues(None).await?;
        for thr in &threads {
            if let Some(slot) = self.get_existing_session_slot(&thr.id).await
                && let Some(record) = slot.read().await.as_ref()
                && let Some(rx) = record.session.model_updates()
                && rx.has_changed().is_ok()
            {
                out.push(BroadcastMessage::ThreadModelChanged(
                    ThreadModelChangedNotification {
                        thread_id: thr.id.clone(),
                        workspace_id: thr.workspace_id.clone(),
                        model: rx.borrow().clone(),
                    },
                ));
            }
            if let Some(queue) = queues.remove(&thr.id) {
                out.push(BroadcastMessage::ThreadQueueChanged(
                    ThreadQueueChangedNotification {
                        thread_id: thr.id.clone(),
                        workspace_id: thr.workspace_id.clone(),
                        queue,
                    },
                ));
            }
            out.push(BroadcastMessage::ThreadStatusChanged(
                ThreadStatusChangedNotification {
                    thread_id: thr.id.clone(),
                    workspace_id: thr.workspace_id.clone(),
                    status: thr.status.clone(),
                },
            ));
        }
        if workspace_filter.is_none() {
            let projects = self.store.list_projects(None).await?;
            let workspaces = self.store.list_workspaces(None).await?;
            let instances = self.store.list_provider_instances().await?;
            out.insert(
                0,
                BroadcastMessage::CatalogSnapshot(CatalogSnapshotNotification {
                    projects: projects.into_iter().map(project_to_dto).collect(),
                    workspaces: workspaces.into_iter().map(workspace_to_dto).collect(),
                    threads: threads.into_iter().map(thread_to_dto).collect(),
                    provider_instances: instances.into_iter().map(provider_to_dto).collect(),
                }),
            );
        }
        let counts = self.store.focus_counts().await?;
        out.push(BroadcastMessage::FocusCountsChanged(
            FocusCountsChangedNotification::from(counts),
        ));
        let quotas: Vec<QuotaUpdatedNotification> = {
            let tracker = self
                .quota_tracker
                .lock()
                .expect("quota tracker mutex poisoned");
            tracker
                .iter()
                .filter_map(|entry| {
                    let snapshot = entry.snapshot()?.clone();
                    let updated_at_ms = entry.updated_at_ms().unwrap_or_else(now_unix_ms);
                    Some(QuotaUpdatedNotification {
                        provider_instance_id: entry.instance_id().clone(),
                        quota_snapshot: snapshot,
                        updated_at_ms,
                    })
                })
                .collect()
        };
        for quota in quotas {
            out.push(BroadcastMessage::QuotaUpdated(quota));
        }
        let cut_bus_seq = self.event_bus.current_seq();
        Ok((cut_bus_seq, out))
    }

    /// Serializes catalog writes through publication and excludes snapshots during that interval.
    pub(crate) async fn lock_catalog_mutation(
        &self,
    ) -> (MutexGuard<'_, ()>, RwLockReadGuard<'_, ()>) {
        let catalog = self.catalog_publish_lock.lock().await;
        (catalog, self.projection_barrier.read().await)
    }

    pub(crate) async fn lock_project(&self, project_id: &ProjectId) -> OwnedMutexGuard<()> {
        let lock = {
            let mut map = self.project_locks.lock().await;
            Arc::clone(
                map.entry(project_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    pub(crate) async fn prune_project_lock(
        &self,
        project_id: &ProjectId,
        guard: OwnedMutexGuard<()>,
    ) {
        let mut map = self.project_locks.lock().await;
        // Count == 2 means only `map` and `guard` hold references; no waiter can observe removal.
        if map
            .get(project_id)
            .is_some_and(|arc| Arc::strong_count(arc) == 2)
        {
            map.remove(project_id);
        }
        drop(guard);
    }

    pub(crate) fn guard_removing_workspaces(
        &self,
        ids: Vec<WorkspaceId>,
    ) -> RemovingWorkspacesGuard<'_> {
        {
            let mut guard = self
                .removing_workspaces
                .lock()
                .expect("removing workspaces mutex poisoned");
            for id in &ids {
                guard.insert(id.clone());
            }
        }
        RemovingWorkspacesGuard {
            set: &self.removing_workspaces,
            ids,
        }
    }

    pub(crate) fn is_workspace_removing(&self, workspace_id: &WorkspaceId) -> bool {
        self.removing_workspaces
            .lock()
            .expect("removing workspaces mutex poisoned")
            .contains(workspace_id)
    }

    async fn lock_thread(&self, thread_id: &ThreadId) -> OwnedMutexGuard<()> {
        let lock = {
            let mut map = self.thread_locks.lock().await;
            Arc::clone(
                map.entry(thread_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    pub(crate) async fn prune_thread_locks(&self, thread_ids: &[ThreadId]) {
        if thread_ids.is_empty() {
            return;
        }
        let mut map = self.thread_locks.lock().await;
        for thread_id in thread_ids {
            if map
                .get(thread_id)
                .is_some_and(|arc| Arc::strong_count(arc) == 1)
            {
                map.remove(thread_id);
            }
        }
    }

    pub(crate) async fn lock_workspace_annotations(
        &self,
        workspace_id: &WorkspaceId,
    ) -> OwnedMutexGuard<()> {
        let lock = {
            let mut map = self.annotation_locks.lock().await;
            Arc::clone(
                map.entry(workspace_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    pub(crate) async fn prune_annotation_locks(&self, workspace_ids: &[WorkspaceId]) {
        if workspace_ids.is_empty() {
            return;
        }
        let mut map = self.annotation_locks.lock().await;
        for workspace_id in workspace_ids {
            if map
                .get(workspace_id)
                .is_some_and(|arc| Arc::strong_count(arc) == 1)
            {
                map.remove(workspace_id);
            }
        }
    }

    /// Cancels launching/streaming turns, closes all live [`AgentSession`] instances, and drains
    /// background turn tasks for `thread_ids` BEFORE worktree directories or DB rows are removed.
    pub(crate) async fn teardown_sessions_for_threads(&self, thread_ids: &[ThreadId]) {
        if thread_ids.is_empty() {
            return;
        }
        let id_set: HashSet<ThreadId> = thread_ids.iter().cloned().collect();

        // 1. Wait for any in-flight `TurnPhase::Launching` turns to finish launching/cancelling so
        // no newly created session escapes eviction below.
        for thread_id in thread_ids {
            loop {
                let maybe_notify = {
                    let mut active = self.active_turns.lock().await;
                    active
                        .get_mut(thread_id)
                        .filter(|state| state.phase == TurnPhase::Launching)
                        .map(|state| {
                            state.cancel_requested = true;
                            Arc::clone(&state.launch_done)
                        })
                };
                let Some(notify) = maybe_notify else {
                    break;
                };
                let notified = notify.notified();
                tokio::pin!(notified);
                // Register waiter before re-checking phase so a concurrent notify cannot be missed.
                notified.as_mut().enable();
                let still_launching = {
                    let active = self.active_turns.lock().await;
                    active
                        .get(thread_id)
                        .is_some_and(|state| state.phase == TurnPhase::Launching)
                };
                if !still_launching {
                    break;
                }
                if time::timeout(SESSION_CLOSE_TIMEOUT, notified)
                    .await
                    .is_err()
                {
                    tracing::warn!(
                        thread_id = %thread_id,
                        "timed out waiting for launching turn during workspace teardown"
                    );
                    break;
                }
            }
        }

        // 2. Mark all remaining active turns for these threads as cancelled and record active turn IDs.
        let active_turn_ids: HashMap<ThreadId, TurnId> = {
            let mut active = self.active_turns.lock().await;
            let mut out = HashMap::new();
            for thread_id in thread_ids {
                if let Some(state) = active.get_mut(thread_id) {
                    state.cancel_requested = true;
                    out.insert(thread_id.clone(), state.turn_id.clone());
                }
            }
            out
        };

        // 3. Evict all live sessions for affected threads and close them concurrently so child
        // processes exit and release working directory handles before disk deletion.
        let slots: Vec<(ThreadId, SessionSlot, Option<TurnId>)> = {
            let mut guard = self.sessions.lock().await;
            thread_ids
                .iter()
                .filter_map(|tid| {
                    guard
                        .remove(tid)
                        .map(|slot| (tid.clone(), slot, active_turn_ids.get(tid).cloned()))
                })
                .collect()
        };

        let mut close_set = JoinSet::new();
        for (thread_id, slot, active_turn_id) in slots {
            close_set.spawn(async move {
                let maybe_record = {
                    let mut guard = slot.write().await;
                    guard.take()
                };
                if let Some(record) = maybe_record {
                    if let Some(turn_id) = active_turn_id {
                        let _ = time::timeout(
                            SESSION_CANCEL_BEFORE_CLOSE_TIMEOUT,
                            record.session.cancel_turn(&turn_id),
                        )
                        .await;
                    }
                    close_session_bounded(&thread_id, record.session).await;
                }
            });
        }
        while let Some(res) = close_set.join_next().await {
            if let Err(err) = res {
                tracing::warn!(error = %err, "session close task panicked during workspace teardown");
            }
        }

        // 4. Drain all background turn consumer tasks belonging to the removed threads.
        let handles: Vec<JoinHandle<()>> = {
            let mut tasks = self.turn_tasks.lock().await;
            let matching_turns: Vec<TurnId> = tasks
                .iter()
                .filter(|(_, (tid, _))| id_set.contains(tid))
                .map(|(turn_id, _)| turn_id.clone())
                .collect();
            matching_turns
                .into_iter()
                .filter_map(|turn_id| tasks.remove(&turn_id).map(|(_, handle)| handle))
                .collect()
        };

        for mut handle in handles {
            if time::timeout(TURN_TASK_DRAIN_TIMEOUT, &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }
        }

        // 5. Clear any residual active_turns entries for aborted consumers.
        let mut active = self.active_turns.lock().await;
        for thread_id in thread_ids {
            if let Some(state) = active.remove(thread_id) {
                state.launch_done.notify_waiters();
            }
        }
    }

    /// Recomputes focus counts while the caller holds the projection barrier.
    pub(crate) async fn publish_focus_counts_now(&self) {
        let _focus_guard = self.focus_publish_lock.lock().await;
        match self.store.focus_counts().await {
            Ok(counts) => self.event_bus.publish_focus_counts(counts),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to recompute focus_counts after workspace/project removal"
                );
            }
        }
    }

    /// Spawns a side-effecting operation on the daemon runtime so it survives client disconnects
    /// and is drained before sessions close and the store shuts down.
    ///
    /// # Cancel safety
    ///
    /// Cancel-safe: dropping the returned future cancels only the caller's wait on the oneshot
    /// reply while the runtime-owned task finishes to completion.
    pub(crate) async fn run_owned<T, F, Fut>(self: &Arc<Self>, op: F) -> Result<T, RpcErrorObject>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Self>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, RpcErrorObject>> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self
                .owned_ops
                .lock()
                .expect("owned operations mutex poisoned");
            if state.shutting_down || *self.shutdown_rx.borrow() {
                return Err(RpcErrorObject::internal_error("daemon is shutting down"));
            }
            while state.tasks.try_join_next().is_some() {}
            let runtime = Arc::clone(self);
            state.tasks.spawn(async move {
                let outcome = op(runtime).await;
                let _ = tx.send(outcome);
            });
        }
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(RpcErrorObject::internal_error(
                "runtime-owned operation aborted unexpectedly",
            )),
        }
    }

    fn allocate_quota_ticket(&self) -> u64 {
        self.next_quota_ticket.fetch_add(1, Ordering::Relaxed)
    }

    /// Aborts expendable health probes, drains accepted runtime-owned operations, closes every
    /// active [`AgentSession`] concurrently, and drains background turn consumer tasks so the
    /// store can be uniquely reclaimed and flushed.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::OwnedOperationsDrainTimeout`] if runtime-owned operations did not
    /// finish within [`OWNED_OPS_SHUTDOWN_DRAIN_TIMEOUT`] and had to be aborted.
    pub(crate) async fn shutdown(&self) -> Result<(), DaemonError> {
        self.health_cache.shutdown().await;

        let mut owned_tasks = {
            let mut state = self
                .owned_ops
                .lock()
                .expect("owned operations mutex poisoned");
            state.shutting_down = true;
            std::mem::take(&mut state.tasks)
        };

        let drain_outcome = if owned_tasks.is_empty() {
            Ok(())
        } else {
            let drained = time::timeout(OWNED_OPS_SHUTDOWN_DRAIN_TIMEOUT, async {
                while let Some(res) = owned_tasks.join_next().await {
                    if let Err(err) = res
                        && !err.is_cancelled()
                    {
                        tracing::warn!(
                            error = %err,
                            "runtime-owned operation panicked during shutdown drain"
                        );
                    }
                }
            })
            .await;

            if drained.is_err() {
                let remaining = owned_tasks.len();
                tracing::warn!(
                    remaining,
                    "aborting lingering runtime-owned operations after shutdown drain timeout"
                );
                owned_tasks.abort_all();
                while owned_tasks.join_next().await.is_some() {}
                Err(DaemonError::OwnedOperationsDrainTimeout { remaining })
            } else {
                Ok(())
            }
        };

        let slots: Vec<(ThreadId, SessionSlot)> = {
            let mut guard = self.sessions.lock().await;
            guard.drain().collect()
        };

        let mut close_set = JoinSet::new();
        for (thread_id, slot) in slots {
            close_set.spawn(async move {
                let maybe_record = {
                    let mut guard = slot.write().await;
                    guard.take()
                };
                if let Some(record) = maybe_record {
                    close_session_bounded(&thread_id, record.session).await;
                }
            });
        }
        while let Some(res) = close_set.join_next().await {
            if let Err(err) = res {
                tracing::warn!(error = %err, "session close task panicked during shutdown");
            }
        }

        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self.turn_tasks.lock().await;
            guard.drain().map(|(_, (_, handle))| handle).collect()
        };

        for mut handle in handles {
            if time::timeout(TURN_TASK_DRAIN_TIMEOUT, &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }
        }

        let mut active = self.active_turns.lock().await;
        for (_, state) in active.drain() {
            state.launch_done.notify_waiters();
        }

        drain_outcome
    }

    // -------------------------------------------------------------------------
    // provider.* handlers
    // -------------------------------------------------------------------------

    pub(crate) async fn provider_list_instances(
        &self,
    ) -> Result<ProviderListInstancesResult, RpcErrorObject> {
        let records = self
            .store
            .list_provider_instances()
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(ProviderListInstancesResult {
            instances: records.into_iter().map(provider_to_dto).collect(),
        })
    }

    pub(crate) async fn provider_add_instance(
        self: &Arc<Self>,
        params: ProviderAddInstanceParams,
    ) -> Result<ProviderAddInstanceResult, RpcErrorObject> {
        let label = resolve_optional_label(Some(&params.label)).ok_or_else(|| {
            RpcErrorObject::invalid_params("provider instance label must not be empty")
        })?;
        let acp_registry_id = resolve_optional_label(params.acp_registry_id.as_deref());
        let driver_kind = params.driver_kind;
        let isolation = params.isolation;

        self.run_owned(move |runtime| async move {
            let instance_id = next_provider_instance_id();

            let isolated_home_dir = match isolation {
                HomeIsolation::Managed => {
                    let dir = runtime
                        .account_homes
                        .ensure_home_dir(&instance_id)
                        .map_err(|err| {
                            RpcErrorObject::internal_error(format!(
                                "failed to allocate isolated account home: {err}"
                            ))
                        })?;
                    Some(path_to_utf8(&dir, "isolated_home_dir")?)
                }
                HomeIsolation::Custom { path } => {
                    let dir = prepare_custom_account_home(&path)?;
                    Some(path_to_utf8(&dir, "isolated_home_dir")?)
                }
                HomeIsolation::HostDefault => None,
                _ => {
                    return Err(RpcErrorObject::invalid_params(
                        "unsupported provider home isolation mode",
                    ));
                }
            };

            let _catalog = runtime.lock_catalog_mutation().await;
            let record = runtime
                .store
                .create_provider_instance(NewProviderInstance {
                    id: instance_id.clone(),
                    driver_kind,
                    acp_registry_id,
                    label,
                    isolated_home_dir,
                    created_at_ms: now_unix_ms(),
                })
                .await
                .map_err(|err| map_create_error(&err, "provider_instance"))?;

            {
                let mut tracker = runtime
                    .quota_tracker
                    .lock()
                    .expect("quota tracker mutex poisoned");
                tracker.register_account(instance_id, driver_kind);
            }

            let instance = provider_to_dto(record);
            runtime.event_bus.publish_catalog_changed(
                CatalogChangedNotification::ProviderInstanceUpserted {
                    instance: instance.clone(),
                },
            );
            Ok(ProviderAddInstanceResult { instance })
        })
        .await
    }

    pub(crate) async fn provider_set_system_prompt(
        self: &Arc<Self>,
        params: ProviderSetSystemPromptParams,
    ) -> Result<ProviderInstance, RpcErrorObject> {
        let mut instance = self.provider_record(&params.instance_id).await?;
        if instance.driver_kind != DriverKind::Acp
            || instance.acp_registry_id.as_deref() != Some("agy")
        {
            return Err(RpcErrorObject::invalid_params(
                "System instructions require an Agy instance",
            ));
        }
        instance.system_prompt_append =
            Some(params.system_prompt_append).filter(|s| !s.trim().is_empty());
        self.run_owned(move |runtime| async move {
            let _catalog = runtime.lock_catalog_mutation().await;
            instance.updated_at_ms = now_unix_ms();
            runtime
                .store
                .set_provider_system_prompt(
                    &instance.id,
                    instance.system_prompt_append.clone(),
                    instance.updated_at_ms,
                )
                .await
                .map_err(|err| map_store_error(&err))?;
            runtime.event_bus.publish_catalog_changed(
                CatalogChangedNotification::ProviderSystemPromptUpdated {
                    instance_id: instance.id.clone(),
                    system_prompt_append: instance.system_prompt_append.clone(),
                    updated_at_ms: instance.updated_at_ms,
                },
            );
            Ok(provider_to_dto(instance))
        })
        .await
    }

    pub(crate) async fn provider_probe_health(
        self: &Arc<Self>,
        params: ProviderProbeHealthParams,
    ) -> Result<ProviderProbeHealthResult, RpcErrorObject> {
        let targets = self
            .load_target_instances(params.instance_id.as_ref())
            .await?;
        if params.model_id.is_some()
            && (params.instance_id.is_none()
                || targets
                    .iter()
                    .any(|inst| inst.driver_kind != DriverKind::Acp))
        {
            return Err(RpcErrorObject::invalid_params(
                "model_id requires a single ACP instance",
            ));
        }

        let freshness = params.freshness;
        let model_id = params.model_id;
        let instances = join_all(targets.into_iter().map(|inst| {
            let model_id = model_id.clone();
            async move {
                let health = self.probe_single_instance(&inst, model_id, freshness).await;
                ProviderInstanceHealth {
                    instance_id: inst.id,
                    driver_kind: inst.driver_kind,
                    label: inst.label,
                    health,
                }
            }
        }))
        .await;

        Ok(ProviderProbeHealthResult { instances })
    }

    async fn probe_single_instance(
        self: &Arc<Self>,
        inst: &ProviderInstanceRecord,
        model_id: Option<String>,
        freshness: ProbeFreshness,
    ) -> ProviderHealthStatus {
        let key = ProbeCacheKey {
            instance_id: inst.id.clone(),
            model_id: model_id.clone(),
        };
        let runtime = Arc::clone(self);
        let inst_owned = inst.clone();
        self.health_cache
            .probe_or_get(key, freshness, move |flight| async move {
                let quota_ticket = runtime.allocate_quota_ticket();
                let (status, quota) = runtime
                    .execute_live_health_probe(&inst_owned, model_id)
                    .await;
                if let Some(snapshot) = quota {
                    let _ = runtime
                        .record_quota_snapshot(
                            &inst_owned.id,
                            inst_owned.driver_kind,
                            snapshot,
                            QuotaUpdateMode::Replace,
                            QuotaCommitOrder::RequestTicket(quota_ticket),
                            Some(&flight),
                        )
                        .await;
                }
                status
            })
            .await
    }

    async fn execute_live_health_probe(
        &self,
        inst: &ProviderInstanceRecord,
        model_id: Option<String>,
    ) -> (ProviderHealthStatus, Option<QuotaSnapshot>) {
        let Some(driver) = self.drivers.get(inst.driver_kind) else {
            return (
                ProviderHealthStatus::Unavailable {
                    error: RpcErrorObject::from_kind(
                        RpcErrorKind::DriverUnavailable { install_hint: None },
                        format!(
                            "agent driver `{}` is not registered in harnd",
                            inst.driver_kind
                        ),
                    ),
                },
                None,
            );
        };

        let spec = DriverProbeSpec {
            isolated_home_dir: inst.isolated_home_dir.as_deref().map(PathBuf::from),
            acp_registry_id: inst.acp_registry_id.clone(),
            model_id,
        };
        match driver.probe_health(spec).await {
            Ok(probe) => (
                ProviderHealthStatus::Healthy {
                    cli_version: probe.cli_version,
                    supports_system_prompt_append: probe.supports_system_prompt_append,
                    tier: probe.tier,
                    auth: probe.auth,
                    models: probe.models,
                    allowed_permission_modes: probe.allowed_permission_modes,
                    default_permission_mode: probe.default_permission_mode,
                },
                probe.quota,
            ),
            Err(err) => (
                ProviderHealthStatus::Unavailable {
                    error: map_driver_error(&err),
                },
                None,
            ),
        }
    }

    pub(crate) async fn provider_refresh_quota(
        self: &Arc<Self>,
        params: ProviderRefreshQuotaParams,
    ) -> Result<ProviderRefreshQuotaResult, RpcErrorObject> {
        let explicit_target = params.instance_id.is_some();
        let targets = self
            .load_target_instances(params.instance_id.as_ref())
            .await?;
        let mut quotas = Vec::with_capacity(targets.len());

        for inst in targets {
            let Some(driver) = self.drivers.get(inst.driver_kind) else {
                if explicit_target {
                    return Err(RpcErrorObject::from_kind(
                        RpcErrorKind::DriverUnavailable { install_hint: None },
                        format!(
                            "agent driver `{}` is not registered in harnd",
                            inst.driver_kind
                        ),
                    ));
                }
                quotas.push(ProviderQuotaEntry {
                    refresh_error: Some(format!("Driver {} is unavailable", inst.driver_kind)),
                    instance_id: inst.id,
                    driver_kind: inst.driver_kind,
                    quota_snapshot: parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                    updated_at_ms: inst.quota_updated_at_ms,
                });
                continue;
            };

            let quota_ticket = self.allocate_quota_ticket();
            let spec = DriverProbeSpec {
                isolated_home_dir: inst.isolated_home_dir.as_deref().map(PathBuf::from),
                acp_registry_id: inst.acp_registry_id.clone(),
                model_id: None,
            };
            let quota = match driver.refresh_quota(spec).await {
                Ok(quota) => quota,
                Err(err) if explicit_target => return Err(map_driver_error(&err)),
                Err(err) => {
                    tracing::warn!(
                        instance_id = %inst.id,
                        driver_kind = %inst.driver_kind,
                        error = %err,
                        "failed to refresh quota for provider instance; falling back to cached snapshot"
                    );
                    quotas.push(ProviderQuotaEntry {
                        refresh_error: Some(err.to_string()),
                        instance_id: inst.id,
                        driver_kind: inst.driver_kind,
                        quota_snapshot: parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                        updated_at_ms: inst.quota_updated_at_ms,
                    });
                    continue;
                }
            };

            let (quota_snapshot, updated_at_ms) = if let Some(snapshot) = quota {
                let inst_id = inst.id.clone();
                let driver_kind = inst.driver_kind;
                match self
                    .run_owned(move |runtime| async move {
                        Ok(runtime
                            .record_quota_snapshot(
                                &inst_id,
                                driver_kind,
                                snapshot,
                                QuotaUpdateMode::Replace,
                                QuotaCommitOrder::RequestTicket(quota_ticket),
                                None,
                            )
                            .await)
                    })
                    .await?
                {
                    Some((effective_snapshot, recorded_at)) => {
                        (Some(effective_snapshot), Some(recorded_at))
                    }
                    None => (
                        parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                        inst.quota_updated_at_ms,
                    ),
                }
            } else {
                (
                    parse_optional_quota(inst.quota_snapshot_json.as_deref()),
                    inst.quota_updated_at_ms,
                )
            };

            quotas.push(ProviderQuotaEntry {
                refresh_error: None,
                instance_id: inst.id,
                driver_kind: inst.driver_kind,
                quota_snapshot,
                updated_at_ms,
            });
        }

        Ok(ProviderRefreshQuotaResult { quotas })
    }

    async fn provider_record(
        &self,
        id: &ProviderInstanceId,
    ) -> Result<ProviderInstanceRecord, RpcErrorObject> {
        self.store
            .get_provider_instance(id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("provider_instance not found: {id}"),
                )
            })
    }

    async fn load_target_instances(
        &self,
        instance_id: Option<&ProviderInstanceId>,
    ) -> Result<Vec<ProviderInstanceRecord>, RpcErrorObject> {
        if let Some(id) = instance_id {
            let record = self.provider_record(id).await?;
            Ok(vec![record])
        } else {
            self.store
                .list_provider_instances()
                .await
                .map_err(|err| map_store_error(&err))
        }
    }

    // -------------------------------------------------------------------------
    // thread.* handlers
    // -------------------------------------------------------------------------

    pub(crate) async fn thread_list(
        &self,
        params: ThreadListParams,
    ) -> Result<ThreadListResult, RpcErrorObject> {
        let records = self
            .store
            .list_threads(params.workspace_id.as_ref())
            .await
            .map_err(|err| map_store_error(&err))?;
        Ok(ThreadListResult {
            threads: records.into_iter().map(thread_to_dto).collect(),
        })
    }

    pub(crate) async fn thread_create(
        self: &Arc<Self>,
        params: ThreadCreateParams,
    ) -> Result<ThreadCreateResult, RpcErrorObject> {
        if self.is_workspace_removing(&params.workspace_id) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!("workspace {} is being removed", params.workspace_id),
            ));
        }
        if self
            .store
            .get_workspace(&params.workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .is_none()
        {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::NotFound,
                format!("workspace not found: {}", params.workspace_id),
            ));
        }

        let provider = self
            .store
            .get_provider_instance(&params.provider_instance_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!(
                        "provider_instance not found: {}",
                        params.provider_instance_id
                    ),
                )
            })?;

        let model_id = params
            .model_id
            .as_deref()
            .map_or_default(str::trim)
            .to_owned();
        let permission_mode = match resolve_optional_label(params.permission_mode.as_deref()) {
            Some(explicit) => explicit,
            None => self.resolve_default_permission_mode(&provider).await?,
        };
        let title = resolve_optional_label(params.title.as_deref())
            .unwrap_or_else(|| "New thread".to_owned());

        let new = NewThread {
            id: next_thread_id(),
            workspace_id: params.workspace_id,
            parent_thread_id: None,
            provider_instance_id: params.provider_instance_id,
            model_id,
            permission_mode,
            provider_session_id: None,
            title,
            created_at_ms: now_unix_ms(),
        };
        self.run_owned(move |runtime| async move {
            let _catalog = runtime.lock_catalog_mutation().await;
            let record = runtime
                .store
                .create_thread(new)
                .await
                .map_err(|err| map_create_error(&err, "thread"))?;

            let thread = thread_to_dto(record);
            runtime
                .event_bus
                .publish_catalog_changed(CatalogChangedNotification::ThreadUpserted {
                    thread: thread.clone(),
                });
            Ok(ThreadCreateResult { thread })
        })
        .await
    }

    async fn resolve_default_permission_mode(
        self: &Arc<Self>,
        provider: &ProviderInstanceRecord,
    ) -> Result<String, RpcErrorObject> {
        match provider.driver_kind {
            DriverKind::Codex => Ok("own".to_owned()),
            DriverKind::Acp => {
                let health = self
                    .probe_single_instance(provider, None, ProbeFreshness::CachedOrProbe)
                    .await;
                match health {
                    ProviderHealthStatus::Healthy {
                        auth: AuthStatus::Unauthenticated { login_hint },
                        ..
                    } => Err(RpcErrorObject::from_kind(
                        RpcErrorKind::DriverUnavailable {
                            install_hint: login_hint,
                        },
                        format!(
                            "provider `{}` requires authentication before creating a thread without an explicit permission_mode",
                            provider.label
                        ),
                    )),
                    ProviderHealthStatus::Healthy {
                        allowed_permission_modes,
                        default_permission_mode,
                        ..
                    } => {
                        if let Some(default_mode) = default_permission_mode {
                            Ok(default_mode)
                        } else if allowed_permission_modes.is_empty() {
                            // Agent exposes no mode selector; empty mode skips `session/set_mode`.
                            Ok(String::new())
                        } else {
                            let choices: Vec<&str> = allowed_permission_modes
                                .iter()
                                .map(|mode| mode.id.as_str())
                                .collect();
                            Err(RpcErrorObject::invalid_params(format!(
                                "provider `{}` has no safe default permission mode; specify permission_mode explicitly (available: {})",
                                provider.label,
                                choices.join(", ")
                            )))
                        }
                    }
                    ProviderHealthStatus::Unavailable { error } => Err(error),
                    _ => Err(RpcErrorObject::internal_error(
                        "unexpected provider health status variant",
                    )),
                }
            }
            _ => Ok("default".to_owned()),
        }
    }

    pub(crate) async fn thread_send_message(
        self: &Arc<Self>,
        params: ThreadSendMessageParams,
    ) -> Result<ThreadSendMessageResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.send_message_inner(params).await })
            .await
    }

    pub(crate) async fn send_message_inner(
        self: &Arc<Self>,
        params: ThreadSendMessageParams,
    ) -> Result<ThreadSendMessageResult, RpcErrorObject> {
        let guard = self.lock_thread(&params.thread_id).await;
        let thread = self.load_thread(&params.thread_id).await?;
        let message =
            queue::validated_message(params.text, params.context, params.reasoning_effort)?;
        let claim = self
            .claim_thread_for_launch_locked(thread, message, None)
            .await?;
        drop(guard);
        self.launch_turn(claim).await
    }

    // A completed stream can launch its successor. Erase the recursive future at this boundary.
    fn launch_turn(
        self: &Arc<Self>,
        claim: ClaimedTurn,
    ) -> harn_store::BoxFuture<'_, Result<ThreadSendMessageResult, RpcErrorObject>> {
        Box::pin(async move {
            let ClaimedTurn {
                thread,
                turn_id,
                running_status,
                turn_guard,
                context,
                message,
                user_seq,
            } = claim;
            let SendContext {
                workspace,
                provider,
                driver,
                shared_mcp_servers,
            } = context;
            let slot = self.session_slot(&thread.id).await;
            let launched = match self
                .ensure_live_session(
                    &slot,
                    driver.as_ref(),
                    &thread,
                    &workspace,
                    &provider,
                    &shared_mcp_servers,
                )
                .await
            {
                Ok(info) => info,
                Err(driver_err) => {
                    let err = self
                        .fail_turn_startup(
                            &thread,
                            &provider,
                            &turn_id,
                            &running_status,
                            &driver_err,
                        )
                        .await;
                    drop(turn_guard);
                    return Err(err);
                }
            };

            if self
                .finish_launch_cancel_if_requested(&thread, &turn_id, &slot)
                .await
            {
                drop(turn_guard);
                return Err(launch_cancelled_error());
            }
            if let Some(sid) = launched.provider_session_id.as_deref() {
                self.ensure_resumed_usage_baseline(&thread, sid).await;
            }

            let user_event_seq = match self
                .persist_turn_start_events(&thread, &turn_id, &running_status, &message, user_seq)
                .await
            {
                Ok(seq) => seq,
                Err(rpc_err) => {
                    drop(turn_guard);
                    return Err(rpc_err);
                }
            };

            let turn_request = TurnRequest::new(turn_id.clone(), message.text)
                .with_reasoning_effort(message.reasoning_effort);

            match self
                .send_turn_with_stale_session_retry(
                    &slot,
                    launched,
                    driver.as_ref(),
                    &thread,
                    &workspace,
                    &provider,
                    &shared_mcp_servers,
                    turn_request,
                )
                .await
            {
                Ok(SendTurnOutcome::Started {
                    stream,
                    session_generation,
                    provider_session_id,
                }) => {
                    self.promote_turn_to_streaming_and_spawn(
                        &thread,
                        &provider,
                        &turn_id,
                        slot,
                        session_generation,
                        provider_session_id,
                        stream,
                        turn_guard,
                    )
                    .await;
                    Ok(ThreadSendMessageResult {
                        turn_id,
                        event_seq: user_event_seq,
                    })
                }
                Ok(SendTurnOutcome::CancelledDuringLaunch) => {
                    self.finish_launch_cancel_if_requested(&thread, &turn_id, &slot)
                        .await;
                    drop(turn_guard);
                    Err(launch_cancelled_error())
                }
                Err(driver_err) => {
                    let err = self
                        .fail_turn_startup(
                            &thread,
                            &provider,
                            &turn_id,
                            &running_status,
                            &driver_err,
                        )
                        .await;
                    drop(turn_guard);
                    Err(err)
                }
            }
        })
    }

    async fn claim_thread_for_launch_locked(
        &self,
        current: ThreadRecord,
        message: QueuedMessage,
        queue: Option<ThreadQueue>,
    ) -> Result<ClaimedTurn, RpcErrorObject> {
        if self.is_workspace_removing(&current.workspace_id) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "cannot send message while workspace {} is being removed",
                    current.workspace_id
                ),
            ));
        }
        if !matches!(
            current.status,
            ThreadStatus::Idle | ThreadStatus::Ready | ThreadStatus::Error { .. }
        ) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "cannot send message while thread {} is in state {:?}",
                    current.id, current.status
                ),
            ));
        }

        let context = self.prepare_send_context(&current).await?;
        let turn_id = next_turn_id();
        let running_status = ThreadStatus::Running {
            turn_id: turn_id.clone(),
        };
        let user_seq = if queue.is_some() {
            // Dequeue and record the prompt together so a restart cannot replay a claimed item.
            Some(
                self.transition_status_with_event_and_broadcast(
                    &current.id,
                    &current.workspace_id,
                    &current.status,
                    running_status.clone(),
                    Some(turn_id.clone()),
                    EventKind::UserMessage,
                    user_message_payload(&message),
                    queue,
                )
                .await
                .map_err(|err| map_store_error(&err))?,
            )
        } else {
            let _barrier = self.projection_barrier.read().await;
            self.store
                .transition_thread_status(&current.id, &current.status, running_status.clone())
                .await
                .map_err(|err| map_store_error(&err))?;
            self.publish_status_and_focus(
                &current.id,
                &current.workspace_id,
                running_status.clone(),
            )
            .await;
            None
        };
        let turn_guard = self.acquire_active_turn_guard();
        self.active_turns.lock().await.insert(
            current.id.clone(),
            ActiveTurnState {
                turn_id: turn_id.clone(),
                phase: TurnPhase::Launching,
                cancel_requested: false,
                launch_done: Arc::new(Notify::new()),
                pending_decisions: VecDeque::new(),
                resolved_approvals: HashSet::new(),
            },
        );
        Ok(ClaimedTurn {
            thread: current,
            turn_id,
            running_status,
            turn_guard,
            context,
            message,
            user_seq,
        })
    }

    async fn finish_launch_cancel_if_requested(
        &self,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        slot: &SessionSlot,
    ) -> bool {
        let _thread_guard = self.lock_thread(&thread.id).await;
        let workspace_removing = self.is_workspace_removing(&thread.workspace_id);
        let cancel_requested = {
            let active = self.active_turns.lock().await;
            active
                .get(&thread.id)
                .is_some_and(|state| state.turn_id == *turn_id && state.cancel_requested)
        };
        if !cancel_requested && !workspace_removing {
            return false;
        }
        if workspace_removing {
            let evicted = {
                let mut guard = slot.write().await;
                guard.take().map(|record| record.session)
            };
            if let Some(session) = evicted {
                close_session_bounded(&thread.id, session).await;
            }
        }
        let _ = self
            .converge_turn_cancelled_locked(&thread.id, &thread.workspace_id, turn_id, None)
            .await;
        true
    }

    async fn ensure_resumed_usage_baseline(
        &self,
        thread: &ThreadRecord,
        provider_session_id: &str,
    ) {
        let already_initialized = {
            let ledger = self
                .usage_ledger
                .lock()
                .expect("usage ledger mutex poisoned");
            ledger.has_thread(&thread.id)
        };
        if already_initialized || thread.provider_session_id.as_deref() != Some(provider_session_id)
        {
            return;
        }

        let mut cursor: Option<EventSeq> = None;
        let mut seeded_from_events = false;
        let mut historical_reports: Vec<UsageReport> = Vec::new();
        loop {
            let Ok(batch) = self
                .store
                .list_thread_events(&thread.id, cursor, USAGE_BASELINE_SCAN_BATCH)
                .await
            else {
                break;
            };
            let count = batch.len();
            for row in batch {
                cursor = Some(row.seq);
                if row.kind != EventKind::UsageReported {
                    continue;
                }
                let Ok(payload) = serde_json::from_str::<Value>(&row.payload_json) else {
                    continue;
                };
                if let Some(event_sid) = payload.get("provider_session_id").and_then(Value::as_str)
                    && event_sid != provider_session_id
                {
                    continue;
                }
                if let Some(usage_val) = payload.get("usage")
                    && let Ok(report) = serde_json::from_value::<UsageReport>(usage_val.clone())
                    && report.scope == UsageScope::Cumulative
                {
                    historical_reports.push(report);
                    seeded_from_events = true;
                }
            }
            if count < USAGE_BASELINE_SCAN_BATCH {
                break;
            }
        }

        let mut ledger = self
            .usage_ledger
            .lock()
            .expect("usage ledger mutex poisoned");
        if ledger.has_thread(&thread.id) {
            return;
        }
        if seeded_from_events {
            for report in &historical_reports {
                ledger.seed_thread_cumulative_report(&thread.id, report);
            }
        } else if thread.total_input_tokens > 0 || thread.total_output_tokens > 0 {
            let input_tokens = thread.total_input_tokens;
            let output_tokens = thread.total_output_tokens;
            ledger.seed_thread_cumulative_baseline(
                &thread.id,
                UsageTotals {
                    input_tokens,
                    output_tokens,
                    total_tokens: input_tokens.saturating_add(output_tokens),
                    ..UsageTotals::default()
                },
            );
        }
    }

    async fn prepare_send_context(
        &self,
        thread: &ThreadRecord,
    ) -> Result<SendContext, RpcErrorObject> {
        let workspace = self
            .store
            .get_workspace(&thread.workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("workspace not found: {}", thread.workspace_id),
                )
            })?;

        let provider = self
            .store
            .get_provider_instance(&thread.provider_instance_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!(
                        "provider_instance not found: {}",
                        thread.provider_instance_id
                    ),
                )
            })?;

        let driver = self.drivers.get(provider.driver_kind).ok_or_else(|| {
            RpcErrorObject::from_kind(
                RpcErrorKind::DriverUnavailable { install_hint: None },
                format!(
                    "agent driver `{}` is not registered in harnd",
                    provider.driver_kind
                ),
            )
        })?;

        let shared_mcp_servers = self.load_project_mcp_servers(&workspace.project_id).await;
        Ok(SendContext {
            workspace,
            provider,
            driver,
            shared_mcp_servers,
        })
    }

    async fn persist_turn_start_events(
        &self,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        running_status: &ThreadStatus,
        message: &QueuedMessage,
        user_seq: Option<EventSeq>,
    ) -> Result<EventSeq, RpcErrorObject> {
        let user_seq = if let Some(seq) = user_seq {
            seq
        } else {
            match self
                .append_and_broadcast_event(
                    &thread.id,
                    &thread.workspace_id,
                    Some(turn_id.clone()),
                    EventKind::UserMessage,
                    user_message_payload(message),
                )
                .await
            {
                Ok(seq) => seq,
                Err(store_err) => {
                    let _thread_guard = self.lock_thread(&thread.id).await;
                    self.cleanup_active_turn(&thread.id, turn_id).await;
                    let _ = self
                        .transition_to_error_and_broadcast(
                            &thread.id,
                            &thread.workspace_id,
                            running_status,
                            "store_error",
                            &store_err.to_string(),
                        )
                        .await;
                    return Err(map_store_error(&store_err));
                }
            }
        };

        if let Err(store_err) = self
            .append_and_broadcast_event(
                &thread.id,
                &thread.workspace_id,
                Some(turn_id.clone()),
                EventKind::TurnStarted,
                json!({ "turn_id": turn_id.as_str() }),
            )
            .await
        {
            let _thread_guard = self.lock_thread(&thread.id).await;
            self.cleanup_active_turn(&thread.id, turn_id).await;
            let _ = self
                .transition_to_error_and_broadcast(
                    &thread.id,
                    &thread.workspace_id,
                    running_status,
                    "store_error",
                    &store_err.to_string(),
                )
                .await;
            return Err(map_store_error(&store_err));
        }

        Ok(user_seq)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "handoff from launch phase to background consumer threads turn identity and guards"
    )]
    async fn promote_turn_to_streaming_and_spawn(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        provider: &ProviderInstanceRecord,
        turn_id: &TurnId,
        slot: SessionSlot,
        session_generation: u64,
        provider_session_id: Option<String>,
        stream: EventStream,
        turn_guard: ActiveTurnCountGuard,
    ) {
        let _thread_guard = self.lock_thread(&thread.id).await;
        let (cancel_requested, launch_done) = {
            let mut active = self.active_turns.lock().await;
            if let Some(state) = active.get_mut(&thread.id)
                && state.turn_id == *turn_id
            {
                state.phase = TurnPhase::Streaming;
                (state.cancel_requested, Some(Arc::clone(&state.launch_done)))
            } else {
                (false, None)
            }
        };
        if cancel_requested {
            let guard = slot.read().await;
            if let Some(record) = guard.as_ref()
                && record.generation == session_generation
            {
                let _ = record.session.cancel_turn(turn_id).await;
            }
        }

        let runtime = Arc::clone(self);
        let thread_id = thread.id.clone();
        let workspace_id = thread.workspace_id.clone();
        let instance_id = provider.id.clone();
        let driver_kind = provider.driver_kind;
        let model_id = (!thread.model_id.trim().is_empty()).then(|| thread.model_id.clone());
        let consumer_turn_id = turn_id.clone();
        let task_turn_id = turn_id.clone();
        let task_thread_id = thread.id.clone();

        // Insert handle while holding `turn_tasks` lock BEFORE waking `launch_done` so both
        // shutdown and workspace teardown always see and drain every spawned consumer.
        let mut tasks = self.turn_tasks.lock().await;
        tasks.retain(|_, (_, existing)| !existing.is_finished());
        let handle = tokio::spawn(async move {
            runtime
                .consume_turn_stream(
                    thread_id,
                    workspace_id,
                    instance_id,
                    driver_kind,
                    model_id,
                    provider_session_id,
                    consumer_turn_id,
                    slot,
                    session_generation,
                    stream,
                    turn_guard,
                )
                .await;
        });
        tasks.insert(task_turn_id, (task_thread_id, handle));
        drop(tasks);

        if let Some(notify) = launch_done {
            notify.notify_waiters();
        }
    }

    pub(crate) async fn thread_resolve_approval(
        self: &Arc<Self>,
        params: ThreadResolveApprovalParams,
    ) -> Result<ThreadResolveApprovalResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let _thread_guard = runtime.lock_thread(&params.thread_id).await;
            let (thread, turn_id, slot, _) = runtime
                .validate_pending_decision_locked(
                    &params.thread_id,
                    &params.approval_id,
                    EventKind::ApprovalRequested,
                )
                .await?;

            {
                let guard = slot.read().await;
                let record = guard.as_ref().ok_or_else(|| {
                    RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        format!("agent session is closed for thread {}", thread.id),
                    )
                })?;
                record
                    .session
                    .resolve_approval(&params.approval_id, params.decision.clone())
                    .await
                    .map_err(|err| map_driver_error(&err))?;
            }

            runtime
                .complete_decision_resolution_locked(
                    &thread,
                    &turn_id,
                    &params.approval_id,
                    EventKind::ApprovalResolved,
                    json!({
                        "approval_id": params.approval_id.as_str(),
                        "decision": params.decision,
                    }),
                )
                .await?;

            Ok(ThreadResolveApprovalResult { ok: true })
        })
        .await
    }

    pub(crate) async fn thread_answer_question(
        self: &Arc<Self>,
        params: ThreadAnswerQuestionParams,
    ) -> Result<ThreadAnswerQuestionResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let _thread_guard = runtime.lock_thread(&params.thread_id).await;
            let (thread, turn_id, slot, secret_ids) = runtime
                .validate_pending_decision_locked(
                    &params.thread_id,
                    &params.approval_id,
                    EventKind::QuestionAsked,
                )
                .await?;

            {
                let guard = slot.read().await;
                let record = guard.as_ref().ok_or_else(|| {
                    RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        format!("agent session is closed for thread {}", thread.id),
                    )
                })?;
                record
                    .session
                    .answer_question(&params.approval_id, params.answers.clone())
                    .await
                    .map_err(|err| map_driver_error(&err))?;
            }

            // Only the provider receives secret values. Storage and subscribers share this payload.
            let mut answers = params.answers;
            for id in secret_ids {
                if let Some(values) = answers.get_mut(&id) {
                    *values = vec!["[REDACTED]".to_owned()];
                }
            }
            runtime
                .complete_decision_resolution_locked(
                    &thread,
                    &turn_id,
                    &params.approval_id,
                    EventKind::QuestionAnswered,
                    json!({
                        "approval_id": params.approval_id.as_str(),
                        "answers": answers,
                    }),
                )
                .await?;

            Ok(ThreadAnswerQuestionResult { ok: true })
        })
        .await
    }

    async fn validate_pending_decision_locked(
        &self,
        thread_id: &ThreadId,
        approval_id: &ApprovalId,
        expected_kind: EventKind,
    ) -> Result<(ThreadRecord, TurnId, SessionSlot, HashSet<String>), RpcErrorObject> {
        let thread = self.load_thread(thread_id).await?;
        let ThreadStatus::NeedsDecision {
            turn_id,
            approval_id: pending_id,
        } = &thread.status
        else {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "thread {} is not awaiting a decision (status={:?})",
                    thread.id, thread.status
                ),
            ));
        };

        if pending_id != approval_id {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "approval_id mismatch for thread {}: expected {}, got {}",
                    thread.id, pending_id, approval_id
                ),
            ));
        }

        let secret_ids = {
            let active = self.active_turns.lock().await;
            let front = active
                .get(thread_id)
                .filter(|state| state.turn_id == *turn_id)
                .and_then(|state| state.pending_decisions.front())
                .filter(|item| item.approval_id == *approval_id)
                .ok_or_else(|| {
                    RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        "missing pending decision metadata",
                    )
                })?;
            if front.event_kind != expected_kind {
                let message = if front.event_kind == EventKind::QuestionAsked {
                    "pending decision is a user question; use thread.answer_question"
                } else {
                    "pending decision is an approval request; use thread.resolve_approval"
                };
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    message,
                ));
            }
            front.secret_ids.clone()
        };

        let slot = self
            .get_existing_session_slot(&thread.id)
            .await
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    format!("no active agent session for thread {}", thread.id),
                )
            })?;
        let turn_id = turn_id.clone();
        Ok((thread, turn_id, slot, secret_ids))
    }

    /// Commits `NeedsDecision -> Running` (and promotes the next queued decision if another
    /// simultaneous server request is waiting), publishes status/focus, and appends the canonical
    /// resolution event before releasing the per-thread lock so reply chronology strictly precedes
    /// any subsequent provider output.
    async fn complete_decision_resolution_locked(
        &self,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        approval_id: &ApprovalId,
        resolved_event_kind: EventKind,
        resolved_payload: Value,
    ) -> Result<(), RpcErrorObject> {
        let next_queued = {
            let mut active = self.active_turns.lock().await;
            if let Some(state) = active.get_mut(&thread.id)
                && state.turn_id == *turn_id
            {
                state.resolved_approvals.insert(approval_id.clone());
                if let Some(pos) = state
                    .pending_decisions
                    .iter()
                    .position(|item| &item.approval_id == approval_id)
                {
                    let _ = state.pending_decisions.remove(pos);
                }
                state.pending_decisions.front().cloned()
            } else {
                None
            }
        };

        let running = ThreadStatus::Running {
            turn_id: turn_id.clone(),
        };
        self.transition_status_with_event_and_broadcast(
            &thread.id,
            &thread.workspace_id,
            &thread.status,
            running.clone(),
            Some(turn_id.clone()),
            resolved_event_kind,
            resolved_payload,
            None,
        )
        .await
        .map_err(|err| map_store_error(&err))?;

        if let Some(next_item) = next_queued {
            let next_status = ThreadStatus::NeedsDecision {
                turn_id: turn_id.clone(),
                approval_id: next_item.approval_id.clone(),
            };
            self.transition_status_with_event_and_broadcast(
                &thread.id,
                &thread.workspace_id,
                &running,
                next_status,
                Some(turn_id.clone()),
                next_item.event_kind,
                next_item.event_payload,
                None,
            )
            .await
            .map_err(|err| map_store_error(&err))?;
        }

        Ok(())
    }

    pub(crate) async fn thread_cancel_turn(
        self: &Arc<Self>,
        params: ThreadCancelTurnParams,
    ) -> Result<ThreadCancelTurnResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let thread_guard = runtime.lock_thread(&params.thread_id).await;
            let thread = runtime.load_thread(&params.thread_id).await?;
            let turn_id = match &thread.status {
                ThreadStatus::Running { turn_id } | ThreadStatus::NeedsDecision { turn_id, .. } => {
                    turn_id.clone()
                }
                _ => {
                    return Err(RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        format!(
                            "cannot cancel turn when thread {} is in state {:?}",
                            thread.id, thread.status
                        ),
                    ));
                }
            };

            runtime
                .pause_queue_locked(&thread.id, &thread.workspace_id)
                .await
                .map_err(|err| map_store_error(&err))?;
            let phase = {
                let mut active = runtime.active_turns.lock().await;
                if let Some(state) = active.get_mut(&thread.id)
                    && state.turn_id == turn_id
                {
                    state.cancel_requested = true;
                    Some(state.phase)
                } else {
                    None
                }
            };

            // While launching, the `thread_send_message` owner checks `cancel_requested` and owns
            // convergence cleanly without detaching the slot or prematurely exposing `Idle`.
            if phase == Some(TurnPhase::Launching) {
                return Ok(ThreadCancelTurnResult { ok: true });
            }

            let maybe_slot = runtime.get_existing_session_slot(&thread.id).await;
            let cancel_outcome = if let Some(slot) = maybe_slot {
                let guard = slot.read().await;
                if let Some(record) = guard.as_ref() {
                    Some((
                        record.generation,
                        record.session.cancel_turn(&turn_id).await,
                    ))
                } else {
                    None
                }
            } else {
                None
            };

            match cancel_outcome {
                Some((_, Ok(()))) => Ok(ThreadCancelTurnResult { ok: true }),
                Some((_, Err(DriverError::UnknownTurn { .. }))) => {
                    // `UnknownTurn` means the provider already finished or queued a terminal event;
                    // preserve the healthy session and let the active consumer stream converge.
                    Ok(ThreadCancelTurnResult { ok: true })
                }
                None | Some((_, Err(DriverError::SessionClosed))) => {
                    // When a Streaming consumer owns this turn, it exclusively owns session close and
                    // terminal convergence so `Idle` is never exposed while the broken process is
                    // still closing or still draining buffered events.
                    if phase == Some(TurnPhase::Streaming) {
                        return Ok(ThreadCancelTurnResult { ok: true });
                    }
                    let evicted = if let Some((generation, _)) = cancel_outcome {
                        runtime
                            .take_session_if_generation(&thread.id, generation)
                            .await
                    } else {
                        None
                    };
                    runtime
                        .converge_turn_cancelled_locked(
                            &thread.id,
                            &thread.workspace_id,
                            &turn_id,
                            None,
                        )
                        .await?;
                    drop(thread_guard);
                    if let Some(old_session) = evicted {
                        close_session_bounded(&thread.id, old_session).await;
                    }
                    Ok(ThreadCancelTurnResult { ok: true })
                }
                Some((_, Err(err))) => Err(map_driver_error(&err)),
            }
        })
        .await
    }

    pub(crate) async fn thread_mark_read(
        self: &Arc<Self>,
        params: ThreadMarkReadParams,
    ) -> Result<ThreadMarkReadResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let _thread_guard = runtime.lock_thread(&params.thread_id).await;
            let thread = runtime.load_thread(&params.thread_id).await?;
            match thread.status {
                ThreadStatus::Idle => Ok(ThreadMarkReadResult { ok: true }),
                ThreadStatus::Ready | ThreadStatus::Error { .. } => {
                    let _barrier = runtime.projection_barrier.read().await;
                    runtime
                        .store
                        .transition_thread_status(&thread.id, &thread.status, ThreadStatus::Idle)
                        .await
                        .map_err(|err| map_store_error(&err))?;
                    runtime
                        .publish_status_and_focus(
                            &thread.id,
                            &thread.workspace_id,
                            ThreadStatus::Idle,
                        )
                        .await;
                    Ok(ThreadMarkReadResult { ok: true })
                }
                ThreadStatus::Running { .. } | ThreadStatus::NeedsDecision { .. } => {
                    Err(RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        format!(
                            "cannot mark thread {} read while active (status={:?})",
                            thread.id, thread.status
                        ),
                    ))
                }
                _ => Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    format!("unsupported status on thread {}", thread.id),
                )),
            }
        })
        .await
    }

    pub(crate) async fn thread_events(
        &self,
        params: ThreadEventsParams,
    ) -> Result<ThreadEventsResult, RpcErrorObject> {
        let _ = self.load_thread(&params.thread_id).await?;
        let limit = params
            .limit
            .map_or(DEFAULT_THREAD_EVENTS_LIMIT, |n| {
                usize::try_from(n).unwrap_or(MAX_THREAD_EVENTS_LIMIT)
            })
            .min(MAX_THREAD_EVENTS_LIMIT);

        let rows = self
            .store
            .list_thread_events(&params.thread_id, params.after_seq, limit)
            .await
            .map_err(|err| map_store_error(&err))?;

        let events = cap_thread_events_by_budget(rows, MAX_THREAD_EVENTS_RESPONSE_BYTES)?;
        Ok(ThreadEventsResult { events })
    }

    // -------------------------------------------------------------------------
    // Internal session & turn stream orchestration
    // -------------------------------------------------------------------------

    async fn load_thread(&self, thread_id: &ThreadId) -> Result<ThreadRecord, RpcErrorObject> {
        self.store
            .get_thread(thread_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("thread not found: {thread_id}"),
                )
            })
    }

    async fn load_project_mcp_servers(
        &self,
        project_id: &harn_protocol::ProjectId,
    ) -> Vec<McpServerSpec> {
        #[derive(Deserialize)]
        struct SharedConfig {
            #[serde(default)]
            mcp_servers: Vec<McpServerSpec>,
        }

        let Ok(Some(project)) = self.store.get_project(project_id).await else {
            return Vec::new();
        };
        serde_json::from_str::<SharedConfig>(&project.shared_config_json)
            .map_or_default(|cfg| cfg.mcp_servers)
    }

    async fn session_slot(&self, thread_id: &ThreadId) -> SessionSlot {
        let mut guard = self.sessions.lock().await;
        Arc::clone(
            guard
                .entry(thread_id.clone())
                .or_insert_with(|| Arc::new(RwLock::new(None))),
        )
    }

    async fn get_existing_session_slot(&self, thread_id: &ThreadId) -> Option<SessionSlot> {
        let guard = self.sessions.lock().await;
        guard.get(thread_id).map(Arc::clone)
    }

    async fn take_session_if_generation(
        &self,
        thread_id: &ThreadId,
        expected_generation: u64,
    ) -> Option<Box<dyn AgentSession>> {
        let slot = self.get_existing_session_slot(thread_id).await?;
        take_slot_if_generation(&slot, expected_generation).await
    }

    fn allocate_session_generation(&self) -> u64 {
        self.next_session_generation.fetch_add(1, Ordering::Relaxed)
    }

    fn acquire_active_turn_guard(&self) -> ActiveTurnCountGuard {
        self.active_turn_count.fetch_add(1, Ordering::AcqRel);
        ActiveTurnCountGuard {
            counter: Arc::clone(&self.active_turn_count),
        }
    }

    async fn cleanup_active_turn(&self, thread_id: &ThreadId, turn_id: &TurnId) {
        let mut active = self.active_turns.lock().await;
        if active
            .get(thread_id)
            .is_some_and(|state| state.turn_id == *turn_id)
            && let Some(removed) = active.remove(thread_id)
        {
            removed.launch_done.notify_waiters();
        }
    }

    async fn install_session(
        self: &Arc<Self>,
        slot: &SessionSlot,
        thread: &ThreadRecord,
        session: Box<dyn AgentSession>,
    ) -> u64 {
        let generation = self.allocate_session_generation();
        let updates = session.model_updates();
        *slot.write().await = Some(SessionRecord {
            generation,
            session,
        });
        if let Some(mut updates) = updates {
            let runtime = Arc::downgrade(self);
            let slot = Arc::downgrade(slot);
            let thread_id = thread.id.clone();
            let workspace_id = thread.workspace_id.clone();
            tokio::spawn(async move {
                updates.mark_changed();
                loop {
                    let closed = updates.changed().await.is_err();
                    let (Some(runtime), Some(slot)) = (runtime.upgrade(), slot.upgrade()) else {
                        break;
                    };
                    let _barrier = runtime.projection_barrier.read().await;
                    let record = slot.read().await;
                    // Eviction can empty the slot before the watch channel closes. Only a
                    // replacement session owns a newer model that we must not clear.
                    if record
                        .as_ref()
                        .is_some_and(|record| record.generation != generation)
                    {
                        break;
                    }
                    let closed = closed || record.is_none();
                    runtime
                        .event_bus
                        .publish(BroadcastMessage::ThreadModelChanged(
                            ThreadModelChangedNotification {
                                thread_id: thread_id.clone(),
                                workspace_id: workspace_id.clone(),
                                model: if closed {
                                    None
                                } else {
                                    updates.borrow_and_update().clone()
                                },
                            },
                        ));
                    if closed {
                        break;
                    }
                }
            });
        }
        generation
    }

    async fn ensure_live_session(
        self: &Arc<Self>,
        slot: &SessionSlot,
        driver: &dyn harn_agent::AgentDriver,
        thread: &ThreadRecord,
        workspace: &WorkspaceRecord,
        provider: &ProviderInstanceRecord,
        shared_mcp_servers: &[McpServerSpec],
    ) -> Result<LaunchedSession, DriverError> {
        {
            let guard = slot.read().await;
            if let Some(record) = guard.as_ref() {
                let existing_sid = record
                    .session
                    .provider_session_id()
                    .map(str::to_owned)
                    .or_else(|| thread.provider_session_id.clone());
                return Ok(LaunchedSession {
                    reused_existing: true,
                    generation: record.generation,
                    provider_session_id: existing_sid,
                });
            }
        }

        let spec = build_session_start_spec(
            thread,
            workspace,
            provider,
            thread.provider_session_id.clone(),
            shared_mcp_servers,
        );
        let session = self.start_session_unless_shutdown(driver, spec).await?;
        let new_sid = session.provider_session_id().map(str::to_owned);
        self.persist_provider_session_id(
            &thread.id,
            thread.provider_session_id.as_deref(),
            new_sid.as_deref(),
        )
        .await;

        if *self.shutdown_rx.borrow() {
            close_session_bounded(&thread.id, session).await;
            return Err(DriverError::SessionClosed);
        }

        let generation = self.install_session(slot, thread, session).await;
        Ok(LaunchedSession {
            reused_existing: false,
            generation,
            provider_session_id: new_sid.or_else(|| thread.provider_session_id.clone()),
        })
    }

    /// Starts an agent session while aborting promptly on daemon shutdown, so neither initial
    /// launch nor stale-session replacement can stall teardown or submit prompts after shutdown.
    async fn start_session_unless_shutdown(
        &self,
        driver: &dyn harn_agent::AgentDriver,
        spec: SessionStartSpec,
    ) -> Result<Box<dyn AgentSession>, DriverError> {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return Err(DriverError::SessionClosed);
        }
        tokio::select! {
            res = driver.start_session(spec) => res,
            _ = shutdown_rx.changed() => Err(DriverError::SessionClosed),
        }
    }

    /// Sends a turn on `slot` while watching `shutdown_rx` so a stalled driver RPC releases the
    /// session slot write lock immediately when daemon shutdown begins.
    async fn send_turn_in_slot_unless_shutdown(
        &self,
        slot: &SessionSlot,
        expected_generation: u64,
        request: TurnRequest,
    ) -> Result<EventStream, DriverError> {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return Err(DriverError::SessionClosed);
        }
        let mut guard = tokio::select! {
            guard = slot.write() => guard,
            _ = shutdown_rx.changed() => return Err(DriverError::SessionClosed),
        };
        if *shutdown_rx.borrow() {
            return Err(DriverError::SessionClosed);
        }
        match guard.as_mut() {
            Some(record) if record.generation == expected_generation => {
                tokio::select! {
                    res = record.session.send_turn(request) => res,
                    _ = shutdown_rx.changed() => Err(DriverError::SessionClosed),
                }
            }
            _ => Err(DriverError::SessionClosed),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal retry helper threads immutable launch context without cloning structs"
    )]
    async fn send_turn_with_stale_session_retry(
        self: &Arc<Self>,
        slot: &SessionSlot,
        launched: LaunchedSession,
        driver: &dyn harn_agent::AgentDriver,
        thread: &ThreadRecord,
        workspace: &WorkspaceRecord,
        provider: &ProviderInstanceRecord,
        shared_mcp_servers: &[McpServerSpec],
        request: TurnRequest,
    ) -> Result<SendTurnOutcome, DriverError> {
        let first_attempt = self
            .send_turn_in_slot_unless_shutdown(slot, launched.generation, request.clone())
            .await;

        match first_attempt {
            Ok(stream) => Ok(SendTurnOutcome::Started {
                stream,
                session_generation: launched.generation,
                provider_session_id: launched.provider_session_id,
            }),
            Err(DriverError::SessionClosed)
                if launched.reused_existing && !*self.shutdown_rx.borrow() =>
            {
                // Idle cached session exited between turns; start a fresh session resuming the
                // persisted provider session ID and retry once.
                if let Some(old_session) = take_slot_if_generation(slot, launched.generation).await
                {
                    close_session_bounded(&thread.id, old_session).await;
                }
                let spec = build_session_start_spec(
                    thread,
                    workspace,
                    provider,
                    launched.provider_session_id.clone(),
                    shared_mcp_servers,
                );
                let fresh_session = self.start_session_unless_shutdown(driver, spec).await?;
                let fresh_sid = fresh_session.provider_session_id().map(str::to_owned);
                self.persist_provider_session_id(
                    &thread.id,
                    launched.provider_session_id.as_deref(),
                    fresh_sid.as_deref(),
                )
                .await;
                if *self.shutdown_rx.borrow() {
                    close_session_bounded(&thread.id, fresh_session).await;
                    return Err(DriverError::SessionClosed);
                }
                let fresh_generation = self.install_session(slot, thread, fresh_session).await;

                // If shutdown, cancel, or workspace removal arrived while replacing the stale
                // session, avoid submitting the prompt to the new session.
                if *self.shutdown_rx.borrow() {
                    if let Some(old) = take_slot_if_generation(slot, fresh_generation).await {
                        close_session_bounded(&thread.id, old).await;
                    }
                    return Err(DriverError::SessionClosed);
                }
                let cancel_requested = self.is_workspace_removing(&thread.workspace_id) || {
                    let active = self.active_turns.lock().await;
                    active
                        .get(&thread.id)
                        .is_some_and(|st| st.turn_id == request.turn_id && st.cancel_requested)
                };
                if cancel_requested {
                    return Ok(SendTurnOutcome::CancelledDuringLaunch);
                }

                let second_attempt = self
                    .send_turn_in_slot_unless_shutdown(slot, fresh_generation, request)
                    .await;
                match second_attempt {
                    Ok(stream) => Ok(SendTurnOutcome::Started {
                        stream,
                        session_generation: fresh_generation,
                        provider_session_id: fresh_sid.or(launched.provider_session_id),
                    }),
                    Err(err) => {
                        if matches!(err, DriverError::SessionClosed)
                            && let Some(old) = take_slot_if_generation(slot, fresh_generation).await
                        {
                            close_session_bounded(&thread.id, old).await;
                        }
                        Err(err)
                    }
                }
            }
            Err(err) => {
                if matches!(err, DriverError::SessionClosed)
                    && let Some(old) = take_slot_if_generation(slot, launched.generation).await
                {
                    close_session_bounded(&thread.id, old).await;
                }
                Err(err)
            }
        }
    }

    async fn persist_provider_session_id(
        &self,
        thread_id: &ThreadId,
        previous_sid: Option<&str>,
        new_sid: Option<&str>,
    ) {
        let Some(sid) = new_sid.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        if previous_sid != Some(sid) {
            if previous_sid.is_some() {
                let mut ledger = self
                    .usage_ledger
                    .lock()
                    .expect("usage ledger mutex poisoned");
                ledger.reset_thread_cumulative_baseline(thread_id);
            }
            if let Err(err) = self
                .store
                .update_thread_provider_session(thread_id, sid)
                .await
            {
                tracing::warn!(
                    thread_id = %thread_id,
                    error = %err,
                    "failed to persist provider_session_id"
                );
            }
        }
    }

    async fn fail_turn_startup(
        &self,
        thread: &ThreadRecord,
        provider: &ProviderInstanceRecord,
        turn_id: &TurnId,
        running_status: &ThreadStatus,
        driver_err: &DriverError,
    ) -> RpcErrorObject {
        let _thread_guard = self.lock_thread(&thread.id).await;
        let (error_code, reset_at_ms) = classify_driver_error_code(driver_err);
        if matches!(driver_err, DriverError::RateLimited { .. }) {
            self.mark_provider_rate_limited(&provider.id, provider.driver_kind, reset_at_ms)
                .await;
        }
        if matches!(
            driver_err,
            DriverError::CliNotInstalled { .. } | DriverError::Unauthenticated { .. }
        ) {
            self.health_cache.invalidate_instance(&provider.id);
        }
        let message = driver_err.to_string();
        self.cleanup_active_turn(&thread.id, turn_id).await;
        let _ = self
            .transition_status_with_event_and_broadcast(
                &thread.id,
                &thread.workspace_id,
                running_status,
                ThreadStatus::Error {
                    code: error_code.to_owned(),
                    message: message.clone(),
                },
                Some(turn_id.clone()),
                EventKind::Error,
                json!({
                    "code": error_code,
                    "message": message,
                    "reset_at_ms": reset_at_ms,
                    "transient": false,
                }),
                None,
            )
            .await;
        map_driver_error(driver_err)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "background stream consumer receives owned turn identity and guards across spawn boundary"
    )]
    async fn consume_turn_stream(
        self: Arc<Self>,
        thread_id: ThreadId,
        workspace_id: WorkspaceId,
        instance_id: ProviderInstanceId,
        driver_kind: DriverKind,
        model_id: Option<String>,
        provider_session_id: Option<String>,
        turn_id: TurnId,
        slot: SessionSlot,
        session_generation: u64,
        mut stream: EventStream,
        turn_guard: ActiveTurnCountGuard,
    ) {
        let mut shutdown_rx = self.shutdown_rx.clone();
        let mut terminal_reached = false;
        let mut next_launch = None;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let next_item = tokio::select! {
                item = next_stream_item(&mut stream) => item,
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
            };

            match next_item {
                Some(Ok(event)) => {
                    let ctx = TurnEventContext {
                        thread_id: &thread_id,
                        workspace_id: &workspace_id,
                        instance_id: &instance_id,
                        driver_kind,
                        model_id: model_id.as_deref(),
                        provider_session_id: provider_session_id.as_deref(),
                        turn_id: &turn_id,
                    };
                    let _thread_guard = self.lock_thread(&thread_id).await;
                    let completed = matches!(&event, DriverEvent::TurnCompleted { .. });
                    if self.handle_driver_event_locked(&ctx, event).await {
                        if completed && !*shutdown_rx.borrow() {
                            next_launch = self
                                .claim_after_success_locked(&thread_id, &workspace_id)
                                .await;
                        }
                        terminal_reached = true;
                        break;
                    }
                }
                Some(Err(driver_err)) => {
                    terminal_reached = true;
                    let ctx = TurnEventContext {
                        thread_id: &thread_id,
                        workspace_id: &workspace_id,
                        instance_id: &instance_id,
                        driver_kind,
                        model_id: model_id.as_deref(),
                        provider_session_id: provider_session_id.as_deref(),
                        turn_id: &turn_id,
                    };
                    self.handle_stream_error(&ctx, &slot, session_generation, driver_err)
                        .await;
                    break;
                }
                None => break,
            }
        }

        if !terminal_reached && !*shutdown_rx.borrow() {
            // Unexpected premature EOF without terminal event: evict and close the broken session
            // BEFORE exposing `Error` / `Idle` so retries start a clean resumed session.
            if let Some(old_session) = take_slot_if_generation(&slot, session_generation).await {
                close_session_bounded(&thread_id, old_session).await;
            }
            let _thread_guard = self.lock_thread(&thread_id).await;
            let cancel_requested = {
                let active = self.active_turns.lock().await;
                active
                    .get(&thread_id)
                    .is_some_and(|state| state.turn_id == turn_id && state.cancel_requested)
            };
            if cancel_requested {
                let _ = self
                    .converge_turn_cancelled_locked(&thread_id, &workspace_id, &turn_id, None)
                    .await;
            } else {
                self.converge_turn_error_locked(
                    &thread_id,
                    &workspace_id,
                    &turn_id,
                    "driver_crashed",
                    "agent session stream ended before turn completed",
                    None,
                    None,
                )
                .await;
            }
        }

        drop(stream);
        drop(turn_guard);
        if let Some(claim) = next_launch {
            if *shutdown_rx.borrow() {
                let _thread_guard = self.lock_thread(&thread_id).await;
                self.cleanup_active_turn(&thread_id, &claim.turn_id).await;
            } else if let Err(err) = self.launch_turn(claim).await {
                tracing::warn!(%thread_id, error = ?err, "queued turn failed to launch");
            }
        } else {
            let _thread_guard = self.lock_thread(&thread_id).await;
            self.cleanup_active_turn(&thread_id, &turn_id).await;
        }
    }

    /// Processes a single normalized [`DriverEvent`] while holding `thread_lock`, returning `true`
    /// if a terminal turn boundary was handled (or the turn is no longer active).
    async fn handle_driver_event_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        event: DriverEvent,
    ) -> bool {
        let is_owner = {
            let active = self.active_turns.lock().await;
            active
                .get(ctx.thread_id)
                .is_some_and(|state| state.turn_id == *ctx.turn_id)
        };
        if !is_owner {
            return true;
        }
        // A resumed provider session can replay a prior turn's plan.
        if matches!(&event, DriverEvent::PlanUpdated { turn_id, .. } if turn_id != ctx.turn_id) {
            return false;
        }
        if let Some((kind, payload)) = map_content_driver_event(&event) {
            let _ = self
                .append_and_broadcast_event(
                    ctx.thread_id,
                    ctx.workspace_id,
                    Some(ctx.turn_id.clone()),
                    kind,
                    payload,
                )
                .await;
            return false;
        }

        match event {
            DriverEvent::TurnStarted {
                provider_turn_id, ..
            } => {
                tracing::trace!(thread_id = %ctx.thread_id, turn_id = %ctx.turn_id, ?provider_turn_id, "driver acknowledged turn start");
                false
            }
            DriverEvent::TurnDiffUpdated { diff, .. } => {
                tracing::debug!(thread_id = %ctx.thread_id, turn_id = %ctx.turn_id, diff_bytes = diff.len(), "received turn diff update");
                false
            }
            DriverEvent::ApprovalRequested {
                auto_review,
                approval_id,
                tool_call_id,
                action,
                options,
                ..
            } => {
                self.handle_approval_requested_locked(
                    ctx,
                    auto_review,
                    approval_id,
                    tool_call_id,
                    action,
                    options,
                )
                .await;
                false
            }
            DriverEvent::ApprovalResolved { approval_id, .. } => {
                self.handle_provider_approval_resolved_locked(ctx, approval_id)
                    .await;
                false
            }
            DriverEvent::QuestionAsked {
                approval_id,
                tool_call_id,
                is_blocking,
                questions,
                ..
            } => {
                self.handle_question_asked_locked(
                    ctx,
                    approval_id,
                    tool_call_id,
                    is_blocking,
                    questions,
                )
                .await;
                false
            }
            DriverEvent::UsageReported { usage, .. } => {
                self.handle_usage_reported(ctx, usage).await;
                false
            }
            DriverEvent::QuotaUpdated { snapshot } => {
                self.record_quota_snapshot(
                    ctx.instance_id,
                    ctx.driver_kind,
                    snapshot,
                    QuotaUpdateMode::SparseMerge,
                    QuotaCommitOrder::LiveStreamPush,
                    None,
                )
                .await;
                false
            }
            DriverEvent::TurnCompleted { .. }
            | DriverEvent::TurnInterrupted { .. }
            | DriverEvent::TurnFailed { .. } => {
                self.handle_terminal_driver_event_locked(ctx, event).await;
                true
            }
            _ => {
                tracing::debug!(thread_id = %ctx.thread_id, "ignoring forward-compatible DriverEvent variant");
                false
            }
        }
    }

    async fn handle_terminal_driver_event_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        event: DriverEvent,
    ) {
        match event {
            DriverEvent::TurnCompleted { duration_ms, .. } => {
                self.handle_turn_completed_locked(ctx, duration_ms).await;
            }
            DriverEvent::TurnInterrupted { duration_ms, .. } => {
                let _ = self
                    .converge_turn_cancelled_locked(
                        ctx.thread_id,
                        ctx.workspace_id,
                        ctx.turn_id,
                        duration_ms,
                    )
                    .await;
            }
            DriverEvent::TurnFailed { failure, .. } => {
                self.handle_turn_failed_locked(ctx, failure).await;
            }
            _ => {}
        }
    }

    async fn handle_turn_completed_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        duration_ms: Option<u64>,
    ) {
        let Ok(Some(current)) = self.store.get_thread(ctx.thread_id).await else {
            return;
        };
        let running_from = match &current.status {
            ThreadStatus::Running { turn_id: cur } if cur == ctx.turn_id => Some(current.status),
            ThreadStatus::NeedsDecision { turn_id: cur, .. } if cur == ctx.turn_id => {
                // Rare provider sequence where turn completed without an explicit resolve echo.
                // Hold the read barrier across this DB status change so concurrent projection
                // snapshots never observe `NeedsDecision` paired with post-transition focus counts,
                // then drop it before `transition_status_with_event_and_broadcast` acquires its own.
                let running = ThreadStatus::Running {
                    turn_id: ctx.turn_id.clone(),
                };
                let _barrier = self.projection_barrier.read().await;
                self.store
                    .transition_thread_status(ctx.thread_id, &current.status, running.clone())
                    .await
                    .is_ok()
                    .then_some(running)
            }
            _ => None,
        };
        if let Some(expected) = running_from {
            let _ = self
                .transition_status_with_event_and_broadcast(
                    ctx.thread_id,
                    ctx.workspace_id,
                    &expected,
                    ThreadStatus::Ready,
                    Some(ctx.turn_id.clone()),
                    EventKind::TurnCompleted,
                    json!({
                        "turn_id": ctx.turn_id.as_str(),
                        "duration_ms": duration_ms,
                    }),
                    None,
                )
                .await;
            self.cleanup_active_turn(ctx.thread_id, ctx.turn_id).await;
        }
    }

    async fn handle_turn_failed_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        failure: harn_agent::TurnFailure,
    ) {
        let (code, reset_at_ms) = classify_turn_failure(&failure);
        if matches!(failure.kind, TurnFailureKind::RateLimited { .. }) {
            self.mark_provider_rate_limited(ctx.instance_id, ctx.driver_kind, reset_at_ms)
                .await;
        }
        if matches!(failure.kind, TurnFailureKind::Unauthorized { .. }) {
            self.health_cache.invalidate_instance(ctx.instance_id);
        }
        self.converge_turn_error_locked(
            ctx.thread_id,
            ctx.workspace_id,
            ctx.turn_id,
            &code,
            &failure.message,
            failure.additional_details.as_deref(),
            reset_at_ms,
        )
        .await;
    }

    async fn enqueue_blocking_decision_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        item: PendingDecisionItem,
    ) {
        let is_new_front = {
            let mut active = self.active_turns.lock().await;
            if let Some(state) = active.get_mut(ctx.thread_id)
                && state.turn_id == *ctx.turn_id
            {
                let was_empty = state.pending_decisions.is_empty();
                state.pending_decisions.push_back(item.clone());
                was_empty
            } else {
                true
            }
        };

        if !is_new_front {
            return;
        }

        let expected = ThreadStatus::Running {
            turn_id: ctx.turn_id.clone(),
        };
        let next = ThreadStatus::NeedsDecision {
            turn_id: ctx.turn_id.clone(),
            approval_id: item.approval_id.clone(),
        };
        if let Err(err) = self
            .transition_status_with_event_and_broadcast(
                ctx.thread_id,
                ctx.workspace_id,
                &expected,
                next,
                Some(ctx.turn_id.clone()),
                item.event_kind,
                item.event_payload,
                None,
            )
            .await
        {
            tracing::warn!(
                thread_id = %ctx.thread_id,
                error = %err,
                "failed to transition thread to needs_decision on blocking decision"
            );
        }
    }

    async fn handle_approval_requested_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        auto_review: Option<harn_protocol::ToolAutoReview>,
        approval_id: ApprovalId,
        tool_call_id: Option<String>,
        action: harn_protocol::ApprovalAction,
        options: Vec<harn_protocol::ApprovalOption>,
    ) {
        let mut payload = json!({
            "approval_id": approval_id.as_str(),
            "tool_call_id": tool_call_id,
            "action": action,
            "options": options,
        });
        if let Some(review) = auto_review {
            payload["auto_review"] = json!(review);
        }
        let item = PendingDecisionItem {
            approval_id,
            secret_ids: HashSet::new(),
            event_kind: EventKind::ApprovalRequested,
            event_payload: payload,
        };
        self.enqueue_blocking_decision_locked(ctx, item).await;
    }

    async fn handle_provider_approval_resolved_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        approval_id: ApprovalId,
    ) {
        let (already_resolved_via_rpc, was_front, next_queued) = {
            let mut active = self.active_turns.lock().await;
            if let Some(state) = active.get_mut(ctx.thread_id) {
                if state.resolved_approvals.remove(&approval_id) {
                    (true, false, None)
                } else {
                    let pos = state
                        .pending_decisions
                        .iter()
                        .position(|item| item.approval_id == approval_id);
                    if let Some(idx) = pos {
                        let _ = state.pending_decisions.remove(idx);
                    }
                    let was_front = pos == Some(0);
                    let next = if was_front {
                        state.pending_decisions.front().cloned()
                    } else {
                        None
                    };
                    (false, was_front, next)
                }
            } else {
                (false, true, None)
            }
        };
        if already_resolved_via_rpc {
            return;
        }

        if was_front {
            let expected = ThreadStatus::NeedsDecision {
                turn_id: ctx.turn_id.clone(),
                approval_id: approval_id.clone(),
            };
            let running = ThreadStatus::Running {
                turn_id: ctx.turn_id.clone(),
            };
            if self
                .transition_status_with_event_and_broadcast(
                    ctx.thread_id,
                    ctx.workspace_id,
                    &expected,
                    running.clone(),
                    Some(ctx.turn_id.clone()),
                    EventKind::ApprovalResolved,
                    json!({
                        "approval_id": approval_id.as_str(),
                        "resolved_by_provider": true,
                    }),
                    None,
                )
                .await
                .is_ok()
                && let Some(next_item) = next_queued
            {
                let next_status = ThreadStatus::NeedsDecision {
                    turn_id: ctx.turn_id.clone(),
                    approval_id: next_item.approval_id.clone(),
                };
                let _ = self
                    .transition_status_with_event_and_broadcast(
                        ctx.thread_id,
                        ctx.workspace_id,
                        &running,
                        next_status,
                        Some(ctx.turn_id.clone()),
                        next_item.event_kind,
                        next_item.event_payload,
                        None,
                    )
                    .await;
            }
        }
    }

    async fn handle_question_asked_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        approval_id: ApprovalId,
        tool_call_id: Option<String>,
        is_blocking: bool,
        questions: Vec<harn_protocol::QuestionItem>,
    ) {
        let payload = json!({
            "approval_id": approval_id.as_str(),
            "tool_call_id": tool_call_id,
            "is_blocking": is_blocking,
            "questions": questions,
        });

        if !is_blocking {
            let _ = self
                .append_and_broadcast_event(
                    ctx.thread_id,
                    ctx.workspace_id,
                    Some(ctx.turn_id.clone()),
                    EventKind::QuestionAsked,
                    payload,
                )
                .await;
            return;
        }

        let item = PendingDecisionItem {
            approval_id,
            secret_ids: questions
                .into_iter()
                .filter(|question| question.is_secret)
                .map(|question| question.id)
                .collect(),
            event_kind: EventKind::QuestionAsked,
            event_payload: payload,
        };
        self.enqueue_blocking_decision_locked(ctx, item).await;
    }

    async fn handle_usage_reported(
        &self,
        ctx: &TurnEventContext<'_>,
        usage: harn_protocol::UsageReport,
    ) {
        let delta = {
            let mut ledger = self
                .usage_ledger
                .lock()
                .expect("usage ledger mutex poisoned");
            ledger.record_usage(ctx.instance_id, ctx.thread_id, ctx.model_id, &usage)
        };
        let payload = json!({
            "provider_session_id": ctx.provider_session_id,
            "usage": usage,
            "delta_input_tokens": delta.input_tokens,
            "delta_output_tokens": delta.output_tokens,
        });
        let created_at_ms = now_unix_ms();
        let Ok(new_event) = NewEvent::from_payload(
            ctx.thread_id.clone(),
            Some(ctx.turn_id.clone()),
            EventKind::UsageReported,
            &payload,
            created_at_ms,
        ) else {
            return;
        };

        let _order_guard = self.event_append_lock.lock().await;
        match self
            .store
            .record_thread_usage_with_event(
                ctx.thread_id,
                delta.input_tokens,
                delta.output_tokens,
                new_event,
            )
            .await
        {
            Ok(seq) => {
                self.event_bus.publish_event(EventAppendedNotification {
                    seq,
                    thread_id: ctx.thread_id.clone(),
                    workspace_id: ctx.workspace_id.clone(),
                    turn_id: Some(ctx.turn_id.clone()),
                    kind: EventKind::UsageReported,
                    payload,
                    created_at_ms,
                });
            }
            Err(err) => {
                tracing::warn!(
                    thread_id = %ctx.thread_id,
                    error = %err,
                    "failed to atomically persist thread token usage and event"
                );
            }
        }
    }

    async fn handle_stream_error(
        &self,
        ctx: &TurnEventContext<'_>,
        slot: &SessionSlot,
        session_generation: u64,
        driver_err: DriverError,
    ) {
        // Because any stream `Err` ends turn consumption, always evict and close this session
        // generation BEFORE exposing `Error`/`Idle` so a subsequent retry never hits a stranded
        // `active_turn` inside the cached driver actor.
        if let Some(old_session) = take_slot_if_generation(slot, session_generation).await {
            close_session_bounded(ctx.thread_id, old_session).await;
        }

        let _thread_guard = self.lock_thread(ctx.thread_id).await;
        let (code, reset_at_ms) = classify_driver_error_code(&driver_err);
        if matches!(driver_err, DriverError::RateLimited { .. }) {
            self.mark_provider_rate_limited(ctx.instance_id, ctx.driver_kind, reset_at_ms)
                .await;
        }
        if matches!(
            driver_err,
            DriverError::CliNotInstalled { .. } | DriverError::Unauthenticated { .. }
        ) {
            self.health_cache.invalidate_instance(ctx.instance_id);
        }
        let cancel_requested = {
            let active = self.active_turns.lock().await;
            active
                .get(ctx.thread_id)
                .is_some_and(|state| state.turn_id == *ctx.turn_id && state.cancel_requested)
        };
        if cancel_requested {
            let _ = self
                .converge_turn_cancelled_locked(ctx.thread_id, ctx.workspace_id, ctx.turn_id, None)
                .await;
            return;
        }

        self.converge_turn_error_locked(
            ctx.thread_id,
            ctx.workspace_id,
            ctx.turn_id,
            code,
            &driver_err.to_string(),
            None,
            reset_at_ms,
        )
        .await;
    }

    async fn converge_turn_cancelled_locked(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        duration_ms: Option<u64>,
    ) -> Result<(), RpcErrorObject> {
        let Some(current) = self
            .store
            .get_thread(thread_id)
            .await
            .map_err(|err| map_store_error(&err))?
        else {
            return Ok(());
        };
        let matches_turn = matches!(
            &current.status,
            ThreadStatus::Running { turn_id: cur } | ThreadStatus::NeedsDecision { turn_id: cur, .. }
                if cur == turn_id
        );
        if !matches_turn {
            return Ok(());
        }

        // Atomically commit `-> Idle` + `TurnCancelled` in one SQLite transaction, then broadcast.
        if let Err(err) = self
            .transition_status_with_event_and_broadcast(
                thread_id,
                workspace_id,
                &current.status,
                ThreadStatus::Idle,
                Some(turn_id.clone()),
                EventKind::TurnCancelled,
                json!({
                    "turn_id": turn_id.as_str(),
                    "duration_ms": duration_ms,
                }),
                None,
            )
            .await
            && !matches!(err, StoreError::InvalidStateTransition { .. })
        {
            return Err(map_store_error(&err));
        }
        self.cleanup_active_turn(thread_id, turn_id).await;
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "error convergence records structured diagnostics and broadcasts status change"
    )]
    async fn converge_turn_error_locked(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        code: &str,
        message: &str,
        additional_details: Option<&str>,
        reset_at_ms: Option<i64>,
    ) {
        let Ok(Some(current)) = self.store.get_thread(thread_id).await else {
            return;
        };
        let matches_turn = matches!(
            &current.status,
            ThreadStatus::Running { turn_id: cur } | ThreadStatus::NeedsDecision { turn_id: cur, .. }
                if cur == turn_id
        );
        if !matches_turn {
            return;
        }

        let _ = self
            .transition_status_with_event_and_broadcast(
                thread_id,
                workspace_id,
                &current.status,
                ThreadStatus::Error {
                    code: code.to_owned(),
                    message: message.to_owned(),
                },
                Some(turn_id.clone()),
                EventKind::Error,
                json!({
                    "code": code,
                    "message": message,
                    "additional_details": additional_details,
                    "reset_at_ms": reset_at_ms,
                    "transient": false,
                }),
                None,
            )
            .await;
        self.cleanup_active_turn(thread_id, turn_id).await;
    }

    async fn transition_to_error_and_broadcast(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        expected: &ThreadStatus,
        code: &str,
        message: &str,
    ) -> Result<(), StoreError> {
        let next = ThreadStatus::Error {
            code: code.to_owned(),
            message: message.to_owned(),
        };
        self.pause_queue_locked(thread_id, workspace_id).await?;
        let _barrier = self.projection_barrier.read().await;
        self.store
            .transition_thread_status(thread_id, expected, next.clone())
            .await?;
        self.publish_status_and_focus(thread_id, workspace_id, next)
            .await;
        Ok(())
    }

    /// Atomically transitions thread status and appends its canonical event within a single SQLite
    /// transaction under `projection_barrier.read()` + `event_append_lock`, then publishes status,
    /// focus counts, and the appended event.
    #[expect(
        clippy::too_many_arguments,
        reason = "atomic status+event commit combines CAS target, event metadata, and broadcast routing"
    )]
    async fn transition_status_with_event_and_broadcast(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        expected: &ThreadStatus,
        next: ThreadStatus,
        turn_id: Option<TurnId>,
        kind: EventKind,
        payload: Value,
        queue: Option<ThreadQueue>,
    ) -> Result<EventSeq, StoreError> {
        let queue = if matches!(next, ThreadStatus::Error { .. } | ThreadStatus::Idle) {
            self.queue_to_pause(thread_id).await?
        } else {
            queue
        };
        let created_at_ms = now_unix_ms();
        let new_event = NewEvent::from_payload(
            thread_id.clone(),
            turn_id.clone(),
            kind,
            &payload,
            created_at_ms,
        )?;

        let _barrier = self.projection_barrier.read().await;
        let _order_guard = self.event_append_lock.lock().await;
        let seq = self
            .store
            .transition_thread_status_with_event(
                thread_id,
                expected,
                next.clone(),
                new_event,
                queue.clone(),
            )
            .await?;
        if let Some(queue) = queue {
            self.publish_queue(thread_id, workspace_id, queue);
        }
        self.publish_status_and_focus(thread_id, workspace_id, next)
            .await;
        self.event_bus.publish_event(EventAppendedNotification {
            seq,
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id,
            kind,
            payload,
            created_at_ms,
        });
        Ok(seq)
    }

    async fn append_and_broadcast_event(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: Option<TurnId>,
        kind: EventKind,
        payload: Value,
    ) -> Result<EventSeq, StoreError> {
        let created_at_ms = now_unix_ms();
        let new_event = NewEvent::from_payload(
            thread_id.clone(),
            turn_id.clone(),
            kind,
            &payload,
            created_at_ms,
        )?;

        // Hold `event_append_lock` across DB commit + broadcast send so `EventAppended` frames
        // always enter the broadcast ring in strictly ascending global `EventSeq` order.
        let _order_guard = self.event_append_lock.lock().await;
        let seq = self.store.append_event(new_event).await?;
        self.event_bus.publish_event(EventAppendedNotification {
            seq,
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id,
            kind,
            payload,
            created_at_ms,
        });
        Ok(seq)
    }

    async fn publish_status_and_focus(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        status: ThreadStatus,
    ) {
        self.event_bus
            .publish_thread_status(ThreadStatusChangedNotification {
                thread_id: thread_id.clone(),
                workspace_id: workspace_id.clone(),
                status,
            });
        let _focus_guard = self.focus_publish_lock.lock().await;
        match self.store.focus_counts().await {
            Ok(counts) => self.event_bus.publish_focus_counts(counts),
            Err(err) => {
                tracing::warn!(error = %err, "failed to recompute focus_counts after status change");
            }
        }
    }

    fn current_quota_snapshot(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> Option<(QuotaSnapshot, i64)> {
        let tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        tracker
            .get(instance_id)
            .and_then(|entry| Some((entry.snapshot()?.clone(), entry.updated_at_ms()?)))
    }

    async fn record_quota_snapshot(
        &self,
        instance_id: &ProviderInstanceId,
        driver_kind: DriverKind,
        snapshot: QuotaSnapshot,
        mode: QuotaUpdateMode,
        order: QuotaCommitOrder,
        flight: Option<&ProbeFlightToken>,
    ) -> Option<(QuotaSnapshot, i64)> {
        let mut accepted_tickets = self.quota_update_lock.lock().await;
        // Acquire the projection read barrier BEFORE deciding singleflight/ticket ownership so
        // an invalidation or newer force-refresh arriving while waiting on a resync snapshot
        // still vetoes this commit immediately before mutating the tracker.
        let _barrier = self.projection_barrier.read().await;
        if let Some(flight) = flight
            && !flight.is_current()
        {
            return self.current_quota_snapshot(instance_id);
        }

        let ticket = match order {
            QuotaCommitOrder::RequestTicket(ticket) => ticket,
            QuotaCommitOrder::LiveStreamPush => self.allocate_quota_ticket(),
        };
        let last_accepted = accepted_tickets.get(instance_id).copied().unwrap_or(0);
        if ticket < last_accepted {
            return self.current_quota_snapshot(instance_id);
        }

        let now_ms = now_unix_ms();
        let (effective_snapshot, effective_ts, should_persist) = {
            let mut tracker = self
                .quota_tracker
                .lock()
                .expect("quota tracker mutex poisoned");
            let prev = tracker
                .get(instance_id)
                .and_then(|entry| Some((entry.snapshot()?.clone(), entry.updated_at_ms()?)));
            if let Some((prev_snap, prev_ts)) = prev
                && now_ms < prev_ts
            {
                (prev_snap, prev_ts, false)
            } else {
                let entry = match mode {
                    QuotaUpdateMode::Replace => tracker.replace_snapshot(
                        instance_id.clone(),
                        driver_kind,
                        snapshot.clone(),
                        now_ms,
                    ),
                    QuotaUpdateMode::SparseMerge => tracker.merge_snapshot(
                        instance_id.clone(),
                        driver_kind,
                        snapshot.clone(),
                        now_ms,
                    ),
                };
                let merged = entry.snapshot().cloned().unwrap_or(snapshot);
                let ts = entry.updated_at_ms().unwrap_or(now_ms);
                (merged, ts, true)
            }
        };

        if should_persist {
            accepted_tickets.insert(instance_id.clone(), ticket);
            if let Ok(json_str) = serde_json::to_string(&effective_snapshot)
                && let Err(err) = self
                    .store
                    .update_provider_quota(instance_id, json_str, effective_ts)
                    .await
            {
                tracing::warn!(
                    instance_id = %instance_id,
                    error = %err,
                    "failed to persist updated provider quota snapshot"
                );
            }
            self.event_bus
                .publish_quota_updated(QuotaUpdatedNotification {
                    provider_instance_id: instance_id.clone(),
                    quota_snapshot: effective_snapshot.clone(),
                    updated_at_ms: effective_ts,
                });
        }

        Some((effective_snapshot, effective_ts))
    }

    async fn mark_provider_rate_limited(
        &self,
        instance_id: &ProviderInstanceId,
        driver_kind: DriverKind,
        reset_at_ms: Option<i64>,
    ) {
        let mut accepted_tickets = self.quota_update_lock.lock().await;
        let ticket = self.allocate_quota_ticket();
        accepted_tickets.insert(instance_id.clone(), ticket);
        let mut tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        tracker.mark_rate_limited(instance_id.clone(), driver_kind, reset_at_ms, now_unix_ms());
    }
}

/// Maps a persistent [`StoreError`] to a §4.4 structured JSON-RPC error object.
#[must_use]
pub fn map_store_error(err: &StoreError) -> RpcErrorObject {
    match err {
        StoreError::NotFound { .. } => {
            RpcErrorObject::from_kind(RpcErrorKind::NotFound, err.to_string())
        }
        StoreError::InvalidStateTransition { .. } => {
            RpcErrorObject::from_kind(RpcErrorKind::InvalidStateTransition, err.to_string())
        }
        _ => RpcErrorObject::internal_error(err.to_string()),
    }
}

/// Maps a [`DriverError`] into a §4.4 structured JSON-RPC error object.
#[must_use]
pub fn map_driver_error(err: &DriverError) -> RpcErrorObject {
    match err {
        DriverError::CliNotInstalled { install_hint, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::DriverUnavailable {
                install_hint: install_hint.clone(),
            },
            err.to_string(),
        ),
        DriverError::Unauthenticated { login_hint, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::DriverUnavailable {
                install_hint: login_hint.clone(),
            },
            err.to_string(),
        ),
        DriverError::RateLimited { reset_at_ms, .. } => RpcErrorObject::from_kind(
            RpcErrorKind::RateLimited {
                reset_at_ms: *reset_at_ms,
            },
            err.to_string(),
        ),
        DriverError::InvalidApproval { .. } | DriverError::UnknownTurn { .. } => {
            RpcErrorObject::from_kind(RpcErrorKind::InvalidStateTransition, err.to_string())
        }
        DriverError::UnsupportedPermissionMode { .. } => {
            RpcErrorObject::invalid_params(err.to_string())
        }
        _ => RpcErrorObject::internal_error(err.to_string()),
    }
}

pub(crate) fn map_create_error(err: &StoreError, entity: &'static str) -> RpcErrorObject {
    match err {
        StoreError::ConstraintViolation { message } => {
            RpcErrorObject::invalid_params(format!("cannot create {entity}: {message}"))
        }
        other => map_store_error(other),
    }
}

fn classify_driver_error_code(err: &DriverError) -> (&'static str, Option<i64>) {
    match err {
        DriverError::CliNotInstalled { .. } | DriverError::Unauthenticated { .. } => {
            ("driver_unavailable", None)
        }
        DriverError::RateLimited { reset_at_ms, .. } => ("rate_limited", *reset_at_ms),
        DriverError::ContextWindowExceeded { .. } => ("context_window_exceeded", None),
        DriverError::SessionClosed => ("driver_crashed", None),
        _ => ("driver_error", None),
    }
}

fn classify_turn_failure(failure: &TurnFailure) -> (String, Option<i64>) {
    match &failure.kind {
        TurnFailureKind::RateLimited { reset_at_ms } => ("rate_limited".to_owned(), *reset_at_ms),
        TurnFailureKind::Unauthorized { .. } => ("driver_unavailable".to_owned(), None),
        TurnFailureKind::ContextWindowExceeded => ("context_window_exceeded".to_owned(), None),
        TurnFailureKind::ServerOverloaded => ("server_overloaded".to_owned(), None),
        TurnFailureKind::SandboxError => ("sandbox_error".to_owned(), None),
        TurnFailureKind::ConnectionFailed { .. } => ("connection_failed".to_owned(), None),
        TurnFailureKind::Other { raw_code } => (
            raw_code
                .clone()
                .filter(|code| !code.trim().is_empty())
                .unwrap_or_else(|| "driver_error".to_owned()),
            None,
        ),
        _ => ("driver_error".to_owned(), None),
    }
}

fn build_session_start_spec(
    thread: &ThreadRecord,
    workspace: &WorkspaceRecord,
    provider: &ProviderInstanceRecord,
    existing_session_id: Option<String>,
    shared_mcp_servers: &[McpServerSpec],
) -> SessionStartSpec {
    let model_id = (!thread.model_id.trim().is_empty()).then(|| thread.model_id.clone());
    SessionStartSpec {
        thread_id: thread.id.clone(),
        workspace_path: PathBuf::from(&workspace.path),
        model_id,
        permission_mode: thread.permission_mode.clone(),
        isolated_home_dir: provider.isolated_home_dir.as_deref().map(PathBuf::from),
        acp_registry_id: provider.acp_registry_id.clone(),
        system_prompt_append: provider.system_prompt_append.clone(),
        existing_session_id,
        shared_mcp_servers: shared_mcp_servers.to_vec(),
        sandbox_scope: SandboxLaunchPolicy::Direct,
    }
}

async fn next_stream_item(stream: &mut EventStream) -> Option<Result<DriverEvent, DriverError>> {
    std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

pub(crate) fn validate_existing_directory(
    raw: &str,
    field: &'static str,
) -> Result<PathBuf, RpcErrorObject> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RpcErrorObject::invalid_params(format!(
            "{field} must not be empty"
        )));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(RpcErrorObject::invalid_params(format!(
            "{field} must be an absolute path: {trimmed}"
        )));
    }
    let meta = fs::metadata(path).map_err(|err| {
        RpcErrorObject::invalid_params(format!("{field} is not accessible ({trimmed}): {err}"))
    })?;
    if !meta.is_dir() {
        return Err(RpcErrorObject::invalid_params(format!(
            "{field} must be an existing directory: {trimmed}"
        )));
    }
    fs::canonicalize(path).map_err(|err| {
        RpcErrorObject::invalid_params(format!("failed to canonicalize {field} ({trimmed}): {err}"))
    })
}

fn prepare_custom_account_home(raw: &str) -> Result<PathBuf, RpcErrorObject> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RpcErrorObject::invalid_params(
            "custom isolated home path must not be empty",
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(RpcErrorObject::invalid_params(format!(
            "custom isolated home path must be an absolute path: {trimmed}"
        )));
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RpcErrorObject::invalid_params(
                    "custom isolated home path must not be a symlink",
                ));
            }
            if !meta.is_dir() {
                return Err(RpcErrorObject::invalid_params(
                    "custom isolated home path must be a directory",
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            builder.create(path).map_err(|create_err| {
                RpcErrorObject::invalid_params(format!(
                    "failed to create custom isolated home directory: {create_err}"
                ))
            })?;
        }
        Err(err) => {
            return Err(RpcErrorObject::invalid_params(format!(
                "failed to inspect custom isolated home path: {err}"
            )));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|err| {
            RpcErrorObject::internal_error(format!(
                "failed to set 0700 permissions on custom isolated home: {err}"
            ))
        })?;
    }
    fs::canonicalize(path).map_err(|err| {
        RpcErrorObject::invalid_params(format!(
            "failed to canonicalize custom isolated home path: {err}"
        ))
    })
}

pub(crate) fn path_to_utf8(path: &Path, field: &'static str) -> Result<String, RpcErrorObject> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| RpcErrorObject::invalid_params(format!("{field} must be valid UTF-8")))
}

pub(crate) fn resolve_optional_label(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn default_dir_name(path: &Path, fallback: &'static str) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

fn parse_optional_quota(raw: Option<&str>) -> Option<QuotaSnapshot> {
    raw.and_then(|json_str| serde_json::from_str::<QuotaSnapshot>(json_str).ok())
}

pub(crate) fn project_to_dto(record: ProjectRecord) -> Project {
    Project {
        id: record.id,
        environment_id: record.environment_id,
        name: record.name,
        root_path: record.root_path,
        default_base_ref: record.default_base_ref,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

pub(crate) fn workspace_to_dto(record: WorkspaceRecord) -> Workspace {
    Workspace {
        id: record.id,
        project_id: record.project_id,
        parent_workspace_id: record.parent_workspace_id,
        name: record.name,
        vcs_kind: record.vcs_kind,
        path: record.path,
        branch_or_change: record.branch_or_change,
        base_ref: record.base_ref,
        preview_port: record.preview_port,
        memory_limit_mb: record.memory_limit_mb,
        sort_order: record.sort_order,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

fn provider_to_dto(record: ProviderInstanceRecord) -> ProviderInstance {
    let quota_snapshot = parse_optional_quota(record.quota_snapshot_json.as_deref());
    ProviderInstance {
        id: record.id,
        driver_kind: record.driver_kind,
        acp_registry_id: record.acp_registry_id,
        label: record.label,
        isolated_home_dir: record.isolated_home_dir,
        system_prompt_append: record.system_prompt_append,
        quota_snapshot,
        quota_updated_at_ms: record.quota_updated_at_ms,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

fn thread_to_dto(record: ThreadRecord) -> Thread {
    Thread {
        id: record.id,
        workspace_id: record.workspace_id,
        parent_thread_id: record.parent_thread_id,
        provider_instance_id: record.provider_instance_id,
        model_id: record.model_id,
        permission_mode: record.permission_mode,
        provider_session_id: record.provider_session_id,
        title: record.title,
        status: record.status,
        total_input_tokens: record.total_input_tokens,
        total_output_tokens: record.total_output_tokens,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

pub(crate) fn stored_event_to_dto(record: StoredEvent) -> Result<ThreadEvent, RpcErrorObject> {
    let payload: Value = serde_json::from_str(&record.payload_json).map_err(|err| {
        RpcErrorObject::internal_error(format!(
            "persisted event {} has invalid json payload: {err}",
            record.seq
        ))
    })?;
    Ok(ThreadEvent {
        seq: record.seq,
        thread_id: record.thread_id,
        turn_id: record.turn_id,
        kind: record.kind,
        payload,
        created_at_ms: record.created_at_ms,
    })
}

struct ClaimedTurn {
    thread: ThreadRecord,
    turn_id: TurnId,
    running_status: ThreadStatus,
    turn_guard: ActiveTurnCountGuard,
    context: SendContext,
    message: QueuedMessage,
    user_seq: Option<EventSeq>,
}

struct SendContext {
    workspace: WorkspaceRecord,
    provider: ProviderInstanceRecord,
    driver: Arc<dyn harn_agent::AgentDriver>,
    shared_mcp_servers: Vec<McpServerSpec>,
}

fn launch_cancelled_error() -> RpcErrorObject {
    RpcErrorObject::from_kind(
        RpcErrorKind::InvalidStateTransition,
        "turn cancelled while starting",
    )
}

struct LaunchedSession {
    reused_existing: bool,
    generation: u64,
    provider_session_id: Option<String>,
}

enum SendTurnOutcome {
    Started {
        stream: EventStream,
        session_generation: u64,
        provider_session_id: Option<String>,
    },
    CancelledDuringLaunch,
}

async fn take_slot_if_generation(
    slot: &SessionSlot,
    expected_generation: u64,
) -> Option<Box<dyn AgentSession>> {
    let mut guard = slot.write().await;
    if guard
        .as_ref()
        .is_some_and(|record| record.generation == expected_generation)
    {
        guard.take().map(|record| record.session)
    } else {
        None
    }
}

async fn close_session_bounded(thread_id: &ThreadId, session: Box<dyn AgentSession>) {
    match time::timeout(SESSION_CLOSE_TIMEOUT, session.close()).await {
        Ok(Ok(())) => {
            tracing::debug!(thread_id = %thread_id, "closed agent session cleanly");
        }
        Ok(Err(err)) => {
            tracing::warn!(
                thread_id = %thread_id,
                error = %err,
                "agent session returned error during close"
            );
        }
        Err(_) => {
            tracing::warn!(
                thread_id = %thread_id,
                "timed out waiting for agent session close"
            );
        }
    }
}

struct TurnEventContext<'a> {
    thread_id: &'a ThreadId,
    workspace_id: &'a WorkspaceId,
    instance_id: &'a ProviderInstanceId,
    driver_kind: DriverKind,
    model_id: Option<&'a str>,
    provider_session_id: Option<&'a str>,
    turn_id: &'a TurnId,
}

fn user_message_payload(message: &QueuedMessage) -> Value {
    match &message.context {
        Some(context) => json!({ "text": message.text, "context": context }),
        None => json!({ "text": message.text }),
    }
}

fn map_content_driver_event(event: &DriverEvent) -> Option<(EventKind, Value)> {
    map_text_driver_event(event).or_else(|| map_tool_driver_event(event))
}

fn map_text_driver_event(event: &DriverEvent) -> Option<(EventKind, Value)> {
    match event {
        DriverEvent::PlanUpdated {
            steps, explanation, ..
        } => Some((
            EventKind::PlanUpdated,
            json!({ "steps": steps, "explanation": explanation }),
        )),
        DriverEvent::AssistantMessageDelta {
            item_id,
            delta,
            phase,
            ..
        } => Some((
            EventKind::AssistantMessage,
            json!({
                "item_id": item_id,
                "delta": delta,
                "is_delta": true,
                "phase": phase,
            }),
        )),
        DriverEvent::AssistantMessageCompleted {
            item_id,
            text,
            phase,
            ..
        } => Some((
            EventKind::AssistantMessage,
            json!({
                "item_id": item_id,
                "text": text,
                "is_delta": false,
                "phase": phase,
            }),
        )),
        DriverEvent::ReasoningDelta {
            item_id,
            summary_index,
            delta,
            ..
        } => Some((
            EventKind::Reasoning,
            json!({
                "item_id": item_id,
                "summary_index": summary_index,
                "delta": delta,
                "is_delta": true,
            }),
        )),
        DriverEvent::ReasoningCompleted {
            item_id,
            summary_parts,
            ..
        } => Some((
            EventKind::Reasoning,
            json!({
                "item_id": item_id,
                "summary_parts": summary_parts,
                "is_delta": false,
            }),
        )),
        _ => None,
    }
}

fn map_tool_driver_event(event: &DriverEvent) -> Option<(EventKind, Value)> {
    match event {
        DriverEvent::ToolCallStarted {
            tool_call_id,
            kind,
            input,
            ..
        } => Some((
            EventKind::ToolCall,
            json!({
                "tool_call_id": tool_call_id,
                "kind": kind,
                "input": input,
            }),
        )),
        DriverEvent::ToolCallOutputDelta {
            tool_call_id,
            delta,
            ..
        } => Some((
            EventKind::ToolResult,
            json!({
                "tool_call_id": tool_call_id,
                "delta": delta,
                "is_delta": true,
            }),
        )),
        DriverEvent::ToolCallCompleted {
            tool_call_id,
            kind,
            result,
            ..
        } => {
            let mut payload = json!({
                "tool_call_id": tool_call_id,
                "kind": kind,
                "is_delta": false,
                "status": result.status,
                "output": result.output,
                "exit_code": result.exit_code,
                "duration_ms": result.duration_ms,
                "file_changes": result.file_changes,
            });
            if let Some(input) = &result.final_input {
                payload["input"] = json!(input);
            }
            if let Some(review) = &result.auto_review {
                payload["auto_review"] = json!(review);
            }
            Some((EventKind::ToolResult, payload))
        }
        DriverEvent::AgentActivity {
            activity_id,
            activity,
            ..
        } => Some((
            EventKind::AgentActivity,
            json!({
                "activity_id": activity_id,
                "activity": activity,
            }),
        )),
        DriverEvent::TransientError {
            message,
            additional_details,
            ..
        } => Some((
            EventKind::Error,
            json!({
                "code": "transient_error",
                "message": message,
                "additional_details": additional_details,
                "transient": true,
            }),
        )),
        _ => None,
    }
}

fn cap_thread_events_by_budget(
    rows: Vec<StoredEvent>,
    max_bytes: usize,
) -> Result<Vec<ThreadEvent>, RpcErrorObject> {
    let mut events = Vec::with_capacity(rows.len());
    let mut total_bytes: usize = 0;

    for row in rows {
        let dto = stored_event_to_dto(row)?;
        let encoded_len = serde_json::to_vec(&dto)
            .map_err(|err| {
                RpcErrorObject::internal_error(format!(
                    "failed to encode thread event {}: {err}",
                    dto.seq
                ))
            })?
            .len();
        let entry_bytes = encoded_len.saturating_add(1);

        if events.is_empty() && entry_bytes > max_bytes {
            return Err(RpcErrorObject::internal_error(format!(
                "thread event seq {} exceeds maximum thread.events response budget ({encoded_len} > {max_bytes} bytes)",
                dto.seq
            )));
        }
        if !events.is_empty() && total_bytes.saturating_add(entry_bytes) > max_bytes {
            break;
        }

        total_bytes = total_bytes.saturating_add(entry_bytes);
        events.push(dto);
    }

    Ok(events)
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DaemonRuntime>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use harn_protocol::RPC_CODE_INTERNAL_ERROR;

    fn make_stored_event(seq: i64, text: &str) -> StoredEvent {
        StoredEvent {
            seq: EventSeq::new(seq),
            thread_id: ThreadId::try_new("thr_budget_1").unwrap(),
            turn_id: None,
            kind: EventKind::UserMessage,
            payload_json: json!({ "text": text }).to_string(),
            created_at_ms: 1_000 + seq,
        }
    }

    #[test]
    fn thread_events_budget_truncates_page_cleanly_so_caller_can_continue() {
        let rows = vec![
            make_stored_event(1, &"a".repeat(80)),
            make_stored_event(2, &"b".repeat(80)),
            make_stored_event(3, &"c".repeat(80)),
        ];
        // Each serialized ThreadEvent is ~180 bytes; a 400-byte budget fits 2 events and stops before #3.
        let page1 = cap_thread_events_by_budget(rows.clone(), 400).unwrap();
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].seq, EventSeq::new(1));
        assert_eq!(page1[1].seq, EventSeq::new(2));

        // Continuing after seq 2 delivers the remaining event.
        let page2 = cap_thread_events_by_budget(rows[2..].to_vec(), 400).unwrap();
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].seq, EventSeq::new(3));
    }

    #[test]
    fn thread_events_budget_errors_when_single_event_exceeds_budget() {
        let rows = vec![make_stored_event(7, &"x".repeat(512))];
        let err = cap_thread_events_by_budget(rows, 200).unwrap_err();
        assert_eq!(err.code, RPC_CODE_INTERNAL_ERROR);
        assert!(err.message.contains("seq 7"));
    }

    #[tokio::test]
    async fn invalidated_probe_blocked_on_projection_barrier_cannot_persist_quota() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!(
            "harn-rt-barrier-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&root).unwrap();
        let _cleanup = TempDirGuard(root.clone());
        let db_path = root.join("barrier.sqlite");
        let store = Arc::new(TursoStore::open(&db_path).await.unwrap());
        store.migrate().await.unwrap();
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let runtime = DaemonRuntime::initialize(
            Arc::clone(&store),
            DriverRegistry::empty(),
            Arc::new(harn_vcs::GitVcs::new()),
            AccountHomes::new(root.join("accounts")),
            root.join("worktrees"),
            shutdown_rx,
            false,
        )
        .await
        .unwrap();

        let inst = runtime
            .provider_add_instance(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Barrier Test".to_owned(),
                acp_registry_id: None,
                isolation: HomeIsolation::HostDefault,
            })
            .await
            .unwrap()
            .instance;

        let key = ProbeCacheKey {
            instance_id: inst.id.clone(),
            model_id: None,
        };
        let barrier_write = runtime.projection_barrier.write().await;
        let commit_entered = Arc::new(Notify::new());
        let rt_clone = Arc::clone(&runtime);
        let inst_id = inst.id.clone();
        let entered_clone = Arc::clone(&commit_entered);

        let probe_handle = tokio::spawn(async move {
            let rt_inner = Arc::clone(&rt_clone);
            rt_clone
                .health_cache
                .probe_or_get(key, ProbeFreshness::CachedOrProbe, move |flight| {
                    let rt = Arc::clone(&rt_inner);
                    let id = inst_id.clone();
                    let entered = Arc::clone(&entered_clone);
                    async move {
                        let ticket = rt.allocate_quota_ticket();
                        entered.notify_waiters();
                        let snapshot = QuotaSnapshot {
                            model_groups: Vec::new(),
                            plan_type: Some("pro".to_owned()),
                            ordinary_usage_allowed: Some(true),
                            buckets: vec![harn_protocol::QuotaBucket {
                                limit_id: "primary".to_owned(),
                                limit_name: Some("Primary".to_owned()),
                                primary: Some(harn_protocol::QuotaWindow {
                                    used_percent: 42,
                                    window_duration_mins: Some(300),
                                    resets_at_ms: None,
                                }),
                                secondary: None,
                                credits: None,
                                spend_control_reached: Some(false),
                                plan_type: Some("pro".to_owned()),
                                rate_limit_reached_type: None,
                            }],
                        };
                        let _ = rt
                            .record_quota_snapshot(
                                &id,
                                DriverKind::Codex,
                                snapshot,
                                QuotaUpdateMode::Replace,
                                QuotaCommitOrder::RequestTicket(ticket),
                                Some(&flight),
                            )
                            .await;
                        ProviderHealthStatus::Healthy {
                            cli_version: Some("1.0".to_owned()),
                            supports_system_prompt_append: None,
                            tier: None,
                            auth: AuthStatus::Unknown,
                            models: Vec::new(),
                            allowed_permission_modes: Vec::new(),
                            default_permission_mode: Some("own".to_owned()),
                        }
                    }
                })
                .await
        });

        commit_entered.notified().await;
        // Let the probe acquire `quota_update_lock` and block on `projection_barrier.read()`.
        time::sleep(Duration::from_millis(30)).await;
        // Invalidate the flight while it is waiting on `projection_barrier`, then release barrier.
        runtime.health_cache.invalidate_instance(&inst.id);
        drop(barrier_write);

        let _ = probe_handle.await.unwrap();

        let persisted = store
            .get_provider_instance(&inst.id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            persisted.quota_snapshot_json.is_none(),
            "invalidated probe blocked on projection_barrier must not persist quota"
        );
        assert!(
            runtime.current_quota_snapshot(&inst.id).is_none(),
            "invalidated probe must not populate QuotaTracker"
        );

        runtime.shutdown().await.unwrap();
        drop(runtime);
        Arc::try_unwrap(store).unwrap().close().await.unwrap();
    }
}
