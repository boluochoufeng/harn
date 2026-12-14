//! End-to-end integration tests for the `harn` CLI binary against a live `DaemonServer`.

use std::collections::BTreeMap;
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
use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalId, AssistantMessageEvent, AssistantMessagePhase,
    DriverKind, EnvironmentId, EventAppendedNotification, EventKind, EventPayload, FocusCounts,
    PermissionModeOption, ProjectAddResult, ProjectId, ProjectListResult, ProjectRemoveResult,
    ProviderAddInstanceResult, ProviderInstanceId, ProviderListInstancesResult,
    ProviderProbeHealthResult, ProviderRefreshQuotaResult, QuotaBucket, QuotaSnapshot, QuotaWindow,
    SystemStatusResult, ThreadCancelTurnResult, ThreadCreateResult, ThreadEventsResult, ThreadId,
    ThreadListResult, ThreadMarkReadResult, ThreadResolveApprovalResult, ThreadSendMessageResult,
    ThreadStatus, TurnId, UserMessageEvent, WorkspaceCreateResult, WorkspaceId,
    WorkspaceListResult, WorkspaceRegisterLocalResult, WorkspaceRemoveResult,
};
use harn_store::{
    NewEvent, NewProject, NewProviderInstance, NewThread, NewWorkspace, Store, VcsKind,
};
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
        let root = std::env::temp_dir().join(format!("hc-{tag}-{pid}-{seq}"));
        fs::create_dir_all(&root).expect("short temp dir should be created");
        Self { root }
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("h")
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn seed_base_entities(store: &dyn Store) -> (WorkspaceId, ProviderInstanceId) {
    let project_id = ProjectId::try_new("prj_cli").expect("fixture project id is valid");
    let workspace_id = WorkspaceId::try_new("ws_cli").expect("fixture workspace id is valid");
    let provider_id = ProviderInstanceId::try_new("prv_cli").expect("fixture provider id is valid");

    store
        .create_project(NewProject {
            id: project_id.clone(),
            environment_id: EnvironmentId::local(),
            name: "harn".to_owned(),
            root_path: "/repos/harn".to_owned(),
            default_base_ref: "master".to_owned(),
            shared_config_json: "{}".to_owned(),
            created_at_ms: 1_000,
        })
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

async fn transition_via_running(
    store: &dyn Store,
    thread_id: &ThreadId,
    turn_id: &TurnId,
    final_status: ThreadStatus,
) {
    let running = ThreadStatus::Running {
        turn_id: turn_id.clone(),
    };
    store
        .transition_thread_status(thread_id, &ThreadStatus::Idle, running.clone())
        .await
        .expect("idle -> running transition should succeed");
    store
        .transition_thread_status(thread_id, &running, final_status)
        .await
        .expect("running -> target transition should succeed");
}

async fn seed_focus_state(store: &dyn Store) {
    let (workspace_id, provider_id) = seed_base_entities(store).await;

    let make_thread = |id: &str| NewThread {
        id: ThreadId::try_new(id).expect("fixture thread id is valid"),
        workspace_id: workspace_id.clone(),
        parent_thread_id: None,
        provider_instance_id: provider_id.clone(),
        model_id: "gpt-5-codex".to_owned(),
        permission_mode: "ask".to_owned(),
        provider_session_id: None,
        title: format!("Thread {id}"),
        created_at_ms: 1_300,
    };

    let t_dec = store
        .create_thread(make_thread("thr_dec"))
        .await
        .expect("needs_decision thread should insert");
    let t_r1 = store
        .create_thread(make_thread("thr_r1"))
        .await
        .expect("ready thread 1 should insert");
    let t_r2 = store
        .create_thread(make_thread("thr_r2"))
        .await
        .expect("ready thread 2 should insert");
    let t_err = store
        .create_thread(make_thread("thr_err"))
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
                    text: format!("msg {idx}"),
                    context: None,
                }),
                created_at_ms: 1_400 + idx,
            })
            .await
            .expect("fixture event should append");
    }
}

