//! End-to-end workspace diff & annotation integration tests for `harn-daemon`:
//! `workspace.diff` (`WorkingTree` & `AgainstBase`), `annotation.{create,list,update,delete}`,
//! Exception #6 re-anchoring and detachment on both `New` and `Old` diff sides, transient VCS
//! error non-corruption, and `annotation.send_batch` Markdown assembly & atomic guards.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture as AgentBoxFuture, DriverError, DriverEvent,
    DriverHealth, DriverInstanceProfile, DriverProbeSpec, EventStream, SessionStartSpec,
    TurnRequest,
};
use harn_daemon::{BoundedLineReader, DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    AnnotationCreateParams, AnnotationCreateResult, AnnotationDeleteParams, AnnotationDeleteResult,
    AnnotationListParams, AnnotationListResult, AnnotationReconcileMode, AnnotationSendBatchParams,
    AnnotationSendBatchResult, AnnotationStatus, AnnotationUpdateParams, AnnotationUpdateResult,
    ApprovalDecision, ApprovalId, ClientKind, DiffDetail, DiffLineKind, DiffNoteAttachmentOrigin,
    DiffNoteAttachmentRef, DiffScope, DiffSide, DriverKind, EventKind, EventPayload, HomeIsolation,
    MAX_FRAME_BYTES, METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE, METHOD_ANNOTATION_LIST,
    METHOD_ANNOTATION_SEND_BATCH, METHOD_ANNOTATION_UPDATE, METHOD_PROJECT_ADD,
    METHOD_PROVIDER_ADD_INSTANCE, METHOD_SYSTEM_HELLO, METHOD_THREAD_CREATE, METHOD_THREAD_EVENTS,
    METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_DIFF,
    METHOD_WORKSPACE_REGISTER_LOCAL, METHOD_WORKSPACE_REMOVE, PROTOCOL_VERSION, ProjectAddParams,
    ProjectAddResult, PromptAttachment, PromptAttachmentKind, PromptContext,
    ProviderAddInstanceParams, ProviderAddInstanceResult, RPC_CODE_ANNOTATION_DETACHED,
    RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS, RPC_CODE_INVALID_STATE_TRANSITION,
    RPC_CODE_NOT_FOUND, RemoveMode, RequestId, RpcErrorKind, RpcErrorObject, RpcFrame, RpcRequest,
    RpcResponse, SystemHelloParams, SystemHelloResult, ThreadCreateParams, ThreadCreateResult,
    ThreadEventsParams, ThreadEventsResult, ThreadSendMessageParams, ThreadSendMessageResult,
    TurnId, WorkspaceChildPolicy, WorkspaceCreateMode, WorkspaceCreateParams,
    WorkspaceCreateResult, WorkspaceDiffParams, WorkspaceDiffResult, WorkspaceRegisterLocalParams,
    WorkspaceRegisterLocalResult, WorkspaceRemoveParams, WorkspaceRemoveResult, decode_frame,
    encode_ndjson_line,
};
use harn_vcs::{
    BoxFuture as VcsBoxFuture, ChildWorktreeSpec, CreatedWorkspace, GitVcs, VcsDiffScope, VcsError,
    VcsSnapshotFacts, WorkspaceCreateSpec, WorkspaceDiff, WorkspaceDirtyStatus, WorkspaceVcs,
    WorktreeInfo,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Notify, mpsc};
use tokio::time;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct ShortTempDir {
    root: PathBuf,
}

impl ShortTempDir {
    fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("hg2b-{tag}-{pid}-{seq}"));
        fs::create_dir_all(&root).expect("short temp dir should be created");
        Self { root }
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("h")
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
    let output = cmd.output().expect("git command should spawn");
    assert!(
        output.status.success(),
        "git -C {} {:?} failed:\nstdout: {}\nstderr: {}",
        dir.display(),
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_git_repo(dir: &Path, default_branch: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("repo dir should be created");
    git_in(dir, &["init", "-b", default_branch]);
    git_in(dir, &["config", "user.name", "Harn Test"]);
    git_in(dir, &["config", "user.email", "test@harn.invalid"]);
    git_in(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(
        dir.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let old_removed = 2;\n    let old_removed_2 = 3;\n    println!(\"{a}\");\n}\n",
    )
    .expect("src.rs should write");
    git_in(dir, &["add", "src.rs"]);
    git_in(dir, &["commit", "-m", "initial commit"]);
    fs::canonicalize(dir).expect("repo dir should canonicalize")
}

struct RpcClient {
    reader: BoundedLineReader<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    next_id: i64,
}

impl RpcClient {
    async fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path)
            .await
            .expect("client should connect to harnd socket");
        let (read_half, write_half) = stream.into_split();
        let mut client = Self {
            reader: BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES),
            writer: write_half,
            next_id: 1,
        };
        let hello: SystemHelloResult = client
            .call(
                METHOD_SYSTEM_HELLO,
                Some(SystemHelloParams {
                    protocol_version: PROTOCOL_VERSION,
                    client_kind: ClientKind::Cli,
                }),
            )
            .await;
        assert_eq!(hello.harnd_version, env!("CARGO_PKG_VERSION"));
        client
    }

    async fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Option<P>,
    ) -> R {
        match self.call_raw(method, params).await {
            RpcResponse::Ok { result, .. } => {
                serde_json::from_value(result).expect("rpc result should deserialize")
            }
            RpcResponse::Err { error, .. } => {
                panic!("unexpected rpc error calling {method}: {error:?}")
            }
        }
    }

    async fn call_err<P: Serialize>(&mut self, method: &str, params: Option<P>) -> RpcErrorObject {
        match self.call_raw(method, params).await {
            RpcResponse::Err { error, .. } => error,
            RpcResponse::Ok { result, .. } => {
                panic!("expected rpc error calling {method}, got ok: {result}")
            }
        }
    }

    async fn call_raw<P: Serialize>(&mut self, method: &str, params: Option<P>) -> RpcResponse {
        let id = RequestId::Int(self.next_id);
        self.next_id += 1;
        let params_val = params.map(|p| serde_json::to_value(p).expect("params should serialize"));
        let line = encode_ndjson_line(&RpcFrame::Request(RpcRequest::new(
            id.clone(),
            method,
            params_val,
        )))
        .expect("request frame should encode");
        self.writer
            .write_all(line.as_bytes())
            .await
            .expect("write should succeed");
        self.writer.flush().await.expect("flush should succeed");

        loop {
            let raw = time::timeout(Duration::from_secs(5), self.reader.next_line())
                .await
                .expect("reading frame timed out")
                .expect("frame read failed")
                .expect("unexpected EOF while waiting for frame");
            match decode_frame(&raw).expect("server frame must be valid JSON-RPC") {
                RpcFrame::Response(resp) => {
                    assert_eq!(resp.id(), Some(&id));
                    return resp;
                }
                RpcFrame::Notification(_) => {}
                RpcFrame::Request(req) => panic!("unexpected server request: {req:?}"),
            }
        }
    }
}

struct MpscEventStream {
    rx: mpsc::UnboundedReceiver<Result<DriverEvent, DriverError>>,
}

