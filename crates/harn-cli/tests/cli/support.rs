//! Shared fake driver, temporary directories, DB seeding, Git, and CLI runner helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverEvent, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, EventStream, ModelInfo, SessionStartSpec, TurnRequest,
};
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalId, AssistantMessagePhase, DriverKind, EnvironmentId,
    EventPayload, PermissionModeOption, ProjectAddResult, ProjectId, ProjectListResult,
    ProviderAddInstanceResult, ProviderInstanceId, ProviderListInstancesResult,
    ProviderProbeHealthResult, ProviderRefreshQuotaResult, QuotaBucket, QuotaSnapshot, QuotaWindow,
    ThreadId, ThreadListResult, ThreadStatus, TurnId, UserMessageEvent, WorkspaceId,
    WorkspaceListResult,
};
use harn_store::{
    NewEvent, NewProject, NewProviderInstance, NewThread, NewWorkspace, Store, VcsKind,
};
use tokio::sync::{Notify, mpsc};
use tokio::time;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct ShortTempDir {
    pub(crate) root: PathBuf,
}

impl ShortTempDir {
    pub(crate) fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("hc-{tag}-{pid}-{seq}"));
        fs::create_dir_all(&root).expect("short temp dir should be created");
        Self { root }
    }

    pub(crate) fn data_dir(&self) -> PathBuf {
        self.root.join("h")
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(crate) async fn seed_base_entities(store: &dyn Store) -> (WorkspaceId, ProviderInstanceId) {
    let project_id = ProjectId::try_new("prj_cli").expect("fixture project id is valid");
    let workspace_id = WorkspaceId::try_new("ws_cli").expect("fixture workspace id is valid");
    let provider_id = ProviderInstanceId::try_new("prv_cli").expect("fixture provider id is valid");

    store
        .create_project_with_root_workspace(
            NewProject {
                id: project_id.clone(),
                environment_id: EnvironmentId::local(),
                name: "harn".to_owned(),
                root_path: "/repos/harn".to_owned(),
                default_base_ref: "master".to_owned(),
                shared_config_json: "{}".to_owned(),
                created_at_ms: 1_000,
            },
            harn_store::NewRootWorkspace {
                id: WorkspaceId::try_new("ws_root").expect("static root workspace id is valid"),
                branch_or_change: "main".into(),
            },
        )
        .await
        .expect("fixture project should insert");

    store
        .create_workspace(NewWorkspace {
            id: workspace_id.clone(),
            project_id,
            parent_workspace_id: None,
            name: "main".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/repos/harn/wt/cli".to_owned(),
            branch_or_change: "feat/cli".to_owned(),
            base_ref: "master".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 0,
            created_at_ms: 1_100,
        })
        .await
        .expect("fixture workspace should insert");

    store
        .create_provider_instance(NewProviderInstance {
            id: provider_id.clone(),
            driver_kind: DriverKind::Codex,
            label: "Codex".to_owned(),
            isolated_home_dir: None,
            created_at_ms: 1_200,
        })
        .await
        .expect("fixture provider should insert");

    (workspace_id, provider_id)
}

pub(crate) async fn transition_via_running(
    store: &dyn Store,
    thread_id: &ThreadId,
    turn_id: &TurnId,
    final_status: ThreadStatus,
) {
    let running = ThreadStatus::Running {
        turn_id: turn_id.clone(),
    };
    store
        .transition_thread_status(None, thread_id, &ThreadStatus::Idle, running.clone())
        .await
        .expect("idle -> running transition should succeed");
    store
        .transition_thread_status(None, thread_id, &running, final_status)
        .await
        .expect("running -> target transition should succeed");
}

pub(crate) async fn seed_focus_state(store: &dyn Store) {
    let (workspace_id, provider_id) = seed_base_entities(store).await;

    let make_thread = |id: &str| NewThread {
        role: harn_protocol::ThreadRole::User,
        id: ThreadId::try_new(id).expect("fixture thread id is valid"),
        workspace_id: workspace_id.clone(),
        parent_thread_id: None,
        provider_instance_id: provider_id.clone(),
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("auto".to_owned()),
        provider_session_id: None,
        title: format!("Thread {id}"),
        created_at_ms: 1_300,
    };

    let t_dec = store
        .create_thread(None, make_thread("thr_dec"))
        .await
        .expect("needs_decision thread should insert");
    let t_r1 = store
        .create_thread(None, make_thread("thr_r1"))
        .await
        .expect("ready thread 1 should insert");
    let t_r2 = store
        .create_thread(None, make_thread("thr_r2"))
        .await
        .expect("ready thread 2 should insert");
    let t_err = store
        .create_thread(None, make_thread("thr_err"))
        .await
        .expect("error thread should insert");

    let trn_1 = TurnId::try_new("trn_1").expect("fixture turn id is valid");
    let trn_2 = TurnId::try_new("trn_2").expect("fixture turn id is valid");
    let trn_3 = TurnId::try_new("trn_3").expect("fixture turn id is valid");
    let trn_4 = TurnId::try_new("trn_4").expect("fixture turn id is valid");
    let apr_1 = ApprovalId::try_new("apr_1").expect("fixture approval id is valid");

    transition_via_running(
        store,
        &t_dec.id,
        &trn_1,
        ThreadStatus::NeedsDecision {
            turn_id: trn_1.clone(),
            approval_id: apr_1,
        },
    )
    .await;
    transition_via_running(store, &t_r1.id, &trn_2, ThreadStatus::Ready).await;
    transition_via_running(store, &t_r2.id, &trn_3, ThreadStatus::Ready).await;
    transition_via_running(
        store,
        &t_err.id,
        &trn_4,
        ThreadStatus::Error {
            code: "driver_unavailable".to_owned(),
            message: "codex not found".to_owned(),
        },
    )
    .await;

    for idx in 1..=3 {
        store
            .append_event(NewEvent {
                thread_id: t_dec.id.clone(),
                turn_id: None,
                payload: EventPayload::UserMessage(UserMessageEvent {
                    client_request_id: None,
                    text: format!("msg {idx}"),
                    context: None,
                }),
                created_at_ms: 1_400 + idx,
            })
            .await
            .expect("fixture event should append");
    }
}

struct CliFakeStream {
    rx: mpsc::UnboundedReceiver<Result<DriverEvent, DriverError>>,
}

impl Stream for CliFakeStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

pub(crate) struct CliFakeDriver;

struct CliFakeSession {
    approval_notify: Arc<Notify>,
    cancel_notify: Arc<Notify>,
}

impl AgentDriver for CliFakeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Codex
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        harn_agent::codex::CodexDriver::new().instance_profile()
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        Box::pin(async {
            Ok(DriverHealth {
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                kind: DriverKind::Codex,
                agent_name: Some("Codex".to_owned()),
                cli_version: Some("0.174.0-cli-fake".to_owned()),
                auth: AuthStatus::Authenticated {
                    auth_mode: "chatgpt".to_owned(),
                    plan_type: Some("pro".to_owned()),
                },
                models: vec![ModelInfo {
                    id: "gpt-5-codex".to_owned(),
                    display_name: "GPT-5 Codex".to_owned(),
                    is_default: true,
                    reasoning_efforts: harn_protocol::ReasoningEffortCatalog::Unsupported,
                }],
                allowed_permission_modes: vec![PermissionModeOption {
                    id: "auto".to_owned(),
                    label: "Approve for me".to_owned(),
                    description: None,
                    is_read_only_hint: Some(false),
                }],
                default_permission_mode: Some("auto".to_owned()),
                quota: Some(QuotaSnapshot {
                    model_groups: Vec::new(),
                    plan_type: Some("pro".to_owned()),
                    ordinary_usage_allowed: Some(true),
                    buckets: vec![QuotaBucket {
                        limit_id: "codex".to_owned(),
                        limit_name: Some("Codex".to_owned()),
                        primary: Some(QuotaWindow {
                            used_percent: 12,
                            window_duration_mins: Some(300),
                            resets_at_ms: Some(4_102_444_800_000),
                        }),
                        secondary: None,
                        credits: None,
                        spend_control_reached: Some(false),
                        plan_type: Some("pro".to_owned()),
                        rate_limit_reached_type: None,
                    }],
                }),
            })
        })
    }

    fn start_session(
        &self,
        _spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        Box::pin(async {
            let session: Box<dyn AgentSession> = Box::new(CliFakeSession {
                approval_notify: Arc::new(Notify::new()),
                cancel_notify: Arc::new(Notify::new()),
            });
            Ok(session)
        })
    }
}

