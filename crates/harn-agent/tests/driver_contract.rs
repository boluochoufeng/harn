use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;
use harn_agent::codex::{
    CodexAccountReadResult, CodexAllowedApprovalPolicy, CodexApprovalPolicy,
    CodexApprovalsReviewer, CodexAutoReviewRequirements, CodexClientInfo, CodexConfigRequirements,
    CodexInboundFrame, CodexModelListResult, CodexOutboundFrame, CodexPermissionMode,
    CodexPermissionProfileEntry, CodexSandboxMode, CodexTranslator, CodexWireId,
    PROFILE_DANGER_FULL_ACCESS, PROFILE_READ_ONLY, PROFILE_WORKSPACE, PendingClientRequest,
    ThreadPersistence, approval_id_for_server_request, build_account_rate_limits_read_request,
    build_account_read_request, build_config_requirements_read_request, build_initialize_request,
    build_initialized_notification, build_model_list_request,
    build_permission_profile_list_request, build_thread_delete_request,
    build_thread_resume_request, build_thread_start_request, build_turn_interrupt_request,
    build_turn_start_request, decode_inbound_line, decode_outbound_line, encode_outbound_frame,
    encode_outbound_line, outbound_frame_to_value, parse_config_requirements,
    parse_permission_profile_list, parse_quota_snapshot, reported_codex_permission_mode,
    resolve_allowed_permission_modes, resolve_allowed_permission_modes_for_model,
};
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverEvent, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, EventStream, ModelInfo, SandboxLaunchPolicy,
    SessionStartSpec, TurnFailureKind, TurnRequest,
};
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalId, DriverKind, McpServerSpec,
    RPC_CODE_METHOD_NOT_FOUND, ReasoningEffortCatalog, ReasoningEffortOption, ThreadId, TurnId,
};
use serde_json::{Value, json};

struct VecEventStream {
    items: VecDeque<Result<DriverEvent, DriverError>>,
}

impl Stream for VecEventStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.items.pop_front())
    }
}

struct FakeSession {
    provider_session_id: String,
    resolved: Arc<Mutex<Vec<(ApprovalId, ApprovalDecision)>>>,
    cancelled: Arc<Mutex<Vec<TurnId>>>,
    closed: Arc<Mutex<bool>>,
}

impl AgentSession for FakeSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.provider_session_id)
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        let TurnRequest { turn_id, .. } = request;
        let stream: EventStream = Box::pin(VecEventStream {
            items: VecDeque::from([
                Ok(DriverEvent::TurnStarted {
                    turn_id: turn_id.clone(),
                    provider_turn_id: Some("prov_trn_1".to_owned()),
                }),
                Ok(DriverEvent::TurnCompleted {
                    turn_id,
                    duration_ms: Some(12),
                }),
            ]),
        });
        Box::pin(async move { Ok(stream) })
    }

    fn resolve_approval(
        &self,
        approval_id: &ApprovalId,
        decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        let approval_id = approval_id.clone();
        Box::pin(async move {
            self.resolved
                .lock()
                .expect("fake resolved lock must not be poisoned")
                .push((approval_id, decision));
            Ok(())
        })
    }

    fn cancel_turn(&self, turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        let turn_id = turn_id.clone();
        Box::pin(async move {
            self.cancelled
                .lock()
                .expect("fake cancelled lock must not be poisoned")
                .push(turn_id);
            Ok(())
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        Box::pin(async move {
            *self
                .closed
                .lock()
                .expect("fake closed lock must not be poisoned") = true;
            Ok(())
        })
    }
}

struct FakeDriver {
    resolved: Arc<Mutex<Vec<(ApprovalId, ApprovalDecision)>>>,
    cancelled: Arc<Mutex<Vec<TurnId>>>,
    closed: Arc<Mutex<bool>>,
}

impl AgentDriver for FakeDriver {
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
                cli_version: Some("0.173.0".to_owned()),
                auth: AuthStatus::Authenticated {
                    auth_mode: "chatgpt".to_owned(),
                    plan_type: Some("pro".to_owned()),
                },
                models: vec![ModelInfo {
                    id: "gpt-6.2-sol".to_owned(),
                    display_name: "GPT-6.2 Sol".to_owned(),
                    is_default: true,
                    reasoning_efforts: ReasoningEffortCatalog::Supported {
                        options: ["low", "high"]
                            .map(|id| ReasoningEffortOption {
                                id: id.to_owned(),
                                label: None,
                            })
                            .to_vec(),
                        default: Some("medium".to_owned()),
                    },
                }],
                allowed_permission_modes: resolve_allowed_permission_modes(&[], None),
                default_permission_mode: Some("own".to_owned()),
                quota: None,
            })
        })
    }

    fn start_session(
        &self,
        spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        let resolved = Arc::clone(&self.resolved);
        let cancelled = Arc::clone(&self.cancelled);
        let closed = Arc::clone(&self.closed);
        Box::pin(async move {
            let session: Box<dyn AgentSession> = Box::new(FakeSession {
                provider_session_id: spec
                    .existing_session_id
                    .unwrap_or_else(|| "prov_thr_new".to_owned()),
                resolved,
                cancelled,
                closed,
            });
            Ok(session)
        })
    }
}

fn poll_ready<T>(mut fut: Pin<Box<dyn std::future::Future<Output = T> + Send + '_>>) -> T {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(val) => val,
        Poll::Pending => panic!("fake future must resolve immediately"),
    }
}

fn drain_stream(mut stream: EventStream) -> Vec<DriverEvent> {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut events = Vec::new();
    loop {
        match stream.as_mut().poll_next(&mut cx) {
            Poll::Ready(Some(Ok(ev))) => events.push(ev),
            Poll::Ready(Some(Err(err))) => panic!("unexpected stream error: {err}"),
            Poll::Ready(None) => return events,
            Poll::Pending => panic!("fake event stream must resolve immediately"),
        }
    }
}