impl Stream for MpscEventStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

/// Fake Codex driver that captures every dispatched prompt, optionally holds a turn open
/// when prompted with `"hold_turn"`, and supports pausing `start_session` for concurrency tests.
#[derive(Default)]
struct CapturingDriverState {
    prompts: Mutex<Vec<String>>,
    start_entered: Arc<Notify>,
    start_gate: Mutex<Option<Arc<Notify>>>,
}

impl CapturingDriverState {
    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().expect("prompts mutex poisoned").clone()
    }

    fn pause_next_start(&self) -> (Arc<Notify>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        *self.start_gate.lock().expect("start_gate mutex poisoned") = Some(Arc::clone(&gate));
        (Arc::clone(&self.start_entered), gate)
    }
}

struct CapturingFakeDriver {
    state: Arc<CapturingDriverState>,
    session_seq: AtomicU64,
}

impl CapturingFakeDriver {
    fn new(state: Arc<CapturingDriverState>) -> Self {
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
                supports_per_model_effort_probe: false,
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
                default_permission_mode: Some("own".to_owned()),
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
enum DiffFaultMode {
    #[default]
    Normal,
    Timeout,
    NotARepository,
    RefNotFound,
    TruncatedEmpty,
}

/// Wrapper around [`GitVcs`] that can inject transient/recoverable `diff()` failures or truncated
/// responses to verify reconciliation never corrupts open annotations.
struct FaultInjectableGitVcs {
    inner: GitVcs,
    fault_mode: Arc<Mutex<DiffFaultMode>>,
    removal_pause: Option<(Arc<Notify>, Arc<Notify>)>,
}

impl FaultInjectableGitVcs {
    fn new(fault_mode: Arc<Mutex<DiffFaultMode>>) -> Self {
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

    fn detect_default_base_ref<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> VcsBoxFuture<'a, Result<String, VcsError>> {
        self.inner.detect_default_base_ref(repo_root)
    }

    fn create_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: WorkspaceCreateSpec,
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

async fn start_daemon(
    dir: &ShortTempDir,
    driver_state: Arc<CapturingDriverState>,
    vcs: Arc<dyn WorkspaceVcs>,
) -> (DaemonServer, RpcClient) {
    let mut registry = DriverRegistry::empty();
    registry.register(Arc::new(CapturingFakeDriver::new(driver_state)));
    let config = DaemonConfig::from_data_dir(dir.data_dir());
    let server = DaemonServer::start_with_drivers_and_vcs(&config, registry, vcs)
        .await
        .expect("daemon should start");
    let client = RpcClient::connect(server.socket_path()).await;
    (server, client)
}

#[tokio::test]
async fn workspace_diff_working_tree_against_base_and_non_git_errors() {
    let dir = ShortTempDir::new("diff");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, driver_state, Arc::new(GitVcs::new())).await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("diff-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let diff_project_id = added.project.id.clone();

    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: diff_project_id.clone(),
                name: Some("feat-diff".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/diff".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Advance `main` independently so we verify `AgainstBase` uses merge-base, not moving `main`.
    fs::write(repo.join("main_only.txt"), "from main\n").expect("main_only should write");
    git_in(&repo, &["add", "main_only.txt"]);
    git_in(&repo, &["commit", "-m", "advance main"]);

    // Commit one change in the worktree, then leave an uncommitted edit + untracked file.
    fs::write(wt_path.join("committed.rs"), "pub fn ok() -> u32 { 1 }\n").unwrap();
    git_in(&wt_path, &["add", "committed.rs"]);
    git_in(&wt_path, &["commit", "-m", "add committed.rs"]);

    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let replaced = 99;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    fs::write(wt_path.join("notes.txt"), "untracked line\n").unwrap();

    // WorkingTree diff sees uncommitted `src.rs` + untracked `notes.txt`, not `committed.rs`.
    let wt_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: created.workspace.id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(wt_diff.scope, DiffScope::WorkingTree);
    assert_eq!(wt_diff.base_ref, "main");
    assert!(!wt_diff.is_truncated);
    let wt_paths: Vec<&str> = wt_diff
        .files
        .iter()
        .map(harn_protocol::FileDiff::display_path)
        .collect();
    assert_eq!(wt_paths, vec!["notes.txt", "src.rs"]);

    // AgainstBase diff includes `committed.rs`, `notes.txt`, and `src.rs`, excluding `main_only.txt`.
    let base_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: created.workspace.id.clone(),
                scope: DiffScope::AgainstBase,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(base_diff.scope, DiffScope::AgainstBase);
    let base_paths: Vec<&str> = base_diff
        .files
        .iter()
        .map(harn_protocol::FileDiff::display_path)
        .collect();
    assert_eq!(base_paths, vec!["committed.rs", "notes.txt", "src.rs"]);

    // Missing workspace returns NotFound (-32001).
    let missing_err = client
        .call_err(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: harn_protocol::WorkspaceId::try_new("ws_missing").unwrap(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(missing_err.code, RPC_CODE_NOT_FOUND);

    // Non-Git `register_local` directory returns InvalidParams (-32602).
    let plain_dir = dir.path("plain");
    fs::create_dir_all(&plain_dir).unwrap();
    let local_ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: diff_project_id,
                name: Some("plain".to_owned()),
                path: plain_dir.to_string_lossy().into_owned(),
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let non_git_err = client
        .call_err(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: local_ws.workspace.id,
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(non_git_err.code, RPC_CODE_INVALID_PARAMS);

    // Nested subdirectory of a Git repo registered via `register_local`: diff and `Old`-side
    // reject (not a Git root), while `New`-side annotation against files inside the subdirectory
    // succeeds cleanly.
    let nested_dir = repo.join("packages/sub");
    fs::create_dir_all(&nested_dir).unwrap();
    fs::write(
        nested_dir.join("local.rs"),
        "pub fn sub_fn() -> u32 { 7 }\n",
    )
    .unwrap();
    let nested_ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: added.project.id,
                name: Some("nested-sub".to_owned()),
                path: nested_dir.to_string_lossy().into_owned(),
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let nested_diff_err = client
        .call_err(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: nested_ws.workspace.id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(nested_diff_err.code, RPC_CODE_INVALID_PARAMS);

    let nested_old_err = client
        .call_err(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: nested_ws.workspace.id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "old side on nested dir".to_owned(),
            }),
        )
        .await;
    assert_eq!(nested_old_err.code, RPC_CODE_INVALID_PARAMS);

    let nested_new: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: nested_ws.workspace.id,
                file_path: "local.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 1,
                end_line: 1,
                hunk_fingerprint: None,
                body_md: "new side on nested dir works".to_owned(),
            }),
        )
        .await;
    assert_eq!(nested_new.annotation.file_path, "local.rs");

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn removal_blocks_annotation_updates_deletes_and_live_reconciliation() {
    let dir = ShortTempDir::new("removing");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let mut vcs = FaultInjectableGitVcs::new(Arc::default());
    vcs.removal_pause = Some((Arc::clone(&entered), Arc::clone(&resume)));
    let (server, mut client) = start_daemon(&dir, Arc::default(), Arc::new(vcs)).await;
    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "remove-me".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let workspace_id = created.workspace.id;
    let annotation: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: workspace_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 1,
                end_line: 1,
                hunk_fingerprint: None,
                body_md: "Check this".to_owned(),
            }),
        )
        .await;
    let annotation_id = annotation.annotation.id;
    let mut remover = RpcClient::connect(server.socket_path()).await;
    let params = WorkspaceRemoveParams {
        workspace_id: workspace_id.clone(),
        remove_mode: RemoveMode::Force,
        child_policy: WorkspaceChildPolicy::RemoveChildren,
    };
    let removal = tokio::spawn(async move {
        remover
            .call::<_, WorkspaceRemoveResult>(METHOD_WORKSPACE_REMOVE, Some(params))
            .await
    });
    time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();

    let update = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: annotation_id.clone(),
                body_md: Some("Edited".to_owned()),
                status: None,
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    let delete = client
        .call_err(
            METHOD_ANNOTATION_DELETE,
            Some(AnnotationDeleteParams { annotation_id }),
        )
        .await;
    let list = client
        .call_err(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: workspace_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    resume.notify_one();
    assert_eq!(removal.await.unwrap().removed_workspace_ids, [workspace_id]);
    for error in [update, delete, list] {
        assert_eq!(error.kind(), Some(&RpcErrorKind::InvalidStateTransition));
        assert_eq!(error.message, "workspace is currently being removed");
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn annotation_crud_validation_old_and_new_sides_and_status_transitions() {
    let dir = ShortTempDir::new("crud");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let outside = dir.path("outside.txt");
    fs::write(&outside, "secret outside workspace\n").unwrap();

    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, driver_state, Arc::new(GitVcs::new())).await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("crud-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-crud".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/crud".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Edit `src.rs` so lines 3..=4 are deleted on the old side and line 3 is added on the new side.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let fresh = 42;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    // Create a binary file, an out-of-workspace symlink, an in-workspace symlink targeting `.git`,
    // and a named pipe (FIFO) to verify non-regular files never block on open.
    fs::write(wt_path.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, wt_path.join("escape_link.txt")).unwrap();
        std::os::unix::fs::symlink(wt_path.join(".git"), wt_path.join("git_internal_link"))
            .unwrap();
        let fifo_status = Command::new("mkfifo")
            .arg(wt_path.join("named_pipe.fifo"))
            .status()
            .expect("mkfifo should spawn");
        assert!(fifo_status.success(), "mkfifo should create test FIFO");
    }

    // Confirm deleted line numbers via workspace.diff.
    let diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    let src_diff = diff
        .files
        .iter()
        .find(|f| f.display_path() == "src.rs")
        .expect("src.rs should be in diff");
    let deleted_lines: Vec<u32> = src_diff.hunks[0]
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Deleted)
        .filter_map(|l| l.old_line)
        .collect();
    assert_eq!(deleted_lines, vec![3, 4]);

    // Create a `New`-side annotation and an `Old`-side annotation on deleted lines 3..=4.
    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Consider naming `fresh` more descriptively.".to_owned(),
            }),
        )
        .await;
    assert_eq!(new_ann.annotation.side, DiffSide::New);
    assert_eq!(new_ann.annotation.status, AnnotationStatus::Open);
    assert!(new_ann.annotation.hunk_fingerprint.starts_with("v1:"));

    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: None,
                body_md: "Why were both old_removed vars deleted?".to_owned(),
            }),
        )
        .await;
    assert_eq!(old_ann.annotation.side, DiffSide::Old);
    assert_eq!(
        old_ann.annotation.hunk_fingerprint,
        src_diff.hunks[0].hunk_fingerprint
    );

    // Boundary rejections (including path aliases, canonical `.git` symlink, FIFO, oversized body).
    let oversized_body = "x".repeat(64 * 1024 + 1);
    let bad_cases: [(&str, DiffSide, u32, u32, &str); 16] = [
        ("../outside.txt", DiffSide::New, 1, 1, "note"),
        (".git/config", DiffSide::New, 1, 1, "note"),
        ("escape_link.txt", DiffSide::New, 1, 1, "note"),
        ("git_internal_link", DiffSide::New, 1, 1, "note"),
        ("named_pipe.fifo", DiffSide::New, 1, 1, "note"),
        ("src/./src.rs", DiffSide::New, 1, 1, "alias dot"),
        ("src//src.rs", DiffSide::New, 1, 1, "alias double slash"),
        ("src.rs/", DiffSide::New, 1, 1, "alias trailing slash"),
        ("blob.bin", DiffSide::New, 1, 1, "note"),
        ("src.rs", DiffSide::New, 0, 1, "note"),
        ("src.rs", DiffSide::New, 4, 2, "note"),
        ("src.rs", DiffSide::New, 1, 202, "note"),
        ("src.rs", DiffSide::New, 1, 1, "   "),
        ("src.rs", DiffSide::New, 1, 1, oversized_body.as_str()),
        ("src.rs", DiffSide::New, 1, 99, "out of bounds"),
        // Old-side line 2 is Context, not Deleted -> must reject.
        ("src.rs", DiffSide::Old, 2, 2, "context line not deleted"),
    ];
    for (file_path, side, start_line, end_line, body_md) in bad_cases {
        let err = client
            .call_err(
                METHOD_ANNOTATION_CREATE,
                Some(AnnotationCreateParams {
                    workspace_id: ws_id.clone(),
                    file_path: file_path.to_owned(),
                    side,
                    scope: DiffScope::WorkingTree,
                    start_line,
                    end_line,
                    hunk_fingerprint: None,
                    body_md: body_md.to_owned(),
                }),
            )
            .await;
        assert_eq!(
            err.code, RPC_CODE_INVALID_PARAMS,
            "expected invalid_params for ({file_path}, {side:?}, {start_line}..={end_line}, {body_md:?}), got {err:?}"
        );
    }

    // Status transitions: Open -> Resolved -> Open succeeds; manual Sent/Detached rejected.
    let resolved: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: Some("Updated review note.".to_owned()),
                status: Some(AnnotationStatus::Resolved),
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(resolved.annotation.status, AnnotationStatus::Resolved);
    assert_eq!(resolved.annotation.body_md, "Updated review note.");

    let list_resolved: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Resolved),
                file_path: Some("src.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(list_resolved.annotations.len(), 1);
    assert_eq!(list_resolved.annotations[0].id, new_ann.annotation.id);

    // Forbidden transitions take precedence over a range absent from the baseline diff.
    for forbidden_status in [AnnotationStatus::Sent, AnnotationStatus::Detached] {
        let err = client
            .call_err(
                METHOD_ANNOTATION_UPDATE,
                Some(AnnotationUpdateParams {
                    annotation_id: old_ann.annotation.id.clone(),
                    body_md: None,
                    status: Some(forbidden_status),
                    start_line: Some(999),
                    end_line: Some(999),
                    hunk_fingerprint: None,
                }),
            )
            .await;
        assert_eq!(err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    }

    let reopened: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Open),
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(reopened.annotation.status, AnnotationStatus::Open);

    // Delete works once, then returns NotFound.
    let deleted: AnnotationDeleteResult = client
        .call(
            METHOD_ANNOTATION_DELETE,
            Some(AnnotationDeleteParams {
                annotation_id: old_ann.annotation.id.clone(),
            }),
        )
        .await;
    assert!(deleted.ok);
    let repeat_err = client
        .call_err(
            METHOD_ANNOTATION_DELETE,
            Some(AnnotationDeleteParams {
                annotation_id: old_ann.annotation.id,
            }),
        )
        .await;
    assert_eq!(repeat_err.code, RPC_CODE_NOT_FOUND);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn exception6_reanchoring_detachment_and_transient_vcs_safety() {
    let dir = ShortTempDir::new("reanchor");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let fault_mode = Arc::new(Mutex::new(DiffFaultMode::Normal));
    let vcs = Arc::new(FaultInjectableGitVcs::new(Arc::clone(&fault_mode)));
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, driver_state, vcs).await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("reanchor-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-reanchor".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/reanchor".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Delete lines 3..=4 from `src.rs` and add two new lines so both New and Old anchors exist.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let target_one = compute_one();\n    let target_two = compute_two();\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: None,
                body_md: "Combine compute_one and compute_two.".to_owned(),
            }),
        )
        .await;
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: None,
                body_md: "Check callers of old_removed.".to_owned(),
            }),
        )
        .await;

    // 1. Insert 3 header lines above in `src.rs`: New-side shifts from 3..=4 to 6..=7;
    //    Old-side deleted lines are still deleted and stay Open.
    fs::write(
        wt_path.join("src.rs"),
        "// line 1\n// line 2\n// line 3\nfn alpha() {\n    let a = 1;\n    let target_one = compute_one();\n    let target_two = compute_two();\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let after_shift: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let shifted_new = after_shift
        .annotations
        .iter()
        .find(|a| a.id == new_ann.annotation.id)
        .expect("new_ann should remain open");
    assert_eq!(shifted_new.start_line, 6);
    assert_eq!(shifted_new.end_line, 7);
    let still_open_old = after_shift
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .expect("old_ann should remain open");
    assert_eq!(still_open_old.start_line, 3);
    assert_eq!(still_open_old.end_line, 4);

    // 2. Recoverable VCS failures (Timeout, NotARepository, RefNotFound) during `annotation.list`
    //    MUST propagate errors and NEVER corrupt `old_ann` into `Detached`.
    for (mode, expected_code) in [
        (DiffFaultMode::Timeout, RPC_CODE_INTERNAL_ERROR),
        (DiffFaultMode::NotARepository, RPC_CODE_INVALID_PARAMS),
        (DiffFaultMode::RefNotFound, RPC_CODE_INVALID_PARAMS),
    ] {
        *fault_mode.lock().unwrap() = mode;
        let err = client
            .call_err(
                METHOD_ANNOTATION_LIST,
                Some(AnnotationListParams {
                    workspace_id: ws_id.clone(),
                    status: None,
                    file_path: None,
                    reconcile: AnnotationReconcileMode::Live,
                }),
            )
            .await;
        assert_eq!(err.code, expected_code, "wrong error code for {mode:?}");
    }
    *fault_mode.lock().unwrap() = DiffFaultMode::Normal;

    let after_recovery: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(
        after_recovery.annotations.len(),
        2,
        "neither annotation should have been detached by recoverable VCS failures"
    );

    // 3. Rewrite the target lines AND restore the deleted old lines -> BOTH annotations detach
    //    and appear immediately when querying `status: Some(Detached)`.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let old_removed = 2;\n    let old_removed_2 = 3;\n    let totally_different = 999;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let detached_list: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Detached),
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(detached_list.annotations.len(), 2);

    // 4. Re-anchoring a Detached annotation requires updating coordinates; status-only reopen fails.
    let reopen_without_range_err = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Open),
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(
        reopen_without_range_err.code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );

    let reanchored: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Open),
                start_line: Some(5),
                end_line: Some(5),
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(reanchored.annotation.status, AnnotationStatus::Open);
    assert_eq!(reanchored.annotation.start_line, 5);
    assert_eq!(reanchored.annotation.end_line, 5);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn annotation_send_batch_assembles_markdown_fences_and_enforces_guards() {
    let dir = ShortTempDir::new("batch");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;

    let provider: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "test-codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("batch-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id.clone(),
                name: Some("wt-batch".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/batch".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    let other_ws: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-other".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/other".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;

    let busy_thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id.clone(),
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("busy".to_owned()),
            }),
        )
        .await;
    let target_thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id.clone(),
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("reviewer".to_owned()),
            }),
        )
        .await;
    let foreign_thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: other_ws.workspace.id,
                provider_instance_id: provider.instance.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("foreign".to_owned()),
            }),
        )
        .await;

    // Prepare files:
    // - `docs.md` containing triple backticks (to verify 4-backtick dynamic fence)
    // - `src.rs` with deleted lines 3..=4 and a disposable line we will later edit to trigger detach
    fs::write(
        wt_path.join("docs.md"),
        "# Example\n```rust\nfn demo() {}\n```\n",
    )
    .unwrap();
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let will_break = 7;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let fence_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "docs.md".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 2,
                end_line: 4,
                hunk_fingerprint: None,
                body_md: "Add error handling to the fenced snippet.".to_owned(),
            }),
        )
        .await;
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: None,
                body_md: "Double-check removal of legacy constants.".to_owned(),
            }),
        )
        .await;
    let breaking_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Rename will_break.".to_owned(),
            }),
        )
        .await;

    // 1. Parameter validation: empty list, duplicate IDs, cross-workspace thread.
    let empty_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                annotation_ids: Vec::new(),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(empty_err.code, RPC_CODE_INVALID_PARAMS);

    let dup_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                annotation_ids: vec![
                    fence_ann.annotation.id.clone(),
                    fence_ann.annotation.id.clone(),
                ],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(dup_err.code, RPC_CODE_INVALID_PARAMS);

    let foreign_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: foreign_thread.thread.id,
                annotation_ids: vec![fence_ann.annotation.id.clone()],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(foreign_err.code, RPC_CODE_INVALID_PARAMS);

    // 2. Busy thread guard: hold `busy_thread` in Running state and verify batch is rejected
    //    without marking annotations as `sent`.
    let _: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: busy_thread.thread.id.clone(),
                text: "hold_turn".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    let busy_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: busy_thread.thread.id,
                annotation_ids: vec![fence_ann.annotation.id.clone()],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(busy_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert_eq!(driver_state.prompts().len(), 1); // only "hold_turn"

    // 3. Detached batch rejection: modify `will_break` line so `breaking_ann` detaches, while
    //    `old_ann` (deleted lines 3..=4) and `fence_ann` remain valid.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let already_renamed = 7;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    let detached_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                annotation_ids: vec![
                    fence_ann.annotation.id.clone(),
                    old_ann.annotation.id.clone(),
                    breaking_ann.annotation.id.clone(),
                ],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(detached_err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert_eq!(
        detached_err.kind(),
        Some(&RpcErrorKind::AnnotationDetached {
            annotation_ids: vec![breaking_ann.annotation.id.clone()],
        })
    );
    // No turn was dispatched and valid annotations remain Open.
    assert_eq!(driver_state.prompts().len(), 1);
    let open_after_reject: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(open_after_reject.annotations.len(), 2);

    // 4. Happy path: send the two valid annotations (`New` with triple backticks + `Old` deleted).
    let sent: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                annotation_ids: vec![
                    old_ann.annotation.id.clone(),
                    fence_ann.annotation.id.clone(),
                ],
                extra_note: Some("Keep edits minimal and add tests.".to_owned()),
            }),
        )
        .await;
    assert_eq!(sent.sent_count, 2);
    assert_eq!(sent.annotations.len(), 2);
    for ann in &sent.annotations {
        assert_eq!(ann.status, AnnotationStatus::Sent);
        assert_eq!(ann.sent_thread_id.as_ref(), Some(&target_thread.thread.id));
    }

    let prompts = driver_state.prompts();
    assert_eq!(prompts.len(), 2);
    let batch_prompt = &prompts[1];
    assert!(batch_prompt.contains("Keep edits minimal and add tests."));
    assert!(batch_prompt.contains("### 1. `docs.md` (L2-L4)"));
    assert!(batch_prompt.contains("````\n```rust\nfn demo() {}\n```\n````"));
    assert!(batch_prompt.contains("Add error handling to the fenced snippet."));
    assert!(batch_prompt.contains("### 2. `src.rs` (deleted old L3-L4)"));
    assert!(
        batch_prompt
            .contains("```diff\n-    let old_removed = 2;\n-    let old_removed_2 = 3;\n```")
    );
    assert!(batch_prompt.contains("Double-check removal of legacy constants."));

    // 5. Re-sending an already-Sent annotation or editing its body is rejected; resolving succeeds.
    let resend_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: target_thread.thread.id,
                annotation_ids: vec![fence_ann.annotation.id.clone()],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(resend_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let edit_sent_err = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: fence_ann.annotation.id.clone(),
                body_md: Some("Trying to rewrite history".to_owned()),
                status: None,
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(edit_sent_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let move_sent_err = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: fence_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                start_line: Some(999),
                end_line: Some(999),
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(move_sent_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let resolve_sent: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: fence_ann.annotation.id,
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(resolve_sent.annotation.status, AnnotationStatus::Resolved);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn old_side_against_base_scope_and_renamed_file_anchoring() {
    let dir = ShortTempDir::new("rename");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;

    let provider: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "rename-codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("rename-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-rename".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/rename".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Rename `src.rs` -> `renamed.rs` while deleting line 3, and COMMIT it so `WorkingTree` is
    // completely clean while `AgainstBase` shows the rename + deletion.
    fs::remove_file(wt_path.join("src.rs")).unwrap();
    fs::write(
        wt_path.join("renamed.rs"),
        "fn alpha() {\n    let a = 1;\n    let old_removed_2 = 3;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    git_in(&wt_path, &["add", "-A"]);
    git_in(
        &wt_path,
        &["commit", "-m", "rename src.rs and delete line 3"],
    );

    // Verify WorkingTree diff is empty, while AgainstBase reports the rename.
    let wt_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert!(wt_diff.files.is_empty());

    let base_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::AgainstBase,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(base_diff.files.len(), 1);
    assert_eq!(base_diff.files[0].old_path.as_deref(), Some("src.rs"));
    assert_eq!(base_diff.files[0].new_path.as_deref(), Some("renamed.rs"));

    // Anchor on the deleted line using `AgainstBase` via BOTH `renamed.rs` (display_path) and
    // `src.rs` (old_path).
    let by_new_path: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "renamed.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::AgainstBase,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Confirm deletion after rename.".to_owned(),
            }),
        )
        .await;
    let by_old_path: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::AgainstBase,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Old path anchor still resolves.".to_owned(),
            }),
        )
        .await;

    // Both creations normalize `file_path` to the immutable baseline `old_path` (`src.rs`).
    assert_eq!(by_new_path.annotation.file_path, "src.rs");
    assert_eq!(by_old_path.annotation.file_path, "src.rs");
    assert_eq!(by_new_path.annotation.scope, DiffScope::AgainstBase);
    assert_eq!(by_old_path.annotation.scope, DiffScope::AgainstBase);

    // Even with a clean working tree, `annotation.list` reconciles against recorded `AgainstBase`
    // scope and exposes `scope` in the DTO while keeping both annotations `Open`.
    let listed: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: Some("src.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let ids: Vec<_> = listed.annotations.iter().map(|a| &a.id).collect();
    assert!(ids.contains(&&by_new_path.annotation.id));
    assert!(ids.contains(&&by_old_path.annotation.id));
    assert!(
        listed
            .annotations
            .iter()
            .all(|a| a.scope == DiffScope::AgainstBase)
    );

    // Second rename (`renamed.rs` -> `renamed_v2.rs`) PLUS recreating an unrelated `renamed.rs`:
    // because `file_path` is canonicalized to baseline `src.rs`, list, range update, and send_batch
    // all resolve against `src.rs -> renamed_v2.rs` without mislabeling the unrelated `renamed.rs`.
    fs::rename(wt_path.join("renamed.rs"), wt_path.join("renamed_v2.rs")).unwrap();
    fs::write(wt_path.join("renamed.rs"), "// brand new unrelated file\n").unwrap();
    let after_second_rename: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: Some("src.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let open_ids: Vec<_> = after_second_rename
        .annotations
        .iter()
        .map(|a| &a.id)
        .collect();
    assert!(open_ids.contains(&&by_new_path.annotation.id));
    assert!(open_ids.contains(&&by_old_path.annotation.id));

    // Range recapture (`annotation.update`) succeeds after second rename + recreation.
    let updated_range: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: by_new_path.annotation.id.clone(),
                body_md: None,
                status: None,
                start_line: Some(3),
                end_line: Some(3),
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(updated_range.annotation.file_path, "src.rs");

    // Batch send labels the authoritative baseline `src.rs`, NOT the recreated unrelated `renamed.rs`.
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("rename-review".to_owned()),
            }),
        )
        .await;
    let sent: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: thread.thread.id,
                annotation_ids: vec![by_new_path.annotation.id],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(sent.sent_count, 1);
    let prompts = driver_state.prompts();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("### 1. `src.rs` (deleted old L3)"));
    assert!(!prompts[0].contains("`renamed.rs`"));

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn concurrent_send_batch_and_update_are_serialized_per_workspace() {
    let dir = ShortTempDir::new("conc");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client1) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;
    let mut client2 = RpcClient::connect(server.socket_path()).await;
    let mut client3 = RpcClient::connect(server.socket_path()).await;

    let provider: ProviderAddInstanceResult = client1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "conc-codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let added: ProjectAddResult = client1
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("conc-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client1
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-conc".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/conc".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;

    let thread_a: ThreadCreateResult = client1
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id.clone(),
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("thread-a".to_owned()),
            }),
        )
        .await;
    let thread_b: ThreadCreateResult = client1
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("thread-b".to_owned()),
            }),
        )
        .await;

    let ann: AnnotationCreateResult = client1
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 2,
                end_line: 2,
                hunk_fingerprint: None,
                body_md: "Original body sent once.".to_owned(),
            }),
        )
        .await;

    // Pause Client 1 inside `start_session` while holding the workspace annotation lock.
    let (start_entered, release_start) = driver_state.pause_next_start();
    let ws_1 = ws_id.clone();
    let tid_a = thread_a.thread.id.clone();
    let ann_1 = ann.annotation.id.clone();
    let send1_task = tokio::spawn(async move {
        let res: AnnotationSendBatchResult = client1
            .call(
                METHOD_ANNOTATION_SEND_BATCH,
                Some(AnnotationSendBatchParams {
                    workspace_id: ws_1,
                    target_thread_id: tid_a,
                    annotation_ids: vec![ann_1],
                    extra_note: None,
                }),
            )
            .await;
        (client1, res)
    });

    time::timeout(Duration::from_secs(5), start_entered.notified())
        .await
        .expect("send1 should enter start_session");

    // While Client 1 is mid-launch, Client 2 attempts a competing `send_batch` to `thread_b`, and
    // Client 3 attempts to mutate `body_md`. Both must queue behind the per-workspace lock.
    let ws_2 = ws_id.clone();
    let tid_b = thread_b.thread.id.clone();
    let ann_2 = ann.annotation.id.clone();
    let send2_task = tokio::spawn(async move {
        client2
            .call_err(
                METHOD_ANNOTATION_SEND_BATCH,
                Some(AnnotationSendBatchParams {
                    workspace_id: ws_2,
                    target_thread_id: tid_b,
                    annotation_ids: vec![ann_2],
                    extra_note: None,
                }),
            )
            .await
    });

    let ann_3 = ann.annotation.id.clone();
    let update_task = tokio::spawn(async move {
        client3
            .call_err(
                METHOD_ANNOTATION_UPDATE,
                Some(AnnotationUpdateParams {
                    annotation_id: ann_3,
                    body_md: Some("Mutated mid-flight!".to_owned()),
                    status: None,
                    start_line: None,
                    end_line: None,
                    hunk_fingerprint: None,
                }),
            )
            .await
    });

    // Give both competing tasks a brief tick to reach the daemon before releasing Client 1.
    time::sleep(Duration::from_millis(40)).await;
    release_start.notify_waiters();

    let (mut client1, sent_res) = send1_task.await.unwrap();
    let send2_err = send2_task.await.unwrap();
    let update_err = update_task.await.unwrap();

    assert_eq!(sent_res.sent_count, 1);
    assert_eq!(send2_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert_eq!(update_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let prompts = driver_state.prompts();
    assert_eq!(
        prompts.len(),
        1,
        "annotation must be dispatched exactly once"
    );
    assert!(prompts[0].contains("Original body sent once."));
    assert!(!prompts[0].contains("Mutated mid-flight!"));

    let final_list: AnnotationListResult = client1
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id,
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(final_list.annotations.len(), 1);
    assert_eq!(final_list.annotations[0].status, AnnotationStatus::Sent);
    assert_eq!(
        final_list.annotations[0].body_md,
        "Original body sent once."
    );

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn send_batch_rejects_unverified_oversized_or_truncated_anchors_and_batch_cap() {
    let dir = ShortTempDir::new("unverified");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let fault_mode = Arc::new(Mutex::new(DiffFaultMode::Normal));
    let vcs = Arc::new(FaultInjectableGitVcs::new(Arc::clone(&fault_mode)));
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, Arc::clone(&driver_state), vcs).await;

    let provider: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "unv-codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("unv-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-unv".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/unv".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("unv-thread".to_owned()),
            }),
        )
        .await;

    // 1. Oversized `New`-side file after creation: `list` preserves `Open`, `send_batch` blocks.
    fs::write(wt_path.join("grow.txt"), "line one\nline two\n").unwrap();
    let grow_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "grow.txt".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 1,
                end_line: 1,
                hunk_fingerprint: None,
                body_md: "Review before growth.".to_owned(),
            }),
        )
        .await;
    let huge = vec![b'a'; 4 * 1024 * 1024 + 1024];
    fs::write(wt_path.join("grow.txt"), huge).unwrap();

    let list_after_grow: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: Some("grow.txt".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(list_after_grow.annotations.len(), 1);
    assert_eq!(
        list_after_grow.annotations[0].status,
        AnnotationStatus::Open
    );

    let send_oversized_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id.clone(),
                annotation_ids: vec![grow_ann.annotation.id],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(send_oversized_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert!(driver_state.prompts().is_empty());

    // 2. Truncated `Old`-side diff: `list` preserves `Open`, `send_batch` blocks without dispatch.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: None,
                body_md: "Old lines under truncated diff.".to_owned(),
            }),
        )
        .await;

    *fault_mode.lock().unwrap() = DiffFaultMode::TruncatedEmpty;
    let list_truncated: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: Some("src.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(list_truncated.annotations.len(), 1);

    let send_truncated_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id.clone(),
                annotation_ids: vec![old_ann.annotation.id],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(send_truncated_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert!(driver_state.prompts().is_empty());
    *fault_mode.lock().unwrap() = DiffFaultMode::Normal;

    // 3. Batch count cap (> 200) is rejected before loading or dispatching.
    let too_many_ids: Vec<_> = (0..201)
        .map(|i| harn_protocol::AnnotationId::try_new(format!("ann_{i}")).unwrap())
        .collect();
    let cap_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: thread.thread.id,
                annotation_ids: too_many_ids,
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(cap_err.code, RPC_CODE_INVALID_PARAMS);
    assert!(driver_state.prompts().is_empty());

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn send_batch_persists_sent_turn_backlink_and_structured_diff_note_context_across_restart() {
    let dir = ShortTempDir::new("backlink");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;

    let provider: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "p3a-codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("p3a-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-p3a".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/p3a".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Edit `src.rs` so old lines 3..=4 are deleted and new line 3 is added.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let replacement = 42;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let thread_b: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("thread-b".to_owned()),
            }),
        )
        .await;

    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: None,
                body_md: "Restore deleted validation check.".to_owned(),
            }),
        )
        .await;
    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Rename replacement to validated_count.".to_owned(),
            }),
        )
        .await;

    assert!(old_ann.annotation.sent_turn_id.is_none());
    let old_anchor = old_ann
        .annotation
        .anchor
        .as_ref()
        .expect("old annotation should expose anchor snapshot");
    assert_eq!(old_anchor.target_lines.len(), 2);

    // Manual composer `diff_note` send must preserve structured metadata without mutating status.
    let manual_send: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thread_b.thread.id.clone(),
                text: "Manual reference to old_ann".to_owned(),
                reasoning_effort: None,
                context: Some(PromptContext {
                    body_text: "Check this manually".to_owned(),
                    attachments: vec![PromptAttachment {
                        id: "att_manual_1".to_owned(),
                        kind: PromptAttachmentKind::DiffNote,
                        label: "src.rs:L3-L4 (old)".to_owned(),
                        payload: old_ann.annotation.body_md.clone(),
                        file_path: Some("src.rs".to_owned()),
                        source_thread_id: None,
                        source_turn_id: None,
                        diff_note: Some(DiffNoteAttachmentRef {
                            annotation_id: old_ann.annotation.id.clone(),
                            scope: DiffScope::WorkingTree,
                            side: DiffSide::Old,
                            start_line: 3,
                            end_line: 4,
                            hunk_fingerprint: old_ann.annotation.hunk_fingerprint.clone(),
                            origin: DiffNoteAttachmentOrigin::Manual,
                            anchor: old_ann.annotation.anchor.clone(),
                        }),
                    }],
                }),
            }),
        )
        .await;

    // Wait briefly for fake turn completion so thread_b returns to ready before batch send.
    time::sleep(Duration::from_millis(40)).await;

    let list_after_manual: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let manual_checked = list_after_manual
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .expect("old_ann should remain listed");
    assert_eq!(manual_checked.status, AnnotationStatus::Open);
    assert!(manual_checked.sent_thread_id.is_none());
    assert!(manual_checked.sent_turn_id.is_none());

    // Formal batch #1 sends old_ann to thread_b with extra_note.
    let batch_1: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread_b.thread.id.clone(),
                annotation_ids: vec![old_ann.annotation.id.clone()],
                extra_note: Some("Please apply carefully.".to_owned()),
            }),
        )
        .await;
    assert_eq!(batch_1.sent_count, 1);
    assert_ne!(batch_1.turn_id, manual_send.turn_id);
    assert_eq!(
        batch_1.annotations[0].sent_thread_id.as_ref(),
        Some(&thread_b.thread.id)
    );
    assert_eq!(
        batch_1.annotations[0].sent_turn_id.as_ref(),
        Some(&batch_1.turn_id)
    );

    time::sleep(Duration::from_millis(40)).await;

    // Formal batch #2 sends new_ann to the SAME thread_b -> distinct sent_turn_id.
    let batch_2: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread_b.thread.id.clone(),
                annotation_ids: vec![new_ann.annotation.id.clone()],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(batch_2.sent_count, 1);
    assert_ne!(batch_2.turn_id, batch_1.turn_id);
    assert_eq!(
        batch_2.annotations[0].sent_turn_id.as_ref(),
        Some(&batch_2.turn_id)
    );

    // Driver received full Markdown plain-text prompt for batch #1 including Additional instructions.
    let prompts = driver_state.prompts();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[1].contains("### 1. `src.rs` (deleted old L3-L4)"));
    assert!(prompts[1].contains("Restore deleted validation check."));
    assert!(prompts[1].contains("Additional instructions:\nPlease apply carefully."));

    // Shut down and restart daemon against the same DB to verify durable backlink + context replay.
    drop(client);
    server.shutdown().await.expect("daemon should shut down");

    let (restarted_server, mut client2) = start_daemon(
        &dir,
        Arc::new(CapturingDriverState::default()),
        Arc::new(GitVcs::new()),
    )
    .await;

    let reloaded_anns: AnnotationListResult = client2
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let reloaded_old = reloaded_anns
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .expect("old_ann should persist");
    let reloaded_new = reloaded_anns
        .annotations
        .iter()
        .find(|a| a.id == new_ann.annotation.id)
        .expect("new_ann should persist");
    assert_eq!(reloaded_old.sent_turn_id.as_ref(), Some(&batch_1.turn_id));
    assert_eq!(reloaded_new.sent_turn_id.as_ref(), Some(&batch_2.turn_id));
    assert!(reloaded_old.anchor.is_some());

    // Thread B event history preserves manual vs batch origins and structured diff_note attachments.
    let events_res: ThreadEventsResult = client2
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread_b.thread.id.clone(),
                after_seq: None,
                limit: Some(100),
            }),
        )
        .await;
    let user_events: Vec<_> = events_res
        .events
        .iter()
        .filter(|e| e.kind() == EventKind::UserMessage)
        .collect();
    assert_eq!(user_events.len(), 3);

    let batch1_ev = user_events
        .iter()
        .find(|e| e.turn_id.as_ref() == Some(&batch_1.turn_id))
        .expect("batch_1 turn event should exist");
    let EventPayload::UserMessage(batch1_msg) = &batch1_ev.payload else {
        panic!("expected UserMessage payload");
    };
    let batch1_ctx = batch1_msg.context.as_ref().expect("batch1 context");
    assert_eq!(batch1_ctx.body_text, "Please apply carefully.");
    assert_eq!(batch1_ctx.attachments.len(), 1);
    let batch1_att = &batch1_ctx.attachments[0];
    assert_eq!(batch1_att.kind, PromptAttachmentKind::DiffNote);
    assert_eq!(batch1_att.file_path.as_deref(), Some("src.rs"));
    assert_eq!(batch1_att.payload, "Restore deleted validation check.");
    let diff_note = batch1_att
        .diff_note
        .as_ref()
        .expect("batch attachment should carry diff_note");
    assert_eq!(diff_note.origin, DiffNoteAttachmentOrigin::Batch);
    assert_eq!(diff_note.annotation_id, old_ann.annotation.id);
    assert_eq!(diff_note.side, DiffSide::Old);
    assert_eq!(diff_note.start_line, 3);
    assert_eq!(diff_note.end_line, 4);
    assert!(
        diff_note
            .anchor
            .as_ref()
            .is_some_and(|a| a.target_lines.len() == 2)
    );

    // Resolving preserves sent_turn_id; reopening clears sent_thread_id and sent_turn_id.
    let resolved: AnnotationUpdateResult = client2
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: old_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(resolved.annotation.status, AnnotationStatus::Resolved);
    assert_eq!(
        resolved.annotation.sent_turn_id.as_ref(),
        Some(&batch_1.turn_id)
    );

    let reopened: AnnotationUpdateResult = client2
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: old_ann.annotation.id,
                body_md: None,
                status: Some(AnnotationStatus::Open),
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
            }),
        )
        .await;
    assert_eq!(reopened.annotation.status, AnnotationStatus::Open);
    assert!(reopened.annotation.sent_thread_id.is_none());
    assert!(reopened.annotation.sent_turn_id.is_none());

    restarted_server
        .shutdown()
        .await
        .expect("restarted daemon should shut down");
}