#[tokio::test]
async fn harn_status_human_and_json_end_to_end() {
    let temp = ShortTempDir::new("e2e");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start(&config).await.unwrap();
    seed_focus_state(server.store()).await;

    let harn_bin = env!("CARGO_BIN_EXE_harn");
    let socket_path = server.socket_path().to_path_buf();
    let data_dir = config.data_dir().to_path_buf();

    // 1. `harn status --json --socket <path>`
    let sock_for_json = socket_path.clone();
    let json_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--json", "--socket"])
            .arg(&sock_for_json)
            .output()
            .expect("harn status --json should execute")
    })
    .await
    .unwrap();

    assert!(
        json_output.status.success(),
        "expected exit 0; stderr: {}",
        String::from_utf8_lossy(&json_output.stderr)
    );
    assert_eq!(json_output.stderr, b"");

    let parsed: SystemStatusResult = serde_json::from_slice(&json_output.stdout)
        .expect("stdout must be valid SystemStatusResult JSON");
    assert_eq!(
        parsed.focus_counts,
        FocusCounts {
            needs_decision: 1,
            ready: 2,
            error: 1,
        }
    );
    assert_eq!(parsed.active_turns, 0);
    assert_eq!(parsed.cgroup_available, server.cgroup_available());
    #[cfg(target_os = "linux")]
    assert!(parsed.memory_rss_bytes > 0);

    // 2. `harn status --socket <path>` (human-readable)
    let sock_for_human = socket_path.clone();
    let human_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--socket"])
            .arg(&sock_for_human)
            .output()
            .expect("harn status should execute")
    })
    .await
    .unwrap();

    assert!(
        human_output.status.success(),
        "expected exit 0; stderr: {}",
        String::from_utf8_lossy(&human_output.stderr)
    );
    let human_stdout = String::from_utf8(human_output.stdout).unwrap();
    assert!(human_stdout.contains(&format!("harnd v{}", env!("CARGO_PKG_VERSION"))));
    assert!(human_stdout.contains("events: seq 3"));
    assert!(human_stdout.contains("focus: needs_decision=1 ready=2 error=1"));
    assert!(human_stdout.contains("active_turns: 0"));
    assert!(human_stdout.contains("memory_rss:"));
    assert!(human_stdout.contains("cgroup_v2:"));

    // 3. `HARN_HOME` env discovery (without `--socket` or `HARN_SOCKET`)
    let env_home_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--json"])
            .env("HARN_HOME", &data_dir)
            .env_remove("HARN_SOCKET")
            .output()
            .expect("harn status via HARN_HOME should execute")
    })
    .await
    .unwrap();
    assert!(
        env_home_output.status.success(),
        "HARN_HOME discovery failed: {}",
        String::from_utf8_lossy(&env_home_output.stderr)
    );
    let env_home_parsed: SystemStatusResult =
        serde_json::from_slice(&env_home_output.stdout).unwrap();
    assert_eq!(env_home_parsed.focus_counts, parsed.focus_counts);

    // 4. `HARN_SOCKET` env discovery
    let env_sock_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--json"])
            .env("HARN_SOCKET", &socket_path)
            .output()
            .expect("harn status via HARN_SOCKET should execute")
    })
    .await
    .unwrap();
    assert!(env_sock_output.status.success());

    server.shutdown().await.unwrap();
}

#[test]
fn harn_status_fails_cleanly_when_daemon_is_not_running() {
    let temp = ShortTempDir::new("down");
    let missing_socket = temp.root.join("missing.sock");
    let harn_bin = env!("CARGO_BIN_EXE_harn");

    let output = Command::new(harn_bin)
        .args(["status", "--socket"])
        .arg(&missing_socket)
        .output()
        .expect("harn binary should execute");

    assert!(!output.status.success(), "expected non-zero exit status");
    assert!(
        output.stdout.is_empty(),
        "stdout must stay empty on connection error"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("harnd"),
        "stderr should mention harnd: {stderr}"
    );
    assert!(
        stderr.contains(&missing_socket.display().to_string()),
        "stderr should include target socket path: {stderr}"
    );
}

