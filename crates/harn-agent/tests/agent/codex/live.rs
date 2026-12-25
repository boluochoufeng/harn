//! Mock subprocess and ignored real-CLI smoke tests for [`harn_agent::codex::CodexDriver`].

use std::collections::BTreeMap;
use std::fs;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_agent::codex::{
    CODEX_FILE_CREDENTIAL_STORE_OVERRIDE, CodexDriver, CodexDriverConfig, CodexPermissionMode,
};
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, DriverError, DriverEvent, DriverProbeSpec, EventStream,
    SandboxLaunchPolicy, SessionStartSpec, ToolCallInput, ToolCallKind, ToolCallStatus,
    TurnFailureKind, TurnRequest,
};
use harn_protocol::{
    ApprovalAction, ApprovalDecision, AssistantMessagePhase, DriverKind, EnvVar, HttpHeader,
    McpServerSpec, ReasoningEffortCatalog, ThreadId, TurnId, UsageScope,
};
use serde_json::Value;

fn mock_codex_executable() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mock_codex_app_server.py")
}

fn mock_driver(scenario: &str, record_path: Option<&Path>, pid_file: Option<&Path>) -> CodexDriver {
    let mut extra_args = vec!["--scenario".to_owned(), scenario.to_owned()];
    if let Some(rec) = record_path {
        extra_args.push("--record".to_owned());
        extra_args.push(rec.to_string_lossy().into_owned());
    }
    if let Some(pid) = pid_file {
        extra_args.push("--pid-file".to_owned());
        extra_args.push(pid.to_string_lossy().into_owned());
    }
    CodexDriver::with_config(
        CodexDriverConfig::new()
            .with_executable(mock_codex_executable())
            .with_extra_args(extra_args)
            .with_handshake_timeout(Duration::from_secs(10))
            .with_shutdown_timeout(Duration::from_millis(300)),
    )
}

fn base_spec(sandbox: &Path, permission_mode: &str) -> SessionStartSpec {
    SessionStartSpec {
        thread_id: ThreadId::try_new("thr_live_1").expect("valid test thread id"),
        workspace_path: sandbox.to_path_buf(),
        model_id: Some("gpt-6.2-sol".to_owned()),
        permission_mode: Some(permission_mode.to_owned()),
        isolated_home_dir: Some(sandbox.join("isolated-home")),
        system_prompt_append: None,
        existing_session_id: None,
        shared_mcp_servers: Vec::new(),
        worker_bridge: None,
        sandbox_scope: SandboxLaunchPolicy::Direct,
    }
}