#[tokio::test]
async fn send_batch_detaches_ambiguous_shifted_duplicate_with_32012() {
    let dir = ShortTempDir::new("ambig");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;

    let provider: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "ambig-codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("ambig-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-ambig".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/ambig".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("ambig-thread".to_owned()),
            }),
        )
        .await;

    fs::write(
        wt_path.join("dup.rs"),
        "fn work() {\n    guard();\n    apply_important_patch();\n    finish();\n}\n",
    )
    .unwrap();

    let ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "dup.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Check this specific patch call.".to_owned(),
            }),
        )
        .await;

    // Shift original block down AND duplicate the exact snippet + surrounding context.
    fs::write(
        wt_path.join("dup.rs"),
        "// inserted header 1\n// inserted header 2\nfn work_a() {\n    guard();\n    apply_important_patch();\n    finish();\n}\nfn work_b() {\n    guard();\n    apply_important_patch();\n    finish();\n}\n",
    )
    .unwrap();

    let err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id,
                annotation_ids: vec![ann.annotation.id.clone()],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert!(
        driver_state.prompts().is_empty(),
        "ambiguous shifted duplicate must never dispatch a turn"
    );

    let list: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id,
                status: None,
                file_path: Some("dup.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(list.annotations.len(), 1);
    assert_eq!(list.annotations[0].status, AnnotationStatus::Detached);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn send_batch_rejects_rewritten_new_side_copied_elsewhere_and_tied_old_side_deletions_with_32012()
 {
    let dir = ShortTempDir::new("stale-send");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;

    let provider: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "stale-codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("stale-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-stale".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/stale".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.instance.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("stale-thread".to_owned()),
            }),
        )
        .await;

    // 1. New-side target rewritten at L3 while an unrelated function at L8 has the same statement
    //    with completely different surrounding context -> must detach and reject with -32012.
    fs::write(
        wt_path.join("rewrite.rs"),
        "fn alpha() {\n    step_alpha();\n    perform_auth_check();\n    done_alpha();\n}\n",
    )
    .unwrap();
    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "rewrite.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Review auth check in alpha.".to_owned(),
            }),
        )
        .await;

    fs::write(
        wt_path.join("rewrite.rs"),
        "fn alpha() {\n    step_alpha();\n    bypass_alpha();\n    done_alpha();\n}\nfn beta() {\n    step_beta();\n    perform_auth_check();\n    done_beta();\n    // unrelated tail\n}\n",
    )
    .unwrap();

    let new_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id.clone(),
                annotation_ids: vec![new_ann.annotation.id],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(new_err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert!(driver_state.prompts().is_empty());

    // 2. Old-side tied deletions after HEAD changes (neither hunk matches saved fingerprint and
    //    both match incomplete context) -> must detach and reject with -32012 instead of picking L3.
    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    legacy_check();\n    finish();\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\n// pad 5\n",
    )
    .unwrap();
    git_in(&wt_path, &["add", "old_tie.rs"]);
    git_in(&wt_path, &["commit", "-m", "add old_tie baseline"]);

    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    finish();\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\n// pad 5\n",
    )
    .unwrap();
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "old_tie.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                body_md: "Why was legacy_check removed?".to_owned(),
            }),
        )
        .await;

    // Advance HEAD with two nearly identical functions whose trailing lines differ from the saved
    // anchor, then delete `legacy_check()` from both so L3 (dist 0) and L13 tie with non-matching fps.
    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    legacy_check();\n    finish();\n    // changed tail 1\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\nfn check() {\n    prep();\n    legacy_check();\n    finish();\n    // changed tail 2\n}\n",
    )
    .unwrap();
    git_in(&wt_path, &["add", "old_tie.rs"]);
    git_in(
        &wt_path,
        &["commit", "-m", "rewrite HEAD with duplicate checks"],
    );

    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    finish();\n    // changed tail 1\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\nfn check() {\n    prep();\n    finish();\n    // changed tail 2\n}\n",
    )
    .unwrap();

    let old_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: thread.thread.id,
                annotation_ids: vec![old_ann.annotation.id],
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(old_err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert!(
        driver_state.prompts().is_empty(),
        "tied old-side deletions without matching fingerprint and full context must not dispatch"
    );

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_diff_summary_and_annotation_list_skip_reconcile_avoid_unnecessary_work() {
    let temp = ShortTempDir::new("sumskip");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let fault_mode = Arc::new(Mutex::new(DiffFaultMode::Normal));
    let vcs: Arc<dyn WorkspaceVcs> = Arc::new(FaultInjectableGitVcs::new(Arc::clone(&fault_mode)));

    let server = DaemonServer::start_with_drivers_and_vcs(
        &DaemonConfig::from_data_dir(temp.data_dir()),
        DriverRegistry::empty(),
        vcs,
    )
    .await
    .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    let proj: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_string_lossy().into_owned(),
                name: Some("SumSkip".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let ws: WorkspaceRegisterLocalResult = client
        .call(
            METHOD_WORKSPACE_REGISTER_LOCAL,
            Some(WorkspaceRegisterLocalParams {
                project_id: proj.project.id,
                path: repo.to_string_lossy().into_owned(),
                name: Some("Main".to_owned()),
                branch_or_change: None,
                base_ref: None,
            }),
        )
        .await;
    let ws_id = ws.workspace.id;

    fs::write(repo.join("src.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
    git_in(&repo, &["add", "src.rs"]);
    git_in(&repo, &["commit", "-m", "add src.rs"]);

    // Modify tracked file and create an untracked file.
    fs::write(
        repo.join("src.rs"),
        "fn alpha() {}\nfn beta_v2() {}\nfn gamma() {}\n",
    )
    .unwrap();
    fs::write(repo.join("notes.txt"), "one\ntwo\n").unwrap();

    // 1. DiffDetail::Summary returns exact totals and file list with empty hunks.
    let summary: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Summary,
            }),
        )
        .await;
    let full: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(summary.detail, DiffDetail::Summary);
    assert_eq!(full.detail, DiffDetail::Full);
    assert_eq!(summary.total_additions, full.total_additions);
    assert_eq!(summary.total_deletions, full.total_deletions);
    assert_eq!(summary.files.len(), full.files.len());
    assert!(summary.files.iter().all(|f| f.hunks.is_empty()));
    assert!(full.files.iter().any(|f| !f.hunks.is_empty()));

    // 2. Create both a `New`-side and an `Old`-side open annotation.
    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 2,
                end_line: 2,
                hunk_fingerprint: None,
                body_md: "Check beta_v2".to_owned(),
            }),
        )
        .await;
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 2,
                end_line: 2,
                hunk_fingerprint: None,
                body_md: "Why remove beta?".to_owned(),
            }),
        )
        .await;

    // Delete `src.rs` on disk and fault VCS diff so any live reconciliation attempt would detach
    // or fail; `AnnotationReconcileMode::Skip` must read directly from SQLite without touching FS/VCS.
    fs::remove_file(repo.join("src.rs")).unwrap();
    *fault_mode.lock().unwrap() = DiffFaultMode::Timeout;

    let skipped: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Skip,
            }),
        )
        .await;
    assert_eq!(skipped.annotations.len(), 2);
    assert!(
        skipped
            .annotations
            .iter()
            .all(|a| a.status == AnnotationStatus::Open),
        "skip reconcile must return persisted open status without running FS/VCS checks"
    );

    // Restoring VCS and running `AnnotationReconcileMode::Live` reconciles the missing file to Detached.
    *fault_mode.lock().unwrap() = DiffFaultMode::Normal;
    let live: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id,
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let new_after = live
        .annotations
        .iter()
        .find(|a| a.id == new_ann.annotation.id)
        .unwrap();
    let old_after = live
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .unwrap();
    assert_eq!(new_after.status, AnnotationStatus::Detached);
    assert_eq!(old_after.status, AnnotationStatus::Open);

    server.shutdown().await.expect("daemon should shut down");
}
