//! Owns per-thread launch, session, decision and consumer lifetimes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, Ordering},
};
use std::time::Duration;

use super::turn::{TurnInput, TurnOwnership};
use super::workers::auth::{BridgeLease, WorkerBridgeAuth};
use harn_agent::AgentSession;
use harn_protocol::{
    ApprovalId, EventKind, RpcErrorKind, RpcErrorObject, ThreadId, ThreadModelChangedNotification,
    TurnId, WorkerCancelReason,
};
use harn_store::{NewWorkerBatch, Store, StoreError, ThreadRecord, WorkerDispatch};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, RwLock};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time;

use super::{DaemonRuntime, PendingDecisionItem, TurnStream, projection_hub::ProjectionHub};

/// Maximum time waited for active `AgentSession::close()` calls during daemon shutdown or
/// workspace/project teardown. Exceeds `CodexDriverConfig::DEFAULT_SHUTDOWN_TIMEOUT` (5s) so
/// graceful exit + SIGKILL reaping completes cleanly before timing out.
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(6);

/// Maximum time waited for best-effort `AgentSession::cancel_turn()` notification before closing a
/// session during workspace or project removal.
const SESSION_CANCEL_BEFORE_CLOSE_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum time waited for background turn stream tasks to finish after sessions close.
const TURN_TASK_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Tracks the active phase and the task and session resources required for teardown.
pub(crate) struct ThreadRuntime {
    /// Per-thread async mutexes serializing DB status transitions, decision queues, and
    /// status/event publication without blocking across slow driver startup I/O.
    thread_locks: AsyncMutex<HashMap<ThreadId, Arc<AsyncMutex<()>>>>,
    sessions: AsyncMutex<HashMap<ThreadId, SessionSlot>>,
    /// Owns credentials for launching and installed sessions.
    pub(super) worker_auth: Arc<WorkerBridgeAuth>,
    next_session_generation: AtomicU64,
    active_turns: AsyncMutex<HashMap<ThreadId, ActiveTurnState>>,
    turn_tasks: AsyncMutex<HashMap<TurnId, (ThreadId, JoinHandle<()>)>>,
    active_turn_count: Arc<AtomicU32>,
}

struct ActiveTurnState {
    turn_id: TurnId,
    cancel_requested: bool,
    cancel_reason: Option<WorkerCancelReason>,
    phase: ActiveTurnPhase,
}

enum ActiveTurnPhase {
    Launching {
        launch_done: Arc<Notify>,
        ownership: TurnOwnership,
    },
    Streaming {
        decisions: PendingDecisionQueue,
        ownership: TurnOwnership,
    },
    /// Caller-owned fallback eviction; terminal worker ownership is recovered from storage.
    Closing { close_done: Arc<Notify> },
}

struct VisibleDecision {
    approval_id: ApprovalId,
    kind: EventKind,
    secret_ids: HashSet<String>,
}

#[derive(Default)]
struct PendingDecisionQueue {
    // Only the visible request is mirrored in the persisted NeedsDecision status.
    visible: Option<VisibleDecision>,
    waiting: VecDeque<PendingDecisionItem>,
    resolved_approvals: HashSet<ApprovalId>,
}

impl ActiveTurnState {
    fn ownership(&self) -> Option<&TurnOwnership> {
        match &self.phase {
            ActiveTurnPhase::Launching { ownership, .. }
            | ActiveTurnPhase::Streaming { ownership, .. } => Some(ownership),
            ActiveTurnPhase::Closing { .. } => None,
        }
    }

    fn decisions(&self, turn_id: &TurnId) -> Option<&PendingDecisionQueue> {
        match &self.phase {
            ActiveTurnPhase::Streaming { decisions, .. } if self.turn_id == *turn_id => {
                Some(decisions)
            }
            _ => None,
        }
    }

    fn decisions_mut(&mut self, turn_id: &TurnId) -> Option<&mut PendingDecisionQueue> {
        match &mut self.phase {
            ActiveTurnPhase::Streaming { decisions, .. } if self.turn_id == *turn_id => {
                Some(decisions)
            }
            _ => None,
        }
    }
}