#[test]
fn object_safe_driver_and_session_traits_work_through_dyn_dispatch() {
    let resolved = Arc::new(Mutex::new(Vec::new()));
    let cancelled = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(Mutex::new(false));

    let driver: Arc<dyn AgentDriver> = Arc::new(FakeDriver {
        resolved: Arc::clone(&resolved),
        cancelled: Arc::clone(&cancelled),
        closed: Arc::clone(&closed),
    });

    assert_eq!(driver.kind(), DriverKind::Codex);
    assert_eq!(
        driver.instance_profile().static_default_permission_mode,
        Some("own")
    );

    let health = poll_ready(driver.probe_health(DriverProbeSpec::default())).unwrap();
    assert_eq!(health.cli_version.as_deref(), Some("0.173.0"));
    assert_eq!(health.models.len(), 1);

    let spec = SessionStartSpec {
        thread_id: ThreadId::try_new("thr_01").unwrap(),
        workspace_path: PathBuf::from("/workspace/demo-repo"),
        model_id: Some("gpt-6.2-sol".to_owned()),
        permission_mode: Some("own".to_owned()),
        isolated_home_dir: None,
        system_prompt_append: None,
        existing_session_id: None,
        shared_mcp_servers: vec![McpServerSpec::Stdio {
            name: "docs".to_owned(),
            command: "npx".to_owned(),
            args: Vec::new(),
            env: Vec::new(),
        }],
        sandbox_scope: SandboxLaunchPolicy::Direct,
    };

    let mut session = poll_ready(driver.start_session(spec)).unwrap();
    assert_eq!(session.provider_session_id(), Some("prov_thr_new"));

    let turn_id = TurnId::try_new("trn_01").unwrap();
    let stream = poll_ready(session.send_turn(TurnRequest::new(turn_id.clone(), "hello"))).unwrap();
    let events = drain_stream(stream);
    assert_eq!(events.len(), 2);

    let approval_id = ApprovalId::try_new("codex_req_0").unwrap();
    poll_ready(session.resolve_approval(&approval_id, ApprovalDecision::AllowOnce)).unwrap();
    poll_ready(session.cancel_turn(&turn_id)).unwrap();
    poll_ready(session.close()).unwrap();

    assert_eq!(resolved.lock().unwrap().len(), 1);
    assert_eq!(cancelled.lock().unwrap().as_slice(), &[turn_id]);
    assert!(*closed.lock().unwrap());
}

#[test]
fn codex_permission_modes_mapping_and_honest_readback() {
    // `own` is default and emits no wire overrides so Codex inherits `~/.codex/config.toml`.
    assert_eq!(CodexPermissionMode::default(), CodexPermissionMode::Own);
    assert_eq!(
        "own".parse::<CodexPermissionMode>().unwrap(),
        CodexPermissionMode::Own
    );
    assert_eq!(CodexPermissionMode::Own.to_string(), "own");
    assert_eq!(CodexPermissionMode::Own.axes(), None);
    assert_eq!(CodexPermissionMode::Own.to_option().is_read_only_hint, None);

    let explicit_cases = [
        (
            "ask",
            CodexPermissionMode::Ask,
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::ReadOnly,
            Some(CodexApprovalsReviewer::User),
            Some(true),
        ),
        (
            "auto",
            CodexPermissionMode::Auto,
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::WorkspaceWrite,
            Some(CodexApprovalsReviewer::AutoReview),
            Some(false),
        ),
        (
            "full-access",
            CodexPermissionMode::FullAccess,
            CodexApprovalPolicy::Never,
            CodexSandboxMode::DangerFullAccess,
            None,
            Some(false),
        ),
    ];

    for (mode_id, mode, expected_policy, expected_sandbox, expected_reviewer, read_only_hint) in
        explicit_cases
    {
        let parsed = CodexPermissionMode::from_mode_id(mode_id).unwrap();
        assert_eq!(parsed, mode);
        assert_eq!(mode_id.parse::<CodexPermissionMode>().unwrap(), mode);
        assert_eq!(parsed.to_string(), mode_id);
        let axes = parsed.axes().unwrap();
        assert_eq!(axes.approval_policy, expected_policy);
        assert_eq!(axes.approval_policy.to_string(), expected_policy.as_str());
        assert_eq!(axes.sandbox, expected_sandbox);
        assert_eq!(axes.sandbox.to_string(), expected_sandbox.as_str());
        assert_eq!(axes.approvals_reviewer, expected_reviewer);
        if let Some(reviewer) = expected_reviewer {
            assert_eq!(reviewer.to_string(), reviewer.as_str());
        }
        assert_eq!(parsed.to_option().is_read_only_hint, read_only_hint);
    }

    // Honest readback rule: custom `workspaceWrite + user` is NEVER mislabeled as `Ask`.
    assert_eq!(
        reported_codex_permission_mode(Some("on-request"), Some("readOnly"), Some("user")),
        Some(CodexPermissionMode::Ask)
    );
    assert_eq!(
        reported_codex_permission_mode(
            Some("on-request"),
            Some("workspaceWrite"),
            Some("auto_review")
        ),
        Some(CodexPermissionMode::Auto)
    );
    assert_eq!(
        reported_codex_permission_mode(
            Some("never"),
            Some("dangerFullAccess"),
            Some("auto_review")
        ),
        Some(CodexPermissionMode::FullAccess)
    );
    assert_eq!(
        reported_codex_permission_mode(Some("on-request"), Some("workspaceWrite"), Some("user")),
        None
    );
}

#[test]
fn codex_permission_mode_session_fallback_degrades_unknown_to_ask() {
    // Strict parsing rejects unknown IDs, while session launch resolution degrades safely to `Ask`
    // and maps omitted selection (`None`) to `Own`.
    assert!(matches!(
        CodexPermissionMode::from_mode_id("yolo"),
        Err(DriverError::UnsupportedPermissionMode { .. })
    ));
    assert_eq!(
        CodexPermissionMode::resolve_for_session(None),
        CodexPermissionMode::Own
    );
    assert_eq!(
        CodexPermissionMode::resolve_for_session(Some("auto")),
        CodexPermissionMode::Auto
    );
    let fallback = CodexPermissionMode::resolve_for_session(Some("yolo"));
    assert_eq!(fallback, CodexPermissionMode::Ask);
    assert_eq!(
        CodexPermissionMode::resolve_for_session(Some("")),
        CodexPermissionMode::Ask
    );
    assert_eq!(
        outbound_frame_to_value(&build_thread_start_request(
            CodexWireId::Int(99),
            &harn_agent::codex::CodexThreadStartParams {
                cwd: Path::new("/workspace/demo-repo"),
                model: None,
                permission_mode: fallback,
                persistence: ThreadPersistence::Ephemeral,
            },
        ))
        .unwrap(),
        json!({
            "id": 99,
            "method": "thread/start",
            "params": {
                "cwd": "/workspace/demo-repo",
                "approvalPolicy": "on-request",
                "sandbox": "read-only",
                "approvalsReviewer": "user",
                "ephemeral": true
            }
        })
    );
}