#[test]
fn harn_help_version_and_invalid_args() {
    let harn_bin = env!("CARGO_BIN_EXE_harn");

    let help = Command::new(harn_bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: harn"));

    let status_help = Command::new(harn_bin)
        .args(["status", "--help"])
        .output()
        .unwrap();
    assert!(status_help.status.success());
    assert!(String::from_utf8_lossy(&status_help.stdout).contains("Usage: harn status"));

    let provider_help = Command::new(harn_bin)
        .args(["provider", "add", "--help"])
        .output()
        .unwrap();
    assert!(provider_help.status.success());
    let help_text = String::from_utf8_lossy(&provider_help.stdout);
    assert!(help_text.contains("codex|agy|qwen|cursor"));
    assert!(!help_text.contains("--acp-id"));

    let version = Command::new(harn_bin).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(
        String::from_utf8_lossy(&version.stdout)
            .contains(&format!("harn {}", env!("CARGO_PKG_VERSION")))
    );

    let missing_cmd = Command::new(harn_bin).output().unwrap();
    assert!(!missing_cmd.status.success());
    assert_ne!(missing_cmd.stderr, b"");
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

struct CliFakeDriver;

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
                supports_per_model_effort_probe: false,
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
                    supported_reasoning_efforts: Vec::new(),
                    reasoning_effort_labels: BTreeMap::default(),
                    default_reasoning_effort: None,
                }],
                allowed_permission_modes: vec![PermissionModeOption {
                    id: "ask".to_owned(),
                    label: "Ask".to_owned(),
                    description: None,
                    is_read_only_hint: Some(false),
                }],
                default_permission_mode: Some("own".to_owned()),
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
            match prompt.as_str() {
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

async fn run_harn_in_dir(socket_path: &Path, cwd: &Path, args: &[&str]) -> std::process::Output {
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

async fn run_harn(socket_path: &Path, args: &[&str]) -> std::process::Output {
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

async fn run_harn_json<T: serde::de::DeserializeOwned>(sock: &Path, args: &[&str]) -> T {
    let out = run_harn(sock, args).await;
    assert!(
        out.status.success(),
        "harn {args:?} failed; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("harn --json output must deserialize")
}

async fn setup_cli_project_ws_provider(sock: &Path, repo_dir: &Path) -> (String, String) {
    let repo_str = repo_dir.display().to_string();
    let project_added: ProjectAddResult = run_harn_json(
        sock,
        &["project", "add", &repo_str, "--name", "demo", "--json"],
    )
    .await;
    let project_list: ProjectListResult = run_harn_json(sock, &["project", "ls", "--json"]).await;
    assert_eq!(project_list.projects.len(), 1);

    let ws_reg: WorkspaceRegisterLocalResult = run_harn_json(
        sock,
        &[
            "ws",
            "register",
            project_added.project.id.as_str(),
            &repo_str,
            "--json",
        ],
    )
    .await;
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
        ws_reg.workspace.id.as_str().to_owned(),
        provider_added.instance.id.as_str().to_owned(),
    )
}

async fn wait_for_cli_thread_status(sock: &Path, expected: &ThreadStatus) {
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

#[tokio::test]
async fn harn_cli_project_ws_provider_and_thread_workflow_end_to_end() {
    let temp = ShortTempDir::new("cli-e2e");
    let repo_dir = temp.root.join("demo-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let drivers = DriverRegistry::empty().with_driver(Arc::new(CliFakeDriver));
    let server = DaemonServer::start_with_drivers(&config, drivers)
        .await
        .unwrap();
    let sock = server.socket_path().to_path_buf();

    let (ws_id, provider_id) = setup_cli_project_ws_provider(&sock, &repo_dir).await;

    let thr_created: ThreadCreateResult = run_harn_json(
        &sock,
        &[
            "thread",
            "new",
            "--workspace",
            &ws_id,
            "--provider",
            &provider_id,
            "--model",
            "gpt-5-codex",
            "--mode",
            "ask",
            "--title",
            "CLI E2E",
            "--json",
        ],
    )
    .await;
    let tid = thr_created.thread.id.as_str();
    let thr_list: ThreadListResult =
        run_harn_json(&sock, &["thread", "ls", "--workspace", &ws_id, "--json"]).await;
    assert_eq!(thr_list.threads.len(), 1);

    // thread send --follow --json (streams NDJSON events until approval_requested)
    let follow_out = run_harn(
        &sock,
        &["thread", "send", tid, "need_approval", "--follow", "--json"],
    )
    .await;
    assert!(
        follow_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&follow_out.stderr)
    );
    let follow_stdout = String::from_utf8(follow_out.stdout).unwrap();
    let streamed_events: Vec<EventAppendedNotification> = follow_stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("follow --json must output valid NDJSON"))
        .collect();
    assert!(
        streamed_events
            .iter()
            .any(|ev| ev.kind() == EventKind::ApprovalRequested),
        "follow output should include ApprovalRequested: {streamed_events:?}"
    );

    // thread approve --allow-once --json
    let approved: ThreadResolveApprovalResult = run_harn_json(
        &sock,
        &[
            "thread",
            "approve",
            tid,
            "apr_cli_1",
            "--allow-once",
            "--json",
        ],
    )
    .await;
    assert!(approved.ok);

    wait_for_cli_thread_status(&sock, &ThreadStatus::Ready).await;

    let read_res: ThreadEventsResult =
        run_harn_json(&sock, &["thread", "read", tid, "--json"]).await;
    assert!(
        read_res.events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::AssistantMessage(AssistantMessageEvent::Completed { text, .. })
                if text == "approved and done"
        )),
        "thread read should include completed assistant output"
    );

    let read_human = run_harn(&sock, &["thread", "read", tid]).await;
    assert!(read_human.status.success());
    assert!(
        String::from_utf8(read_human.stdout)
            .unwrap()
            .contains("approved and done")
    );

    let marked: ThreadMarkReadResult =
        run_harn_json(&sock, &["thread", "mark-read", tid, "--json"]).await;
    assert!(marked.ok);

    let _sent: ThreadSendMessageResult =
        run_harn_json(&sock, &["thread", "send", tid, "wait_cancel", "--json"]).await;
    let cancelled: ThreadCancelTurnResult =
        run_harn_json(&sock, &["thread", "cancel", tid, "--json"]).await;
    assert!(cancelled.ok);

    wait_for_cli_thread_status(&sock, &ThreadStatus::Idle).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn harn_cli_resolves_relative_paths_against_cli_cwd_and_fails_nonzero_on_follow_error() {
    let temp = ShortTempDir::new("cli-rel-err");
    let repo_dir = temp.root.join("my-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let canonical_repo = fs::canonicalize(&repo_dir).unwrap();

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(CliFakeDriver)),
    )
    .await
    .unwrap();
    let sock = server.socket_path().to_path_buf();

    // `harn project add .` and `harn ws register <id> .` run with cwd = repo_dir.
    let add_out = run_harn_in_dir(&sock, &repo_dir, &["project", "add", ".", "--json"]).await;
    assert!(
        add_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let added: ProjectAddResult = serde_json::from_slice(&add_out.stdout).unwrap();
    assert_eq!(PathBuf::from(&added.project.root_path), canonical_repo);

    let ws_out = run_harn_in_dir(
        &sock,
        &repo_dir,
        &["ws", "register", added.project.id.as_str(), ".", "--json"],
    )
    .await;
    assert!(ws_out.status.success());
    let ws: WorkspaceRegisterLocalResult = serde_json::from_slice(&ws_out.stdout).unwrap();
    assert_eq!(PathBuf::from(&ws.workspace.path), canonical_repo);

    let prov: ProviderAddInstanceResult = run_harn_json(
        &sock,
        &["provider", "add", "codex", "--label", "Fake", "--json"],
    )
    .await;
    let thr: ThreadCreateResult = run_harn_json(
        &sock,
        &[
            "thread",
            "new",
            "--workspace",
            ws.workspace.id.as_str(),
            "--provider",
            prov.instance.id.as_str(),
            "--json",
        ],
    )
    .await;

    // `--` allows hyphen-prefixed messages.
    let dash_out = run_harn(
        &sock,
        &[
            "thread",
            "send",
            "--follow",
            "--json",
            "--",
            thr.thread.id.as_str(),
            "- fix lint",
        ],
    )
    .await;
    assert!(
        dash_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dash_out.stderr)
    );
    let dash_stdout = String::from_utf8(dash_out.stdout).unwrap();
    assert!(dash_stdout.contains("cli-echo:- fix lint"));

    // Terminal error on `--follow` prints JSON event AND exits non-zero.
    let fail_out = run_harn(
        &sock,
        &[
            "thread",
            "send",
            thr.thread.id.as_str(),
            "fail_turn",
            "--follow",
            "--json",
        ],
    )
    .await;
    assert!(
        !fail_out.status.success(),
        "follow on failed turn must exit non-zero"
    );
    let fail_stdout = String::from_utf8(fail_out.stdout).unwrap();
    let fail_events: Vec<EventAppendedNotification> = fail_stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid NDJSON event"))
        .collect();
    assert!(fail_events.iter().any(|e| e.kind() == EventKind::Error));

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn harn_cli_rejects_empty_path_and_resolves_relative_provider_home() {
    let temp = ShortTempDir::new("cli-home-empty");
    let work_dir = temp.root.join("caller-cwd");
    fs::create_dir_all(&work_dir).unwrap();
    let canonical_work = fs::canonicalize(&work_dir).unwrap();

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(CliFakeDriver)),
    )
    .await
    .unwrap();
    let sock = server.socket_path().to_path_buf();

    // Empty path must fail cleanly instead of silently resolving to caller cwd.
    let empty_out = run_harn_in_dir(&sock, &work_dir, &["project", "add", ""]).await;
    assert!(!empty_out.status.success(), "empty project path must fail");
    let ws_empty = run_harn_in_dir(&sock, &work_dir, &["ws", "register", "prj_1", "   "]).await;
    assert!(!ws_empty.status.success(), "blank workspace path must fail");

    // Relative `--home` resolves against caller cwd rather than daemon cwd.
    let prov_out = run_harn_in_dir(
        &sock,
        &work_dir,
        &[
            "provider",
            "add",
            "codex",
            "--label",
            "Custom Relative",
            "--home",
            "./custom-codex-home",
            "--json",
        ],
    )
    .await;
    assert!(
        prov_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&prov_out.stderr)
    );
    let prov: ProviderAddInstanceResult = serde_json::from_slice(&prov_out.stdout).unwrap();
    let expected_home = canonical_work.join("custom-codex-home");
    assert_eq!(
        prov.instance
            .isolated_home_dir
            .as_deref()
            .map(PathBuf::from),
        Some(expected_home.clone())
    );
    assert!(expected_home.is_dir());
    assert_eq!(prov.instance.driver_kind, DriverKind::Codex);

    for driver in [DriverKind::Agy, DriverKind::Qwen, DriverKind::Cursor] {
        let added: ProviderAddInstanceResult = run_harn_json(
            &sock,
            &[
                "provider",
                "add",
                driver.as_str(),
                "--label",
                "Work",
                "--json",
            ],
        )
        .await;
        assert_eq!(added.instance.driver_kind, driver);
    }

    server.shutdown().await.unwrap();
}

