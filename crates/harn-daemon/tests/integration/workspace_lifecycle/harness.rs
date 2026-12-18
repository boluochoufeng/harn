//! Fake driver and instrumented Git VCS fixtures for workspace lifecycle tests.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture as AgentBoxFuture, DriverError, DriverEvent,
    DriverHealth, DriverInstanceProfile, DriverProbeSpec, EventStream, SessionStartSpec,
    TurnRequest,
};
use harn_protocol::{
    ApprovalDecision, ApprovalId, DriverKind, FocusCounts, FocusCountsChangedNotification,
    NOTIF_FOCUS_COUNTS_CHANGED, RemoveMode, TurnId,
};
use harn_vcs::{
    BoxFuture as VcsBoxFuture, ChildWorktreeSpec, CreatedWorkspace, DiffDetail, GitVcs,
    NewWorktreeSpec, VcsDiffScope, VcsError, VcsSnapshotFacts, WorkspaceDiff, WorkspaceDirtyStatus,
    WorkspaceVcs, WorktreeInfo,
};
use tokio::sync::{Notify, mpsc};
use tokio::time;

use crate::common::{MpscEventStream, RpcClient};

#[derive(Debug, Default)]
pub(super) struct TeardownTelemetry {
    pub(super) worktree_lists: AtomicUsize,
    pub(super) dirty_checks: AtomicUsize,
    pub(super) started_sessions: AtomicUsize,
    pub(super) cancelled_turns: AtomicUsize,
    pub(super) closed_sessions: AtomicUsize,
    /// Holds an idle close until the competing removal has been submitted.
    pub(super) close_gate: Mutex<Option<Arc<Notify>>>,
    /// Signals that the idle session is waiting for the close gate.
    pub(super) close_entered: Notify,
    pub(super) events: Mutex<Vec<String>>,
}

impl TeardownTelemetry {
    pub(super) fn record(&self, event: impl Into<String>) {
        self.events
            .lock()
            .expect("telemetry events mutex poisoned")
            .push(event.into());
    }
}

/// Minimal fake Codex driver whose sessions stay open on `"hold_open"` until cancelled/closed,
/// or complete immediately into `Ready` on `"complete_ready"`.
pub(super) struct HoldingFakeDriver {
    telemetry: Arc<TeardownTelemetry>,
    session_seq: AtomicU64,
    start_entered: Arc<Notify>,
    start_gate: Mutex<Option<Arc<Notify>>>,
}

impl HoldingFakeDriver {
    pub(super) fn new(telemetry: Arc<TeardownTelemetry>) -> Self {
        Self {
            telemetry,
            session_seq: AtomicU64::new(1),
            start_entered: Arc::new(Notify::new()),
            start_gate: Mutex::new(None),
        }
    }

    pub(super) fn pause_next_start(&self) -> (Arc<Notify>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        *self.start_gate.lock().expect("start_gate mutex poisoned") = Some(Arc::clone(&gate));
        (Arc::clone(&self.start_entered), gate)
    }
}

struct HoldingFakeSession {
    provider_session_id: String,
    telemetry: Arc<TeardownTelemetry>,
    active_tx: Mutex<Option<mpsc::UnboundedSender<Result<DriverEvent, DriverError>>>>,
}

impl AgentDriver for HoldingFakeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Codex
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        harn_agent::codex::CodexDriver::new().instance_profile()
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> AgentBoxFuture<'_, Result<DriverHealth, DriverError>> {
        Box::pin(async {
            Ok(DriverHealth {
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                kind: DriverKind::Codex,
                agent_name: Some("Fake Codex".to_owned()),
                cli_version: Some("fake-0.1".to_owned()),
                auth: AuthStatus::Authenticated {
                    auth_mode: "chatgpt".to_owned(),
                    plan_type: None,
                },
                models: Vec::new(),
                allowed_permission_modes: Vec::new(),
                default_permission_mode: Some("auto".to_owned()),
                quota: None,
            })
        })
    }

    fn start_session(
        &self,
        spec: SessionStartSpec,
    ) -> AgentBoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        let seq = self.session_seq.fetch_add(1, Ordering::Relaxed);
        let sid = spec
            .existing_session_id
            .unwrap_or_else(|| format!("fake_sid_{seq}"));
        let telemetry = Arc::clone(&self.telemetry);
        let start_entered = Arc::clone(&self.start_entered);
        let gate = self
            .start_gate
            .lock()
            .expect("start_gate mutex poisoned")
            .take();
        Box::pin(async move {
            start_entered.notify_waiters();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            telemetry.started_sessions.fetch_add(1, Ordering::SeqCst);
            telemetry.record(format!("session_start:{sid}"));
            let session: Box<dyn AgentSession> = Box::new(HoldingFakeSession {
                provider_session_id: sid,
                telemetry,
                active_tx: Mutex::new(None),
            });
            Ok(session)
        })
    }
}