impl AgentSession for CliFakeSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some("cli_fake_session_1")
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        let TurnRequest {
            turn_id, prompt, ..
        } = request;
        let (tx, rx) = mpsc::unbounded_channel();
        let approval_notify = Arc::clone(&self.approval_notify);
        let cancel_notify = Arc::clone(&self.cancel_notify);

        tokio::spawn(async move {
            let _ = tx.send(Ok(DriverEvent::TurnStarted {
                turn_id: turn_id.clone(),
                provider_turn_id: None,
            }));
            let directive = prompt
                .strip_prefix("Review only. Do not modify files or repository state.\n\n")
                .unwrap_or(&prompt);
            match directive {
                "need_approval" => {
                    let _ = tx.send(Ok(DriverEvent::ApprovalRequested {
                        auto_review: None,
                        turn_id: turn_id.clone(),
                        approval_id: ApprovalId::try_new("apr_cli_1")
                            .expect("static approval id is valid"),
                        tool_call_id: None,
                        action: ApprovalAction::CommandExecution {
                            command: "echo hi".to_owned(),
                            cwd: None,
                            reason: None,
                        },
                        options: Vec::new(),
                    }));
                    approval_notify.notified().await;
                    let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                        turn_id: turn_id.clone(),
                        item_id: "m1".to_owned(),
                        delta: "approved and done".to_owned(),
                        phase: Some(AssistantMessagePhase::FinalAnswer),
                    }));
                    let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
                        turn_id: turn_id.clone(),
                        item_id: "m1".to_owned(),
                        text: "approved and done".to_owned(),
                        phase: Some(AssistantMessagePhase::FinalAnswer),
                    }));
                    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                        turn_id,
                        duration_ms: Some(10),
                    }));
                }
                "wait_cancel" => {
                    cancel_notify.notified().await;
                    let _ = tx.send(Ok(DriverEvent::TurnInterrupted {
                        turn_id,
                        duration_ms: Some(10),
                    }));
                }
                "fail_turn" => {
                    let _ = tx.send(Ok(DriverEvent::TurnFailed {
                        turn_id,
                        failure: harn_agent::TurnFailure {
                            kind: harn_agent::TurnFailureKind::Other {
                                raw_code: Some("boom".to_owned()),
                            },
                            message: "simulated failure".to_owned(),
                            additional_details: None,
                        },
                        duration_ms: Some(5),
                    }));
                }
                other => {
                    let _ = tx.send(Ok(DriverEvent::AssistantMessageDelta {
                        turn_id: turn_id.clone(),
                        item_id: "m_echo".to_owned(),
                        delta: format!("cli-echo:{other}"),
                        phase: Some(AssistantMessagePhase::FinalAnswer),
                    }));
                    let _ = tx.send(Ok(DriverEvent::AssistantMessageCompleted {
                        turn_id: turn_id.clone(),
                        item_id: "m_echo".to_owned(),
                        text: format!("cli-echo:{other}"),
                        phase: Some(AssistantMessagePhase::FinalAnswer),
                    }));
                    let _ = tx.send(Ok(DriverEvent::TurnCompleted {
                        turn_id,
                        duration_ms: Some(5),
                    }));
                }
            }
        });

        let stream: EventStream = Box::pin(CliFakeStream { rx });
        Box::pin(async move { Ok(stream) })
    }

    fn resolve_approval(
        &self,
        _approval_id: &ApprovalId,
        _decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        self.approval_notify.notify_one();
        Box::pin(async { Ok(()) })
    }

    fn cancel_turn(&self, _turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        self.cancel_notify.notify_one();
        Box::pin(async { Ok(()) })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }
}