#[test]
fn codex_permission_profile_and_enterprise_policy_filtering() {
    let denied_profiles = vec![
        CodexPermissionProfileEntry {
            id: PROFILE_READ_ONLY.to_owned(),
            allowed: true,
        },
        CodexPermissionProfileEntry {
            id: PROFILE_WORKSPACE.to_owned(),
            allowed: true,
        },
        CodexPermissionProfileEntry {
            id: PROFILE_DANGER_FULL_ACCESS.to_owned(),
            allowed: false,
        },
    ];
    let filtered_ids: Vec<String> = resolve_allowed_permission_modes(&denied_profiles, None)
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(filtered_ids, vec!["own", "ask", "auto"]);

    let all_allowed = vec![
        CodexPermissionProfileEntry {
            id: PROFILE_READ_ONLY.to_owned(),
            allowed: true,
        },
        CodexPermissionProfileEntry {
            id: PROFILE_WORKSPACE.to_owned(),
            allowed: true,
        },
        CodexPermissionProfileEntry {
            id: PROFILE_DANGER_FULL_ACCESS.to_owned(),
            allowed: true,
        },
    ];
    let all_ids: Vec<String> = resolve_allowed_permission_modes(&all_allowed, None)
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(all_ids, vec!["own", "ask", "auto", "full-access"]);

    // Enterprise configRequirements with structured `granular` entries alongside named strings.
    let enterprise = CodexConfigRequirements {
        allowed_approval_policies: Some(vec![
            CodexAllowedApprovalPolicy::Named("on-request".to_owned()),
            CodexAllowedApprovalPolicy::Structured(json!({
                "granular": {
                    "mcp_elicitations": true,
                    "rules": true,
                    "sandbox_approval": true
                }
            })),
        ]),
        allowed_sandbox_modes: Some(vec!["read-only".to_owned(), "workspace-write".to_owned()]),
        auto_review: None,
    };
    let enterprise_ids: Vec<String> =
        resolve_allowed_permission_modes(&all_allowed, Some(&enterprise))
            .into_iter()
            .map(|m| m.id)
            .collect();
    assert_eq!(enterprise_ids, vec!["own", "ask", "auto"]);
}

#[test]
fn codex_auto_review_required_on_models_matches_bare_and_provider_aliases() {
    let all_allowed = vec![
        CodexPermissionProfileEntry {
            id: PROFILE_READ_ONLY.to_owned(),
            allowed: true,
        },
        CodexPermissionProfileEntry {
            id: PROFILE_WORKSPACE.to_owned(),
            allowed: true,
        },
        CodexPermissionProfileEntry {
            id: PROFILE_DANGER_FULL_ACCESS.to_owned(),
            allowed: true,
        },
    ];
    let model_managed = CodexConfigRequirements {
        allowed_approval_policies: None,
        allowed_sandbox_modes: None,
        auto_review: Some(CodexAutoReviewRequirements {
            required_on_models: Some(vec!["gpt-6.2-managed".to_owned()]),
        }),
    };

    // Instance-level probes do not hide modes globally for unrelated models.
    let instance_ids: Vec<String> =
        resolve_allowed_permission_modes(&all_allowed, Some(&model_managed))
            .into_iter()
            .map(|m| m.id)
            .collect();
    assert_eq!(instance_ids, vec!["own", "ask", "auto", "full-access"]);

    // Both bare and valid single-namespace provider aliases are filtered.
    for managed in [
        "gpt-6.2-managed",
        "openai/gpt-6.2-managed",
        "org_1-prod/gpt-6.2-managed",
    ] {
        let ids: Vec<String> = resolve_allowed_permission_modes_for_model(
            &all_allowed,
            Some(&model_managed),
            Some(managed),
        )
        .into_iter()
        .map(|m| m.id)
        .collect();
        assert_eq!(
            ids,
            vec!["own", "auto"],
            "model {managed:?} should hide ask/full-access"
        );
    }

    // Unrelated models and malformed aliases remain unmatched.
    for unmatched in [
        "gpt-6.2-sol",
        "/gpt-6.2-managed",
        "openai/sub/gpt-6.2-managed",
        "bad space/gpt-6.2-managed",
        "openai/",
    ] {
        let ids: Vec<String> = resolve_allowed_permission_modes_for_model(
            &all_allowed,
            Some(&model_managed),
            Some(unmatched),
        )
        .into_iter()
        .map(|m| m.id)
        .collect();
        assert_eq!(
            ids,
            vec!["own", "ask", "auto", "full-access"],
            "model {unmatched:?} should not match requiredOnModels"
        );
    }
}

