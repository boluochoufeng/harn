//! Capturing fake driver, fault-injectable Git VCS, and fixture repo helpers for annotation tests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture as AgentBoxFuture, DriverError, DriverEvent,
    DriverHealth, DriverInstanceProfile, DriverProbeSpec, EventStream, SessionStartSpec,
    TurnRequest,
};
use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{ApprovalDecision, ApprovalId, DiffDetail, DriverKind, RemoveMode, TurnId};
use harn_vcs::{
    BoxFuture as VcsBoxFuture, ChildWorktreeSpec, CreatedWorkspace, GitVcs, NewWorktreeSpec,
    VcsDiffScope, VcsError, VcsSnapshotFacts, WorkspaceDiff, WorkspaceDirtyStatus, WorkspaceVcs,
    WorktreeInfo,
};
use tokio::sync::{Notify, mpsc};

use crate::common::{MpscEventStream, RpcClient, ShortTempDir, init_git_repo_with_file};

pub(super) fn init_git_repo(dir: &Path, default_branch: &str) -> PathBuf {
    init_git_repo_with_file(
        dir,
        default_branch,
        "src.rs",
        "fn alpha() {\n    let a = 1;\n    let old_removed = 2;\n    let old_removed_2 = 3;\n    println!(\"{a}\");\n}\n",
    )
}

/// Fake Codex driver that captures every dispatched prompt, optionally holds a turn open
/// when prompted with `"hold_turn"`, and supports pausing `start_session` for concurrency tests.
#[derive(Default)]
pub(super) struct CapturingDriverState {
    prompts: Mutex<Vec<String>>,
    start_entered: Arc<Notify>,
    start_gate: Mutex<Option<Arc<Notify>>>,
}

impl CapturingDriverState {
    pub(super) fn prompts(&self) -> Vec<String> {
        self.prompts.lock().expect("prompts mutex poisoned").clone()
    }

    pub(super) fn pause_next_start(&self) -> (Arc<Notify>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        *self.start_gate.lock().expect("start_gate mutex poisoned") = Some(Arc::clone(&gate));
        (Arc::clone(&self.start_entered), gate)
    }
}

pub(super) struct CapturingFakeDriver {
    state: Arc<CapturingDriverState>,
    session_seq: AtomicU64,
}

impl CapturingFakeDriver {
    pub(super) fn new(state: Arc<CapturingDriverState>) -> Self {
        Self {
            state,
            session_seq: AtomicU64::new(1),
        }
    }
}

struct CapturingFakeSession {
    provider_session_id: String,
    state: Arc<CapturingDriverState>,
    active_tx: Mutex<Option<mpsc::UnboundedSender<Result<DriverEvent, DriverError>>>>,
}

impl AgentDriver for CapturingFakeDriver {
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
                agent_name: Some("Capturing Fake Codex".to_owned()),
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
            .unwrap_or_else(|| format!("cap_sid_{seq}"));
        let state = Arc::clone(&self.state);
        let start_entered = Arc::clone(&self.state.start_entered);
        let gate = self
            .state
            .start_gate
            .lock()
            .expect("start_gate mutex poisoned")
            .take();
        Box::pin(async move {
            start_entered.notify_waiters();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            let session: Box<dyn AgentSession> = Box::new(CapturingFakeSession {
                provider_session_id: sid,
                state,
                active_tx: Mutex::new(None),
            });
            Ok(session)
        })
    }
}

impl AgentSession for CapturingFakeSession {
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
        self.state
            .prompts
            .lock()
            .expect("prompts mutex poisoned")
            .push(prompt.clone());
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(Ok(DriverEvent::TurnStarted {
            turn_id: turn_id.clone(),
            provider_turn_id: Some(turn_id.to_string()),
        }));
        if prompt == "hold_turn" {
            *self.active_tx.lock().expect("active_tx mutex poisoned") = Some(tx);
        } else {
            let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
                turn_id: turn_id.clone(),
                item_id: "msg_1".to_owned(),
                text: "acknowledged annotations".to_owned(),
                phase: None,
            }));
            let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                turn_id,
                duration_ms: Some(5),
            }));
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
        let _ = self
            .active_tx
            .lock()
            .expect("active_tx mutex poisoned")
            .take();
        Box::pin(async { Ok(()) })
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) enum DiffFaultMode {
    #[default]
    Normal,
    Timeout,
    NotARepository,
    RefNotFound,
    TruncatedEmpty,
}

/// Wrapper around [`GitVcs`] that can inject transient/recoverable `diff()` failures or truncated
/// responses to verify reconciliation never corrupts open annotations.
pub(super) struct FaultInjectableGitVcs {
    inner: GitVcs,
    fault_mode: Arc<Mutex<DiffFaultMode>>,
    pub(super) removal_pause: Option<(Arc<Notify>, Arc<Notify>)>,
}