impl AgentSession for HoldingFakeSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.provider_session_id)
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> AgentBoxFuture<'_, Result<EventStream, DriverError>> {
        let TurnRequest {
            turn_id, prompt, ..
        } = request;
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(Ok(DriverEvent::TurnStarted {
            turn_id: turn_id.clone(),
            provider_turn_id: Some(turn_id.to_string()),
        }));
        if prompt == "complete_ready" {
            let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
                turn_id: turn_id.clone(),
                item_id: "msg_1".to_owned(),
                text: "completed".to_owned(),
                phase: None,
            }));
            let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                turn_id,
                duration_ms: Some(10),
            }));
        } else {
            // Stay open until cancelled or closed.
            *self.active_tx.lock().expect("active_tx mutex poisoned") = Some(tx);
        }
        let stream: EventStream = Box::pin(MpscEventStream { rx });
        Box::pin(async move { Ok(stream) })
    }

    fn resolve_approval(
        &self,
        _approval_id: &ApprovalId,
        _decision: ApprovalDecision,
    ) -> AgentBoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn answer_question(
        &self,
        _approval_id: &ApprovalId,
        _answers: BTreeMap<String, Vec<String>>,
    ) -> AgentBoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn cancel_turn(&self, turn_id: &TurnId) -> AgentBoxFuture<'_, Result<(), DriverError>> {
        self.telemetry
            .cancelled_turns
            .fetch_add(1, Ordering::SeqCst);
        self.telemetry
            .record(format!("turn_cancel:{}", self.provider_session_id));
        if let Some(tx) = self
            .active_tx
            .lock()
            .expect("active_tx mutex poisoned")
            .take()
        {
            let _ = tx.send(Ok(DriverEvent::TurnInterrupted {
                turn_id: turn_id.clone(),
                duration_ms: Some(1),
            }));
        }
        Box::pin(async { Ok(()) })
    }

    fn close(self: Box<Self>) -> AgentBoxFuture<'static, Result<(), DriverError>> {
        self.telemetry
            .closed_sessions
            .fetch_add(1, Ordering::SeqCst);
        self.telemetry
            .record(format!("session_close:{}", self.provider_session_id));
        let _ = self
            .active_tx
            .lock()
            .expect("active_tx mutex poisoned")
            .take();
        let gate = self
            .telemetry
            .close_gate
            .lock()
            .expect("test gate mutex must remain unpoisoned")
            .take();
        Box::pin(async move {
            if let Some(gate) = gate {
                self.telemetry.close_entered.notify_one();
                gate.notified().await;
                self.telemetry.record("close_released");
            }
            Ok(())
        })
    }
}

/// Wrapper around [`GitVcs`] recording lifecycle ordering and enforcing/measuring concurrency.
pub(super) struct InstrumentedGitVcs {
    inner: GitVcs,
    telemetry: Arc<TeardownTelemetry>,
    create_delay: Duration,
    pub(super) create_attempts: Mutex<Vec<NewWorktreeSpec>>,
    pub(super) collide_first: AtomicUsize,
    in_flight_creates: AtomicUsize,
    pub(super) max_concurrent_creates: AtomicUsize,
    pub(super) create_entered: Arc<Notify>,
}

impl InstrumentedGitVcs {
    pub(super) fn new(telemetry: Arc<TeardownTelemetry>, create_delay: Duration) -> Self {
        Self {
            inner: GitVcs::new(),
            telemetry,
            create_delay,
            create_attempts: Mutex::default(),
            collide_first: AtomicUsize::new(0),
            in_flight_creates: AtomicUsize::new(0),
            max_concurrent_creates: AtomicUsize::new(0),
            create_entered: Arc::new(Notify::new()),
        }
    }
}