impl Drop for ActiveTurnState {
    fn drop(&mut self) {
        // Wake any `teardown_sessions_for_threads` waiter even when a launch or caller-owned close
        // fails or is removed early, so no cleanup path can leave teardown blocked until timeout.
        match &self.phase {
            ActiveTurnPhase::Launching {
                launch_done: done, ..
            }
            | ActiveTurnPhase::Closing { close_done: done } => done.notify_waiters(),
            ActiveTurnPhase::Streaming { .. } => {}
        }
    }
}

/// Identifies who must converge a cancellation after signalling the driver.
#[derive(PartialEq, Eq)]
pub(super) enum CancelOwner {
    /// Defers cancellation to the in-flight launch.
    Launcher,
    /// Leaves terminal convergence to the stream consumer.
    Consumer,
    /// Defers convergence to an in-flight caller-owned session close.
    Closing,
    /// Requires the caller to converge when no active turn owns the session.
    Caller,
}

/// Counts a turn from its claim through the end of its consumer.
pub(super) struct ActiveTurnCountGuard {
    counter: Arc<AtomicU32>,
}

impl Drop for ActiveTurnCountGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Associates a live session with its eviction guard.
pub(super) struct SessionRecord {
    /// Revokes bridge access when the record leaves the slot.
    _bridge: Option<BridgeLease>,
    /// Distinguishes replacements from stale consumers.
    pub(super) generation: u64,
    /// Owns the driver session until eviction.
    pub(super) session: Box<dyn AgentSession>,
}

/// Serializes use and replacement of a thread’s current session.
pub(super) type SessionSlot = Arc<RwLock<Option<SessionRecord>>>;

impl ThreadRuntime {
    /// Starts with no live sessions or turns.
    pub(super) fn new() -> Self {
        Self {
            thread_locks: AsyncMutex::new(HashMap::new()),
            sessions: AsyncMutex::new(HashMap::new()),
            worker_auth: Arc::default(),
            next_session_generation: AtomicU64::new(1),
            active_turns: AsyncMutex::new(HashMap::new()),
            turn_tasks: AsyncMutex::new(HashMap::new()),
            active_turn_count: Arc::new(AtomicU32::new(0)),
        }
    }

    /// Counts launching, streaming, and caller-owned closing turns.
    pub(super) fn active_turn_count(&self) -> u32 {
        self.active_turn_count.load(Ordering::Acquire)
    }