impl FaultInjectableGitVcs {
    pub(super) fn new(fault_mode: Arc<Mutex<DiffFaultMode>>) -> Self {
        Self {
            inner: GitVcs::new(),
            fault_mode,
            removal_pause: None,
        }
    }
}

impl WorkspaceVcs for FaultInjectableGitVcs {
    fn ensure_workspace_root<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> VcsBoxFuture<'a, Result<(), VcsError>> {
        self.inner.ensure_workspace_root(workspace_path)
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
        self.inner.create_workspace(repo_root, spec)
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
        self.inner.inspect_dirty(workspace_path)
    }

    fn list_worktrees<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> VcsBoxFuture<'a, Result<Vec<WorktreeInfo>, VcsError>> {
        self.inner.list_worktrees(repo_root)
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
            if let Some((entered, resume)) = &self.removal_pause {
                entered.notify_one();
                resume.notified().await;
            }
            self.inner
                .remove_workspace(repo_root, workspace_path, mode)
                .await
        })
    }

    fn diff<'a>(
        &'a self,
        workspace_path: &'a Path,
        scope: VcsDiffScope,
        detail: DiffDetail,
    ) -> VcsBoxFuture<'a, Result<WorkspaceDiff, VcsError>> {
        let mode = *self.fault_mode.lock().expect("fault_mode mutex poisoned");
        match mode {
            DiffFaultMode::Normal => self.inner.diff(workspace_path, scope, detail),
            DiffFaultMode::Timeout => Box::pin(async {
                Err(VcsError::CommandTimedOut {
                    program: "git".to_owned(),
                    args: "diff".to_owned(),
                    timeout_secs: 30,
                })
            }),
            DiffFaultMode::NotARepository => {
                let path = workspace_path.to_path_buf();
                Box::pin(async move { Err(VcsError::NotARepository { path }) })
            }
            DiffFaultMode::RefNotFound => Box::pin(async {
                Err(VcsError::RefNotFound {
                    reference: "main".to_owned(),
                })
            }),
            DiffFaultMode::TruncatedEmpty => Box::pin(async {
                Ok(WorkspaceDiff {
                    files: Vec::new(),
                    total_additions: 0,
                    total_deletions: 0,
                    is_truncated: true,
                })
            }),
        }
    }

    fn snapshot_facts<'a>(
        &'a self,
        workspace_path: &'a Path,
        base_ref: &'a str,
    ) -> VcsBoxFuture<'a, Result<VcsSnapshotFacts, VcsError>> {
        self.inner.snapshot_facts(workspace_path, base_ref)
    }
}

pub(super) async fn start_daemon(
    dir: &ShortTempDir,
    driver_state: Arc<CapturingDriverState>,
    vcs: Arc<dyn WorkspaceVcs>,
) -> (DaemonServer, RpcClient) {
    let mut registry = DriverRegistry::empty();
    registry.register(Arc::new(CapturingFakeDriver::new(driver_state)));
    let config = DaemonConfig::from_data_dir(dir.data_dir())
        .expect("short test home fits the Unix socket limit");
    let server = DaemonServer::start_with_drivers_and_vcs(&config, registry, vcs)
        .await
        .expect("daemon should start");
    let client = RpcClient::connect(server.socket_path()).await;
    (server, client)
}

/// Captures the exact fixture selection without requiring surrounding context.
pub(super) fn expected(lines: &[&str]) -> harn_protocol::ExpectedAnchor {
    harn_protocol::ExpectedAnchor {
        target_lines: lines.iter().map(|line| line.to_string()).collect(),
        before_context: vec![],
        after_context: vec![],
    }
}

/// Reads the actual baseline hunk observed before a write.
pub(super) async fn baseline_fingerprint(
    client: &mut RpcClient,
    workspace: &harn_protocol::WorkspaceId,
    path: &str,
) -> String {
    let diff: harn_protocol::WorkspaceDiffResult = client
        .call(
            harn_protocol::METHOD_WORKSPACE_DIFF,
            Some(harn_protocol::WorkspaceDiffParams {
                workspace_id: workspace.clone(),
                scope: harn_protocol::DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    diff.files
        .iter()
        .find(|f| f.old_path.as_deref() == Some(path))
        .expect("fixture deletes lines from this baseline file")
        .hunks[0]
        .hunk_fingerprint
        .clone()
}

/// Builds reviewed items in wire order.
pub(super) fn items(
    ids: Vec<harn_protocol::AnnotationId>,
    expected_revision: u64,
) -> Vec<harn_protocol::AnnotationBatchItem> {
    ids.into_iter()
        .map(|id| harn_protocol::AnnotationBatchItem {
            id,
            expected_revision,
        })
        .collect()
}
