//! Codex NDJSON frame codec, outbound request builders, and health response parser tests.

use std::path::Path;

use harn_agent::codex::{
    CodexAccountReadResult, CodexClientInfo, CodexInboundFrame, CodexModelListResult,
    CodexPermissionMode, CodexWireId, ThreadPersistence, build_account_rate_limits_read_request,
    build_account_read_request, build_config_requirements_read_request, build_initialize_request,
    build_initialized_notification, build_model_list_request,
    build_permission_profile_list_request, build_thread_delete_request,
    build_thread_resume_request, build_thread_start_request, build_turn_interrupt_request,
    build_turn_start_request, decode_inbound_line, decode_outbound_line, encode_outbound_frame,
    encode_outbound_line, outbound_frame_to_value, parse_config_requirements,
    parse_permission_profile_list, parse_quota_snapshot,
};
use harn_agent::{AuthStatus, DriverError};
use harn_protocol::{ReasoningEffortCatalog, ReasoningEffortOption};
use serde_json::json;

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
    // `workspace-write` sends on-request + workspace-write + approvalsReviewer: "user" (omitting model when None).
    assert_eq!(
        outbound_frame_to_value(&build_thread_start_request(
            CodexWireId::Int(6),
            &harn_agent::codex::CodexThreadStartParams {
                cwd: Path::new("/workspace/demo-repo"),
                model: None,
                permission_mode: CodexPermissionMode::WorkspaceWrite,
                persistence: ThreadPersistence::Persistent,
            },
        ))
        .unwrap(),
        json!({
            "id": 6,
            "method": "thread/start",
            "params": {
                "cwd": "/workspace/demo-repo",
                "approvalPolicy": "on-request",
                "sandbox": "workspace-write",
                "approvalsReviewer": "user",
                "ephemeral": false
            }
        })
    );

    // `read-only` sends on-request + read-only + approvalsReviewer: "user".
    assert_eq!(
        outbound_frame_to_value(&build_thread_start_request(
            CodexWireId::Int(7),
            &harn_agent::codex::CodexThreadStartParams {
                cwd: Path::new("/workspace/demo-repo"),
                model: Some("gpt-6.2-sol"),
                permission_mode: CodexPermissionMode::ReadOnly,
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
        authed.to_auth_status(None),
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