async fn next_event(stream: &mut EventStream) -> Option<Result<DriverEvent, DriverError>> {
    poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

async fn collect_stream(mut stream: EventStream) -> Vec<Result<DriverEvent, DriverError>> {
    let mut items = Vec::new();
    while let Some(item) = next_event(&mut stream).await {
        items.push(item);
    }
    items
}

#[cfg(target_os = "linux")]
async fn assert_process_reaped(pid: u32) {
    let proc_path = PathBuf::from(format!("/proc/{pid}"));
    for _ in 0..40 {
        if !proc_path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let state = fs::read_to_string(proc_path.join("stat")).unwrap_or_default();
    panic!("expected child pid {pid} to be terminated and reaped, still present: {state}");
}

/// Asserts that a non-direct descendant (`grandchild`) is no longer alive (either absent from
/// `/proc` or dead/zombie waiting on its adopter, which Harn itself cannot reap).
#[cfg(target_os = "linux")]
async fn assert_process_terminated(pid: u32) {
    let proc_path = PathBuf::from(format!("/proc/{pid}"));
    for _ in 0..40 {
        if !proc_path.exists() {
            return;
        }
        if let Ok(stat) = fs::read_to_string(proc_path.join("stat"))
            && let Some((_, after_comm)) = stat.rsplit_once(')')
            && matches!(after_comm.split_whitespace().next(), Some("Z" | "X" | "x"))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let state = fs::read_to_string(proc_path.join("stat")).unwrap_or_default();
    panic!("expected descendant pid {pid} to be terminated, still alive: {state}");
}

#[cfg(target_os = "linux")]
async fn wait_for_pid_file(path: &Path) -> u32 {
    for _ in 0..100 {
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for pid file {}", path.display());
}

#[tokio::test]
async fn refresh_quota_only_initializes_and_reads_rate_limits() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-quota-")
        .tempdir()
        .expect("failed to create temp test dir");
    let record_path = sandbox.path().join("record.json");
    let driver = mock_driver("basic", Some(&record_path), None);
    let quota = driver
        .refresh_quota(DriverProbeSpec::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(quota.earliest_reset_at_ms(), Some(1_796_888_118_000));

    let recorded: Value = serde_json::from_str(&fs::read_to_string(record_path).unwrap()).unwrap();
    let methods: Vec<_> = recorded["inbound"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| frame["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods,
        ["initialize", "initialized", "account/rateLimits/read"]
    );
}

#[tokio::test]
async fn probe_health_handles_paginated_models_auth_quota_and_missing_binary() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-probe-")
        .tempdir()
        .expect("failed to create temp test dir");
    let record_path = sandbox.path().join("record.json");
    let isolated_home = sandbox.path().join("acct-a");
    fs::create_dir_all(&isolated_home).unwrap();

    let driver = mock_driver("basic", Some(&record_path), None);
    let dyn_driver: &dyn AgentDriver = &driver;
    assert_eq!(dyn_driver.kind(), DriverKind::Codex);
    assert_eq!(
        dyn_driver.instance_profile().static_default_permission_mode,
        Some("auto")
    );

    let health = dyn_driver
        .probe_health(DriverProbeSpec {
            isolated_home_dir: Some(isolated_home.clone()),
            model_id: None,
        })
        .await
        .unwrap();
    assert_eq!(health.cli_version.as_deref(), Some("0.174.0"));
    assert_eq!(
        harn_protocol::driver_descriptor(health.kind).quota_support,
        harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe
    );
    assert!(health.models.iter().all(|m| matches!(
        m.reasoning_efforts,
        ReasoningEffortCatalog::Supported { .. }
    )));
    assert_eq!(
        health.auth,
        AuthStatus::Authenticated {
            auth_mode: "chatgpt".to_owned(),
            plan_type: Some("pro".to_owned()),
        }
    );
    assert_eq!(health.models.len(), 2, "must paginate model/list");
    assert_eq!(health.models[0].id, "gpt-6.2-sol");
    assert_eq!(health.models[1].id, "gpt-6.1-mini");
    assert_eq!(health.allowed_permission_modes.len(), 4);
    assert_eq!(health.default_permission_mode.as_deref(), Some("auto"));
    assert_eq!(
        health.quota.as_ref().unwrap().earliest_reset_at_ms(),
        Some(1_796_888_118_000)
    );

    // Verify CODEX_HOME, file credential store override last, and absence of analytics flag.
    let recorded: Value = serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
    assert_eq!(
        recorded["codex_home"].as_str(),
        Some(isolated_home.to_string_lossy().as_ref())
    );
    let argv: Vec<&str> = recorded["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(argv.last(), Some(&CODEX_FILE_CREDENTIAL_STORE_OVERRIDE));
    assert!(!argv.contains(&"--analytics-default-enabled"));

    // Unauthenticated probe succeeds without failing on rateLimits -32600.
    let unauth_driver = mock_driver("unauthenticated", None, None);
    let unauth_health = unauth_driver
        .probe_health(DriverProbeSpec {
            isolated_home_dir: Some(isolated_home.clone()),
            model_id: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        unauth_health.auth,
        AuthStatus::Unauthenticated { .. }
    ));
    assert!(unauth_health.quota.is_none());

    // Enterprise-restricted profiles omit full-access.
    let restricted = mock_driver("enterprise_restricted", None, None);
    let restricted_health = restricted
        .probe_health(DriverProbeSpec::default())
        .await
        .unwrap();
    let mode_ids: Vec<&str> = restricted_health
        .allowed_permission_modes
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(mode_ids, vec!["read-only", "workspace-write", "auto"]);
    assert_eq!(
        restricted_health.default_permission_mode.as_deref(),
        Some("auto")
    );

    // Missing executable returns CliNotInstalled.
    let missing = CodexDriver::with_config(
        CodexDriverConfig::new().with_executable(sandbox.path().join("definitely-missing-codex")),
    );
    assert!(matches!(
        missing
            .probe_health(DriverProbeSpec::default())
            .await
            .unwrap_err(),
        DriverError::CliNotInstalled {
            driver: DriverKind::Codex,
            ..
        }
    ));
}

fn assert_recorded_mcp_and_codex_home(record_path: &Path, expected_home: &Path) {
    assert_ne!(
        std::env::var_os("CODEX_HOME"),
        Some(expected_home.as_os_str().to_os_string()),
        "CodexDriver must never mutate current process CODEX_HOME"
    );
    let recorded: Value = serde_json::from_str(
        &fs::read_to_string(record_path).expect("mock record file must exist"),
    )
    .expect("mock record file must be valid JSON");
    assert_eq!(
        recorded["codex_home"].as_str(),
        Some(expected_home.to_string_lossy().as_ref())
    );
    let argv: Vec<&str> = recorded["argv"]
        .as_array()
        .expect("recorded argv must be array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(argv.last(), Some(&CODEX_FILE_CREDENTIAL_STORE_OVERRIDE));
    let mcp_arg = argv
        .iter()
        .find(|arg| arg.starts_with("mcp_servers="))
        .expect("mcp_servers -c override must be passed");
    assert_eq!(recorded["received_mcp_secret"], true);
    assert!(!argv.iter().any(|arg| arg.contains("env-val-123")));
    assert!(mcp_arg.contains(r#"env_vars=["MCP_SECRET"]"#));
    assert!(mcp_arg.contains(r#""local.tools"={command="echo""#));
    assert!(mcp_arg.contains(r#""remote-http"={url="https://example.com/mcp""#));
}

#[tokio::test]
async fn start_session_injects_mcp_and_codex_home_streams_turns_and_rejects_overlap() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-basic-turn-")
        .tempdir()
        .expect("failed to create temp test dir");
    let record_path = sandbox.path().join("record.json");
    let pid_file = sandbox.path().join("mock.pid");
    let driver = mock_driver("basic", Some(&record_path), Some(&pid_file));

    let mut spec = base_spec(sandbox.path(), "read-only");
    spec.shared_mcp_servers = vec![
        McpServerSpec::Stdio {
            name: "local.tools".to_owned(),
            command: "echo".to_owned(),
            args: vec!["ok".to_owned()],
            env: vec![EnvVar {
                name: "MCP_SECRET".to_owned(),
                value: "env-val-123".to_owned(),
            }],
        },
        McpServerSpec::Http {
            name: "remote-http".to_owned(),
            url: "https://example.com/mcp".to_owned(),
            headers: vec![HttpHeader {
                name: "Authorization".to_owned(),
                value: "Bearer hdr-val-456".to_owned(),
            }],
        },
    ];

    let isolated_home = spec.isolated_home_dir.clone().unwrap();
    let mut session = driver.start_codex_session(spec).await.unwrap();
    assert_eq!(session.provider_session_id(), Some("thr_mock_started"));
    assert_eq!(
        session.reported_permission_mode(),
        Some(CodexPermissionMode::ReadOnly)
    );
    assert_recorded_mcp_and_codex_home(&record_path, &isolated_home);

    // Turn 1 streaming events.
    let turn_1 = TurnId::try_new("trn_live_1").unwrap();
    let stream_1 = session
        .send_turn(TurnRequest::new(turn_1.clone(), "Hello live Codex"))
        .await
        .unwrap();
    let events_1: Vec<DriverEvent> = collect_stream(stream_1)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(events_1.iter().any(|ev| matches!(
        ev,
        DriverEvent::AssistantMessageDelta {
            phase: Some(AssistantMessagePhase::Commentary),
            delta,
            ..
        } if delta == "Checking..."
    )));
    assert!(events_1.iter().any(|ev| matches!(
        ev,
        DriverEvent::AssistantMessageCompleted {
            phase: Some(AssistantMessagePhase::FinalAnswer),
            text,
            ..
        } if text == "Echo: Hello live Codex"
    )));
    assert!(events_1.iter().any(|ev| matches!(
        ev,
        DriverEvent::UsageReported { usage, .. }
            if usage.scope == UsageScope::Cumulative && usage.total_tokens == Some(120)
    )));
    assert!(matches!(
        events_1.last(),
        Some(DriverEvent::TurnCompleted { turn_id, duration_ms: Some(42) }) if turn_id == &turn_1
    ));

    // Turn 2 succeeds cleanly after Turn 1 finished.
    let turn_2 = TurnId::try_new("trn_live_2").unwrap();
    let stream_2 = session
        .send_turn(TurnRequest::new(turn_2.clone(), "Second turn"))
        .await
        .unwrap();
    let events_2: Vec<DriverEvent> = collect_stream(stream_2)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(matches!(
        events_2.last(),
        Some(DriverEvent::TurnCompleted { turn_id, .. }) if turn_id == &turn_2
    ));

    #[cfg(target_os = "linux")]
    let child_pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    Box::new(session).close().await.unwrap();

    #[cfg(target_os = "linux")]
    assert_process_reaped(child_pid).await;
}

#[tokio::test]
async fn start_session_resumes_existing_thread_and_enforces_auth_and_permission_guards() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-resume-guards-")
        .tempdir()
        .expect("failed to create temp test dir");

    // 1. thread/resume hydrates existing session ID and turn count.
    let driver = mock_driver("basic", None, None);
    let mut resume_spec = base_spec(sandbox.path(), "workspace-write");
    resume_spec.existing_session_id = Some("thr_persisted_99".to_owned());
    let session = driver.start_codex_session(resume_spec).await.unwrap();
    assert_eq!(session.provider_session_id(), Some("thr_persisted_99"));
    assert_eq!(session.hydrated_turn_count(), 2);
    assert_eq!(
        session.reported_permission_mode(),
        Some(CodexPermissionMode::WorkspaceWrite)
    );
    Box::new(session).close().await.unwrap();

    // 2. Unauthenticated instance fails fast at startup before turn/start.
    let unauth_driver = mock_driver("unauthenticated", None, None);
    let err = unauth_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .err()
        .expect("unauthenticated session start must fail");
    assert!(matches!(
        err,
        DriverError::Unauthenticated {
            driver: DriverKind::Codex,
            ..
        }
    ));

    // 3. Downgraded sandbox (requested full-access, server enforced workspaceWrite) is rejected.
    let downgrade_sandbox = mock_driver("downgrade_sandbox", None, None);
    let err = downgrade_sandbox
        .start_session(base_spec(sandbox.path(), "full-access"))
        .await
        .err()
        .expect("downgraded sandbox must fail");
    assert!(matches!(err, DriverError::UnsupportedPermissionMode { .. }));

    // 4. Downgraded reviewer (requested read-only -> user, server enforced auto_review) is rejected.
    let downgrade_reviewer = mock_driver("downgrade_reviewer", None, None);
    let err = downgrade_reviewer
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .err()
        .expect("downgraded reviewer must fail");
    assert!(matches!(err, DriverError::UnsupportedPermissionMode { .. }));
}

#[tokio::test]
async fn mcp_elicitations_round_trip_scoped_decisions_and_reject_unsupported_forms() {
    let root = tempfile::tempdir().unwrap();
    let mut spec = base_spec(root.path(), "read-only");
    spec.worker_bridge = Some(crate::support::worker_bridge());
    let driver = mock_driver("mcp_elicitation", None, None);
    let mut session = driver.start_session(spec).await.unwrap();
    let turn = TurnId::try_new("mcp-turn").unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn.clone(), "Cancel worker"))
        .await
        .unwrap();
    let mut decisions = [
        ApprovalDecision::AllowOnce,
        ApprovalDecision::AllowSession,
        ApprovalDecision::SelectOption {
            option_id: "accept_always".into(),
        },
        ApprovalDecision::Deny { reason: None },
        ApprovalDecision::SelectOption {
            option_id: "cancel".into(),
        },
    ]
    .into_iter();
    let mut resolved = 0;
    let mut redacted = false;
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), next_event(&mut stream))
        .await
        .unwrap()
    {
        match event.unwrap() {
            DriverEvent::ApprovalRequested {
                approval_id,
                turn_id,
                options,
                action: ApprovalAction::ToolCall { .. },
                ..
            } => {
                assert_eq!(turn_id, turn);
                if resolved == 0 {
                    assert_eq!(options.len(), 3);
                    assert!(matches!(
                        session
                            .resolve_approval(&approval_id, ApprovalDecision::AllowSession)
                            .await,
                        Err(DriverError::InvalidApproval { .. })
                    ));
                }
                session
                    .resolve_approval(&approval_id, decisions.next().unwrap())
                    .await
                    .unwrap();
            }
            DriverEvent::ApprovalResolved { .. } => resolved += 1,
            DriverEvent::TransientError {
                message,
                additional_details,
                ..
            } => {
                assert_eq!(message, "[REDACTED]");
                assert_eq!(additional_details.as_deref(), Some("[REDACTED]"));
                redacted = true;
            }
            DriverEvent::TurnStarted { .. } | DriverEvent::TurnCompleted { .. } => {}
            other => panic!("unexpected MCP turn event {other:?}"),
        }
    }
    assert_eq!(resolved, 5);
    assert!(redacted);
    session.close().await.unwrap();
}

#[tokio::test]
async fn approvals_user_input_and_unsupported_server_requests_flow_without_deadlock() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-approvals-")
        .tempdir()
        .expect("failed to create temp test dir");
    let driver = mock_driver("approvals_and_unsupported", None, None);
    let mut session = driver
        .start_codex_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();

    let turn_id = TurnId::try_new("trn_appr_1").unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn_id.clone(), "Apply patch and ask"))
        .await
        .unwrap();

    let (mut saw_file_started, mut saw_file_completed, mut completed) = (false, false, false);
    while let Some(item) = next_event(&mut stream).await {
        match item.unwrap() {
            DriverEvent::ToolCallStarted {
                kind: ToolCallKind::FileChange,
                input: ToolCallInput::FileChange { changes },
                ..
            } => {
                assert_eq!(changes[0].path, "src/lib.rs");
                saw_file_started = true;
            }
            DriverEvent::ApprovalRequested {
                approval_id,
                action: ApprovalAction::FileChange { changes, .. },
                ..
            } => {
                assert!(changes[0].diff.as_deref().unwrap().contains("+new"));
                let accept_session = ApprovalDecision::SelectOption {
                    option_id: "acceptForSession".to_owned(),
                };
                session
                    .resolve_approval(&approval_id, accept_session)
                    .await
                    .unwrap();
                assert!(matches!(
                    session
                        .resolve_approval(&approval_id, ApprovalDecision::AllowOnce)
                        .await
                        .unwrap_err(),
                    DriverError::InvalidApproval { .. }
                ));
            }
            DriverEvent::ApprovalRequested {
                approval_id,
                action: ApprovalAction::CommandExecution { command, .. },
                ..
            } => {
                assert_eq!(command, "rm -rf /tmp/demo");
                let deny = ApprovalDecision::Deny {
                    reason: Some("skip cleanup".to_owned()),
                };
                session.resolve_approval(&approval_id, deny).await.unwrap();
            }
            DriverEvent::QuestionAsked {
                approval_id,
                questions,
                ..
            } => {
                assert_eq!(questions[0].id, "env");
                let answers = BTreeMap::from([("env".to_owned(), vec!["staging".to_owned()])]);
                session
                    .respond_user_input(&approval_id, answers)
                    .await
                    .unwrap();
            }
            DriverEvent::ToolCallCompleted {
                kind: ToolCallKind::FileChange,
                result,
                ..
            } => {
                assert_eq!(result.status, ToolCallStatus::Completed);
                saw_file_completed = true;
            }
            DriverEvent::TurnCompleted {
                turn_id: finished_turn,
                ..
            } => {
                assert_eq!(finished_turn, turn_id);
                completed = true;
            }
            _ => {}
        }
    }

    assert!(saw_file_started && saw_file_completed && completed);
    Box::new(session).close().await.unwrap();
}

#[tokio::test]
async fn cancel_turn_interrupts_active_turn_and_rejects_overlap_or_unknown_turn() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-interrupt-")
        .tempdir()
        .expect("failed to create temp test dir");
    let driver = mock_driver("interruptible", None, None);
    let mut session = driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();

    let turn_1 = TurnId::try_new("trn_int_1").unwrap();
    let mut stream = session
        .send_turn(TurnRequest::new(turn_1.clone(), "Run long task"))
        .await
        .unwrap();

    // Concurrent second turn while turn_1 is still active must be rejected.
    let overlap_err = session
        .send_turn(TurnRequest::new(
            TurnId::try_new("trn_int_2").unwrap(),
            "Overlap",
        ))
        .await
        .err()
        .expect("overlapping send_turn must be rejected");
    assert!(matches!(overlap_err, DriverError::TurnAlreadyActive));

    // Cancelling an unknown turn returns UnknownTurn.
    let unknown_id = TurnId::try_new("trn_unknown").unwrap();
    assert!(matches!(
        session.cancel_turn(&unknown_id).await.unwrap_err(),
        DriverError::UnknownTurn { turn_id } if turn_id == unknown_id
    ));

    // Wait for TurnStarted then interrupt active turn.
    let first = next_event(&mut stream).await.unwrap().unwrap();
    assert!(matches!(first, DriverEvent::TurnStarted { .. }));
    session.cancel_turn(&turn_1).await.unwrap();

    let rest: Vec<DriverEvent> = collect_stream(stream)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(matches!(
        rest.last(),
        Some(DriverEvent::TurnInterrupted { turn_id, .. }) if turn_id == &turn_1
    ));

    session.close().await.unwrap();

    // Stale turn/interrupt rejection from Turn 1 arriving during Turn 2 must not contaminate Turn 2.
    let stale_driver = mock_driver("stale_interrupt_error_before_next_turn", None, None);
    let mut stale_session = stale_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let t1 = TurnId::try_new("trn_stale_1").unwrap();
    let mut s1 = stale_session
        .send_turn(TurnRequest::new(t1.clone(), "First turn"))
        .await
        .unwrap();
    let _ = next_event(&mut s1).await.unwrap().unwrap();
    stale_session.cancel_turn(&t1).await.unwrap();
    let evs_1: Vec<DriverEvent> = collect_stream(s1)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(matches!(
        evs_1.last(),
        Some(DriverEvent::TurnCompleted { turn_id, .. }) if turn_id == &t1
    ));

    let t2 = TurnId::try_new("trn_stale_2").unwrap();
    let s2 = stale_session
        .send_turn(TurnRequest::new(t2.clone(), "Second turn"))
        .await
        .unwrap();
    let evs_2: Vec<DriverEvent> = collect_stream(s2)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(matches!(
        evs_2.last(),
        Some(DriverEvent::TurnCompleted { turn_id, .. }) if turn_id == &t2
    ));
    stale_session.close().await.unwrap();
}

#[tokio::test]
async fn premature_eof_flushes_buffered_terminal_error_or_reports_runtime_failure() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-crash-")
        .tempdir()
        .expect("failed to create temp test dir");

    // 1. Crash after error(willRetry: false) flushes structured TurnFailed via take_pending_terminal_error.
    let err_driver = mock_driver("crash_after_terminal_error", None, None);
    let mut session = err_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let turn_id = TurnId::try_new("trn_err_1").unwrap();
    let stream = session
        .send_turn(TurnRequest::new(turn_id.clone(), "Trigger limit"))
        .await
        .unwrap();
    let items = collect_stream(stream).await;
    assert!(items.iter().any(|item| matches!(
        item,
        Ok(DriverEvent::TurnFailed {
            turn_id: tid,
            failure,
            ..
        }) if tid == &turn_id
            && matches!(failure.kind, TurnFailureKind::RateLimited { reset_at_ms: Some(1_796_888_118_000) })
    )));
    session.close().await.unwrap();

    // 2. Sudden crash with no buffered error emits DriverError::Runtime including stderr tail.
    let crash_driver = mock_driver("crash_suddenly", None, None);
    let mut session2 = crash_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let stream2 = session2
        .send_turn(TurnRequest::new(
            TurnId::try_new("trn_crash_1").unwrap(),
            "Crash",
        ))
        .await
        .unwrap();
    let items2 = collect_stream(stream2).await;
    let runtime_err = items2
        .into_iter()
        .find_map(Result::err)
        .expect("sudden crash must emit DriverError::Runtime");
    assert!(
        matches!(&runtime_err, DriverError::Runtime { message } if message.contains("fatal mock backend crash")),
        "expected stderr diagnostic in runtime error, got {runtime_err:?}"
    );
    session2.close().await.unwrap();
}

#[tokio::test]
async fn close_gracefully_sends_eof_escalates_on_timeout_and_drop_is_non_blocking() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-teardown-")
        .tempdir()
        .expect("failed to create temp test dir");

    // 1. Cooperative child receives graceful stdin EOF (not immediate SIGKILL).
    let eof_marker = sandbox.path().join("eof.marker");
    let pid_coop = sandbox.path().join("coop.pid");
    let coop_driver = CodexDriver::with_config(
        CodexDriverConfig::new()
            .with_executable(mock_codex_executable())
            .with_extra_args(vec![
                "--scenario".to_owned(),
                "basic".to_owned(),
                "--pid-file".to_owned(),
                pid_coop.to_string_lossy().into_owned(),
                "--eof-marker".to_owned(),
                eof_marker.to_string_lossy().into_owned(),
            ])
            .with_shutdown_timeout(Duration::from_secs(2)),
    );
    let coop_session = coop_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let coop_pid: u32 = fs::read_to_string(&pid_coop)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    coop_session.close().await.unwrap();
    assert!(
        eof_marker.exists(),
        "cooperative child must observe stdin EOF before exit during close()"
    );
    #[cfg(target_os = "linux")]
    assert_process_reaped(coop_pid).await;

    // 2. Graceful close waits shutdown_timeout before escalating to SIGKILL on uncooperative child.
    let pid_close = sandbox.path().join("close.pid");
    let close_driver = mock_driver("ignore_eof_on_close", None, Some(&pid_close));
    let session = close_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let close_pid: u32 = fs::read_to_string(&pid_close)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let close_start = std::time::Instant::now();
    session.close().await.unwrap();
    assert!(
        close_start.elapsed() >= Duration::from_millis(200),
        "close() must wait configured grace period before force-killing; elapsed={:?}",
        close_start.elapsed()
    );
    #[cfg(target_os = "linux")]
    assert_process_reaped(close_pid).await;

    // 3. Dropping CodexSession without close() returns immediately and reaps the child.
    let pid_drop = sandbox.path().join("drop.pid");
    let drop_driver = mock_driver("ignore_eof_on_close", None, Some(&pid_drop));
    let session2 = drop_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let drop_pid: u32 = fs::read_to_string(&pid_drop)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let drop_start = std::time::Instant::now();
    drop(session2);
    assert!(
        drop_start.elapsed() < Duration::from_millis(50),
        "Drop must be strictly non-blocking"
    );
    #[cfg(target_os = "linux")]
    assert_process_reaped(drop_pid).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_group_teardown_reaps_grandchildren_across_close_drop_and_startup_failure() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-pgid-reap-")
        .tempdir()
        .expect("failed to create temp test dir");

    let build_driver = |scenario: &str, pid_file: &Path, gc_file: &Path, shutdown: Duration| {
        CodexDriver::with_config(
            CodexDriverConfig::new()
                .with_executable(mock_codex_executable())
                .with_extra_args(vec![
                    "--scenario".to_owned(),
                    scenario.to_owned(),
                    "--pid-file".to_owned(),
                    pid_file.to_string_lossy().into_owned(),
                    "--grandchild-pid-file".to_owned(),
                    gc_file.to_string_lossy().into_owned(),
                ])
                .with_handshake_timeout(Duration::from_secs(10))
                .with_shutdown_timeout(shutdown),
        )
    };

    // 1. Cooperative `close()`: leader exits cleanly on stdin EOF while grandchild is still alive
    //    holding stderr open -> close finishes fast AND sweeps the grandchild via PGID.
    let coop_pid_file = sandbox.path().join("coop.pid");
    let coop_gc_file = sandbox.path().join("coop_gc.pid");
    let coop_driver = build_driver(
        "basic",
        &coop_pid_file,
        &coop_gc_file,
        Duration::from_secs(5),
    );
    let coop_session = coop_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let coop_pid: u32 = fs::read_to_string(&coop_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let coop_gc_pid: u32 = fs::read_to_string(&coop_gc_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let coop_start = std::time::Instant::now();
    coop_session.close().await.unwrap();
    assert!(
        coop_start.elapsed() < Duration::from_secs(2),
        "cooperative close must not stall for shutdown_timeout when leader exits on EOF"
    );
    assert_process_reaped(coop_pid).await;
    assert_process_terminated(coop_gc_pid).await;

    // 2. Uncooperative `close()` (`ignore_eof_on_close`): escalates to SIGKILL on the entire PGID.
    let hang_pid_file = sandbox.path().join("hang.pid");
    let hang_gc_file = sandbox.path().join("hang_gc.pid");
    let hang_driver = build_driver(
        "ignore_eof_on_close",
        &hang_pid_file,
        &hang_gc_file,
        Duration::from_millis(250),
    );
    let hang_session = hang_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let hang_pid: u32 = fs::read_to_string(&hang_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let hang_gc_pid: u32 = fs::read_to_string(&hang_gc_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    hang_session.close().await.unwrap();
    assert_process_reaped(hang_pid).await;
    assert_process_terminated(hang_gc_pid).await;

    // 3. Dropping `CodexSession` without `close()` is non-blocking and terminates the grandchild.
    let drop_pid_file = sandbox.path().join("drop.pid");
    let drop_gc_file = sandbox.path().join("drop_gc.pid");
    let drop_driver = build_driver(
        "ignore_eof_on_close",
        &drop_pid_file,
        &drop_gc_file,
        Duration::from_millis(250),
    );
    let drop_session = drop_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let drop_pid: u32 = fs::read_to_string(&drop_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let drop_gc_pid: u32 = fs::read_to_string(&drop_gc_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let drop_start = std::time::Instant::now();
    drop(drop_session);
    assert!(
        drop_start.elapsed() < Duration::from_millis(50),
        "Drop must remain strictly non-blocking"
    );
    assert_process_reaped(drop_pid).await;
    assert_process_terminated(drop_gc_pid).await;

    // 4. Failed session startup (`unauthenticated`) also terminates any spawned grandchildren.
    let fail_pid_file = sandbox.path().join("fail.pid");
    let fail_gc_file = sandbox.path().join("fail_gc.pid");
    let fail_driver = build_driver(
        "unauthenticated",
        &fail_pid_file,
        &fail_gc_file,
        Duration::from_millis(250),
    );
    let err = fail_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .err()
        .expect("unauthenticated startup must fail");
    assert!(matches!(err, DriverError::Unauthenticated { .. }));
    let fail_pid: u32 = fs::read_to_string(&fail_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let fail_gc_pid: u32 = fs::read_to_string(&fail_gc_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_process_reaped(fail_pid).await;
    assert_process_terminated(fail_gc_pid).await;

    // 5. Leader crash during an active turn while a same-PGID grandchild retains inherited stdout:
    //    actor detects leader exit independently of stdout EOF, sweeps the grandchild so buffered
    //    stdout frames drain to clean EOF, preserves exit code 42, and reaps the leader.
    let crash_pid_file = sandbox.path().join("crash.pid");
    let crash_gc_file = sandbox.path().join("crash_gc.pid");
    let crash_driver = CodexDriver::with_config(
        CodexDriverConfig::new()
            .with_executable(mock_codex_executable())
            .with_extra_args(vec![
                "--scenario".to_owned(),
                "crash_during_turn_with_grandchild".to_owned(),
                "--pid-file".to_owned(),
                crash_pid_file.to_string_lossy().into_owned(),
                "--grandchild-pid-file".to_owned(),
                crash_gc_file.to_string_lossy().into_owned(),
                "--inherit-grandchild-stdout".to_owned(),
            ])
            .with_handshake_timeout(Duration::from_secs(10))
            .with_shutdown_timeout(Duration::from_millis(250)),
    );
    let mut crash_session = crash_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let crash_pid = wait_for_pid_file(&crash_pid_file).await;
    let crash_gc_pid = wait_for_pid_file(&crash_gc_file).await;
    let stream = crash_session
        .send_turn(TurnRequest::new(
            TurnId::try_new("trn_crash_gc").unwrap(),
            "trigger crash",
        ))
        .await
        .unwrap();
    let items = tokio::time::timeout(Duration::from_secs(2), collect_stream(stream))
        .await
        .expect("active turn must not hang when grandchild retains inherited stdout");
    assert!(
        items.iter().any(|item| matches!(
            item,
            Ok(DriverEvent::AssistantMessageDelta { delta, .. }) if delta == "before crash"
        )),
        "buffered stdout frames written before crash must still drain; items={items:?}"
    );
    match items.last() {
        Some(Err(DriverError::Runtime { message })) => {
            assert!(
                message.contains("42"),
                "expected preserved exit status 42 in diagnostic, got: {message}"
            );
        }
        other => panic!("expected terminal Runtime error with exit code 42, got: {other:?}"),
    }
    assert_process_reaped(crash_pid).await;
    assert_process_terminated(crash_gc_pid).await;
    drop(crash_session);

    // 6. Dropping a mid-handshake `start_session` future directly exercises `ProcessGroupChild::drop`
    //    (without going through `CodexSessionActor`), terminating both leader and grandchild.
    let cancel_pid_file = sandbox.path().join("cancel.pid");
    let cancel_gc_file = sandbox.path().join("cancel_gc.pid");
    let cancel_driver = build_driver(
        "hang_after_spawn_for_cancel",
        &cancel_pid_file,
        &cancel_gc_file,
        Duration::from_millis(250),
    );
    let cancel_spec = base_spec(sandbox.path(), "read-only");
    let (cancel_pid, cancel_gc_pid) = {
        let mut start_fut = Box::pin(cancel_driver.start_session(cancel_spec));
        let pids = tokio::select! {
            _ = &mut start_fut => panic!("hang_after_spawn_for_cancel should not finish handshake"),
            pids = async {
                let p = wait_for_pid_file(&cancel_pid_file).await;
                let g = wait_for_pid_file(&cancel_gc_file).await;
                (p, g)
            } => pids,
        };
        drop(start_fut);
        pids
    };
    assert_process_reaped(cancel_pid).await;
    assert_process_terminated(cancel_gc_pid).await;
}

#[tokio::test]
async fn cancel_turn_succeeds_under_backpressure_and_eof_flush_preserves_terminal_error() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-backpressure-flush-")
        .tempdir()
        .expect("failed to create temp test dir");

    // 1. Saturated event channel + actor queue must not deadlock sequential cancel_turn().
    let burst_driver = mock_driver("burst_then_interrupt", None, None);
    let mut session = burst_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let turn_id = TurnId::try_new("trn_burst_1").unwrap();
    let stream = session
        .send_turn(TurnRequest::new(turn_id.clone(), "Burst output"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    tokio::time::timeout(Duration::from_secs(2), session.cancel_turn(&turn_id))
        .await
        .expect("cancel_turn must not deadlock when event buffer is full")
        .unwrap();

    let events: Vec<DriverEvent> = collect_stream(stream)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(matches!(
        events.last(),
        Some(DriverEvent::TurnInterrupted { turn_id: tid, .. }) if tid == &turn_id
    ));
    session.close().await.unwrap();

    // 2. Concurrent control command arriving during EOF flush must not drop synthesized TurnFailed.
    let eof_driver = mock_driver("burst_crash_after_terminal_error", None, None);
    let mut session2 = eof_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let turn_2 = TurnId::try_new("trn_flush_1").unwrap();
    let stream2 = session2
        .send_turn(TurnRequest::new(turn_2.clone(), "Burst then crash"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    // Submit concurrent cancel while actor is blocked flushing 320+ queued events after EOF.
    let cancel_res = session2.cancel_turn(&turn_2).await;
    assert!(matches!(cancel_res, Err(DriverError::SessionClosed)));

    let items = collect_stream(stream2).await;
    assert!(
        items.iter().any(|item| matches!(
            item,
            Ok(DriverEvent::TurnFailed { turn_id: tid, failure, .. })
                if tid == &turn_2 && failure.kind == TurnFailureKind::ServerOverloaded
        )),
        "EOF flush must preserve synthesized TurnFailed across concurrent control commands"
    );
    session2.close().await.unwrap();
}

#[tokio::test]
async fn redacts_mcp_secrets_rejects_sse_and_fails_fast_on_malformed_or_wedged_io() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-safety-edge-")
        .tempdir()
        .expect("failed to create temp test dir");

    // 1. Legacy SSE MCP server is rejected honestly before spawning.
    let basic_driver = mock_driver("basic", None, None);
    let mut sse_spec = base_spec(sandbox.path(), "read-only");
    sse_spec.shared_mcp_servers = vec![McpServerSpec::Sse {
        name: "legacy-sse".to_owned(),
        url: "https://example.com/sse".to_owned(),
        headers: Vec::new(),
    }];
    let sse_err = basic_driver
        .start_session(sse_spec)
        .await
        .err()
        .expect("legacy SSE must be rejected for Codex");
    assert!(matches!(sse_err, DriverError::Protocol { .. }));

    // 2. MCP secret values echoed in provider RPC / stderr diagnostics are redacted.
    let secret_driver = mock_driver("echo_secret_startup_error", None, None);
    let mut secret_spec = base_spec(sandbox.path(), "read-only");
    secret_spec.worker_bridge = Some(crate::support::worker_bridge());
    secret_spec.shared_mcp_servers = vec![
        McpServerSpec::Stdio {
            name: "s1".to_owned(),
            command: "echo".to_owned(),
            args: Vec::new(),
            env: vec![EnvVar {
                name: "SECRET_ENV".to_owned(),
                value: "env-secret-888".to_owned(),
            }],
        },
        McpServerSpec::Http {
            name: "h1".to_owned(),
            url: "https://example.com/mcp".to_owned(),
            headers: vec![HttpHeader {
                name: "Authorization".to_owned(),
                value: "Bearer hdr-val-secret-999".to_owned(),
            }],
        },
    ];
    let err_msg = secret_driver
        .start_session(secret_spec)
        .await
        .err()
        .expect("startup error must be returned")
        .to_string();
    assert!(!err_msg.contains("env-secret-888"));
    assert!(!err_msg.contains("hdr-val-secret-999"));
    assert!(!err_msg.contains("mock-worker-bootstrap"));
    assert!(err_msg.contains("[REDACTED]"));

    // 3. Structurally malformed wire frame during pending turn/start fails fast without hanging.
    let malformed_driver = mock_driver("malformed_turn_start", None, None);
    let mut malformed_sess = malformed_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    let malformed_res = tokio::time::timeout(
        Duration::from_secs(2),
        malformed_sess.send_turn(TurnRequest::new(
            TurnId::try_new("trn_bad_1").unwrap(),
            "hi",
        )),
    )
    .await
    .expect("malformed turn/start reply must not hang");
    assert!(matches!(malformed_res, Err(DriverError::Protocol { .. })));

    // 4. Wedged child that stops reading stdin triggers bounded write_timeout and reaps child.
    let pid_wedge = sandbox.path().join("wedge.pid");
    let wedge_driver = CodexDriver::with_config(
        CodexDriverConfig::new()
            .with_executable(mock_codex_executable())
            .with_extra_args(vec![
                "--scenario".to_owned(),
                "wedge_stdin_after_start".to_owned(),
                "--pid-file".to_owned(),
                pid_wedge.to_string_lossy().into_owned(),
            ])
            .with_write_timeout(Duration::from_millis(150))
            .with_shutdown_timeout(Duration::from_millis(150)),
    );
    let mut wedge_sess = wedge_driver
        .start_session(base_spec(sandbox.path(), "read-only"))
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let wedge_pid: u32 = fs::read_to_string(&pid_wedge)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Write > 512 KiB prompt to saturate the Linux pipe buffer while child sleeps without reading.
    let huge_prompt = "x".repeat(512 * 1024);
    let wedge_res = tokio::time::timeout(
        Duration::from_secs(2),
        wedge_sess.send_turn(TurnRequest::new(
            TurnId::try_new("trn_wedge_1").unwrap(),
            huge_prompt,
        )),
    )
    .await
    .expect("wedged stdin write must time out rather than hanging");
    assert!(matches!(wedge_res, Err(DriverError::Runtime { .. })));
    #[cfg(target_os = "linux")]
    assert_process_reaped(wedge_pid).await;
}

/// Live smoke test against the real locally installed `codex` CLI in an isolated temporary
/// `CODEX_HOME` (never reads or mutates `~/.codex`).
///
/// Run manually with:
/// `cargo test -p harn-agent --test agent codex::live::live_codex_isolated_probe_and_auth_preflight_smoke -- --ignored --nocapture`
#[tokio::test]
#[ignore = "requires local `codex` CLI binary; runs in isolated temporary CODEX_HOME"]
async fn live_codex_isolated_probe_and_auth_preflight_smoke() {
    let sandbox = tempfile::Builder::new()
        .prefix("harn-agent-live-real-codex-smoke-")
        .tempdir()
        .expect("failed to create temp test dir");
    let isolated_home = sandbox.path().join("codex-home");
    fs::create_dir_all(&isolated_home).unwrap();

    let driver = CodexDriver::new();
    let health = driver
        .probe_health(DriverProbeSpec {
            isolated_home_dir: Some(isolated_home.clone()),
            model_id: None,
        })
        .await
        .expect("real codex probe_health should succeed in empty isolated CODEX_HOME");

    assert_eq!(health.kind, DriverKind::Codex);
    assert!(
        health.cli_version.as_deref().is_some_and(|v| !v.is_empty()),
        "expected non-empty CLI version from real codex, got {:?}",
        health.cli_version
    );
    assert!(
        matches!(health.auth, AuthStatus::Unauthenticated { .. }),
        "fresh isolated CODEX_HOME must not inherit host ~/.codex auth, got {:?}",
        health.auth
    );
    assert!(
        !health.models.is_empty(),
        "real codex model/list should return at least one model"
    );
    assert!(
        health
            .allowed_permission_modes
            .iter()
            .any(|m| m.id == "read-only")
            && health
                .allowed_permission_modes
                .iter()
                .any(|m| m.id == "workspace-write")
            && health
                .allowed_permission_modes
                .iter()
                .any(|m| m.id == "auto"),
        "expected canonical permission modes, got {:?}",
        health.allowed_permission_modes
    );
    assert_eq!(health.default_permission_mode.as_deref(), Some("auto"));
    assert!(health.quota.is_none());

    // Starting a session with an isolated empty CODEX_HOME + MCP -c overlay must pass strict
    // config loading and fail fast with Unauthenticated before turn/start.
    let mut spec = base_spec(sandbox.path(), "read-only");
    spec.isolated_home_dir = Some(isolated_home);
    spec.shared_mcp_servers = vec![McpServerSpec::Stdio {
        name: "smoke-noop".to_owned(),
        command: "true".to_owned(),
        args: Vec::new(),
        env: Vec::new(),
    }];
    let start_err = driver
        .start_session(spec)
        .await
        .err()
        .expect("unauthenticated isolated CODEX_HOME must fail fast on start_session");
    assert!(
        matches!(
            start_err,
            DriverError::Unauthenticated {
                driver: DriverKind::Codex,
                ..
            }
        ),
        "expected DriverError::Unauthenticated, got {start_err:?}"
    );
}
