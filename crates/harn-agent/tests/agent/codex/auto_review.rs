//! Guardian auto-approval review correlation, escalation, denial, and per-turn cleanup tests.

use harn_agent::codex::{CodexPermissionMode, CodexTranslator, CodexWireId};
use harn_agent::{DriverEvent, ToolCallStatus};
use harn_protocol::ToolAutoReview;
use serde_json::json;

#[test]
fn codex_auto_approval_review_distinguishes_approved_escalated_denied_and_cleans_up_per_turn() {
    let mut translator = CodexTranslator::new();
    let start_req = harn_agent::codex::build_thread_start_request(
        CodexWireId::Int(1),
        &harn_agent::codex::CodexThreadStartParams {
            cwd: std::path::Path::new("/repo"),
            model: None,
            permission_mode: CodexPermissionMode::Auto,
            persistence: harn_agent::codex::ThreadPersistence::Ephemeral,
        },
    );
    translator
        .register_outbound_frame(&start_req, None)
        .unwrap();
    translator
        .feed_inbound_line(
            &json!({
                "id": 1,
                "result": {
                    "thread": { "id": "thr_auto", "turns": [] },
                    "approvalPolicy": "on-request",
                    "sandbox": { "type": "workspaceWrite" },
                    "approvalsReviewer": "auto_review"
                }
            })
            .to_string(),
        )
        .unwrap();

    // 1. Guardian approved -> `ToolAutoReview::Approved { mode: "auto" }` on command & MCP completions.
    let rev_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/started",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_1",
                    "targetItemId": "cmd_ok",
                    "action": { "type": "command", "command": "cargo test" },
                    "review": { "status": "inProgress" },
                    "startedAtMs": 100
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(rev_start.is_empty());

    let rev_ok = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_1",
                    "targetItemId": "cmd_ok",
                    "action": { "type": "command", "command": "cargo test" },
                    "review": { "status": "approved", "riskLevel": "low" },
                    "startedAtMs": 100,
                    "completedAtMs": 120,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(rev_ok.is_empty());

    let cmd_ok = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "item": {
                        "type": "commandExecution",
                        "id": "cmd_ok",
                        "command": "cargo test",
                        "status": "completed",
                        "exitCode": 0
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        cmd_ok.as_slice(),
        [DriverEvent::ToolCallCompleted { result, .. }]
            if result.auto_review == Some(ToolAutoReview::Approved { mode: "auto".to_owned() })
    ));

    // MCP tool call also inherits auto-review metadata.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_mcp",
                    "targetItemId": "mcp_ok",
                    "action": { "type": "mcpToolCall" },
                    "review": { "status": "approved" },
                    "startedAtMs": 130,
                    "completedAtMs": 140,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    let mcp_ok = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_ok",
                        "server": "github",
                        "tool": "get_pr",
                        "arguments": {},
                        "status": "completed"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(mcp_ok.len(), 1);
    assert!(matches!(
        &mcp_ok[0],
        DriverEvent::ToolCallCompleted { result, .. }
            if result.auto_review == Some(ToolAutoReview::Approved { mode: "auto".to_owned() })
    ));

    // 2. Denied + rationale + followed by user `requestApproval` -> `Escalated` preserving rationale.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_esc",
                    "targetItemId": "cmd_esc",
                    "action": { "type": "command" },
                    "review": {
                        "status": "denied",
                        "riskLevel": "high",
                        "rationale": "  Pushing directly to a remote branch requires user sign-off.  "
                    },
                    "startedAtMs": 200,
                    "completedAtMs": 220,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    let esc_req = translator
        .feed_inbound_line(
            &json!({
                "id": 10,
                "method": "item/commandExecution/requestApproval",
                "params": { "turnId": "turn_1", "itemId": "cmd_esc", "command": "git push" }
            })
            .to_string(),
        )
        .unwrap();
    let expected_escalated = Some(ToolAutoReview::Escalated {
        mode: "auto".to_owned(),
        trigger: Some("risk_high".to_owned()),
        rationale: Some("Pushing directly to a remote branch requires user sign-off.".to_owned()),
    });
    assert!(matches!(
        esc_req.as_slice(),
        [DriverEvent::ApprovalRequested { tool_call_id, auto_review, .. }]
            if tool_call_id.as_deref() == Some("cmd_esc") && *auto_review == expected_escalated
    ));
    let esc_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "item": {
                        "type": "commandExecution",
                        "id": "cmd_esc",
                        "command": "git push",
                        "status": "completed",
                        "exitCode": 0
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        esc_done.as_slice(),
        [DriverEvent::ToolCallCompleted { result, .. }] if result.auto_review == expected_escalated
    ));

    // 3. Hard guardian denial WITHOUT user request -> `Denied` with rationale (never mislabeled as `Escalated`).
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_deny",
                    "targetItemId": "cmd_deny",
                    "action": { "type": "command" },
                    "review": {
                        "status": "denied",
                        "riskLevel": "critical",
                        "rationale": "Destructive filesystem removal outside workspace."
                    },
                    "startedAtMs": 300,
                    "completedAtMs": 320,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    let denied_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "item": {
                        "type": "commandExecution",
                        "id": "cmd_deny",
                        "command": "rm -rf /",
                        "status": "declined"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        denied_done.as_slice(),
        [DriverEvent::ToolCallCompleted { result, .. }]
            if result.status == ToolCallStatus::Declined
                && result.auto_review == Some(ToolAutoReview::Denied {
                    mode: "auto".to_owned(),
                    reason: Some("risk_critical".to_owned()),
                    rationale: Some("Destructive filesystem removal outside workspace.".to_owned()),
                })
    ));

    // 4. Child `execve` & `writeStdin` reviews sharing the parent `targetItemId` stay isolated from
    //    the parent command's decision, and `writeStdin` correlates strictly by `(turnId, itemId, approvalId)`.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_parent",
                    "targetItemId": "cmd_parent",
                    "action": { "type": "command", "command": "python3 repl.py" },
                    "review": { "status": "approved", "riskLevel": "low" },
                    "startedAtMs": 330,
                    "completedAtMs": 335,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    // Child `execve` review denied on the same `targetItemId` must NOT clobber parent `Approved`.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_child_execve",
                    "targetItemId": "cmd_parent",
                    "action": { "type": "execve", "program": "/usr/bin/curl" },
                    "review": { "status": "denied", "riskLevel": "high", "rationale": "Subprocess network call" },
                    "startedAtMs": 340,
                    "completedAtMs": 345,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    // Child execve callback prompt (`approvalId` present, `kind: "command"`) stays detached (`tool_call_id: None`).
    let execve_req = translator
        .feed_inbound_line(
            &json!({
                "id": 12,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "turnId": "turn_1",
                    "itemId": "cmd_parent",
                    "approvalId": "execve_cb_1",
                    "kind": "command",
                    "command": "curl https://example.com"
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        execve_req.as_slice(),
        [DriverEvent::ApprovalRequested {
            tool_call_id: None,
            auto_review: None,
            ..
        }]
    ));
    // Child `writeStdin` review correlates strictly to its matching `writeStdin` approvalId.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_child_stdin",
                    "targetItemId": "cmd_parent",
                    "action": {
                        "type": "writeStdin",
                        "approvalId": "stdin_cb_1",
                        "command": "python3 repl.py",
                        "chars": "drop table users;\n"
                    },
                    "review": {
                        "status": "denied",
                        "riskLevel": "high",
                        "rationale": "Destructive SQL written to interactive stdin."
                    },
                    "startedAtMs": 350,
                    "completedAtMs": 355,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    // Mismatched `approvalId` receives no auto_review and stays detached.
    let stdin_mismatch = translator
        .feed_inbound_line(
            &json!({
                "id": 13,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "turnId": "turn_1",
                    "itemId": "cmd_parent",
                    "approvalId": "stdin_cb_other",
                    "kind": "writeStdin",
                    "command": "python3 repl.py"
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        stdin_mismatch.as_slice(),
        [DriverEvent::ApprovalRequested {
            tool_call_id: None,
            auto_review: None,
            ..
        }]
    ));
    // Matching `writeStdin` approval receives its own Escalated review while staying detached (`tool_call_id: None`).
    let stdin_match = translator
        .feed_inbound_line(
            &json!({
                "id": 14,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "turnId": "turn_1",
                    "itemId": "cmd_parent",
                    "approvalId": "stdin_cb_1",
                    "kind": "writeStdin",
                    "command": "python3 repl.py"
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        stdin_match.as_slice(),
        [DriverEvent::ApprovalRequested { tool_call_id: None, auto_review, .. }]
            if *auto_review == Some(ToolAutoReview::Escalated {
                mode: "auto".to_owned(),
                trigger: Some("risk_high".to_owned()),
                rationale: Some("Destructive SQL written to interactive stdin.".to_owned()),
            })
    ));
    // Cross-scope `requestPermissions` review sharing `cmd_parent` also cannot overwrite the parent command.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_cross_scope",
                    "targetItemId": "cmd_parent",
                    "action": { "type": "requestPermissions" },
                    "review": { "status": "denied", "riskLevel": "high" },
                    "startedAtMs": 360,
                    "completedAtMs": 365,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    // Parent command completion retains its own original `Approved` review.
    let parent_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "item": {
                        "type": "commandExecution",
                        "id": "cmd_parent",
                        "command": "python3 repl.py",
                        "status": "completed",
                        "exitCode": 0
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        parent_done.as_slice(),
        [DriverEvent::ToolCallCompleted { result, .. }]
            if result.auto_review == Some(ToolAutoReview::Approved { mode: "auto".to_owned() })
    ));

    // 5. `timedOut`: escalated when followed by user approval, omitted honestly when not.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_to_esc",
                    "targetItemId": "fc_esc",
                    "action": { "type": "applyPatch" },
                    "review": { "status": "timedOut", "rationale": "   " },
                    "startedAtMs": 400,
                    "completedAtMs": 450,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    let fc_req = translator
        .feed_inbound_line(
            &json!({
                "id": 11,
                "method": "item/fileChange/requestApproval",
                "params": { "turnId": "turn_1", "itemId": "fc_esc" }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        fc_req.as_slice(),
        [DriverEvent::ApprovalRequested { auto_review, .. }]
            if *auto_review == Some(ToolAutoReview::Escalated {
                mode: "auto".to_owned(),
                trigger: Some("timed_out".to_owned()),
                rationale: None,
            })
    ));

    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_to_plain",
                    "targetItemId": "cmd_to",
                    "action": { "type": "command" },
                    "review": { "status": "timedOut" },
                    "startedAtMs": 460,
                    "completedAtMs": 500,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    let cmd_to = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "item": { "type": "commandExecution", "id": "cmd_to", "command": "echo hi", "status": "failed" }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        cmd_to.as_slice(),
        [DriverEvent::ToolCallCompleted { result, .. }] if result.auto_review.is_none()
    ));

    // 5. `targetItemId: null` (network policy review) is ignored without error, and leftover
    //    per-turn reviews are cleared by `turn/completed`.
    let net_rev = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_net",
                    "targetItemId": null,
                    "action": { "type": "networkAccess", "host": "example.com" },
                    "review": { "status": "approved" },
                    "startedAtMs": 510,
                    "completedAtMs": 520,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(net_rev.is_empty());

    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/autoApprovalReview/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_1",
                    "reviewId": "rev_stale",
                    "targetItemId": "reused_id",
                    "action": { "type": "command" },
                    "review": { "status": "approved" },
                    "startedAtMs": 530,
                    "completedAtMs": 540,
                    "decisionSource": "agent"
                }
            })
            .to_string(),
        )
        .unwrap();
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "turn/completed",
                "params": { "turn": { "id": "turn_1", "status": "completed" } }
            })
            .to_string(),
        )
        .unwrap();

    let next_turn_item = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_auto",
                    "turnId": "turn_2",
                    "item": { "type": "commandExecution", "id": "reused_id", "command": "ls", "status": "completed" }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        next_turn_item.as_slice(),
        [DriverEvent::ToolCallCompleted { result, .. }] if result.auto_review.is_none()
    ));
}