    /// Serializes status, decision and queue changes for one thread.
    pub(super) async fn lock_thread(&self, thread_id: &ThreadId) -> OwnedMutexGuard<()> {
        let lock = {
            let mut map = self.thread_locks.lock().await;
            Arc::clone(
                map.entry(thread_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    /// Checks launch reservations, streaming turns, and caller-owned closes.
    pub(super) async fn has_active_turn(&self, thread_id: &ThreadId) -> bool {
        self.active_turns.lock().await.contains_key(thread_id)
    }

    /// Revokes bridge access and detaches a deleted thread under the catalog lock.
    pub(super) async fn evict_idle_thread(&self, thread_id: &ThreadId) -> Option<SessionSlot> {
        self.worker_auth.revoke_thread(thread_id);
        self.sessions.lock().await.remove(thread_id)
    }

    /// Drains an evicted slot after releasing the catalog lock.
    pub(super) async fn close_evicted_session(&self, thread_id: &ThreadId, slot: SessionSlot) {
        let record = slot.write().await.take();
        if let Some(record) = record {
            close_session_bounded(thread_id, record.session).await;
        }
    }

    /// Forgets a permanently deleted ID even if waiters still own the old lock.
    pub(super) async fn remove_thread_lock(&self, thread_id: &ThreadId) {
        self.thread_locks.lock().await.remove(thread_id);
    }

    /// Reclaims unused locks after thread deletion.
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

    /// Gets or creates the slot for launching a session.
    pub(super) async fn session_slot(&self, thread_id: &ThreadId) -> SessionSlot {
        let mut guard = self.sessions.lock().await;
        Arc::clone(
            guard
                .entry(thread_id.clone())
                .or_insert_with(|| Arc::new(RwLock::new(None))),
        )
    }

    /// Looks up a slot without creating a session.
    pub(super) async fn get_existing_session_slot(
        &self,
        thread_id: &ThreadId,
    ) -> Option<SessionSlot> {
        let guard = self.sessions.lock().await;
        guard.get(thread_id).map(Arc::clone)
    }

    /// Evicts a closed session only if it has not been replaced.
    pub(super) async fn take_session_if_generation(
        &self,
        thread_id: &ThreadId,
        expected_generation: u64,
    ) -> Option<Box<dyn AgentSession>> {
        let slot = self.get_existing_session_slot(thread_id).await?;
        take_slot_if_generation(&slot, expected_generation).await
    }

    /// Reserves the launch phase before releasing the thread lock.
    pub(super) async fn claim(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        input: &TurnInput,
    ) -> ActiveTurnCountGuard {
        self.claim_locked(
            &mut *self.active_turns.lock().await,
            thread_id,
            turn_id,
            input,
        )
    }

    /// Keeps cancellation and teardown behind the reservation until every child has an owner.
    pub(super) async fn reserve_workers(
        &self,
        store: &dyn Store,
        batch: NewWorkerBatch,
        inputs: &[TurnInput],
    ) -> Result<(WorkerDispatch, Vec<ActiveTurnCountGuard>), StoreError> {
        let mut active = self.active_turns.lock().await;
        let dispatch = store.dispatch_worker_batch(batch).await?;
        let guards = match &dispatch {
            WorkerDispatch::Created { batch, .. } => batch
                .runs
                .iter()
                .zip(inputs)
                .map(|(run, input)| {
                    let child = run
                        .worker_thread_id
                        .as_ref()
                        .expect("reserved workers exist at dispatch commit");
                    self.claim_locked(&mut active, child, &run.child_turn_id, input)
                })
                .collect(),
            _ => Vec::new(),
        };
        Ok((dispatch, guards))
    }

    /// Reserves the closing phase before releasing the thread lock for a caller-evicted session.
    pub(super) async fn claim_closing(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        cancel_reason: Option<WorkerCancelReason>,
    ) -> ActiveTurnCountGuard {
        let mut active = self.active_turns.lock().await;
        let previous = active.insert(
            thread_id.clone(),
            ActiveTurnState {
                turn_id: turn_id.clone(),
                cancel_requested: true,
                cancel_reason,
                phase: ActiveTurnPhase::Closing {
                    close_done: Arc::new(Notify::new()),
                },
            },
        );
        assert!(
            previous.is_none(),
            "caller-owned close requires no active turn entry for thread {thread_id}"
        );
        self.track_active_turn()
    }

    fn claim_locked(
        &self,
        active: &mut HashMap<ThreadId, ActiveTurnState>,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        input: &TurnInput,
    ) -> ActiveTurnCountGuard {
        active.insert(
            thread_id.clone(),
            ActiveTurnState {
                turn_id: turn_id.clone(),
                phase: ActiveTurnPhase::Launching {
                    launch_done: Arc::new(Notify::new()),
                    ownership: TurnOwnership::from(input),
                },
                cancel_requested: false,
                cancel_reason: None,
            },
        );
        self.track_active_turn()
    }

    fn track_active_turn(&self) -> ActiveTurnCountGuard {
        self.active_turn_count.fetch_add(1, Ordering::AcqRel);
        ActiveTurnCountGuard {
            counter: Arc::clone(&self.active_turn_count),
        }
    }

    /// Removes only the finishing turn, preserving any queued successor.
    pub(super) async fn cleanup_active_turn(&self, thread_id: &ThreadId, turn_id: &TurnId) {
        let mut active = self.active_turns.lock().await;
        if active
            .get(thread_id)
            .is_some_and(|state| state.turn_id == *turn_id)
        {
            active.remove(thread_id);
        }
    }

    /// Allocates a stable identity before driver startup can spawn the bridge.
    pub(super) fn allocate_session_generation(&self) -> u64 {
        self.next_session_generation.fetch_add(1, Ordering::Relaxed)
    }

    /// Installs a new generation and watches model changes until eviction.
    pub(super) async fn install_session(
        &self,
        projections: &Arc<ProjectionHub>,
        slot: &SessionSlot,
        thread: &ThreadRecord,
        generation: u64,
        session: Box<dyn AgentSession>,
        bridge: Option<BridgeLease>,
    ) {
        let updates = session.model_updates();
        {
            let mut record = slot.write().await;
            *record = Some(SessionRecord {
                generation,
                session,
                _bridge: bridge,
            });
            self.worker_auth.activate_generation(&thread.id, generation);
        }
        if let Some(mut updates) = updates {
            let projections = Arc::downgrade(projections);
            let slot = Arc::downgrade(slot);
            let thread_id = thread.id.clone();
            let workspace_id = thread.workspace_id.clone();
            tokio::spawn(async move {
                updates.mark_changed();
                loop {
                    let closed = updates.changed().await.is_err();
                    let (Some(projections), Some(slot)) = (projections.upgrade(), slot.upgrade())
                    else {
                        break;
                    };
                    let publication = projections.mutation().await;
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
                    publication.publish_model(ThreadModelChangedNotification {
                        thread_id: thread_id.clone(),
                        workspace_id: workspace_id.clone(),
                        model: if closed {
                            None
                        } else {
                            updates.borrow_and_update().clone()
                        },
                    });
                    if closed {
                        break;
                    }
                }
            });
        }
    }

    /// Records the consumer before notifying workspace teardown that launch finished.
    pub(super) async fn start_stream(&self, runtime: Arc<DaemonRuntime>, turn: TurnStream) {
        let _guard = self.lock_thread(&turn.thread_id).await;
        if self
            .cancel_requested(&turn.thread_id, Some(&turn.turn_id))
            .await
        {
            let guard = turn.slot.read().await;
            if let Some(record) = guard.as_ref()
                && record.generation == turn.session_generation
            {
                let _ = record.session.cancel_turn(&turn.turn_id).await;
            }
        }

        // Keep the phase and task registry consistent without holding either lock over driver I/O.
        let mut active = self.active_turns.lock().await;
        let mut tasks = self.turn_tasks.lock().await;
        let launch_done = {
            let Some(state) = active
                .get_mut(&turn.thread_id)
                .filter(|state| state.turn_id == turn.turn_id)
            else {
                return;
            };
            let ActiveTurnPhase::Launching {
                launch_done,
                ownership,
            } = std::mem::replace(
                &mut state.phase,
                ActiveTurnPhase::Streaming {
                    decisions: PendingDecisionQueue::default(),
                    ownership: TurnOwnership::User,
                },
            )
            else {
                unreachable!("each claimed turn starts a single consumer")
            };
            state.phase = ActiveTurnPhase::Streaming {
                decisions: PendingDecisionQueue::default(),
                ownership,
            };
            launch_done
        };
        tasks.retain(|_, (_, existing)| !existing.is_finished());
        let thread_id = turn.thread_id.clone();
        let turn_id = turn.turn_id.clone();
        let handle = tokio::spawn(runtime.consume_turn_stream(turn));
        tasks.insert(turn_id, (thread_id, handle));
        drop(tasks);
        drop(active);
        // Notify only after registering the handle so waking teardown is guaranteed to observe and
        // drain this consumer task.
        launch_done.notify_waiters();
    }

    /// Checks that the consumer still owns the thread's active stream.
    pub(super) async fn is_streaming(&self, thread: &ThreadId, turn: &TurnId) -> bool {
        self.active_turns
            .lock()
            .await
            .get(thread)
            .is_some_and(|state| {
                state.turn_id == *turn && matches!(state.phase, ActiveTurnPhase::Streaming { .. })
            })
    }

    /// Reports whether the current turn is stopping, optionally scoped to one generation of work.
    pub(super) async fn cancel_requested(&self, thread: &ThreadId, turn: Option<&TurnId>) -> bool {
        self.active_turns
            .lock()
            .await
            .get(thread)
            .is_some_and(|state| {
                state.cancel_requested && turn.is_none_or(|id| state.turn_id == *id)
            })
    }

    /// Reads the exact generation's terminal metadata while the thread is locked.
    pub(super) async fn ownership(
        &self,
        thread: &ThreadId,
        turn: &TurnId,
    ) -> Option<(Option<TurnOwnership>, Option<WorkerCancelReason>)> {
        self.active_turns
            .lock()
            .await
            .get(thread)
            .filter(|state| state.turn_id == *turn)
            .map(|state| (state.ownership().cloned(), state.cancel_reason))
    }

    /// Requests cancellation without exposing an idle thread before the owner finishes.
    pub(super) async fn request_cancel_with_reason(
        &self,
        thread: &ThreadId,
        turn: &TurnId,
        reason: Option<WorkerCancelReason>,
    ) -> CancelOwner {
        let mut active = self.active_turns.lock().await;
        let Some(state) = active
            .get_mut(thread)
            .filter(|state| state.turn_id == *turn)
        else {
            return CancelOwner::Caller;
        };
        state.cancel_requested = true;
        state.cancel_reason = state.cancel_reason.or(reason);
        match state.phase {
            ActiveTurnPhase::Launching { .. } => CancelOwner::Launcher,
            ActiveTurnPhase::Streaming { .. } => CancelOwner::Consumer,
            ActiveTurnPhase::Closing { .. } => CancelOwner::Closing,
        }
    }

    /// Checks the front decision kind and returns the secret question identifiers.
    pub(super) async fn decision_secrets(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        approval_id: &ApprovalId,
        expected_kind: EventKind,
    ) -> Result<HashSet<String>, RpcErrorObject> {
        let active = self.active_turns.lock().await;
        let front = active
            .get(thread_id)
            .and_then(|state| state.decisions(turn_id))
            .and_then(|queue| queue.visible.as_ref())
            .filter(|item| item.approval_id == *approval_id)
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    "missing pending decision metadata",
                )
            })?;
        if front.kind != expected_kind {
            let message = if front.kind == EventKind::QuestionAsked {
                "pending decision is a user question; use thread.answer_question"
            } else {
                "pending decision is an approval request; use thread.resolve_approval"
            };
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                message,
            ));
        }
        Ok(front.secret_ids.clone())
    }

    /// Keeps concurrent requests private until the current decision is resolved.
    pub(super) async fn defer_if_busy(
        &self,
        thread: &ThreadId,
        turn: &TurnId,
        item: PendingDecisionItem,
    ) -> Option<PendingDecisionItem> {
        let mut active = self.active_turns.lock().await;
        let queue = active.get_mut(thread)?.decisions_mut(turn)?;
        if queue.visible.is_some() {
            queue.waiting.push_back(item);
            None
        } else {
            Some(item)
        }
    }

    /// Exposes the committed request to decision RPCs.
    pub(super) async fn show_decision(
        &self,
        thread: &ThreadId,
        turn: &TurnId,
        approval_id: ApprovalId,
        kind: EventKind,
        secret_ids: HashSet<String>,
    ) {
        let mut active = self.active_turns.lock().await;
        if let Some(queue) = active
            .get_mut(thread)
            .and_then(|state| state.decisions_mut(turn))
        {
            queue.visible = Some(VisibleDecision {
                approval_id,
                kind,
                secret_ids,
            });
        }
    }

    /// Retires the committed decision and returns the next request for promotion.
    pub(super) async fn retire_decision(
        &self,
        thread: &ThreadId,
        turn: &TurnId,
        expected_echo: Option<&ApprovalId>,
    ) -> Option<PendingDecisionItem> {
        let mut active = self.active_turns.lock().await;
        let queue = active.get_mut(thread)?.decisions_mut(turn)?;
        queue.visible = None;
        if let Some(id) = expected_echo {
            queue.resolved_approvals.insert(id.clone());
        }
        queue.waiting.pop_front()
    }

    /// Consumes echoes and hidden requests, leaving visible resolutions for the database commit.
    pub(super) async fn provider_resolves_visible(
        &self,
        thread: &ThreadId,
        turn: &TurnId,
        id: &ApprovalId,
    ) -> bool {
        let mut active = self.active_turns.lock().await;
        let Some(queue) = active
            .get_mut(thread)
            .and_then(|state| state.decisions_mut(turn))
        else {
            return false;
        };
        if queue.resolved_approvals.remove(id) {
            return false;
        }
        if queue
            .visible
            .as_ref()
            .is_some_and(|item| item.approval_id == *id)
        {
            return true;
        }
        queue.waiting.retain(|item| item.approval_id != *id);
        false
    }

    /// Cancels launching/streaming turns, closes all live [`AgentSession`] instances, and drains
    /// background turn tasks for `thread_ids` BEFORE worktree directories or DB rows are removed.
    pub(crate) async fn teardown_sessions_for_threads(&self, thread_ids: &[ThreadId]) {
        if thread_ids.is_empty() {
            return;
        }
        for id in thread_ids {
            self.worker_auth.revoke_thread(id);
        }
        let id_set: HashSet<ThreadId> = thread_ids.iter().cloned().collect();

        // 1. Wait for any in-flight `Launching` or caller-owned `Closing` turns to finish so no
        // newly created session escapes eviction and no evicted session outlives teardown.
        for thread_id in thread_ids {
            loop {
                let notified = {
                    // A parent wake, user claim, or caller-owned close may already have passed the removal fence.
                    let _guard = self.lock_thread(thread_id).await;
                    let mut active = self.active_turns.lock().await;
                    let Some(state) = active.get_mut(thread_id) else {
                        break;
                    };
                    let (ActiveTurnPhase::Launching {
                        launch_done: done, ..
                    }
                    | ActiveTurnPhase::Closing { close_done: done }) = &state.phase
                    else {
                        break;
                    };
                    state.cancel_requested = true;
                    state.cancel_reason = Some(WorkerCancelReason::WorkspaceRemoved);
                    // Register while the phase is locked so transition or cleanup cannot wake early.
                    Arc::clone(done).notified_owned()
                };
                if time::timeout(SESSION_CLOSE_TIMEOUT, notified)
                    .await
                    .is_err()
                {
                    tracing::warn!(
                        thread_id = %thread_id,
                        "timed out waiting for launching or closing turn during workspace teardown"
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
                    state.cancel_reason = Some(WorkerCancelReason::WorkspaceRemoved);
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

        close_slots(slots).await;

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

        drain_tasks(handles).await;

        // 5. Clear any residual active_turns entries for aborted consumers.
        let mut active = self.active_turns.lock().await;
        for thread_id in thread_ids {
            active.remove(thread_id);
        }
    }

    /// Closes all sessions and joins consumers before the store is reclaimed.
    pub(super) async fn shutdown(&self) {
        self.worker_auth.revoke_all();
        // Precondition: `DaemonRuntime::shutdown` has already drained/aborted `owned_ops`, so no
        // turn remains in `Launching` or `Closing` that needs a barrier wait.
        let slots = self
            .sessions
            .lock()
            .await
            .drain()
            .map(|(id, slot)| (id, slot, None))
            .collect();
        close_slots(slots).await;
        let handles = self
            .turn_tasks
            .lock()
            .await
            .drain()
            .map(|(_, (_, handle))| handle)
            .collect();
        drain_tasks(handles).await;
        self.active_turns.lock().await.clear();
    }
}

async fn close_slots(slots: Vec<(ThreadId, SessionSlot, Option<TurnId>)>) {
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
            tracing::warn!(error = %err, "session close task panicked during teardown");
        }
    }
}

async fn drain_tasks(handles: Vec<JoinHandle<()>>) {
    for mut handle in handles {
        if time::timeout(TURN_TASK_DRAIN_TIMEOUT, &mut handle)
            .await
            .is_err()
        {
            handle.abort();
            let _ = handle.await;
        }
    }
}

/// Takes the session owned by this consumer if its generation still matches.
pub(super) async fn take_slot_if_generation(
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

/// Waits for driver cleanup up to the session close deadline.
pub(super) async fn close_session_bounded(thread_id: &ThreadId, session: Box<dyn AgentSession>) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::DriverRegistry;
    use crate::runtime::fault_store::{Fault, FaultInjectingStore, ReadGate, ReadGates};
    use harn_ledger::AccountHomes;
    use harn_protocol::{
        DriverKind, HomeIsolation, ProjectAddParams, ProviderAddInstanceParams, StreamDelta,
        ThreadCreateParams, ThreadDeleteParams, ThreadStreamDeltaNotification,
    };

    #[tokio::test]
    async fn delete_clears_runtime_state_and_forgets_lock_even_with_waiters() {
        let root = std::env::temp_dir().join(format!("harn-delete-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let store = Arc::new(harn_store::TursoStore::open(":memory:").await.unwrap());
        store.migrate().await.unwrap();
        let gates = Arc::new(ReadGates::default());
        let gated = Arc::new(FaultInjectingStore {
            inner: store,
            fault: Fault::ReadGate(gates.clone()),
        });
        let runtime = DaemonRuntime::initialize(
            gated,
            DriverRegistry::default_live(),
            Arc::new(harn_vcs::GitVcs::new()),
            AccountHomes::new(root.join("accounts")),
            root.join("worktrees"),
            tokio::sync::watch::channel(false).0,
            crate::server::test_identity(),
            None,
        )
        .await
        .unwrap();
        let provider = runtime
            .provider_add_instance(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "test".into(),
                isolation: HomeIsolation::HostDefault,
            })
            .await
            .unwrap()
            .instance;
        let workspace = runtime
            .project_add(ProjectAddParams {
                root_path: root.display().to_string(),
                name: None,
                default_base_ref: Some("main".into()),
            })
            .await
            .unwrap()
            .workspace;
        let thread = runtime
            .thread_create(ThreadCreateParams {
                client_request_id: None,
                workspace_id: workspace.id.clone(),
                provider_instance_id: provider.id,
                model_id: None,
                permission_mode: Some("auto".into()),
                title: None,
            })
            .await
            .unwrap()
            .thread;
        let id = thread.id;
        runtime
            .usage_ledger
            .lock()
            .unwrap()
            .seed_thread_cumulative_baseline(&id, Default::default());
        runtime.streams.push_delta(ThreadStreamDeltaNotification {
            thread_id: id.clone(),
            workspace_id: workspace.id,
            turn_id: TurnId::try_new("turn").unwrap(),
            created_at_ms: 1,
            delta: StreamDelta::AssistantMessage {
                item_id: "m".into(),
                delta: "content".into(),
                phase: None,
            },
        });
        assert_eq!(runtime.streams.snapshot_for_workspace(None).1.len(), 1);
        let slot = runtime.threads.session_slot(&id).await;
        let read = slot.read().await;
        let params = ThreadDeleteParams {
            thread_id: id.clone(),
        };
        // Pause one caller after its initial lookup so the other commits first.
        let gate = ReadGate::default();
        let (entered, release) = (gate.entered.clone(), gate.release.clone());
        *gates.thread_gate.lock().unwrap() = Some((id.clone(), gate));
        let second = tokio::spawn({
            let runtime = runtime.clone();
            let params = params.clone();
            async move { runtime.thread_delete(params).await }
        });
        time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        let delete = tokio::spawn({
            let runtime = runtime.clone();
            let params = params.clone();
            async move { runtime.thread_delete(params).await }
        });
        time::timeout(Duration::from_secs(5), async {
            while runtime.threads.sessions.lock().await.contains_key(&id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let waiter = runtime.threads.lock_thread(&id);
        tokio::pin!(waiter);
        assert!(futures_util::poll!(&mut waiter).is_pending());
        release.notify_one();
        drop(read);
        delete.await.unwrap().unwrap();
        assert_eq!(
            second.await.unwrap().unwrap_err().code,
            harn_protocol::RPC_CODE_NOT_FOUND
        );
        let _guard = waiter.await;
        assert!(runtime.streams.snapshot_for_workspace(None).1.is_empty());
        assert!(!runtime.usage_ledger.lock().unwrap().has_thread(&id));
        assert_eq!(
            runtime.thread_delete(params).await.unwrap_err().code,
            harn_protocol::RPC_CODE_NOT_FOUND
        );
        assert!(!runtime.threads.thread_locks.lock().await.contains_key(&id));
        runtime.shutdown().await.unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