impl WorkspaceVcs for InstrumentedGitVcs {
    fn ensure_workspace_root<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> VcsBoxFuture<'a, Result<(), VcsError>> {
        self.inner.ensure_workspace_root(workspace_path)
    }

    fn list_worktrees<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> VcsBoxFuture<'a, Result<Vec<WorktreeInfo>, VcsError>> {
        self.telemetry.worktree_lists.fetch_add(1, Ordering::SeqCst);
        self.inner.list_worktrees(repo_root)
    }

    fn current_branch<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> VcsBoxFuture<'a, Result<Option<String>, VcsError>> {
        self.inner.current_branch(workspace_path)
    }

    fn detect_default_base_ref<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> VcsBoxFuture<'a, Result<String, VcsError>> {
        self.inner.detect_default_base_ref(repo_root)
    }

    fn preflight_worktree_create<'a>(
        &'a self,
        repo_root: &'a Path,
        target: harn_vcs::WorktreePreflightTarget,
    ) -> VcsBoxFuture<'a, Result<harn_protocol::WorkspaceCreatePreflightResult, VcsError>> {
        self.inner.preflight_worktree_create(repo_root, target)
    }

    fn create_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: NewWorktreeSpec,
    ) -> VcsBoxFuture<'a, Result<CreatedWorkspace, VcsError>> {
        Box::pin(async move {
            let attempt = {
                let mut attempts = self
                    .create_attempts
                    .lock()
                    .expect("create recorder is not poisoned");
                attempts.push(spec.clone());
                attempts.len()
            };
            if attempt <= self.collide_first.load(Ordering::SeqCst)
                && let harn_vcs::WorktreeBranch::NewBranch { branch_name, .. } = &spec.branch
            {
                return Err(if attempt % 2 == 1 {
                    VcsError::BranchAlreadyExists {
                        branch: branch_name.clone(),
                    }
                } else {
                    VcsError::BranchInUse {
                        branch: branch_name.clone(),
                        conflict_path: repo_root.to_owned(),
                    }
                });
            }
            let active = self.in_flight_creates.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent_creates
                .fetch_max(active, Ordering::SeqCst);
            self.create_entered.notify_waiters();
            if !self.create_delay.is_zero() {
                time::sleep(self.create_delay).await;
            }
            let res = self.inner.create_workspace(repo_root, spec).await;
            self.in_flight_creates.fetch_sub(1, Ordering::SeqCst);
            res
        })
    }

    fn create_child_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: ChildWorktreeSpec,
    ) -> VcsBoxFuture<'a, Result<CreatedWorkspace, VcsError>> {
        self.inner.create_child_workspace(repo_root, spec)
    }

    fn inspect_dirty<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> VcsBoxFuture<'a, Result<WorkspaceDirtyStatus, VcsError>> {
        self.telemetry.dirty_checks.fetch_add(1, Ordering::SeqCst);
        self.inner.inspect_dirty(workspace_path)
    }

    fn diff<'a>(
        &'a self,
        workspace_path: &'a Path,
        scope: VcsDiffScope,
        detail: DiffDetail,
    ) -> VcsBoxFuture<'a, Result<WorkspaceDiff, VcsError>> {
        self.inner.diff(workspace_path, scope, detail)
    }

    fn snapshot_facts<'a>(
        &'a self,
        workspace_path: &'a Path,
        base_ref: &'a str,
    ) -> VcsBoxFuture<'a, Result<VcsSnapshotFacts, VcsError>> {
        self.inner.snapshot_facts(workspace_path, base_ref)
    }

    fn delete_local_branch_at_oid<'a>(
        &'a self,
        repo_root: &'a Path,
        branch_name: &'a str,
        expected_oid: &'a str,
    ) -> VcsBoxFuture<'a, Result<(), VcsError>> {
        self.inner
            .delete_local_branch_at_oid(repo_root, branch_name, expected_oid)
    }

    fn remove_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        workspace_path: &'a Path,
        mode: RemoveMode,
    ) -> VcsBoxFuture<'a, Result<(), VcsError>> {
        Box::pin(async move {
            self.telemetry
                .record(format!("vcs_remove:{}", workspace_path.display()));
            self.inner
                .remove_workspace(repo_root, workspace_path, mode)
                .await
        })
    }
}

pub(super) async fn wait_for_focus_counts(client: &mut RpcClient, expected: FocusCounts) {
    let deadline = time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for FocusCounts {expected:?}"
        );
        let notif = time::timeout(remaining, client.next_notification())
            .await
            .expect("timed out waiting for notification");
        if notif.method == NOTIF_FOCUS_COUNTS_CHANGED {
            let counts: FocusCountsChangedNotification =
                serde_json::from_value(notif.params.expect("focus notification must have params"))
                    .expect("focus notification should deserialize");
            if FocusCounts::from(counts) == expected {
                return;
            }
        }
    }
}