fn git_in(dir: &Path, args: &[&str]) -> String {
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

fn init_git_repo(dir: &Path, default_branch: &str) -> PathBuf {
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

#[tokio::test]
async fn harn_cli_ws_create_lineage_no_worktree_and_branch_in_use() {
    let temp = ShortTempDir::new("g2a-create");
    let repo = init_git_repo(&temp.root.join("repo"), "trunk");
    git_in(&repo, &["branch", "alt"]);

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let sock = server.socket_path().to_path_buf();
    let repo_str = repo.display().to_string();

    let added: ProjectAddResult =
        run_harn_json(&sock, &["project", "add", &repo_str, "--json"]).await;
    assert_eq!(added.project.default_base_ref, "trunk");
    let project_id = added.project.id.as_str();

    // 1. Create top-level linked worktree via `harn ws create`.
    let parent_created: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/parent",
            "--name",
            "Parent WT",
            "--json",
        ],
    )
    .await;
    let parent_ws = &parent_created.workspace;
    assert_eq!(parent_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(parent_ws.branch_or_change, "feat/parent");
    assert_eq!(parent_ws.base_ref, "trunk");
    assert_eq!(parent_ws.name, "Parent WT");
    assert!(parent_ws.parent_workspace_id.is_none());
    let parent_path = PathBuf::from(&parent_ws.path);
    assert!(parent_path.is_dir());

    // Commit inside parent worktree so child derivation proves parent HEAD inheritance.
    fs::write(parent_path.join("parent.txt"), "from parent\n").unwrap();
    git_in(&parent_path, &["add", "parent.txt"]);
    git_in(&parent_path, &["commit", "-m", "parent commit"]);

    // 2. Derive child worktree via `--parent`.
    let child_created: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/child",
            "--parent",
            parent_ws.id.as_str(),
            "--json",
        ],
    )
    .await;
    let child_ws = &child_created.workspace;
    assert_eq!(child_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(child_ws.parent_workspace_id, Some(parent_ws.id.clone()));
    assert_eq!(child_ws.base_ref, "feat/parent");
    assert!(Path::new(&child_ws.path).join("parent.txt").exists());

    // 3. Bind existing local branch in place via `--no-worktree`.
    let branch_created: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "alt",
            "--no-worktree",
            "--json",
        ],
    )
    .await;
    let branch_ws = &branch_created.workspace;
    assert_eq!(branch_ws.vcs_kind, VcsKind::GitBranch);
    assert_eq!(PathBuf::from(&branch_ws.path), repo);
    assert_eq!(branch_ws.branch_or_change, "alt");
    assert_eq!(git_in(&repo, &["branch", "--show-current"]), "alt");

    // 4. `harn ws ls` in both JSON and human modes surfaces VCS, branch, and parent lineage.
    let ws_list: WorkspaceListResult =
        run_harn_json(&sock, &["ws", "ls", "--project", project_id, "--json"]).await;
    assert_eq!(ws_list.workspaces.len(), 3);

    let ws_list_human = run_harn(&sock, &["ws", "ls", "--project", project_id]).await;
    assert!(ws_list_human.status.success());
    let list_stdout = String::from_utf8(ws_list_human.stdout).unwrap();
    assert!(list_stdout.contains("VCS"));
    assert!(list_stdout.contains("BRANCH"));
    assert!(list_stdout.contains("PARENT"));
    assert!(list_stdout.contains("git_worktree"));
    assert!(list_stdout.contains("git_branch"));
    assert!(list_stdout.contains("feat/child"));
    assert!(list_stdout.contains(parent_ws.id.as_str()));

    // 5. Exception #9 (`branch_in_use`): checked-out branch fails non-zero and prints conflict_path.
    let conflict_out = run_harn(
        &sock,
        &["ws", "create", project_id, "--branch", "feat/parent"],
    )
    .await;
    assert!(
        !conflict_out.status.success(),
        "creating worktree on checked-out branch must fail"
    );
    assert!(
        conflict_out.stdout.is_empty(),
        "stdout must stay empty on branch_in_use error"
    );
    let conflict_stderr = String::from_utf8_lossy(&conflict_out.stderr);
    assert!(
        conflict_stderr.contains("-32011"),
        "stderr should include -32011 code: {conflict_stderr}"
    );
    assert!(
        conflict_stderr.contains(&format!("conflict_path: {}", parent_ws.path)),
        "stderr should include exact conflict_path: {conflict_stderr}"
    );

    // 6. Human mode output for `harn ws create` includes lineage and VCS fields.
    let human_create = run_harn(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/human",
            "--parent",
            parent_ws.id.as_str(),
        ],
    )
    .await;
    assert!(
        human_create.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human_create.stderr)
    );
    let human_stdout = String::from_utf8(human_create.stdout).unwrap();
    assert!(human_stdout.contains("vcs=git_worktree"));
    assert!(human_stdout.contains("branch=feat/human"));
    assert!(human_stdout.contains(&format!("parent={}", parent_ws.id)));

    // 7. Removing `GitBranch` preserves the primary repository directory on disk.
    let rm_branch: WorkspaceRemoveResult =
        run_harn_json(&sock, &["ws", "rm", branch_ws.id.as_str(), "--json"]).await;
    assert_eq!(rm_branch.removed_workspace_ids, vec![branch_ws.id.clone()]);
    assert!(rm_branch.detached_child_ids.is_empty());
    assert!(
        repo.join("README.md").exists(),
        "removing GitBranch workspace must never delete primary repo files"
    );

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn harn_cli_ws_rm_dirty_children_policies_and_project_rm() {
    let temp = ShortTempDir::new("g2a-rm");
    let repo = init_git_repo(&temp.root.join("repo"), "main");

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let sock = server.socket_path().to_path_buf();
    let repo_str = repo.display().to_string();

    let added: ProjectAddResult =
        run_harn_json(&sock, &["project", "add", &repo_str, "--json"]).await;
    let project_id = added.project.id.as_str();

    let parent: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/parent",
            "--json",
        ],
    )
    .await;
    let child: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/child",
            "--parent",
            parent.workspace.id.as_str(),
            "--json",
        ],
    )
    .await;
    let grandchild: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/grandchild",
            "--parent",
            child.workspace.id.as_str(),
            "--json",
        ],
    )
    .await;
    let dirty_leaf: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/leaf",
            "--json",
        ],
    )
    .await;

    // 1. Exception #8 (`dirty_workspace`): dirty leaf refused under Safe, removed under `--force`.
    fs::write(Path::new(&dirty_leaf.workspace.path).join("wip1.txt"), "a").unwrap();
    fs::write(Path::new(&dirty_leaf.workspace.path).join("wip2.txt"), "b").unwrap();

    let safe_dirty_out = run_harn(&sock, &["ws", "rm", dirty_leaf.workspace.id.as_str()]).await;
    assert!(!safe_dirty_out.status.success());
    assert!(safe_dirty_out.stdout.is_empty());
    let safe_dirty_err = String::from_utf8_lossy(&safe_dirty_out.stderr);
    assert!(
        safe_dirty_err.contains("-32010"),
        "stderr: {safe_dirty_err}"
    );
    assert!(
        safe_dirty_err.contains("dirty_files: 2"),
        "stderr: {safe_dirty_err}"
    );
    assert!(
        safe_dirty_err.contains("--force"),
        "stderr: {safe_dirty_err}"
    );
    assert!(Path::new(&dirty_leaf.workspace.path).exists());

    let forced_leaf: WorkspaceRemoveResult = run_harn_json(
        &sock,
        &[
            "ws",
            "rm",
            dirty_leaf.workspace.id.as_str(),
            "--force",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        forced_leaf.removed_workspace_ids,
        vec![dirty_leaf.workspace.id.clone()]
    );
    assert!(!Path::new(&dirty_leaf.workspace.path).exists());

    // 2. Exception #8 (`dirty_workspace`): parent with children refused under Safe, reporting child IDs.
    let safe_parent_out = run_harn(&sock, &["ws", "rm", parent.workspace.id.as_str()]).await;
    assert!(!safe_parent_out.status.success());
    assert!(safe_parent_out.stdout.is_empty());
    let safe_parent_err = String::from_utf8_lossy(&safe_parent_out.stderr);
    assert!(
        safe_parent_err.contains("-32010"),
        "stderr: {safe_parent_err}"
    );
    assert!(
        safe_parent_err.contains(child.workspace.id.as_str()),
        "stderr should list child workspace id: {safe_parent_err}"
    );
    assert!(
        safe_parent_err.contains(grandchild.workspace.id.as_str()),
        "stderr should list descendant workspace id: {safe_parent_err}"
    );
    assert!(safe_parent_err.contains("--force --keep-children"));
    assert!(safe_parent_err.contains("--force --remove-children"));

    // 3. `--force --keep-children` removes only parent and detaches direct child.
    let keep_res: WorkspaceRemoveResult = run_harn_json(
        &sock,
        &[
            "ws",
            "rm",
            parent.workspace.id.as_str(),
            "--force",
            "--keep-children",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        keep_res.removed_workspace_ids,
        vec![parent.workspace.id.clone()]
    );
    assert_eq!(
        keep_res.detached_child_ids,
        vec![child.workspace.id.clone()]
    );
    assert!(!Path::new(&parent.workspace.path).exists());
    assert!(Path::new(&child.workspace.path).exists());
    assert!(Path::new(&grandchild.workspace.path).exists());

    let after_detach: WorkspaceListResult =
        run_harn_json(&sock, &["ws", "ls", "--project", project_id, "--json"]).await;
    let detached_child = after_detach
        .workspaces
        .iter()
        .find(|w| w.id == child.workspace.id)
        .expect("detached child should still exist");
    assert!(detached_child.parent_workspace_id.is_none());

    // 4. `--force --remove-children` deletes subtree (tested in human mode).
    fs::write(Path::new(&grandchild.workspace.path).join("wip.txt"), "x").unwrap();
    let rm_subtree_out = run_harn(
        &sock,
        &[
            "ws",
            "rm",
            child.workspace.id.as_str(),
            "--force",
            "--remove-children",
        ],
    )
    .await;
    assert!(
        rm_subtree_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rm_subtree_out.stderr)
    );
    let subtree_stdout = String::from_utf8(rm_subtree_out.stdout).unwrap();
    assert!(subtree_stdout.contains(child.workspace.id.as_str()));
    assert!(subtree_stdout.contains(grandchild.workspace.id.as_str()));
    assert!(!subtree_stdout.contains("detached_child_ids"));
    assert!(!Path::new(&child.workspace.path).exists());
    assert!(!Path::new(&grandchild.workspace.path).exists());

    // 5. `harn project rm`: Safe refuses dirty managed worktree; `--force` cleans up while keeping repo root.
    let proj_wt: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/proj-dirty",
            "--json",
        ],
    )
    .await;
    let proj_branch: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "main",
            "--no-worktree",
            "--json",
        ],
    )
    .await;
    fs::write(
        Path::new(&proj_wt.workspace.path).join("dirty.txt"),
        "uncommitted",
    )
    .unwrap();

    let safe_proj_rm = run_harn(&sock, &["project", "rm", project_id]).await;
    assert!(!safe_proj_rm.status.success());
    assert!(safe_proj_rm.stdout.is_empty());
    let safe_proj_err = String::from_utf8_lossy(&safe_proj_rm.stderr);
    assert!(safe_proj_err.contains("-32010"), "stderr: {safe_proj_err}");
    assert!(
        safe_proj_err.contains("dirty_files: 1"),
        "stderr: {safe_proj_err}"
    );
    assert!(
        safe_proj_err.contains(proj_wt.workspace.id.as_str()),
        "stderr should report dirty workspace id: {safe_proj_err}"
    );
    assert!(safe_proj_err.contains("--force"));
    assert!(!safe_proj_err.contains("--remove-children"));

    let forced_proj_rm: ProjectRemoveResult =
        run_harn_json(&sock, &["project", "rm", project_id, "--force", "--json"]).await;
    assert_eq!(forced_proj_rm.project_id, added.project.id);
    assert!(
        forced_proj_rm
            .removed_workspace_ids
            .contains(&proj_wt.workspace.id)
    );
    assert!(
        forced_proj_rm
            .removed_workspace_ids
            .contains(&proj_branch.workspace.id)
    );
    assert!(!Path::new(&proj_wt.workspace.path).exists());
    assert!(
        repo.join("README.md").exists(),
        "force project rm must preserve primary repository root"
    );

    let projects_after: ProjectListResult =
        run_harn_json(&sock, &["project", "ls", "--json"]).await;
    assert!(projects_after.projects.is_empty());

    // 6. Human mode `harn project rm` on a clean project.
    let readded: ProjectAddResult =
        run_harn_json(&sock, &["project", "add", &repo_str, "--json"]).await;
    let human_proj_rm = run_harn(&sock, &["project", "rm", readded.project.id.as_str()]).await;
    assert!(
        human_proj_rm.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human_proj_rm.stderr)
    );
    let human_proj_stdout = String::from_utf8(human_proj_rm.stdout).unwrap();
    assert!(human_proj_stdout.contains(&format!("project removed: {}", readded.project.id)));
    assert!(repo.join("README.md").exists());

    server.shutdown().await.unwrap();
}