pub(crate) async fn run_harn_in_dir(
    socket_path: &Path,
    cwd: &Path,
    args: &[&str],
) -> std::process::Output {
    let harn_bin = env!("CARGO_BIN_EXE_harn");
    let socket = socket_path.to_path_buf();
    let workdir = cwd.to_path_buf();
    let owned_args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .current_dir(&workdir)
            .arg("--socket")
            .arg(&socket)
            .args(&owned_args)
            .output()
            .expect("harn binary should execute")
    })
    .await
    .expect("blocking CLI runner task should not panic")
}

pub(crate) async fn run_harn(socket_path: &Path, args: &[&str]) -> std::process::Output {
    let harn_bin = env!("CARGO_BIN_EXE_harn");
    let socket = socket_path.to_path_buf();
    let owned_args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .arg("--socket")
            .arg(&socket)
            .args(&owned_args)
            .output()
            .expect("harn binary should execute")
    })
    .await
    .expect("blocking CLI runner task should not panic")
}

pub(crate) async fn run_harn_json<T: serde::de::DeserializeOwned>(sock: &Path, args: &[&str]) -> T {
    let out = run_harn(sock, args).await;
    assert!(
        out.status.success(),
        "harn {args:?} failed; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("harn --json output must deserialize")
}

pub(crate) async fn setup_cli_project_ws_provider(
    sock: &Path,
    repo_dir: &Path,
) -> (String, String) {
    let repo_str = repo_dir.display().to_string();
    let project_added: ProjectAddResult = run_harn_json(
        sock,
        &["project", "add", &repo_str, "--name", "demo", "--json"],
    )
    .await;
    let project_list: ProjectListResult = run_harn_json(sock, &["project", "ls", "--json"]).await;
    assert_eq!(project_list.projects.len(), 1);

    let ws_list: WorkspaceListResult = run_harn_json(
        sock,
        &[
            "ws",
            "ls",
            "--project",
            project_added.project.id.as_str(),
            "--json",
        ],
    )
    .await;
    assert_eq!(ws_list.workspaces.len(), 1);

    let provider_added: ProviderAddInstanceResult = run_harn_json(
        sock,
        &[
            "provider",
            "add",
            "codex",
            "--label",
            "Fake Codex",
            "--json",
        ],
    )
    .await;
    let provider_list: ProviderListInstancesResult =
        run_harn_json(sock, &["provider", "ls", "--json"]).await;
    assert_eq!(provider_list.instances.len(), 1);

    let probed: ProviderProbeHealthResult = run_harn_json(
        sock,
        &[
            "provider",
            "probe",
            provider_added.instance.id.as_str(),
            "--json",
        ],
    )
    .await;
    assert_eq!(probed.instances.len(), 1);

    let quota: ProviderRefreshQuotaResult = run_harn_json(
        sock,
        &[
            "provider",
            "quota",
            provider_added.instance.id.as_str(),
            "--json",
        ],
    )
    .await;
    assert_eq!(quota.quotas.len(), 1);

    (
        project_added.workspace.id.as_str().to_owned(),
        provider_added.instance.id.as_str().to_owned(),
    )
}

pub(crate) async fn wait_for_cli_thread_status(sock: &Path, expected: &ThreadStatus) {
    let deadline = time::Instant::now() + Duration::from_secs(5);
    loop {
        let parsed: ThreadListResult = run_harn_json(sock, &["thread", "ls", "--json"]).await;
        if &parsed.threads[0].status == expected {
            return;
        }
        assert!(
            time::Instant::now() < deadline,
            "thread never reached {expected:?}; got {:?}",
            parsed.threads[0].status
        );
        time::sleep(Duration::from_millis(20)).await;
    }
}

pub(crate) fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("git command should execute");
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

pub(crate) fn init_git_repo(dir: &Path, default_branch: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("temp git repo directory should create");
    git_in(dir, &["init", "-b", default_branch]);
    git_in(dir, &["config", "user.name", "Harn CLI Test"]);
    git_in(dir, &["config", "user.email", "cli-test@harn.invalid"]);
    git_in(dir, &["config", "commit.gpgsign", "false"]);
    // Override any host global core.excludesFile so daemon-spawned git status sees untracked test files.
    git_in(dir, &["config", "core.excludesFile", "/dev/null"]);
    fs::write(dir.join("README.md"), "harn cli test repo\n").expect("README should write");
    git_in(dir, &["add", "README.md"]);
    git_in(dir, &["commit", "-m", "initial commit"]);
    fs::canonicalize(dir).expect("temp git repo path should canonicalize")
}
