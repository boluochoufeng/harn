//! End-to-end workspace lifecycle & VCS integration tests for `harn-daemon`:
//! `project.add` default-branch detection, `project.remove`, `workspace.create`,
//! `workspace.remove` (`Safe`/`Force`, `KeepChildren`/`RemoveChildren`), Exception #8/#9,
//! in-place `GitBranch` safety, sibling worktree layout, per-project serialization, and
//! active `AgentSession` teardown before worktree deletion.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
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
    ApprovalDecision, ApprovalId, ClientKind, DriverKind, FocusCounts,
    FocusCountsChangedNotification, HomeIsolation, MAX_FRAME_BYTES, METHOD_PROJECT_ADD,
    METHOD_PROJECT_LIST, METHOD_PROJECT_REMOVE, METHOD_PROVIDER_ADD_INSTANCE, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_CREATE, METHOD_THREAD_LIST,
    METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_LIST,
    METHOD_WORKSPACE_REMOVE, NOTIF_FOCUS_COUNTS_CHANGED, PROTOCOL_VERSION, ProjectAddParams,
    ProjectAddResult, ProjectListParams, ProjectListResult, ProjectRemoveParams,
    ProjectRemoveResult, ProviderAddInstanceParams, ProviderAddInstanceResult,
    RPC_CODE_BRANCH_IN_USE, RPC_CODE_DIRTY_WORKSPACE, RPC_CODE_INVALID_PARAMS, RPC_CODE_NOT_FOUND,
    RemoveMode, RequestId, RpcErrorKind, RpcErrorObject, RpcFrame, RpcNotification, RpcRequest,
    RpcResponse, SystemHelloParams, SystemHelloResult, SystemStatusResult,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult, ThreadCreateParams,
    ThreadCreateResult, ThreadListParams, ThreadListResult, ThreadSendMessageParams,
    ThreadSendMessageResult, TurnId, VcsKind, WorkspaceChildPolicy, WorkspaceCreateMode,
    WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceListParams, WorkspaceListResult,
    WorkspaceRemoveParams, WorkspaceRemoveResult, decode_frame, encode_ndjson_line,
};
use harn_vcs::{
    BoxFuture as VcsBoxFuture, ChildWorktreeSpec, CreatedWorkspace, DiffDetail, GitVcs,
    VcsDiffScope, VcsError, VcsSnapshotFacts, WorkspaceCreateSpec, WorkspaceDiff,
    WorkspaceDirtyStatus, WorkspaceVcs, WorktreeInfo,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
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
        let root = std::env::temp_dir().join(format!("hg2-{tag}-{pid}-{seq}"));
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
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git command should spawn");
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
    fs::write(dir.join("README.md"), "hello harn\n").expect("README should write");
    git_in(dir, &["add", "README.md"]);
    git_in(dir, &["commit", "-m", "initial commit"]);
    fs::canonicalize(dir).expect("repo dir should canonicalize")
}

fn init_unborn_git_repo(dir: &Path, default_branch: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("unborn repo dir should be created");
    git_in(dir, &["init", "-b", default_branch]);
    git_in(dir, &["config", "user.name", "Harn Test"]);
    git_in(dir, &["config", "user.email", "test@harn.invalid"]);
    git_in(dir, &["config", "commit.gpgsign", "false"]);
    fs::canonicalize(dir).expect("unborn repo dir should canonicalize")
}

struct RpcClient {
    reader: BoundedLineReader<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    next_id: i64,
    buffered_notifications: Vec<RpcNotification>,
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
            buffered_notifications: Vec::new(),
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

    async fn subscribe_catalog(&mut self) {
        let _: SystemSubscribeEventsResult =
            self.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
        assert_eq!(
            self.next_notification().await.method,
            harn_protocol::NOTIF_CATALOG_SNAPSHOT
        );
        assert_eq!(
            self.next_notification().await.method,
            NOTIF_FOCUS_COUNTS_CHANGED
        );
    }

    async fn catalog_mutation(
        &mut self,
        sibling: &mut Self,
        method: &str,
        params: Value,
        kind: &str,
    ) -> Value {
        let result: Value = self.call(method, Some(params)).await;
        let mut expected = if method == harn_protocol::METHOD_PROVIDER_SET_SYSTEM_PROMPT {
            json!({
                "instance_id": result["id"],
                "system_prompt_append": result["system_prompt_append"],
                "updated_at_ms": result["updated_at_ms"],
            })
        } else {
            result.clone()
        };
        expected["kind"] = json!(kind);
        let change = RpcNotification::new(harn_protocol::NOTIF_CATALOG_CHANGED, Some(expected));
        // call_raw buffers only frames read before the matching response.
        assert_eq!(
            self.buffered_notifications.first(),
            Some(&change),
            "{method}"
        );
        self.buffered_notifications.remove(0);
        assert_eq!(sibling.next_notification().await, change, "{method}");
        result
    }

    async fn call_err<P: Serialize>(&mut self, method: &str, params: Option<P>) -> RpcErrorObject {
        match self.call_raw(method, params).await {
            RpcResponse::Err { error, .. } => error,
            RpcResponse::Ok { result, .. } => {
                panic!("expected rpc error calling {method}, got ok: {result}")
            }
        }
    }