#[test]
fn codex_frame_codec_omits_jsonrpc_tolerates_unknown_fields_and_rejects_malformed() {
    let init = build_initialize_request(CodexWireId::Int(1), &CodexClientInfo::harn_default());
    let wire = encode_outbound_frame(&init).unwrap();
    assert!(!wire.contains("jsonrpc"));
    let line = encode_outbound_line(&init).unwrap();
    assert!(line.ends_with('\n'));
    assert_eq!(decode_outbound_line(&line).unwrap(), init);

    // Inbound notification without `jsonrpc`, with `emittedAtMs` and extra unknown top-level field.
    let notif = decode_inbound_line(
        r#"{"method":"remoteControl/status/changed","params":{"status":"disabled","extraField":true},"emittedAtMs":1796316861984,"futureTopLevel":123}"#,
    )
    .unwrap();
    match notif {
        CodexInboundFrame::ServerNotification(n) => {
            assert_eq!(n.method, "remoteControl/status/changed");
            assert_eq!(n.emitted_at_ms, Some(1_796_316_861_984));
        }
        other => panic!("expected ServerNotification, got {other:?}"),
    }

    // Inbound frame WITH `jsonrpc: "2.0"` is also tolerated.
    let with_jsonrpc =
        decode_inbound_line(r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#).unwrap();
    assert!(matches!(with_jsonrpc, CodexInboundFrame::ClientResponse(_)));

    // Server request with integer ID 0 is classified as ServerRequest (never ClientResponse).
    let server_req = decode_inbound_line(
        r#"{"method":"item/commandExecution/requestApproval","id":0,"params":{"turnId":"t1","itemId":"i1","command":"ls"}}"#,
    )
    .unwrap();
    assert!(
        matches!(server_req, CodexInboundFrame::ServerRequest(r) if r.id == CodexWireId::Int(0))
    );

    // Malformed frames are rejected with DriverError::Protocol.
    let invalid_lines = [
        "",
        "not json",
        "[]",
        "{}",
        "{\"id\":1}\n{\"id\":2}",
        r#"{"id":null,"result":{}}"#,
        r#"{"id":1,"method":""}"#,
        r#"{"id":1,"method":"x","result":{}}"#,
        r#"{"id":1,"result":{},"error":{"code":-1,"message":"both"}}"#,
        r#"{"id":1.5,"result":{}}"#,
        r#"{"id":"","method":"x"}"#,
    ];
    for bad in invalid_lines {
        assert!(
            matches!(decode_inbound_line(bad), Err(DriverError::Protocol { .. })),
            "expected Protocol error for {bad:?}"
        );
    }
}

#[test]
fn codex_request_builders_and_health_parsers_match_wire_contract() {
    assert_eq!(
        outbound_frame_to_value(&build_initialized_notification()).unwrap(),
        json!({"method": "initialized"})
    );
    assert_eq!(
        outbound_frame_to_value(&build_account_read_request(CodexWireId::Int(2))).unwrap(),
        json!({"id": 2, "method": "account/read", "params": {"refreshToken": false}})
    );
    assert_eq!(
        outbound_frame_to_value(&build_account_rate_limits_read_request(CodexWireId::Int(3)))
            .unwrap(),
        json!({"id": 3, "method": "account/rateLimits/read"})
    );
    assert_eq!(
        outbound_frame_to_value(&build_model_list_request(
            CodexWireId::Int(4),
            Some("cur_1")
        ))
        .unwrap(),
        json!({"id": 4, "method": "model/list", "params": {"includeHidden": false, "cursor": "cur_1"}})
    );
    assert_eq!(
        outbound_frame_to_value(&build_permission_profile_list_request(CodexWireId::Int(5)))
            .unwrap(),
        json!({"id": 5, "method": "permissionProfile/list", "params": {}})
    );
    assert_eq!(
        outbound_frame_to_value(&build_config_requirements_read_request(CodexWireId::Int(6)))
            .unwrap(),
        json!({"id": 6, "method": "configRequirements/read"})
    );
}

#[test]
fn codex_thread_start_and_resume_request_builders_match_wire_contract() {
    // `own` omits model (when None), approvalPolicy, sandbox, and approvalsReviewer.
    assert_eq!(
        outbound_frame_to_value(&build_thread_start_request(
            CodexWireId::Int(6),
            &harn_agent::codex::CodexThreadStartParams {
                cwd: Path::new("/workspace/demo-repo"),
                model: None,
                permission_mode: CodexPermissionMode::Own,
                persistence: ThreadPersistence::Persistent,
            },
        ))
        .unwrap(),
        json!({
            "id": 6,
            "method": "thread/start",
            "params": {
                "cwd": "/workspace/demo-repo",
                "ephemeral": false
            }
        })
    );

    // `ask` sends on-request + read-only + approvalsReviewer: "user".
    assert_eq!(
        outbound_frame_to_value(&build_thread_start_request(
            CodexWireId::Int(7),
            &harn_agent::codex::CodexThreadStartParams {
                cwd: Path::new("/workspace/demo-repo"),
                model: Some("gpt-6.2-sol"),
                permission_mode: CodexPermissionMode::Ask,
                persistence: ThreadPersistence::Persistent,
            },
        ))
        .unwrap(),
        json!({
            "id": 7,
            "method": "thread/start",
            "params": {
                "cwd": "/workspace/demo-repo",
                "model": "gpt-6.2-sol",
                "approvalPolicy": "on-request",
                "sandbox": "read-only",
                "approvalsReviewer": "user",
                "ephemeral": false
            }
        })
    );

    // `auto` sends on-request + workspace-write + approvalsReviewer: "auto_review" and optional model.
    assert_eq!(
        outbound_frame_to_value(&build_thread_resume_request(
            CodexWireId::Int(8),
            &harn_agent::codex::CodexThreadResumeParams {
                provider_thread_id: "thr_prov",
                cwd: Path::new("/workspace/demo-repo"),
                model: Some("gpt-6.2-sol"),
                permission_mode: CodexPermissionMode::Auto,
            },
        ))
        .unwrap(),
        json!({
            "id": 8,
            "method": "thread/resume",
            "params": {
                "threadId": "thr_prov",
                "cwd": "/workspace/demo-repo",
                "model": "gpt-6.2-sol",
                "approvalPolicy": "on-request",
                "sandbox": "workspace-write",
                "approvalsReviewer": "auto_review"
            }
        })
    );

    // `full-access` omits `approvalsReviewer` (and `model` when None) so managed auto_review passes.
    assert_eq!(
        outbound_frame_to_value(&build_thread_resume_request(
            CodexWireId::Int(9),
            &harn_agent::codex::CodexThreadResumeParams {
                provider_thread_id: "thr_prov",
                cwd: Path::new("/workspace/demo-repo"),
                model: None,
                permission_mode: CodexPermissionMode::FullAccess,
            },
        ))
        .unwrap(),
        json!({
            "id": 9,
            "method": "thread/resume",
            "params": {
                "threadId": "thr_prov",
                "cwd": "/workspace/demo-repo",
                "approvalPolicy": "never",
                "sandbox": "danger-full-access"
            }
        })
    );
}

#[test]
fn codex_thread_delete_and_turn_request_builders_match_wire_contract() {
    assert_eq!(
        outbound_frame_to_value(&build_thread_delete_request(
            CodexWireId::Int(10),
            "thr_prov"
        ))
        .unwrap(),
        json!({"id": 10, "method": "thread/delete", "params": {"threadId": "thr_prov"}})
    );
    assert_eq!(
        outbound_frame_to_value(&build_turn_start_request(
            CodexWireId::Int(11),
            &harn_agent::codex::CodexTurnStartParams {
                provider_thread_id: "thr_prov",
                prompt: "hello",
                effort: Some("high"),
                summary: Some("detailed"),
            },
        ))
        .unwrap(),
        json!({
            "id": 11,
            "method": "turn/start",
            "params": {
                "threadId": "thr_prov",
                "effort": "high",
                "summary": "detailed",
                "input": [{"type": "text", "text": "hello"}]
            }
        })
    );
    assert_eq!(
        outbound_frame_to_value(&build_turn_interrupt_request(
            CodexWireId::Int(12),
            "thr_prov",
            "trn_prov",
        ))
        .unwrap(),
        json!({
            "id": 12,
            "method": "turn/interrupt",
            "params": {"threadId": "thr_prov", "turnId": "trn_prov"}
        })
    );
}

#[test]
fn codex_health_response_parsers_decode_auth_models_profiles_and_requirements() {
    // Health response parsers
    let authed: CodexAccountReadResult = serde_json::from_value(json!({
        "account": {"type": "chatgpt", "planType": "pro"},
        "requiresOpenaiAuth": true
    }))
    .unwrap();
    assert_eq!(
        authed.to_auth_status(),
        AuthStatus::Authenticated {
            auth_mode: "chatgpt".to_owned(),
            plan_type: Some("pro".to_owned()),
        }
    );

    let models: CodexModelListResult = serde_json::from_value(json!({
        "data": [{
            "id": "m1",
            "model": "gpt-6.2-sol",
            "displayName": "GPT-6.2 Sol",
            "isDefault": true,
            "defaultReasoningEffort": "medium",
            "supportedReasoningEfforts": ["low", {"reasoningEffort": "high"}]
        }],
        "nextCursor": null
    }))
    .unwrap();
    let infos = models.to_model_infos();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].id, "gpt-6.2-sol");
    assert_eq!(
        infos[0].reasoning_efforts,
        ReasoningEffortCatalog::Supported {
            options: ["low", "high"]
                .map(|id| ReasoningEffortOption {
                    id: id.to_owned(),
                    label: None
                })
                .to_vec(),
            default: Some("medium".to_owned()),
        }
    );

    let profiles = parse_permission_profile_list(json!({
        "profiles": [
            {"id": ":read-only", "allowed": true},
            {"id": ":workspace", "allowed": true},
            {"id": ":danger-full-access", "allowed": false}
        ]
    }))
    .unwrap();
    assert_eq!(profiles.len(), 3);

    // Enterprise configRequirements with structured `granular` policy and `autoReview` decodes cleanly.
    let reqs = parse_config_requirements(json!({
        "requirements": {
            "allowedApprovalPolicies": [
                "on-request",
                {"granular": {"mcp_elicitations": true, "rules": true, "sandbox_approval": true}}
            ],
            "allowedSandboxModes": ["read-only", "workspace-write"],
            "autoReview": {
                "requiredOnModels": ["gpt-6.2-managed"]
            }
        }
    }))
    .unwrap()
    .unwrap();
    assert_eq!(reqs.allowed_approval_policies.as_ref().unwrap().len(), 2);
    assert!(reqs.requires_auto_review_for_model("gpt-6.2-managed"));
    assert!(!reqs.requires_auto_review_for_model("gpt-6.2-sol"));

    // Schema-valid `rateLimitsByLimitId: null` decodes single-bucket `rateLimits` cleanly.
    let single_bucket = parse_quota_snapshot(json!({
        "rateLimits": {
            "limitId": "codex",
            "primary": {"usedPercent": 42, "windowDurationMins": 10_080, "resetsAt": 1_796_888_118},
            "planType": "pro"
        },
        "rateLimitsByLimitId": null
    }))
    .unwrap();
    assert_eq!(single_bucket.buckets.len(), 1);
    assert_eq!(
        single_bucket.buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .resets_at_ms,
        Some(1_796_888_118_000)
    );
}

