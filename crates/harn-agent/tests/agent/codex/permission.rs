//! Codex permission-mode mapping, readback, and enterprise policy filtering tests.

use std::path::Path;

use harn_agent::DriverError;
use harn_agent::codex::{
    CodexAllowedApprovalPolicy, CodexApprovalPolicy, CodexApprovalsReviewer,
    CodexAutoReviewRequirements, CodexConfigRequirements, CodexPermissionMode,
    CodexPermissionProfileEntry, CodexSandboxMode, CodexWireId, PROFILE_DANGER_FULL_ACCESS,
    PROFILE_READ_ONLY, PROFILE_WORKSPACE, ThreadPersistence, build_thread_start_request,
    outbound_frame_to_value, reported_codex_permission_mode, resolve_allowed_permission_modes,
    resolve_allowed_permission_modes_for_model,
};
use serde_json::json;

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