    async fn send_request<P: Serialize>(&mut self, id: RequestId, method: &str, params: Option<P>) {
        let params_val = params.map(|p| serde_json::to_value(p).expect("params should serialize"));
        let line = encode_ndjson_line(&RpcFrame::Request(RpcRequest::new(id, method, params_val)))
            .expect("request frame should encode");
        self.writer
            .write_all(line.as_bytes())
            .await
            .expect("write should succeed");
        self.writer.flush().await.expect("flush should succeed");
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
            let frame = self.recv_frame().await;
            match frame {
                RpcFrame::Response(resp) => {
                    assert_eq!(resp.id(), Some(&id));
                    return resp;
                }
                RpcFrame::Notification(notif) => {
                    self.buffered_notifications.push(notif);
                }
                RpcFrame::Request(req) => panic!("unexpected server request: {req:?}"),
            }
        }
    }

    async fn recv_frame(&mut self) -> RpcFrame {
        let line = time::timeout(Duration::from_secs(5), self.reader.next_line())
            .await
            .expect("reading frame timed out")
            .expect("frame read failed")
            .expect("unexpected EOF while waiting for frame");
        decode_frame(&line).expect("server frame must be valid JSON-RPC")
    }

    async fn next_notification(&mut self) -> RpcNotification {
        if !self.buffered_notifications.is_empty() {
            return self.buffered_notifications.remove(0);
        }
        match self.recv_frame().await {
            RpcFrame::Notification(notif) => notif,
            other => panic!("expected notification, got {other:?}"),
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

#[derive(Debug, Default)]
struct TeardownTelemetry {
    started_sessions: AtomicUsize,
    cancelled_turns: AtomicUsize,
    closed_sessions: AtomicUsize,
    events: Mutex<Vec<String>>,
}

impl TeardownTelemetry {
    fn record(&self, event: impl Into<String>) {
        self.events
            .lock()
            .expect("telemetry events mutex poisoned")
            .push(event.into());
    }
}

/// Minimal fake Codex driver whose sessions stay open on `"hold_open"` until cancelled/closed,
/// or complete immediately into `Ready` on `"complete_ready"`.
struct HoldingFakeDriver {
    telemetry: Arc<TeardownTelemetry>,
    session_seq: AtomicU64,
    start_entered: Arc<Notify>,
    start_gate: Mutex<Option<Arc<Notify>>>,
}

impl HoldingFakeDriver {
    fn new(telemetry: Arc<TeardownTelemetry>) -> Self {
        Self {
            telemetry,
            session_seq: AtomicU64::new(1),
            start_entered: Arc::new(Notify::new()),
            start_gate: Mutex::new(None),
        }
    }

    fn pause_next_start(&self) -> (Arc<Notify>, Arc<Notify>) {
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
                supports_per_model_effort_probe: false,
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
        Box::pin(async { Ok(()) })
    }
}

/// Wrapper around [`GitVcs`] recording lifecycle ordering and enforcing/measuring concurrency.
struct InstrumentedGitVcs {
    inner: GitVcs,
    telemetry: Arc<TeardownTelemetry>,
    create_delay: Duration,
    in_flight_creates: AtomicUsize,
    max_concurrent_creates: AtomicUsize,
    create_entered: Arc<Notify>,
}

impl InstrumentedGitVcs {
    fn new(telemetry: Arc<TeardownTelemetry>, create_delay: Duration) -> Self {
        Self {
            inner: GitVcs::new(),
            telemetry,
            create_delay,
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
        self.inner.list_worktrees(repo_root)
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
        Box::pin(async move {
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

#[tokio::test]
async fn project_add_detects_default_branch_handles_unborn_plain_dirs_and_canonicalizes() {
    let temp = ShortTempDir::new("projadd");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    // 1. Git repo with custom default branch `trunk`, added via symlinked path -> canonicalized + detected `trunk`.
    let trunk_repo = init_git_repo(&temp.path("repo-trunk"), "trunk");
    let symlink_path = temp.path("repo-trunk-link");
    std::os::unix::fs::symlink(&trunk_repo, &symlink_path).expect("symlink should create");

    let added_trunk: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: symlink_path.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(added_trunk.project.root_path, trunk_repo.to_str().unwrap());
    assert_eq!(added_trunk.project.default_base_ref, "trunk");
    assert_eq!(added_trunk.project.name, "repo-trunk");

    // 2. Unborn Git repo initialized on `develop` (zero commits) -> detects `develop` cleanly,
    //    and creating a worktree against the unborn branch fails with InvalidParams (RefNotFound).
    let unborn_repo = init_unborn_git_repo(&temp.path("repo-unborn"), "develop");
    let added_unborn: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: unborn_repo.to_str().unwrap().to_owned(),
                name: Some("unborn".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(added_unborn.project.default_base_ref, "develop");

    let unborn_wt_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added_unborn.project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/init".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    assert_eq!(unborn_wt_err.code, RPC_CODE_INVALID_PARAMS);

    // 3. Plain non-Git directory -> falls back to `"main"`.
    let plain_dir = temp.path("plain-dir");
    fs::create_dir_all(&plain_dir).unwrap();
    let canonical_plain = fs::canonicalize(&plain_dir).unwrap();
    let added_plain: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: plain_dir.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(
        added_plain.project.root_path,
        canonical_plain.to_str().unwrap()
    );
    assert_eq!(added_plain.project.default_base_ref, "main");

    // 4. Explicit `default_base_ref` overrides detection.
    let explicit_repo = init_git_repo(&temp.path("repo-explicit"), "master");
    let added_explicit: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: explicit_repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: Some("release/v1".to_owned()),
            }),
        )
        .await;
    assert_eq!(added_explicit.project.default_base_ref, "release/v1");

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn catalog_mutations_precede_responses_and_reach_only_global_subscribers() {
    let temp = ShortTempDir::new("catalog");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start(&config).await.unwrap();
    let mut caller = RpcClient::connect(server.socket_path()).await;
    let mut sibling = RpcClient::connect(server.socket_path()).await;
    caller.subscribe_catalog().await;
    sibling.subscribe_catalog().await;

    let project = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_PROJECT_ADD,
            json!({"root_path": repo}),
            "project_upserted",
        )
        .await;
    let project_id = &project["project"]["id"];
    let local = caller
        .catalog_mutation(
            &mut sibling,
            harn_protocol::METHOD_WORKSPACE_REGISTER_LOCAL,
            json!({"project_id": project_id, "path": repo}),
            "workspace_upserted",
        )
        .await;
    let local_id = &local["workspace"]["id"];
    let mut filtered = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = filtered
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(json!({"workspace_id": local_id})),
        )
        .await;
    assert_eq!(
        filtered.next_notification().await.method,
        NOTIF_FOCUS_COUNTS_CHANGED
    );

    let linked = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_WORKSPACE_CREATE,
            json!({
                "project_id": project_id,
                "mode": {"kind": "new_worktree", "branch_name": "feature"}
            }),
            "workspace_upserted",
        )
        .await;
    let account = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_PROVIDER_ADD_INSTANCE,
            json!({"driver_kind": "agy", "label": "Agy"}),
            "provider_instance_upserted",
        )
        .await;
    let account_id = &account["instance"]["id"];
    caller
        .catalog_mutation(
            &mut sibling,
            harn_protocol::METHOD_PROVIDER_SET_SYSTEM_PROMPT,
            json!({"instance_id": account_id, "system_prompt_append": "Use Rust."}),
            "provider_system_prompt_updated",
        )
        .await;
    caller
        .catalog_mutation(
            &mut sibling,
            METHOD_THREAD_CREATE,
            json!({
                "workspace_id": local_id,
                "provider_instance_id": account_id,
                "permission_mode": "ask"
            }),
            "thread_upserted",
        )
        .await;
    caller
        .catalog_mutation(
            &mut sibling,
            METHOD_WORKSPACE_REMOVE,
            json!({"workspace_id": linked["workspace"]["id"]}),
            "workspaces_removed",
        )
        .await;
    // Focus counts follow the removal on every subscription, including the filtered one.
    for client in [&mut caller, &mut sibling, &mut filtered] {
        assert_eq!(
            client.next_notification().await.method,
            NOTIF_FOCUS_COUNTS_CHANGED
        );
    }
    let removed = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_PROJECT_REMOVE,
            json!({"project_id": project_id}),
            "project_removed",
        )
        .await;
    assert_eq!(removed["removed_workspace_ids"], json!([local_id]));
    assert_eq!(
        filtered.next_notification().await.method,
        NOTIF_FOCUS_COUNTS_CHANGED
    );
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_prompt_deltas_end_at_the_persisted_value() {
    let temp = ShortTempDir::new("prompts");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let account: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(json!({"driver_kind": "agy", "label": "Agy"})),
        )
        .await;
    client.subscribe_catalog().await;

    let edits = 32;
    for id in 1..=edits {
        client
            .send_request(
                RequestId::Int(id),
                harn_protocol::METHOD_PROVIDER_SET_SYSTEM_PROMPT,
                Some(json!({
                    "instance_id": account.instance.id,
                    "system_prompt_append": id.to_string()
                })),
            )
            .await;
    }
    let mut prompts = Vec::new();
    let mut responses = 0;
    while responses < edits {
        match client.recv_frame().await {
            RpcFrame::Notification(change) => {
                assert_eq!(change.method, harn_protocol::NOTIF_CATALOG_CHANGED);
                prompts.push(change.params.unwrap()["system_prompt_append"].take());
            }
            RpcFrame::Response(RpcResponse::Ok { result, .. }) => {
                assert!(prompts.contains(&result["system_prompt_append"]));
                responses += 1;
            }
            other => panic!("unexpected prompt update frame: {other:?}"),
        }
    }
    let listed: Value = client
        .call(harn_protocol::METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(prompts.len(), usize::try_from(edits).unwrap());
    assert_eq!(
        prompts.last().unwrap(),
        &listed["instances"][0]["system_prompt_append"]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn workspace_create_new_child_existing_branch_in_use_and_duplicate_in_place_preflight() {
    let temp = ShortTempDir::new("wscreate");
    let repo = init_git_repo(&temp.path("repo"), "main");
    // Create an extra local branch `alt` (not checked out) for in-place switch testing.
    git_in(&repo, &["branch", "alt"]);

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    let project = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;
    assert_eq!(project.default_base_ref, "main");

    // 1. Create a top-level linked worktree under `<harn_home>/worktrees/<project_id>/...`.
    let parent_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: Some("Auth".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(parent_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(parent_ws.branch_or_change, "feat/auth");
    assert_eq!(parent_ws.base_ref, "main");
    assert_eq!(parent_ws.name, "Auth");
    assert!(parent_ws.parent_workspace_id.is_none());

    let canonical_wt_parent = fs::canonicalize(config.worktrees_dir().join(project.id.as_str()))
        .expect("project worktrees dir should exist");
    let parent_path = PathBuf::from(&parent_ws.path);
    assert_eq!(parent_path.parent(), Some(canonical_wt_parent.as_path()));
    assert!(parent_path.exists());

    // Make a commit inside parent worktree so child derivation proves it branches from parent HEAD.
    fs::write(parent_path.join("auth.txt"), "auth v1\n").unwrap();
    git_in(&parent_path, &["add", "auth.txt"]);
    git_in(&parent_path, &["commit", "-m", "add auth"]);

    // 2. Derive child worktree from parent -> sibling directory (NEVER nested inside parent!).
    let child_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "fix/token".to_owned(),
                    base_ref: None,
                    parent_workspace_id: Some(parent_ws.id.clone()),
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(child_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(child_ws.parent_workspace_id, Some(parent_ws.id.clone()));
    assert_eq!(child_ws.branch_or_change, "fix/token");
    assert_eq!(child_ws.base_ref, "feat/auth");
    let child_path = PathBuf::from(&child_ws.path);
    assert_eq!(child_path.parent(), Some(canonical_wt_parent.as_path()));
    assert!(
        !child_path.starts_with(&parent_path),
        "child worktree must be a sibling, never nested inside parent"
    );
    assert!(
        child_path.join("auth.txt").exists(),
        "child worktree must inherit commits from parent branch"
    );

    // 3. Exception #9 (`branch_in_use`, -32011): attempting to create worktree on `feat/auth`
    //    or `main` returns exact canonical `conflict_path`.
    let conflict_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    assert_eq!(conflict_err.code, RPC_CODE_BRANCH_IN_USE);
    assert_eq!(
        conflict_err.kind(),
        Some(&RpcErrorKind::BranchInUse {
            conflict_path: parent_ws.path.clone(),
        })
    );

    // Attempting `ExistingBranch` on a branch already checked out in a linked worktree -> BranchInUse.
    let in_place_conflict = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await;
    assert_eq!(in_place_conflict.code, RPC_CODE_BRANCH_IN_USE);
    assert_eq!(
        in_place_conflict.kind(),
        Some(&RpcErrorKind::BranchInUse {
            conflict_path: parent_ws.path.clone(),
        })
    );

    // 4. Bind `main` in place (`ExistingBranch` -> `VcsKind::GitBranch` on repo root).
    let main_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "main".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(main_ws.vcs_kind, VcsKind::GitBranch);
    assert_eq!(main_ws.path, repo.to_str().unwrap());
    assert_eq!(main_ws.branch_or_change, "main");
    assert_eq!(git_in(&repo, &["branch", "--show-current"]), "main");

    // 5. Duplicate in-place preflight: calling `ExistingBranch { branch_name: "alt" }` while repo
    //    root is already registered must reject BEFORE running `git switch`, leaving repo on `main`.
    let dup_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "alt".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await;
    assert_eq!(dup_err.code, RPC_CODE_INVALID_PARAMS);
    assert_eq!(
        git_in(&repo, &["branch", "--show-current"]),
        "main",
        "failed duplicate ExistingBranch must never switch the already-registered repo branch"
    );

    // 6. Removing `GitBranch` unregisters DB row WITHOUT deleting the primary checkout on disk.
    let rm_main: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: main_ws.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_main.removed_workspace_ids, vec![main_ws.id]);
    assert!(rm_main.detached_child_ids.is_empty());
    assert!(
        repo.join("README.md").exists(),
        "primary repository working tree must never be deleted on GitBranch removal"
    );

    // Now that the primary checkout is unregistered, binding `alt` in place succeeds cleanly.
    let alt_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "alt".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(alt_ws.vcs_kind, VcsKind::GitBranch);
    assert_eq!(alt_ws.branch_or_change, "alt");
    assert_eq!(git_in(&repo, &["branch", "--show-current"]), "alt");

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn project_remove_deletes_worktrees_leaf_first_and_reports_catalog_order() {
    let temp = ShortTempDir::new("forest");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let telemetry = Arc::new(TeardownTelemetry::default());
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::ZERO,
    ));
    let server = DaemonServer::start_with_drivers_and_vcs(&config, DriverRegistry::empty(), vcs)
        .await
        .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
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
    let project_id = added.project.id;
    let project_dir = config.worktrees_dir().join(project_id.as_str());

    let mut ids = Vec::new();
    let mut expected = Vec::new();
    for branch in ["parent", "child", "grandchild"] {
        let created: WorkspaceCreateResult = client
            .call(
                METHOD_WORKSPACE_CREATE,
                Some(WorkspaceCreateParams {
                    project_id: project_id.clone(),
                    name: None,
                    mode: WorkspaceCreateMode::NewWorktree {
                        branch_name: branch.to_owned(),
                        base_ref: None,
                        parent_workspace_id: ids.last().cloned(),
                    },
                }),
            )
            .await;
        ids.push(created.workspace.id);
        expected.push(format!("vcs_remove:{}", created.workspace.path));
    }
    let removed: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id,
                remove_mode: RemoveMode::Force,
            }),
        )
        .await;
    assert_eq!(removed.removed_workspace_ids, ids);
    expected.reverse();
    assert_eq!(*telemetry.events.lock().unwrap(), expected);
    assert!(!project_dir.exists());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn workspace_remove_safe_force_keep_and_remove_children_atomic_preflight() {
    let temp = ShortTempDir::new("wsremove");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    let project = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    // Create tree: parent -> child -> grandchild, plus an independent leaf.
    let parent = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/parent".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;
    let child = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/child".to_owned(),
                    base_ref: None,
                    parent_workspace_id: Some(parent.id.clone()),
                },
            }),
        )
        .await
        .workspace;
    let grandchild = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/grandchild".to_owned(),
                    base_ref: None,
                    parent_workspace_id: Some(child.id.clone()),
                },
            }),
        )
        .await
        .workspace;
    let leaf = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/leaf".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    // 1. Clean leaf removes under Safe.
    let rm_leaf: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: leaf.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_leaf.removed_workspace_ids, vec![leaf.id]);
    assert!(!Path::new(&leaf.path).exists());
    let project_dir = config.worktrees_dir().join(project.id.as_str());
    assert!(project_dir.is_dir());

    // 2. Make grandchild dirty (2 untracked files) while parent & child remain clean.
    fs::write(Path::new(&grandchild.path).join("wip1.txt"), "a").unwrap();
    fs::write(Path::new(&grandchild.path).join("wip2.txt"), "b").unwrap();

    // Safe + RemoveChildren preflight must detect BOTH dirty_files=2 AND child_workspaces=[child, grandchild],
    // without deleting any directory!
    let safe_rm_children_err = client
        .call_err(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: parent.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::RemoveChildren,
            }),
        )
        .await;
    assert_eq!(safe_rm_children_err.code, RPC_CODE_DIRTY_WORKSPACE);
    assert_eq!(
        safe_rm_children_err.kind(),
        Some(&RpcErrorKind::DirtyWorkspace {
            dirty_files: 2,
            child_workspaces: vec![child.id.clone(), grandchild.id.clone()],
        })
    );
    assert!(Path::new(&parent.path).exists());
    assert!(Path::new(&child.path).exists());
    assert!(Path::new(&grandchild.path).exists());

    // 3. Safe + KeepChildren on clean parent with descendants still rejects with child_workspaces.
    let safe_keep_err = client
        .call_err(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: parent.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(safe_keep_err.code, RPC_CODE_DIRTY_WORKSPACE);
    assert_eq!(
        safe_keep_err.kind(),
        Some(&RpcErrorKind::DirtyWorkspace {
            dirty_files: 0,
            child_workspaces: vec![child.id.clone(), grandchild.id.clone()],
        })
    );

    // 4. Force + KeepChildren deletes ONLY parent; child and grandchild survive intact on disk
    //    (sibling layout!) and direct child is detached (`parent_workspace_id = None`).
    let force_keep: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: parent.id.clone(),
                remove_mode: RemoveMode::Force,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(force_keep.removed_workspace_ids, vec![parent.id.clone()]);
    assert_eq!(force_keep.detached_child_ids, vec![child.id.clone()]);
    assert!(!Path::new(&parent.path).exists());
    assert!(Path::new(&child.path).exists());
    assert!(Path::new(&grandchild.path).join("wip1.txt").exists());

    let remaining = client
        .call::<_, WorkspaceListResult>(
            METHOD_WORKSPACE_LIST,
            Some(WorkspaceListParams {
                project_id: Some(project.id.clone()),
            }),
        )
        .await
        .workspaces;
    assert_eq!(remaining.len(), 2);
    let updated_child = remaining.iter().find(|w| w.id == child.id).unwrap();
    assert!(updated_child.parent_workspace_id.is_none());
    let updated_grandchild = remaining.iter().find(|w| w.id == grandchild.id).unwrap();
    assert_eq!(
        updated_grandchild.parent_workspace_id,
        Some(child.id.clone())
    );

    // 5. Force + RemoveChildren on child removes both child and dirty grandchild cleanly.
    let force_subtree: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: child.id.clone(),
                remove_mode: RemoveMode::Force,
                child_policy: WorkspaceChildPolicy::RemoveChildren,
            }),
        )
        .await;
    assert_eq!(
        force_subtree.removed_workspace_ids,
        vec![child.id.clone(), grandchild.id.clone()]
    );
    assert!(force_subtree.detached_child_ids.is_empty());
    assert!(!Path::new(&child.path).exists());
    assert!(!Path::new(&grandchild.path).exists());
    assert!(!project_dir.exists());

    let after_all = client
        .call::<_, WorkspaceListResult>(
            METHOD_WORKSPACE_LIST,
            Some(WorkspaceListParams {
                project_id: Some(project.id),
            }),
        )
        .await
        .workspaces;
    assert!(after_all.is_empty());

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_and_project_remove_tear_down_active_sessions_before_disk_delete_and_update_focus()
 {
    let temp = ShortTempDir::new("teardown");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let telemetry = Arc::new(TeardownTelemetry::default());
    let mut drivers = DriverRegistry::empty();
    drivers.register(Arc::new(HoldingFakeDriver::new(Arc::clone(&telemetry))));
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::ZERO,
    ));

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers_and_vcs(&config, drivers, vcs)
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;
    let mut sub_client = RpcClient::connect(server.socket_path()).await;

    let _sub: SystemSubscribeEventsResult = sub_client
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: harn_protocol::EventSeq::ZERO,
                workspace_id: None,
            }),
        )
        .await;

    let provider = client
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Test Codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await
        .instance;

    let project = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let ws_active = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/active-session".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    let thr_active = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_active.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("ask".to_owned()),
                title: Some("Running turn".to_owned()),
            }),
        )
        .await
        .thread;

    // Launch a turn that stays open until cancelled/closed.
    let _sent: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thr_active.id.clone(),
                text: "hold_open".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;

    let status_before: SystemStatusResult = client
        .call(METHOD_SYSTEM_STATUS, None::<serde_json::Value>)
        .await;
    assert_eq!(status_before.active_turns, 1);

    // Dirty the worktree first and confirm Safe removal rejects WITHOUT closing the live session!
    fs::write(Path::new(&ws_active.path).join("dirty.txt"), "unsaved").unwrap();
    let dirty_err = client
        .call_err(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: ws_active.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(dirty_err.code, RPC_CODE_DIRTY_WORKSPACE);
    assert_eq!(
        telemetry.closed_sessions.load(Ordering::SeqCst),
        0,
        "failed Safe preflight must not close active sessions"
    );

    // Now force-remove: session MUST be cancelled & closed STRICTLY BEFORE `vcs.remove_workspace`!
    let rm_res: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: ws_active.id.clone(),
                remove_mode: RemoveMode::Force,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_res.removed_workspace_ids, vec![ws_active.id.clone()]);
    assert!(!Path::new(&ws_active.path).exists());
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);
    assert!(telemetry.cancelled_turns.load(Ordering::SeqCst) >= 1);

    let events = telemetry.events.lock().unwrap().clone();
    let close_pos = events
        .iter()
        .position(|e| e.starts_with("session_close:"))
        .expect("session_close must have been recorded");
    let vcs_rm_pos = events
        .iter()
        .position(|e| e == &format!("vcs_remove:{}", ws_active.path))
        .expect("vcs_remove must have been recorded");
    assert!(
        close_pos < vcs_rm_pos,
        "AgentSession must close BEFORE worktree directory removal; events={events:?}"
    );

    let status_after: SystemStatusResult = client
        .call(METHOD_SYSTEM_STATUS, None::<serde_json::Value>)
        .await;
    assert_eq!(status_after.active_turns, 0);

    // Now test `project.remove` with a `GitBranch` workspace + a dirty linked worktree + a `Ready` thread!
    let ws_branch = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "main".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await
        .workspace;
    let ws_wt = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/project-rm".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    let thr_ready = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws_wt.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("ask".to_owned()),
                title: Some("Ready thread".to_owned()),
            }),
        )
        .await
        .thread;
    let _sent_ready: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                thread_id: thr_ready.id.clone(),
                text: "complete_ready".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;

    // Wait for Ready focus count = 1.
    wait_for_focus_counts(
        &mut sub_client,
        FocusCounts {
            needs_decision: 0,
            ready: 1,
            error: 0,
        },
    )
    .await;

    // Dirty the linked worktree; `project.remove` under Safe must reject and keep everything intact.
    fs::write(Path::new(&ws_wt.path).join("uncommitted.txt"), "wip").unwrap();
    let proj_dirty_err = client
        .call_err(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id: project.id.clone(),
                remove_mode: RemoveMode::Safe,
            }),
        )
        .await;
    assert_eq!(proj_dirty_err.code, RPC_CODE_DIRTY_WORKSPACE);
    assert_eq!(
        proj_dirty_err.kind(),
        Some(&RpcErrorKind::DirtyWorkspace {
            dirty_files: 1,
            child_workspaces: vec![ws_wt.id.clone()],
        })
    );
    assert!(Path::new(&ws_wt.path).exists());
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);

    // Force-remove project: closes live idle session on `thr_ready`, removes linked worktree dir,
    // preserves primary repo root (`ws_branch`), deletes project + cascades rows, and pushes FocusCounts=0.
    let proj_rm: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id: project.id.clone(),
                remove_mode: RemoveMode::Force,
            }),
        )
        .await;
    assert_eq!(proj_rm.project_id, project.id);
    assert_eq!(proj_rm.removed_workspace_ids.len(), 2);
    assert!(proj_rm.removed_workspace_ids.contains(&ws_branch.id));
    assert!(proj_rm.removed_workspace_ids.contains(&ws_wt.id));

    assert_eq!(
        telemetry.closed_sessions.load(Ordering::SeqCst),
        2,
        "cached live session on removed project's workspace must be closed"
    );
    assert!(!Path::new(&ws_wt.path).exists());
    assert!(
        repo.join("README.md").exists(),
        "project.remove must never delete the primary repository root directory"
    );
    assert!(
        !config.worktrees_dir().join(project.id.as_str()).exists(),
        "empty per-project worktrees dir should be cleaned up after project.remove"
    );

    // Focus Bar must update to zero after cascading thread deletion.
    wait_for_focus_counts(&mut sub_client, FocusCounts::default()).await;

    let projects_after = client
        .call::<_, ProjectListResult>(METHOD_PROJECT_LIST, Some(ProjectListParams::default()))
        .await
        .projects;
    assert!(projects_after.is_empty());
    let threads_after = client
        .call::<_, ThreadListResult>(METHOD_THREAD_LIST, Some(ThreadListParams::default()))
        .await
        .threads;
    assert!(threads_after.is_empty());

    // Removing the same project again returns NotFound (-32001).
    let missing_proj_err = client
        .call_err(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id: project.id,
                remove_mode: RemoveMode::Safe,
            }),
        )
        .await;
    assert_eq!(missing_proj_err.code, RPC_CODE_NOT_FOUND);

    drop(sub_client);
    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn concurrent_workspace_mutations_on_same_project_are_serialized() {
    let temp = ShortTempDir::new("serial");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let telemetry = Arc::new(TeardownTelemetry::default());
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::from_millis(80),
    ));

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers_and_vcs(
        &config,
        DriverRegistry::empty(),
        Arc::clone(&vcs) as Arc<dyn WorkspaceVcs>,
    )
    .await
    .expect("daemon should start");

    let mut client1 = RpcClient::connect(server.socket_path()).await;
    let mut client2 = RpcClient::connect(server.socket_path()).await;

    let project = client1
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let pid1 = project.id.clone();
    let pid2 = project.id.clone();
    let (res1, res2) = tokio::join!(
        client1.call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: pid1,
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/conc-1".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        ),
        client2.call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: pid2,
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/conc-2".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
    );

    assert_ne!(res1.workspace.id, res2.workspace.id);
    assert_ne!(res1.workspace.sort_order, res2.workspace.sort_order);
    assert_eq!(
        vcs.max_concurrent_creates.load(Ordering::SeqCst),
        1,
        "per-project lifecycle lock must serialize concurrent workspace mutations"
    );

    drop(client1);
    drop(client2);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_remove_during_session_launch_closes_session_before_deleting_worktree() {
    let temp = ShortTempDir::new("rmlaunch");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let telemetry = Arc::new(TeardownTelemetry::default());
    let driver = Arc::new(HoldingFakeDriver::new(Arc::clone(&telemetry)));
    let (start_entered, start_gate) = driver.pause_next_start();
    let mut drivers = DriverRegistry::empty();
    drivers.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::ZERO,
    ));

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers_and_vcs(&config, drivers, vcs)
        .await
        .expect("daemon should start");

    let mut client1 = RpcClient::connect(server.socket_path()).await;
    let mut client2 = RpcClient::connect(server.socket_path()).await;

    let provider = client1
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Launch Codex".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await
        .instance;

    let project = client1
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let ws = client1
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/launch-race".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    let thread = client1
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                workspace_id: ws.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("ask".to_owned()),
                title: Some("Launching turn".to_owned()),
            }),
        )
        .await
        .thread;

    let send_task = tokio::spawn(async move {
        let err = client1
            .call_err(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    thread_id: thread.id,
                    text: "hold_open".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        (client1, err)
    });

    // Wait until `start_session` is actively executing (TurnPhase::Launching).
    time::timeout(Duration::from_secs(5), start_entered.notified())
        .await
        .expect("start_session should enter");

    let ws_id = ws.id.clone();
    let remove_task = tokio::spawn(async move {
        let res: WorkspaceRemoveResult = client2
            .call(
                METHOD_WORKSPACE_REMOVE,
                Some(WorkspaceRemoveParams {
                    workspace_id: ws_id,
                    remove_mode: RemoveMode::Safe,
                    child_policy: WorkspaceChildPolicy::KeepChildren,
                }),
            )
            .await;
        (client2, res)
    });

    // Give `workspace.remove` time to mark `removing_workspaces` and wait on `launch_done`,
    // then release `start_session`.
    time::sleep(Duration::from_millis(40)).await;
    start_gate.notify_one();

    let (client1, send_err) = send_task.await.unwrap();
    let (mut client2, remove_res) = remove_task.await.unwrap();
    assert_eq!(send_err.kind(), Some(&RpcErrorKind::InvalidStateTransition));
    assert_eq!(remove_res.removed_workspace_ids, vec![ws.id]);
    assert!(!Path::new(&ws.path).exists());

    // The freshly launched session MUST have been closed BEFORE `vcs.remove_workspace` ran!
    assert_eq!(telemetry.started_sessions.load(Ordering::SeqCst), 1);
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);
    let events = telemetry.events.lock().unwrap().clone();
    let close_pos = events
        .iter()
        .position(|e| e.starts_with("session_close:"))
        .expect("session_close must have been recorded");
    let vcs_rm_pos = events
        .iter()
        .position(|e| e == &format!("vcs_remove:{}", ws.path))
        .expect("vcs_remove must have been recorded");
    assert!(
        close_pos < vcs_rm_pos,
        "launching session must close before worktree deletion; events={events:?}"
    );

    let status: SystemStatusResult = client2
        .call(METHOD_SYSTEM_STATUS, None::<serde_json::Value>)
        .await;
    assert_eq!(status.active_turns, 0);

    drop(client1);
    drop(client2);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_parent_validation_missing_dir_cleanup_and_safe_project_remove() {
    let temp = ShortTempDir::new("edgecases");
    let repo_a = init_git_repo(&temp.path("repo-a"), "main");
    let repo_b = init_git_repo(&temp.path("repo-b"), "main");

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    let proj_a = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo_a.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;
    let proj_b = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo_b.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let ws_a = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_a.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/a".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    // 1. Cross-project parent_workspace_id is rejected without creating `<worktrees>/<proj_b>`.
    let cross_proj_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_b.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/cross".to_owned(),
                    base_ref: None,
                    parent_workspace_id: Some(ws_a.id.clone()),
                },
            }),
        )
        .await;
    assert_eq!(cross_proj_err.code, RPC_CODE_INVALID_PARAMS);
    assert!(!config.worktrees_dir().join(proj_b.id.as_str()).exists());

    // 2. Non-existent parent_workspace_id returns NotFound (-32001).
    let missing_parent_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_b.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/missing-parent".to_owned(),
                    base_ref: None,
                    parent_workspace_id: Some(
                        harn_protocol::WorkspaceId::try_new("ws_nonexistent").unwrap(),
                    ),
                },
            }),
        )
        .await;
    assert_eq!(missing_parent_err.code, RPC_CODE_NOT_FOUND);

    let failed = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_b.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/unavailable-base".to_owned(),
                    base_ref: Some("nonexistent-base".to_owned()),
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    assert_eq!(failed.code, RPC_CODE_INVALID_PARAMS);
    assert!(!config.worktrees_dir().join(proj_b.id.as_str()).exists());

    // 3. Externally deleted linked worktree removes cleanly under Safe (prunes git metadata).
    let ws_externally_deleted = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_a.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/ext-del".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;
    fs::remove_dir_all(&ws_externally_deleted.path).unwrap();
    let rm_ext: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: ws_externally_deleted.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_ext.removed_workspace_ids, vec![ws_externally_deleted.id]);

    // 4. Clean `project.remove` under Safe removes linked worktrees, preserves primary repo root,
    //    and deletes the project cleanly.
    let rm_proj_a: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id: proj_a.id.clone(),
                remove_mode: RemoveMode::Safe,
            }),
        )
        .await;
    assert_eq!(rm_proj_a.project_id, proj_a.id);
    assert_eq!(rm_proj_a.removed_workspace_ids, vec![ws_a.id]);
    assert!(!Path::new(&ws_a.path).exists());
    assert!(repo_a.join("README.md").exists());

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_create_survives_client_disconnect_and_shutdown_drain_beyond_500ms() {
    let temp = ShortTempDir::new("owned");
    let repo = init_git_repo(&temp.path("repo"), "main");

    // Hold `create_workspace` for 700ms (strictly above the old 500ms connection grace window)
    // to prove runtime-owned operations finish both across abrupt client disconnect and across
    // daemon shutdown without orphaning Git worktrees.
    let telemetry = Arc::new(TeardownTelemetry::default());
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::from_millis(700),
    ));
    let create_entered = Arc::clone(&vcs.create_entered);

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers_and_vcs(&config, DriverRegistry::empty(), vcs)
        .await
        .expect("daemon should start");

    let mut observer = RpcClient::connect(server.socket_path()).await;
    let project = observer
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.display().to_string(),
                name: Some("OwnedOps".to_owned()),
                default_base_ref: None,
            }),
        )
        .await
        .project;

    // 1. Abrupt client disconnect mid-`workspace.create`: runtime-owned task finishes and persists.
    let mut c_disconnect = RpcClient::connect(server.socket_path()).await;
    c_disconnect
        .send_request(
            RequestId::Int(101),
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: Some("Survives Disconnect".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/survives-disconnect".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    create_entered.notified().await;
    drop(c_disconnect);

    let deadline = time::Instant::now() + Duration::from_secs(5);
    loop {
        let workspaces = observer
            .call::<_, WorkspaceListResult>(
                METHOD_WORKSPACE_LIST,
                Some(WorkspaceListParams {
                    project_id: Some(project.id.clone()),
                }),
            )
            .await
            .workspaces;
        if workspaces
            .iter()
            .any(|ws| ws.branch_or_change == "feat/survives-disconnect")
        {
            break;
        }
        assert!(
            time::Instant::now() < deadline,
            "workspace.create must complete and persist after client disconnect"
        );
        time::sleep(Duration::from_millis(50)).await;
    }

    // 2. Daemon shutdown mid-`workspace.create` (>500ms): shutdown drains the owned op cleanly
    //    before closing the store so the newly created worktree is persisted with zero orphans.
    let mut c_shutdown = RpcClient::connect(server.socket_path()).await;
    c_shutdown
        .send_request(
            RequestId::Int(102),
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: Some("Survives Shutdown".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/survives-shutdown".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    create_entered.notified().await;
    drop(observer);
    drop(c_shutdown);

    server
        .shutdown()
        .await
        .expect("daemon shutdown must drain >500ms runtime-owned workspace.create cleanly");

    // Restart daemon against the same data_dir and verify both workspaces are registered cleanly.
    let restarted = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("restarted daemon should open cleanly");
    let mut verify = RpcClient::connect(restarted.socket_path()).await;
    let listed = verify
        .call::<_, WorkspaceListResult>(
            METHOD_WORKSPACE_LIST,
            Some(WorkspaceListParams {
                project_id: Some(project.id),
            }),
        )
        .await
        .workspaces;
    let branches: Vec<&str> = listed
        .iter()
        .map(|ws| ws.branch_or_change.as_str())
        .collect();
    assert!(
        branches.contains(&"feat/survives-disconnect"),
        "expected disconnected workspace in DB, got {branches:?}"
    );
    assert!(
        branches.contains(&"feat/survives-shutdown"),
        "expected shutdown-drained workspace in DB, got {branches:?}"
    );
    drop(verify);
    restarted.shutdown().await.unwrap();
}

async fn wait_for_focus_counts(client: &mut RpcClient, expected: FocusCounts) {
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