#[test]
fn codex_approval_id_encoding_is_turn_scoped_and_collision_free() {
    // Length-prefixed turn-scoped ApprovalId prevents restart reuse AND int/string collisions.
    let trn_a = TurnId::try_new("trn_a").unwrap();
    let trn_b = TurnId::try_new("trn_b").unwrap();
    let id_a = approval_id_for_server_request(&trn_a, &CodexWireId::Int(0));
    let id_b = approval_id_for_server_request(&trn_b, &CodexWireId::Int(0));
    assert_eq!(id_a.as_str(), "codex_5:trn_a:i:0");
    assert_ne!(id_a, id_b);
    let id_weird =
        approval_id_for_server_request(&trn_a, &CodexWireId::String("req 1\nline2".to_owned()));
    assert_eq!(id_weird.as_str(), "codex_5:trn_a:s:req%201%0Aline2");
    // Disambiguates `(turn_s, Int(7))` vs `(turn, String("7"))` and handles internal space + empty wire string.
    let turn_s = TurnId::try_new("turn_s").unwrap();
    let turn_plain = TurnId::try_new("turn").unwrap();
    assert_ne!(
        approval_id_for_server_request(&turn_s, &CodexWireId::Int(7)),
        approval_id_for_server_request(&turn_plain, &CodexWireId::String("7".to_owned()))
    );
    let turn_space = TurnId::try_new("turn 1").unwrap();
    assert_eq!(
        approval_id_for_server_request(&turn_space, &CodexWireId::String(String::new())).as_str(),
        "codex_6:turn 1:s:"
    );
}

#[test]
fn codex_translator_handles_permissions_user_input_output_delta_and_error_variants() {
    let mut translator = CodexTranslator::new();
    let turn_id = TurnId::try_new("trn_edge_1").unwrap();
    translator.register_client_request(
        CodexWireId::Int(1),
        PendingClientRequest::TurnStart {
            turn_id: turn_id.clone(),
        },
    );

    // `turn/started` arriving BEFORE `turn/start` response still binds to `trn_edge_1`.
    let started = translator
        .feed_inbound_line(
            r#"{"method":"turn/started","params":{"threadId":"thr_1","turn":{"id":"prov_t1"}}}"#,
        )
        .unwrap();
    assert_eq!(
        started,
        vec![DriverEvent::TurnStarted {
            turn_id: turn_id.clone(),
            provider_turn_id: Some("prov_t1".to_owned()),
        }]
    );
    assert_eq!(translator.provider_turn_id(&turn_id), Some("prov_t1"));

    // Command outputDelta streams properly.
    let delta = translator
        .feed_inbound_line(
            r#"{"method":"item/commandExecution/outputDelta","params":{"turnId":"prov_t1","itemId":"exec-1","delta":"line 1\n"}}"#,
        )
        .unwrap();
    assert_eq!(
        delta,
        vec![DriverEvent::ToolCallOutputDelta {
            turn_id: turn_id.clone(),
            tool_call_id: "exec-1".to_owned(),
            delta: "line 1\n".to_owned(),
        }]
    );

    // Permissions approval request encodes turn/session/deny and `SelectOption` wire payloads.
    let perm_events = translator
        .feed_inbound_line(
            r#"{"method":"item/permissions/requestApproval","id":0,"params":{"turnId":"prov_t1","itemId":"perm-1","cwd":"/repo","permissions":{"network":true},"reason":"fetch docs"}}"#,
        )
        .unwrap();
    let perm_approval_id = match &perm_events[0] {
        DriverEvent::ApprovalRequested {
            approval_id,
            action: ApprovalAction::Permissions { requested, .. },
            ..
        } => {
            assert_eq!(requested, &json!({"network": true}));
            approval_id.clone()
        }
        other => panic!("expected Permissions ApprovalRequested, got {other:?}"),
    };
    let grant_turn = translator
        .encode_approval_response(&perm_approval_id, &ApprovalDecision::AllowOnce)
        .unwrap();
    assert_eq!(
        outbound_frame_to_value(&grant_turn).unwrap(),
        json!({"id": 0, "result": {"permissions": {"network": true}, "scope": "turn"}})
    );
    let grant_session = translator
        .encode_approval_response(
            &perm_approval_id,
            &ApprovalDecision::SelectOption {
                option_id: "acceptForSession".to_owned(),
            },
        )
        .unwrap();
    assert_eq!(
        outbound_frame_to_value(&grant_session).unwrap(),
        json!({"id": 0, "result": {"permissions": {"network": true}, "scope": "session"}})
    );
    let deny_perm = translator
        .encode_approval_response(&perm_approval_id, &ApprovalDecision::Deny { reason: None })
        .unwrap();
    assert_eq!(
        outbound_frame_to_value(&deny_perm).unwrap(),
        json!({"id": 0, "result": {"permissions": {}}})
    );
    assert!(matches!(
        translator.encode_approval_response(
            &perm_approval_id,
            &ApprovalDecision::SelectOption {
                option_id: "unknown_opt".to_owned(),
            },
        ),
        Err(DriverError::InvalidApproval { .. })
    ));
}

#[test]
fn codex_translator_handles_nullable_command_user_input_and_unsupported_server_requests() {
    let mut translator = CodexTranslator::new();
    let turn_id = TurnId::try_new("trn_srv_1").unwrap();
    translator.register_client_request(
        CodexWireId::Int(10),
        PendingClientRequest::TurnStart {
            turn_id: turn_id.clone(),
        },
    );
    let _ = translator
        .feed_inbound_line(
            r#"{"method":"turn/started","params":{"threadId":"thr_1","turn":{"id":"prov_s1"}}}"#,
        )
        .unwrap();

    // Schema-valid `command: null` with managed-network context decodes cleanly.
    let net_events = translator
        .feed_inbound_line(
            r#"{"method":"item/commandExecution/requestApproval","id":0,"params":{"turnId":"prov_s1","itemId":"net-1","startedAtMs":1,"command":null,"networkApprovalContext":{"host":"api.github.com"},"reason":"Allow HTTPS to api.github.com"}}"#,
        )
        .unwrap();
    assert!(matches!(
        &net_events[0],
        DriverEvent::ApprovalRequested {
            action: ApprovalAction::CommandExecution { command, .. },
            ..
        } if command == "network access: api.github.com"
    ));

    // Non-blocking questions stay visible without leaving the server waiting for a reply.
    let events = translator
        .feed_inbound_line(
            r#"{"method":"item/tool/requestUserInput","id":9,"params":{"turnId":"prov_s1","itemId":"q-0","isBlocking":false,"questions":[{"id":"env","header":"Target","question":"Which environment?"}]}}"#,
        )
        .unwrap();
    let [
        DriverEvent::QuestionAsked {
            is_blocking: false,
            approval_id,
            ..
        },
    ] = events.as_slice()
    else {
        panic!("expected a non-blocking question");
    };
    let replies = translator.drain_outbound_responses();
    assert_eq!(replies.len(), 1);
    assert_eq!(
        outbound_frame_to_value(&replies[0]).unwrap(),
        json!({"id": 9, "result": {"answers": {}}})
    );
    assert!(
        translator
            .encode_user_input_response(approval_id, &BTreeMap::new())
            .is_err()
    );

    // Schema-valid `options: null` and presentation flags (`isBlocking`, `isOther`, `isSecret`)
    // parse cleanly and `encode_user_input_response` encodes answers.
    let question_events = translator
        .feed_inbound_line(
            r#"{"method":"item/tool/requestUserInput","id":1,"params":{"turnId":"prov_s1","itemId":"q-1","isBlocking":true,"questions":[{"id":"env","header":"Target","question":"Which environment?","options":null,"isOther":true,"isSecret":true}]}}"#,
        )
        .unwrap();
    let question_approval_id = match &question_events[0] {
        DriverEvent::QuestionAsked {
            approval_id,
            is_blocking,
            questions,
            ..
        } => {
            assert!(*is_blocking);
            assert_eq!(questions.len(), 1);
            assert_eq!(questions[0].options, Vec::new());
            assert!(questions[0].allow_other);
            assert!(questions[0].is_secret);
            approval_id.clone()
        }
        other => panic!("expected QuestionAsked, got {other:?}"),
    };
    assert!(matches!(
        translator.encode_approval_response(&question_approval_id, &ApprovalDecision::AllowOnce),
        Err(DriverError::InvalidApproval { .. })
    ));
    let answers = BTreeMap::from([("env".to_owned(), vec!["staging".to_owned()])]);
    let reply = translator
        .encode_user_input_response(&question_approval_id, &answers)
        .unwrap();
    assert_eq!(
        outbound_frame_to_value(&reply).unwrap(),
        json!({"id": 1, "result": {"answers": {"env": {"answers": ["staging"]}}}})
    );

    // Unsupported server request queues JSON-RPC -32601 so Codex never hangs waiting for a reply.
    let unsupported = translator
        .feed_inbound_line(
            r#"{"method":"mcpServer/elicitation/request","id":2,"params":{"serverName":"docs"}}"#,
        )
        .unwrap();
    assert_eq!(unsupported, Vec::<DriverEvent>::new());
    let queued = translator.drain_outbound_responses();
    assert_eq!(queued.len(), 1);
    assert!(matches!(
        &queued[0],
        CodexOutboundFrame::ServerRequestError {
            id: CodexWireId::Int(2),
            error,
        } if error.code == RPC_CODE_METHOD_NOT_FOUND
    ));
    assert_eq!(translator.drain_outbound_responses(), Vec::new());
}

#[test]
fn codex_translator_verifies_requested_reviewer_and_isolates_simultaneous_id_collisions() {
    // 1. Explicit `ask` mode rejects silently enforced `auto_review`.
    let mut strict = CodexTranslator::new();
    let ask_req = build_thread_start_request(
        CodexWireId::Int(1),
        &harn_agent::codex::CodexThreadStartParams {
            cwd: Path::new("/repo"),
            model: None,
            permission_mode: CodexPermissionMode::Ask,
            persistence: ThreadPersistence::Ephemeral,
        },
    );
    strict.register_outbound_frame(&ask_req, None).unwrap();
    let mismatch = strict.feed_inbound_line(
        r#"{"id":1,"result":{"thread":{"id":"thr_1","turns":[]},"approvalPolicy":"on-request","approvalsReviewer":"auto_review","sandbox":{"type":"readOnly"}}}"#,
    );
    assert!(matches!(
        mismatch,
        Err(DriverError::UnsupportedPermissionMode { .. })
    ));

    // 2. `own` mode accepts user's `auto_review` and reports `Auto` honestly.
    let mut own = CodexTranslator::new();
    let own_req = build_thread_start_request(
        CodexWireId::Int(1),
        &harn_agent::codex::CodexThreadStartParams {
            cwd: Path::new("/repo"),
            model: None,
            permission_mode: CodexPermissionMode::Own,
            persistence: ThreadPersistence::Ephemeral,
        },
    );
    own.register_outbound_frame(&own_req, None).unwrap();
    own.feed_inbound_line(
        r#"{"id":1,"result":{"thread":{"id":"thr_own","turns":[]},"approvalPolicy":"on-request","approvalsReviewer":"auto_review","sandbox":{"type":"workspaceWrite"}}}"#,
    )
    .unwrap();
    assert_eq!(
        own.reported_permission_mode(),
        Some(CodexPermissionMode::Auto)
    );

    // 3. Simultaneous in-flight client request `id = 1` and server request `id = 1` never collide.
    let turn_id = TurnId::try_new("trn_col_1").unwrap();
    own.register_client_request(
        CodexWireId::Int(1),
        PendingClientRequest::TurnStart {
            turn_id: turn_id.clone(),
        },
    );
    let _ = own
        .feed_inbound_line(
            r#"{"method":"turn/started","params":{"threadId":"thr_own","turn":{"id":"prov_col_1"}}}"#,
        )
        .unwrap();
    let _ = own
        .feed_inbound_line(
            r#"{"method":"item/commandExecution/requestApproval","id":1,"params":{"turnId":"prov_col_1","itemId":"cmd-1","command":"ls"}}"#,
        )
        .unwrap();
    assert_eq!(own.pending_client_request_count(), 1);
    assert_eq!(own.pending_approval_count(), 1);

    // Resolving server request `id = 1` leaves client request `id = 1` pending.
    let resolved = own
        .feed_inbound_line(
            r#"{"method":"serverRequest/resolved","params":{"threadId":"thr_own","requestId":1}}"#,
        )
        .unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(own.pending_approval_count(), 0);
    assert_eq!(own.pending_client_request_count(), 1);

    // Client response `id = 1` resolves the pending client request cleanly.
    let _ = own
        .feed_inbound_line(
            r#"{"id":1,"result":{"turn":{"id":"prov_col_1","status":"inProgress"}}}"#,
        )
        .unwrap();
    assert_eq!(own.pending_client_request_count(), 0);
}

#[test]
fn codex_translator_verifies_effective_policy_and_sandbox_on_start_and_resume() {
    // 1. Explicit `full-access` omits reviewer, yet MUST reject sandbox downgrade to `workspaceWrite`.
    let mut full = CodexTranslator::new();
    let full_req = build_thread_start_request(
        CodexWireId::Int(1),
        &harn_agent::codex::CodexThreadStartParams {
            cwd: Path::new("/repo"),
            model: Some("gpt-6.2-managed"),
            permission_mode: CodexPermissionMode::FullAccess,
            persistence: ThreadPersistence::Ephemeral,
        },
    );
    full.register_outbound_frame(&full_req, None).unwrap();
    let sandbox_downgrade = full.feed_inbound_line(
        r#"{"id":1,"result":{"thread":{"id":"thr_downgraded","turns":[]},"approvalPolicy":"never","approvalsReviewer":"auto_review","sandbox":{"type":"workspaceWrite"}}}"#,
    );
    assert!(matches!(
        sandbox_downgrade,
        Err(DriverError::UnsupportedPermissionMode { .. })
    ));
    assert_eq!(full.provider_thread_id(), None);
    // Subsequent `thread/started` notification must NOT populate an unverified thread ID.
    let started_notif = full
        .feed_inbound_line(
            r#"{"method":"thread/started","params":{"thread":{"id":"thr_downgraded","turns":[]}}}"#,
        )
        .unwrap();
    assert_eq!(started_notif, Vec::<DriverEvent>::new());
    assert_eq!(full.provider_thread_id(), None);

    // 2. Explicit `full-access` accepts `never + dangerFullAccess` regardless of effective reviewer.
    let mut full_ok = CodexTranslator::new();
    full_ok.register_outbound_frame(&full_req, None).unwrap();
    full_ok
        .feed_inbound_line(
            r#"{"id":1,"result":{"thread":{"id":"thr_full","turns":[]},"approvalPolicy":"never","approvalsReviewer":"auto_review","sandbox":{"type":"dangerFullAccess"}}}"#,
        )
        .unwrap();
    assert_eq!(full_ok.provider_thread_id(), Some("thr_full"));
    assert_eq!(
        full_ok.reported_permission_mode(),
        Some(CodexPermissionMode::FullAccess)
    );

    // 3. Explicit `ask` on `thread/resume` rejects changed `approvalPolicy` (including granular) or `sandbox`.
    let mut resume_bad_policy = CodexTranslator::new();
    let resume_ask = build_thread_resume_request(
        CodexWireId::Int(2),
        &harn_agent::codex::CodexThreadResumeParams {
            provider_thread_id: "thr_prev",
            cwd: Path::new("/repo"),
            model: None,
            permission_mode: CodexPermissionMode::Ask,
        },
    );
    resume_bad_policy
        .register_outbound_frame(&resume_ask, None)
        .unwrap();
    assert!(matches!(
        resume_bad_policy.feed_inbound_line(
            r#"{"id":2,"result":{"thread":{"id":"thr_prev","turns":[]},"approvalPolicy":{"granular":{"mcp_elicitations":true,"rules":true,"sandbox_approval":true}},"approvalsReviewer":"user","sandbox":{"type":"readOnly"}}}"#,
        ),
        Err(DriverError::UnsupportedPermissionMode { .. })
    ));
    assert_eq!(resume_bad_policy.provider_thread_id(), None);

    let mut resume_bad_sandbox = CodexTranslator::new();
    resume_bad_sandbox
        .register_outbound_frame(&resume_ask, None)
        .unwrap();
    assert!(matches!(
        resume_bad_sandbox.feed_inbound_line(
            r#"{"id":2,"result":{"thread":{"id":"thr_prev","turns":[]},"approvalPolicy":"on-request","approvalsReviewer":"user","sandbox":{"type":"workspaceWrite"}}}"#,
        ),
        Err(DriverError::UnsupportedPermissionMode { .. })
    ));
    assert_eq!(resume_bad_sandbox.provider_thread_id(), None);
}

#[test]
fn codex_translator_buffers_terminal_errors_and_classifies_error_info_variants() {
    let mut translator = CodexTranslator::new();
    let turn_id = TurnId::try_new("trn_err_1").unwrap();
    translator.register_client_request(
        CodexWireId::Int(1),
        PendingClientRequest::TurnStart {
            turn_id: turn_id.clone(),
        },
    );
    let _ = translator
        .feed_inbound_line(
            r#"{"method":"turn/started","params":{"threadId":"thr_1","turn":{"id":"prov_t1"}}}"#,
        )
        .unwrap();

    // Non-retryable `error` followed by EOF is recoverable via `take_pending_terminal_error`.
    let buffered = translator
        .feed_inbound_line(
            r#"{"method":"error","params":{"error":{"message":"context full","codexErrorInfo":"contextWindowExceeded"},"willRetry":false,"turnId":"prov_t1"}}"#,
        )
        .unwrap();
    assert_eq!(buffered, Vec::<DriverEvent>::new());
    let failure = translator
        .take_pending_terminal_error(&turn_id)
        .expect("buffered terminal error must be available");
    assert_eq!(failure.kind, TurnFailureKind::ContextWindowExceeded);

    // Additional codexErrorInfo classifications via `turn/completed(status="failed")`.
    let error_cases: &[(&str, Value, TurnFailureKind)] = &[
        (
            "prov_t2",
            json!("rateLimitExceeded"),
            TurnFailureKind::RateLimited { reset_at_ms: None },
        ),
        (
            "prov_t3",
            json!("unauthorized"),
            TurnFailureKind::Unauthorized {
                http_status_code: None,
            },
        ),
        (
            "prov_t4",
            json!("serverOverloaded"),
            TurnFailureKind::ServerOverloaded,
        ),
        (
            "prov_t5",
            json!("sandboxError"),
            TurnFailureKind::SandboxError,
        ),
        (
            "prov_t6",
            json!({"httpConnectionFailed": {"httpStatusCode": 502}}),
            TurnFailureKind::ConnectionFailed {
                http_status_code: Some(502),
            },
        ),
    ];
    for (prov_id, err_info, expected_kind) in error_cases {
        let frame =
            CodexInboundFrame::ServerNotification(harn_agent::codex::CodexServerNotification {
                method: "turn/completed".to_owned(),
                params: Some(json!({
                    "turn": {
                        "id": prov_id,
                        "status": "failed",
                        "error": {
                            "message": "failed",
                            "codexErrorInfo": err_info,
                        }
                    }
                })),
                emitted_at_ms: None,
            });
        let events = translator.feed_inbound_frame(frame).unwrap();
        match &events[0] {
            DriverEvent::TurnFailed { failure, .. } => {
                assert_eq!(&failure.kind, expected_kind, "prov_id={prov_id}");
            }
            other => panic!("expected TurnFailed, got {other:?}"),
        }
    }
}

#[test]
fn codex_translator_guards_awaiting_turn_starts_and_prunes_stale_approvals_on_interrupt() {
    let mut translator = CodexTranslator::new();
    let new_turn_id = TurnId::try_new("trn_new_2").unwrap();
    translator.register_client_request(
        CodexWireId::Int(2),
        PendingClientRequest::TurnStart {
            turn_id: new_turn_id.clone(),
        },
    );

    // An unrelated item delta from an older unbound turn must NOT steal `trn_new_2`.
    let old_events = translator
        .feed_inbound_line(
            r#"{"method":"item/agentMessage/delta","params":{"turnId":"prov_old_1","itemId":"m0","delta":"stale"}}"#,
        )
        .unwrap();
    assert!(matches!(
        &old_events[0],
        DriverEvent::AssistantMessageDelta { turn_id, .. } if turn_id.as_str() == "prov_old_1"
    ));

    // Subsequent `turn/started` for the new turn still receives `trn_new_2`.
    let started = translator
        .feed_inbound_line(
            r#"{"method":"turn/started","params":{"threadId":"thr_1","turn":{"id":"prov_new_2"}}}"#,
        )
        .unwrap();
    assert_eq!(
        started,
        vec![DriverEvent::TurnStarted {
            turn_id: new_turn_id.clone(),
            provider_turn_id: Some("prov_new_2".to_owned()),
        }]
    );

    // Pending approval is pruned when the turn is interrupted without `serverRequest/resolved`.
    let req_events = translator
        .feed_inbound_line(
            r#"{"method":"item/commandExecution/requestApproval","id":7,"params":{"turnId":"prov_new_2","itemId":"cmd-7","command":"rm -rf tmp"}}"#,
        )
        .unwrap();
    let approval_id = match &req_events[0] {
        DriverEvent::ApprovalRequested { approval_id, .. } => approval_id.clone(),
        other => panic!("expected ApprovalRequested, got {other:?}"),
    };
    assert_eq!(translator.pending_approval_count(), 1);

    let interrupted = translator
        .feed_inbound_line(
            r#"{"method":"turn/completed","params":{"turn":{"id":"prov_new_2","status":"interrupted","durationMs":100}}}"#,
        )
        .unwrap();
    assert_eq!(
        interrupted,
        vec![DriverEvent::TurnInterrupted {
            turn_id: new_turn_id,
            duration_ms: Some(100),
        }]
    );
    assert_eq!(translator.pending_approval_count(), 0);
    assert!(matches!(
        translator.encode_approval_response(&approval_id, &ApprovalDecision::AllowOnce),
        Err(DriverError::InvalidApproval { .. })
    ));
}

#[test]
fn codex_tier1_notification_constants_and_custom_auto_review_mode_contract() {
    assert_eq!(
        harn_agent::codex::NOTIF_MCP_TOOL_CALL_PROGRESS,
        "item/mcpToolCall/progress"
    );
    assert_eq!(
        harn_agent::codex::NOTIF_THREAD_COMPACTED,
        "thread/compacted"
    );
    assert_eq!(
        harn_agent::codex::NOTIF_AUTO_APPROVAL_REVIEW_STARTED,
        "item/autoApprovalReview/started"
    );
    assert_eq!(
        harn_agent::codex::NOTIF_AUTO_APPROVAL_REVIEW_COMPLETED,
        "item/autoApprovalReview/completed"
    );

    // Custom config (`on-request` x `readOnly` x `auto_review`) reports `"auto_review"` as review mode.
    let mut translator = CodexTranslator::new();
    let start_req = harn_agent::codex::build_thread_start_request(
        CodexWireId::Int(1),
        &harn_agent::codex::CodexThreadStartParams {
            cwd: Path::new("/repo"),
            model: None,
            permission_mode: CodexPermissionMode::Own,
            persistence: harn_agent::codex::ThreadPersistence::Ephemeral,
        },
    );
    translator
        .register_outbound_frame(&start_req, None)
        .unwrap();
    translator
        .feed_inbound_line(
            r#"{"id":1,"result":{"thread":{"id":"thr_custom","turns":[]},"approvalPolicy":"on-request","approvalsReviewer":"auto_review","sandbox":{"type":"readOnly"}}}"#,
        )
        .unwrap();
    assert_eq!(translator.reported_permission_mode(), None);

    translator
        .feed_inbound_line(
            r#"{"method":"item/autoApprovalReview/completed","params":{"threadId":"thr_custom","turnId":"t1","reviewId":"r1","targetItemId":"perm_1","action":{"type":"requestPermissions"},"review":{"status":"aborted"},"startedAtMs":1,"completedAtMs":2,"decisionSource":"agent"}}"#,
        )
        .unwrap();
    let req = translator
        .feed_inbound_line(
            r#"{"id":5,"method":"item/permissions/requestApproval","params":{"turnId":"t1","itemId":"perm_1","permissions":{"network":true}}}"#,
        )
        .unwrap();
    assert!(matches!(
        req.as_slice(),
        [DriverEvent::ApprovalRequested { auto_review, .. }]
            if *auto_review == Some(harn_protocol::ToolAutoReview::Escalated {
                mode: "auto_review".to_owned(),
                trigger: Some("aborted".to_owned()),
                rationale: None,
            })
    ));
}
