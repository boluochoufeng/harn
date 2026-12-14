use std::fs;
use std::path::PathBuf;

use harn_agent::codex::{
    CodexOutboundFrame, CodexPermissionMode, CodexThreadStatus, CodexTranslator, CodexWireId,
    build_turn_interrupt_request, decode_inbound_value, decode_outbound_value,
    outbound_frame_to_value,
};
use harn_agent::{
    AuthStatus, CommandAction, DriverError, DriverEvent, ToolCallInput, ToolCallKind,
    ToolCallStatus, TurnFailureKind,
};
use harn_protocol::{
    AgentActivity, ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOptionKind,
    AssistantMessagePhase, ContextCompactionPhase, FileChangeKind, SubAgentActivityKind,
    ToolAutoReview, TurnId, UsageScope,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
struct FixtureEnvelope {
    direction: String,
    frame: Value,
}

fn load_fixture(name: &str) -> Vec<FixtureEnvelope> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read fixture {}: {err}", path.display()));
    raw.lines()
        .enumerate()
        .map(|(idx, line)| {
            serde_json::from_str::<FixtureEnvelope>(line)
                .unwrap_or_else(|err| panic!("failed to parse {name} line {}: {err}", idx + 1))
        })
        .collect()
}

struct ReplayOutput {
    translator: CodexTranslator,
    events: Vec<DriverEvent>,
    rpc_errors: Vec<DriverError>,
    observed_waiting_on_approval: bool,
    observed_system_error: bool,
}

fn verify_outbound_fixture_frame(
    name: &str,
    line_no: usize,
    raw_frame: &Value,
    turn_id_prefix: &str,
    turn_counter: &mut u32,
    last_approval_id: Option<&ApprovalId>,
    translator: &mut CodexTranslator,
) {
    let outbound = decode_outbound_value(raw_frame.clone()).unwrap_or_else(|err| {
        panic!("{name} line {line_no}: failed to decode outbound frame: {err}")
    });
    match &outbound {
        CodexOutboundFrame::ClientRequest { method, .. } => {
            let turn_id = if method == "turn/start" {
                *turn_counter += 1;
                Some(
                    TurnId::try_new(format!("{turn_id_prefix}_{turn_counter}"))
                        .expect("formatted fixture TurnId must be valid"),
                )
            } else {
                None
            };
            translator
                .register_outbound_frame(&outbound, turn_id)
                .unwrap_or_else(|err| {
                    panic!("{name} line {line_no}: failed to register outbound request: {err}")
                });
        }
        CodexOutboundFrame::ServerRequestResponse { id, result } => {
            if let Some(decision_str) = result.get("decision").and_then(Value::as_str) {
                let decision = match decision_str {
                    "accept" => ApprovalDecision::AllowOnce,
                    "acceptForSession" => ApprovalDecision::AllowSession,
                    "decline" => ApprovalDecision::Deny { reason: None },
                    other => panic!("{name} line {line_no}: unexpected fixture decision `{other}`"),
                };
                let approval_id = last_approval_id
                    .expect("fixture approval response must follow an ApprovalRequested event");
                let encoded = translator
                    .encode_approval_response(approval_id, &decision)
                    .unwrap_or_else(|err| {
                        panic!(
                            "{name} line {line_no}: failed to encode approval response for id {id}: {err}"
                        )
                    });
                assert_eq!(
                    outbound_frame_to_value(&encoded)
                        .expect("encoded approval response must convert to JSON"),
                    *raw_frame,
                    "{name} line {line_no}: encoded approval response diverged from captured wire frame"
                );
            }
        }
        _ => {}
    }
}

fn replay_fixture(name: &str, turn_id_prefix: &str) -> ReplayOutput {
    let envelopes = load_fixture(name);
    let mut translator = CodexTranslator::new();
    let mut events = Vec::new();
    let mut rpc_errors = Vec::new();
    let mut turn_counter: u32 = 0;
    let mut observed_waiting_on_approval = false;
    let mut observed_system_error = false;
    let mut last_approval_id: Option<ApprovalId> = None;

    for (idx, env) in envelopes.into_iter().enumerate() {
        let line_no = idx + 1;
        match env.direction.as_str() {
            "client_to_server" => verify_outbound_fixture_frame(
                name,
                line_no,
                &env.frame,
                turn_id_prefix,
                &mut turn_counter,
                last_approval_id.as_ref(),
                &mut translator,
            ),
            "server_to_client" => {
                let inbound = decode_inbound_value(env.frame).unwrap_or_else(|err| {
                    panic!("{name} line {line_no}: failed to decode inbound frame: {err}")
                });
                match translator.feed_inbound_frame(inbound) {
                    Ok(batch) => {
                        if matches!(
                            translator.thread_status(),
                            CodexThreadStatus::Active {
                                waiting_on_approval: true,
                                ..
                            }
                        ) {
                            observed_waiting_on_approval = true;
                        }
                        if matches!(translator.thread_status(), CodexThreadStatus::SystemError) {
                            observed_system_error = true;
                        }
                        for ev in &batch {
                            if let DriverEvent::ApprovalRequested { approval_id, .. } = ev {
                                last_approval_id = Some(approval_id.clone());
                            }
                        }
                        events.extend(batch);
                    }
                    Err(err @ DriverError::ProviderRpc { .. }) => rpc_errors.push(err),
                    Err(err) => panic!("{name} line {line_no}: unexpected translator error: {err}"),
                }
            }
            other => panic!("{name} line {line_no}: unknown direction `{other}`"),
        }
    }

    ReplayOutput {
        translator,
        events,
        rpc_errors,
        observed_waiting_on_approval,
        observed_system_error,
    }
}

fn collect_deltas_by_phase(events: &[DriverEvent], target: AssistantMessagePhase) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::AssistantMessageDelta { delta, phase, .. } if *phase == Some(target) => {
                Some(delta.as_str())
            }
            _ => None,
        })
        .collect()
}

fn assert_basic_turn_quota_and_usage(events: &[DriverEvent], expected_turn_id: &TurnId) {
    let quota_events: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::QuotaUpdated { snapshot } => Some(snapshot),
            _ => None,
        })
        .collect();
    assert_eq!(quota_events.len(), 3);
    let final_quota = quota_events.last().expect("quota events must be non-empty");
    assert_eq!(final_quota.ordinary_usage_allowed, Some(true));
    assert_eq!(final_quota.plan_type.as_deref(), Some("pro"));
    assert_eq!(final_quota.buckets.len(), 1);
    assert_eq!(final_quota.buckets[0].limit_id, "codex");
    assert_eq!(final_quota.buckets[0].spend_control_reached, Some(false));
    assert_eq!(
        final_quota.buckets[0]
            .primary
            .as_ref()
            .expect("primary quota window must exist")
            .resets_at_ms,
        Some(1_796_888_118_000)
    );

    let usages: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::UsageReported { turn_id, usage } => Some((turn_id, usage)),
            _ => None,
        })
        .collect();
    assert_eq!(usages.len(), 2);
    assert_eq!(usages[1].0.as_ref(), Some(expected_turn_id));
    assert_eq!(usages[1].1.scope, UsageScope::Cumulative);
    assert_eq!(usages[1].1.input_tokens, Some(37_224));
    assert_eq!(usages[1].1.cached_input_tokens, Some(32_128));
    assert_eq!(usages[1].1.output_tokens, Some(72));
    assert_eq!(usages[1].1.context_used_tokens, Some(18_691));
    assert_eq!(usages[1].1.context_window_tokens, Some(475_000));
}

#[test]
fn replay_codex_basic_turn() {
    let out = replay_fixture("codex_basic_turn.ndjson", "trn_basic");
    assert!(out.rpc_errors.is_empty());

    let expected_turn_id = TurnId::try_new("trn_basic_1").unwrap();
    assert_eq!(
        out.translator.provider_thread_id(),
        Some("01a23cd4-1b5f-7930-a5b9-05467555f701")
    );
    assert_eq!(out.translator.approvals_reviewer(), Some("user"));
    // `on-request` + `workspaceWrite` + `user` is custom (not mislabeled as Harn `Ask`).
    assert_eq!(out.translator.reported_permission_mode(), None);
    assert_eq!(
        out.translator.provider_turn_id(&expected_turn_id),
        Some("01a23cd4-1b9c-77c1-adb3-dae33444c1a5")
    );
    assert_eq!(out.translator.pending_client_request_count(), 0);
    assert_eq!(out.translator.pending_approval_count(), 0);

    // Sparse quota merge preserves `ordinary_usage_allowed` and `spend_control_reached` across
    // sparse `account/rateLimits/updated` pushes, and usage tracks cumulative + context totals.
    assert_basic_turn_quota_and_usage(&out.events, &expected_turn_id);

    // Commentary + final_answer streaming deltas match completed messages.
    assert_eq!(
        collect_deltas_by_phase(&out.events, AssistantMessagePhase::Commentary),
        "I’ll read `hello.txt`."
    );
    assert_eq!(
        collect_deltas_by_phase(&out.events, AssistantMessagePhase::FinalAnswer),
        "The file contains “Harn Meta-Harness Spike 1 fixture text.”"
    );

    let completed_msgs: Vec<_> = out
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::AssistantMessageCompleted { text, phase, .. } => {
                Some((text.as_str(), *phase))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        completed_msgs,
        vec![
            (
                "I’ll read `hello.txt`.",
                Some(AssistantMessagePhase::Commentary),
            ),
            (
                "The file contains “Harn Meta-Harness Spike 1 fixture text.”",
                Some(AssistantMessagePhase::FinalAnswer),
            ),
        ]
    );

    // Command execution tool call captured in real time (not omitted by itemsView="summary").
    let tool_started = out
        .events
        .iter()
        .find(|e| matches!(e, DriverEvent::ToolCallStarted { .. }))
        .unwrap();
    assert!(matches!(
        tool_started,
        DriverEvent::ToolCallStarted {
            kind: ToolCallKind::CommandExecution,
            input: ToolCallInput::Command { command, cwd, actions, .. },
            ..
        } if command.contains("cat hello.txt")
            && cwd.as_deref() == Some("/workspace/demo-repo")
            && matches!(actions.as_slice(), [CommandAction::Read { name, .. }] if name.as_deref() == Some("hello.txt"))
    ));

    let tool_completed = out
        .events
        .iter()
        .find_map(|e| match e {
            DriverEvent::ToolCallCompleted { result, .. } => Some(result),
            _ => None,
        })
        .unwrap();
    assert_eq!(tool_completed.status, ToolCallStatus::Completed);
    assert_eq!(tool_completed.exit_code, Some(0));
    assert_eq!(
        tool_completed.output.as_deref(),
        Some("Harn Meta-Harness Spike 1 fixture text.\n")
    );

    // Exactly one authoritative TurnCompleted barrier at the very end.
    let completions = out
        .events
        .iter()
        .filter(|e| matches!(e, DriverEvent::TurnCompleted { .. }))
        .count();
    assert_eq!(completions, 1);
    assert_eq!(
        out.events.last(),
        Some(&DriverEvent::TurnCompleted {
            turn_id: expected_turn_id,
            duration_ms: Some(8_625),
        })
    );
}

#[test]
fn replay_codex_reasoning_turn() {
    let out = replay_fixture("codex_reasoning_turn.ndjson", "trn_reason");
    assert!(out.rpc_errors.is_empty());

    let expected_turn_id = TurnId::try_new("trn_reason_1").unwrap();
    // `on-request` + `readOnly` + `user` maps honestly to Harn `Ask`.
    assert_eq!(
        out.translator.reported_permission_mode(),
        Some(CodexPermissionMode::Ask)
    );

    let reasoning_deltas: Vec<_> = out
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::ReasoningDelta {
                summary_index,
                delta,
                ..
            } => Some((*summary_index, delta.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning_deltas, vec![(0, "**Checking the result 23**")]);

    let reasoning_completed: Vec<_> = out
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::ReasoningCompleted { summary_parts, .. } => Some(summary_parts.as_slice()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reasoning_completed,
        vec![&["**Checking the result 23**".to_owned()][..]]
    );

    let answer = out
        .events
        .iter()
        .find_map(|e| match e {
            DriverEvent::AssistantMessageCompleted { text, phase, .. } => {
                Some((text.as_str(), *phase))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(answer, ("23", Some(AssistantMessagePhase::FinalAnswer)));

    let usage = out
        .events
        .iter()
        .find_map(|e| match e {
            DriverEvent::UsageReported { usage, .. } => Some(usage),
            _ => None,
        })
        .unwrap();
    assert_eq!(usage.reasoning_output_tokens, Some(38));
    assert_eq!(usage.output_tokens, Some(45));
    assert_eq!(usage.cached_input_tokens, Some(13_696));

    assert_eq!(
        out.events.last(),
        Some(&DriverEvent::TurnCompleted {
            turn_id: expected_turn_id,
            duration_ms: Some(11_884),
        })
    );
}

fn assert_approval_tools_and_diffs(events: &[DriverEvent]) {
    let resolved_ids: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::ApprovalResolved { approval_id, .. } => Some(approval_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        resolved_ids,
        vec![
            "codex_13:trn_approve_1:i:0",
            "codex_13:trn_approve_1:i:1",
            "codex_13:trn_approve_1:i:2",
            "codex_13:trn_approve_1:i:3",
            "codex_13:trn_approve_1:i:4",
        ]
    );

    let completed_tools: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::ToolCallCompleted { kind, result, .. } => Some((*kind, result)),
            _ => None,
        })
        .collect();
    assert_eq!(completed_tools.len(), 5);
    assert_eq!(completed_tools[0].1.status, ToolCallStatus::Declined);
    assert_eq!(completed_tools[1].1.status, ToolCallStatus::Completed);
    assert_eq!(
        completed_tools[1].1.output.as_deref(),
        Some("attempt-2-ok\n")
    );
    assert_eq!(completed_tools[3].0, ToolCallKind::FileChange);
    assert_eq!(completed_tools[3].1.status, ToolCallStatus::Completed);
    assert_eq!(completed_tools[3].1.file_changes.len(), 1);

    let diffs: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::TurnDiffUpdated { diff, .. } => Some(diff.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(diffs.len(), 2);
    assert!(diffs[0].contains("+Line 2: edited after approval."));
}

#[test]
fn replay_codex_approval_joins_file_change_diff_and_isolates_ids() {
    let out = replay_fixture("codex_approval.ndjson", "trn_approve");
    assert!(out.rpc_errors.is_empty());
    assert!(out.observed_waiting_on_approval);
    assert_eq!(out.translator.pending_approval_count(), 0);
    assert_eq!(out.translator.pending_client_request_count(), 0);

    // 5 approval requests (server IDs 0..=4), overlapping client IDs 1..=3 without collision.
    let approvals: Vec<_> = out
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::ApprovalRequested {
                approval_id,
                tool_call_id,
                action,
                options,
                ..
            } => Some((approval_id, tool_call_id, action, options)),
            _ => None,
        })
        .collect();
    assert_eq!(approvals.len(), 5);

    for (_, _, _, options) in &approvals {
        let kinds: Vec<ApprovalOptionKind> = options.iter().map(|o| o.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ApprovalOptionKind::AllowOnce,
                ApprovalOptionKind::AllowSession,
                ApprovalOptionKind::DenyOnce,
            ]
        );
    }

    assert_eq!(approvals[0].0.as_str(), "codex_13:trn_approve_1:i:0");
    assert!(matches!(
        approvals[0].2,
        ApprovalAction::CommandExecution { command, .. } if command.contains("attempt-1")
    ));
    assert_eq!(approvals[1].0.as_str(), "codex_13:trn_approve_1:i:1");
    assert!(matches!(
        approvals[1].2,
        ApprovalAction::CommandExecution { command, .. } if command.contains("attempt-2-ok")
    ));

    // Approval #3: `item/fileChange/requestApproval` MUST contain the diff joined by `itemId`
    // from the preceding `item/started(type="fileChange")` frame!
    assert_eq!(approvals[3].0.as_str(), "codex_13:trn_approve_1:i:3");
    assert_eq!(
        approvals[3].1.as_deref(),
        Some("exec-48153562-74a1-4fa1-9f87-c9fc1a7f3d2c")
    );
    match approvals[3].2 {
        ApprovalAction::FileChange { changes, .. } => {
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].path, "/workspace/demo-repo/notes.txt");
            assert_eq!(
                changes[0].change,
                FileChangeKind::Update { move_path: None }
            );
            assert_eq!(
                changes[0].diff.as_deref(),
                Some("@@ -1 +1,2 @@\n Line 1: initial note.\n+Line 2: edited after approval.\n")
            );
        }
        other => panic!("expected joined FileChange approval action, got {other:?}"),
    }

    assert_approval_tools_and_diffs(&out.events);

    assert_eq!(
        out.events.last(),
        Some(&DriverEvent::TurnCompleted {
            turn_id: TurnId::try_new("trn_approve_1").unwrap(),
            duration_ms: Some(19_587),
        })
    );
}

#[test]
fn replay_codex_turn_interrupt() {
    let out = replay_fixture("codex_turn_interrupt.ndjson", "trn_int");
    assert!(out.rpc_errors.is_empty());

    let expected_turn_id = TurnId::try_new("trn_int_1").unwrap();
    let provider_turn_id = out
        .translator
        .provider_turn_id(&expected_turn_id)
        .expect("turn/start response must bind provider_turn_id");
    assert_eq!(provider_turn_id, "01a23cd4-3f46-7ed1-a73e-f092fbbc1470");

    // Verify our interrupt builder matches line 25 of the fixture verbatim.
    let interrupt_req = build_turn_interrupt_request(
        CodexWireId::Int(6),
        out.translator
            .provider_thread_id()
            .expect("turn/started sets provider_thread_id"),
        provider_turn_id,
    );
    assert_eq!(
        outbound_frame_to_value(&interrupt_req).unwrap(),
        json!({
            "id": 6,
            "method": "turn/interrupt",
            "params": {
                "threadId": "01a23cd4-1b5f-7930-a5b9-05467555f701",
                "turnId": "01a23cd4-3f46-7ed1-a73e-f092fbbc1470"
            }
        })
    );

    assert!(!out.events.iter().any(|e| matches!(
        e,
        DriverEvent::TurnCompleted { .. } | DriverEvent::TurnFailed { .. }
    )));
    assert_eq!(
        out.events.last(),
        Some(&DriverEvent::TurnInterrupted {
            turn_id: expected_turn_id,
            duration_ms: Some(2_931),
        })
    );
}

#[test]
fn replay_codex_thread_resume_and_delete() {
    let out = replay_fixture("codex_thread_resume.ndjson", "trn_resume");
    assert!(out.rpc_errors.is_empty());

    let expected_turn_id = TurnId::try_new("trn_resume_1").unwrap();
    assert_eq!(out.translator.hydrated_turn_count(), 1);
    // Deleted at the end of the fixture.
    assert_eq!(out.translator.provider_thread_id(), None);
    assert_eq!(
        out.translator.thread_status(),
        &CodexThreadStatus::NotLoaded
    );

    // First usage update (line 11) belonged to historical Turn 1 -> `turn_id: None`.
    // Second usage update (line 33) belongs to resumed follow-up turn -> `turn_id: Some(trn_resume_1)`.
    let usage_turns: Vec<Option<&TurnId>> = out
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::UsageReported { turn_id, .. } => Some(turn_id.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(usage_turns, vec![None, Some(&expected_turn_id)]);

    let final_answer = out
        .events
        .iter()
        .find_map(|e| match e {
            DriverEvent::AssistantMessageCompleted { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .unwrap();
    assert_eq!(final_answer, "HARN-SPIKE-42");

    assert_eq!(
        out.events.last(),
        Some(&DriverEvent::TurnCompleted {
            turn_id: expected_turn_id,
            duration_ms: Some(5_711),
        })
    );
}

#[test]
fn replay_codex_auth_error_distinguishes_retries_and_deduplicates_terminal_failure() {
    let out = replay_fixture("codex_auth_error.ndjson", "trn_auth");
    assert!(out.observed_system_error);

    // `account/read` returned null with `requiresOpenaiAuth: true`.
    assert!(matches!(
        out.translator.auth_status(),
        Some(AuthStatus::Unauthenticated { .. })
    ));

    // `account/rateLimits/read` failed fast with JSON-RPC -32600.
    assert_eq!(out.rpc_errors.len(), 1);
    assert!(matches!(
        &out.rpc_errors[0],
        DriverError::ProviderRpc { code: -32600, message }
            if message.contains("authentication required")
    ));

    // 9 transient `error(willRetry: true)` retries emitted as `TransientError`, never `TurnFailed`.
    let transient_count = out
        .events
        .iter()
        .filter(|e| matches!(e, DriverEvent::TransientError { .. }))
        .count();
    assert_eq!(transient_count, 9);

    // `systemError` -> `error(willRetry: false)` -> `turn/completed(status="failed")`
    // deduplicates into a SINGLE structured `TurnFailed` event.
    let failures: Vec<_> = out
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::TurnFailed {
                turn_id,
                failure,
                duration_ms,
            } => Some((turn_id, failure, *duration_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0.as_str(), "trn_auth_1");
    assert_eq!(
        failures[0].1.kind,
        TurnFailureKind::Unauthorized {
            http_status_code: Some(401),
        }
    );
    assert!(failures[0].1.message.contains("401 Unauthorized"));
    assert_eq!(failures[0].2, Some(27_232));
}

#[test]
fn replay_codex_rate_limit_enriches_failure_with_quota_reset_ms() {
    let out = replay_fixture("codex_rate_limit.synthetic.ndjson", "trn_limit");
    assert!(out.rpc_errors.is_empty());
    assert!(out.observed_system_error);

    let quota = out
        .translator
        .quota_snapshot()
        .expect("rateLimits/updated must populate cached QuotaSnapshot");
    assert_eq!(quota.buckets.len(), 1);
    assert_eq!(quota.buckets[0].primary.as_ref().unwrap().used_percent, 100);
    assert_eq!(
        quota.buckets[0].primary.as_ref().unwrap().resets_at_ms,
        Some(1_796_888_118_000)
    );
    assert_eq!(
        quota.buckets[0].rate_limit_reached_type.as_deref(),
        Some("rate_limit_reached")
    );

    let failures: Vec<_> = out
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::TurnFailed {
                turn_id,
                failure,
                duration_ms,
            } => Some((turn_id, failure, *duration_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0.as_str(), "trn_limit_1");
    assert_eq!(
        failures[0].1.kind,
        TurnFailureKind::RateLimited {
            reset_at_ms: Some(1_796_888_118_000),
        }
    );
    assert!(failures[0].1.message.contains("usage limit"));
    assert_eq!(failures[0].2, Some(510));
}

#[test]
fn codex_plan_updates_replace_the_turn_checklist() {
    let mut translator = CodexTranslator::new();
    let events = translator
        .feed_inbound_line(
            &json!({"method":"turn/plan/updated","params":{
        "threadId":"thread","turnId":"turn","explanation":"Check first",
        "plan":[{"step":"Inspect","status":"completed"},{"step":"Run","status":"inProgress"}]
    }}).to_string(),
        )
        .unwrap();
    let [
        DriverEvent::PlanUpdated {
            turn_id,
            steps,
            explanation,
        },
    ] = events.as_slice()
    else {
        panic!("expected a single plan snapshot");
    };
    assert_eq!(turn_id.as_str(), "turn");
    assert_eq!(explanation.as_deref(), Some("Check first"));
    assert_eq!(steps[0].status, harn_protocol::PlanStepStatus::Completed);
    assert_eq!(steps[1].status, harn_protocol::PlanStepStatus::InProgress);
    assert_eq!(steps[1].step, "Run");
}

#[test]
fn codex_web_search_variants_and_completion_refinement() {
    let mut translator = CodexTranslator::new();

    // 1. Placeholder start (`query: ""`, `action: null`) refines on completion with structured results.
    let started = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": { "type": "webSearch", "id": "ws_1", "query": "", "action": null }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        started,
        vec![DriverEvent::ToolCallStarted {
            turn_id: TurnId::try_new("turn_ws").unwrap(),
            tool_call_id: "ws_1".to_owned(),
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic {
                title: "web".to_owned(),
                arguments: None,
            },
        }]
    );

    let completed = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_1",
                        "query": "rust 2024 edition",
                        "action": { "type": "search", "query": "rust 2024 edition", "queries": ["rust 2024"] },
                        "results": [
                            { "title": "Rust Edition Guide", "url": "https://doc.rust-lang.org/edition-guide/", "snippet": "What's new in 2024" }
                        ]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(completed.len(), 1);
    assert!(matches!(
        &completed[0],
        DriverEvent::ToolCallCompleted {
            tool_call_id,
            kind: ToolCallKind::Search,
            result,
            ..
        } if tool_call_id == "ws_1"
            && result.status == ToolCallStatus::Completed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, arguments: Some(args) })
                    if title == "rust 2024 edition"
                        && args["action"] == "search"
                        && args["query"] == "rust 2024 edition"
            )
            && result.output.as_deref() == Some("- Rust Edition Guide (https://doc.rust-lang.org/edition-guide/)\n  What's new in 2024")
    ));

    // 2. `openPage` maps to `Fetch` without emitting a duplicate start when unchanged.
    let open_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_2",
                        "query": "",
                        "action": { "type": "openPage", "url": "https://example.com/guide" }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        open_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Fetch,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "https://example.com/guide"
    ));
    let open_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_2",
                        "query": "",
                        "action": { "type": "openPage", "url": "https://example.com/guide" },
                        "results": null
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(open_done.len(), 1);
    assert!(matches!(
        &open_done[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::Fetch,
            result,
            ..
        } if result.status == ToolCallStatus::Completed
            && result.output.is_none()
            && result.final_input.is_none()
    ));

    // 3. `findInPage`, `search` with `queries`-only, and `other` fallback.
    let find_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_3",
                        "query": "",
                        "action": { "type": "findInPage", "url": "https://example.com/docs", "pattern": "async" }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        find_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "async in https://example.com/docs"
    ));

    let queries_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_4",
                        "query": "",
                        "action": { "type": "search", "query": null, "queries": ["harn", "codex"] }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        queries_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "harn, codex"
    ));

    let other_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_ws",
                    "item": {
                        "type": "webSearch",
                        "id": "ws_5",
                        "query": "fallback query",
                        "action": { "type": "other" }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        other_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::Search,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "fallback query"
    ));
}

#[test]
fn codex_mcp_tool_call_streams_progress_and_extracts_result_or_error() {
    let mut translator = CodexTranslator::new();

    let started = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_1",
                        "server": "context7",
                        "tool": "query-docs",
                        "arguments": { "libraryId": "/tokio-rs/tokio" },
                        "status": "inProgress"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        started.as_slice(),
        [DriverEvent::ToolCallStarted {
            tool_call_id,
            kind: ToolCallKind::Generic,
            input: ToolCallInput::Generic { title, arguments: Some(args) },
            ..
        }] if tool_call_id == "mcp_1"
            && title == "context7/query-docs"
            && args["libraryId"] == "/tokio-rs/tokio"
    ));

    // Progress notifications emit newline-terminated output deltas and drop empty lines.
    let prog1 = translator
        .feed_inbound_line(
            &json!({
                "method": "item/mcpToolCall/progress",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "itemId": "mcp_1",
                    "message": "Resolving docs index..."
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        prog1,
        vec![DriverEvent::ToolCallOutputDelta {
            turn_id: TurnId::try_new("turn_mcp").unwrap(),
            tool_call_id: "mcp_1".to_owned(),
            delta: "Resolving docs index...\n".to_owned(),
        }]
    );

    let prog_empty = translator
        .feed_inbound_line(
            &json!({
                "method": "item/mcpToolCall/progress",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "itemId": "mcp_1",
                    "message": ""
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(prog_empty.is_empty());

    let done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_1",
                        "server": "context7",
                        "tool": "query-docs",
                        "arguments": { "libraryId": "/tokio-rs/tokio" },
                        "status": "completed",
                        "durationMs": 315,
                        "result": {
                            "content": [{ "type": "text", "text": "Use tokio::select! carefully." }],
                            "structuredContent": { "hits": 1 }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        done.as_slice(),
        [DriverEvent::ToolCallCompleted {
            tool_call_id,
            kind: ToolCallKind::Generic,
            result,
            ..
        }] if tool_call_id == "mcp_1"
            && result.status == ToolCallStatus::Completed
            && result.final_input.is_none()
            && result.duration_ms == Some(315)
            && result.output.as_deref() == Some("Use tokio::select! carefully.")
    ));

    // Failed MCP tool (completed-only) carries `final_input` on `ToolCallCompleted` instead of a
    // synthetic start; empty content falls back to `structuredContent`.
    let failed = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_err",
                        "server": "github",
                        "tool": "list_issues",
                        "arguments": {},
                        "status": "failed",
                        "error": { "message": "HTTP 503 upstream unavailable" },
                        "durationMs": 42
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(failed.len(), 1);
    assert!(matches!(
        &failed[0],
        DriverEvent::ToolCallCompleted {
            tool_call_id,
            result,
            ..
        } if tool_call_id == "mcp_err"
            && result.status == ToolCallStatus::Failed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, .. }) if title == "github/list_issues"
            )
            && result.output.as_deref() == Some("HTTP 503 upstream unavailable")
            && result.duration_ms == Some(42)
    ));

    let structured_only = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_mcp",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "mcp_struct",
                        "server": "",
                        "tool": "ping",
                        "arguments": null,
                        "status": "completed",
                        "result": { "content": [], "structuredContent": { "ok": true } }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(structured_only.len(), 1);
    assert!(matches!(
        &structured_only[0],
        DriverEvent::ToolCallCompleted { result, .. }
            if matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, arguments: None }) if title == "ping"
            ) && result.output.as_deref().is_some_and(|out| out.contains("\"ok\": true"))
    ));
}

#[test]
fn codex_dynamic_collab_subagent_and_image_items_translate_cleanly() {
    let mut translator = CodexTranslator::new();

    // 1. `dynamicToolCall` with namespace + `contentItems` + inline `data:` URL suppression + `success: false`.
    let dyn_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "dynamicToolCall",
                        "id": "dyn_1",
                        "namespace": "calendar",
                        "tool": "create_event",
                        "arguments": { "title": "Standup" },
                        "status": "completed",
                        "success": false,
                        "contentItems": [
                            { "type": "inputText", "text": "Calendar conflict" },
                            { "type": "inputImage", "imageUrl": "https://img.example/slot.png" },
                            { "type": "inputImage", "imageUrl": "//ab例.org/x.png" },
                            { "type": "inputImage", "imageUrl": "data:image/png;base64,iVBORw0KGgoAAAANS" },
                            { "type": "inputAudio", "audioUrl": "data:audio/wav;base64,UklGRg==" },
                            { "type": "inputImage", "imageUrl": "data:;base64,AAAA" }
                        ],
                        "durationMs": 77
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(dyn_done.len(), 1);
    assert!(matches!(
        &dyn_done[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::Generic,
            result,
            ..
        } if result.status == ToolCallStatus::Failed
            && result.duration_ms == Some(77)
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, .. }) if title == "calendar/create_event"
            )
            && result.output.as_deref()
                == Some("Calendar conflict\n[image: https://img.example/slot.png]\n[image: //ab例.org/x.png]\n[image: image/png]\n[audio: audio/wav]\n[image: inline data]")
    ));

    // 2. `collabAgentToolCall` maps to `ToolCallKind::SubAgent` with humanized action name.
    let collab_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_1",
                        "tool": "spawnAgent",
                        "status": "inProgress",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": ["thr_sub_b", "thr_sub_a"],
                        "agentsStates": {},
                        "prompt": "Audit tests"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        collab_start.as_slice(),
        [DriverEvent::ToolCallStarted {
            kind: ToolCallKind::SubAgent,
            input: ToolCallInput::Generic { title, .. },
            ..
        }] if title == "spawn agent"
    ));
    let collab_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_1",
                        "tool": "spawnAgent",
                        "status": "interrupted",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": ["thr_sub_b", "thr_sub_a"],
                        "agentsStates": {
                            "thr_sub_b": { "status": "completed", "message": "all green" },
                            "thr_sub_a": { "status": "interrupted", "message": null }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(collab_done.len(), 1);
    // Completion omitted `prompt`; retained start-time fields prevent overwriting/clobbering it.
    assert!(matches!(
        &collab_done[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::SubAgent,
            result,
            ..
        } if result.status == ToolCallStatus::Cancelled
            && result.final_input.is_none()
            && result.output.as_deref() == Some("thr_sub_a: interrupted\nthr_sub_b: completed — all green")
    ));

    // When completion adds new fields (`receiverThreadIds`) while omitting `prompt`, `final_input`
    // merges both so start-time `prompt` is preserved alongside newly discovered fields.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_merge",
                        "tool": "spawnAgent",
                        "status": "inProgress",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": [],
                        "agentsStates": {},
                        "prompt": "Check migration"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    let collab_merged = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "col_merge",
                        "tool": "spawnAgent",
                        "status": "completed",
                        "senderThreadId": "thr_1",
                        "receiverThreadIds": ["thr_sub_new"],
                        "agentsStates": {
                            "thr_sub_new": { "status": "completed", "message": "done" }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(collab_merged.len(), 1);
    assert!(matches!(
        &collab_merged[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::SubAgent,
            result,
            ..
        } if matches!(
            &result.final_input,
            Some(ToolCallInput::Generic { arguments: Some(args), .. })
                if args["prompt"] == "Check migration"
                    && args["receiverThreadIds"] == json!(["thr_sub_new"])
        )
    ));

    // 3. `subAgentActivity` emits neutral `AgentActivity` once per identical started+completed pair
    //    and once for completed-only lifecycle items.
    let sub_paired_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "subAgentActivity",
                        "id": "sa_1",
                        "agentPath": "reviewer",
                        "agentThreadId": "thr_sub_1",
                        "kind": "started",
                        "model": "gpt-5.4",
                        "reasoningEffort": "high"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        sub_paired_start,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            activity_id: "sa_1".to_owned(),
            activity: AgentActivity::SubAgent {
                agent_path: "reviewer".to_owned(),
                agent_thread_id: Some("thr_sub_1".to_owned()),
                activity: SubAgentActivityKind::Started,
                model: Some("gpt-5.4".to_owned()),
                reasoning_effort: Some("high".to_owned()),
            },
        }]
    );
    let sub_paired_done = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "subAgentActivity",
                        "id": "sa_1",
                        "agentPath": "reviewer",
                        "agentThreadId": "thr_sub_1",
                        "kind": "started",
                        "model": "gpt-5.4",
                        "reasoningEffort": "high"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert!(sub_paired_done.is_empty());

    let sub_completed_only = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "subAgentActivity",
                        "id": "sa_2",
                        "agentPath": "reviewer",
                        "agentThreadId": "thr_sub_1",
                        "kind": "interrupted"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        sub_completed_only,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            activity_id: "sa_2".to_owned(),
            activity: AgentActivity::SubAgent {
                agent_path: "reviewer".to_owned(),
                agent_thread_id: Some("thr_sub_1".to_owned()),
                activity: SubAgentActivityKind::Interrupted,
                model: None,
                reasoning_effort: None,
            },
        }]
    );

    // 4. `imageView` maps to `ToolCallKind::Read` with path title and arguments.
    let img_view_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageView",
                        "id": "iv_1",
                        "path": "/workspace/demo-repo/screenshots/login.png"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        img_view_start,
        vec![DriverEvent::ToolCallStarted {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            tool_call_id: "iv_1".to_owned(),
            kind: ToolCallKind::Read,
            input: ToolCallInput::Generic {
                title: "/workspace/demo-repo/screenshots/login.png".to_owned(),
                arguments: Some(json!({ "path": "/workspace/demo-repo/screenshots/login.png" })),
            },
        }]
    );

    // 5. `imageGeneration` uses `ToolCallKind::ImageGeneration`, omits base64 `result`, refines
    //    `savedPath`/`revisedPrompt` via `final_input`, and maps `failure`.
    let img_gen_start = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageGeneration",
                        "id": "ig_1",
                        "status": "inProgress",
                        "result": ""
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        img_gen_start,
        vec![DriverEvent::ToolCallStarted {
            turn_id: TurnId::try_new("turn_misc").unwrap(),
            tool_call_id: "ig_1".to_owned(),
            kind: ToolCallKind::ImageGeneration,
            input: ToolCallInput::Generic {
                title: String::new(),
                arguments: None,
            },
        }]
    );
    let img_gen_ok = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageGeneration",
                        "id": "ig_1",
                        "status": "completed",
                        "result": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB_SECRET_BASE64_BLOB",
                        "savedPath": "/workspace/demo-repo/diagram.png",
                        "revisedPrompt": "Minimal architecture diagram"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(img_gen_ok.len(), 1);
    assert!(matches!(
        &img_gen_ok[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::ImageGeneration,
            result,
            ..
        } if result.status == ToolCallStatus::Completed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, arguments: None })
                    if title == "/workspace/demo-repo/diagram.png"
            )
            && result.output.as_deref()
                == Some("Saved to: /workspace/demo-repo/diagram.png\nPrompt: Minimal architecture diagram")
    ));

    let img_gen_fail = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_misc",
                    "item": {
                        "type": "imageGeneration",
                        "id": "ig_2",
                        "status": "failed",
                        "result": "",
                        "failure": { "type": "usageLimitExceeded", "limitId": "images", "resetsAt": 1_796_888_118 }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(img_gen_fail.len(), 1);
    assert!(matches!(
        &img_gen_fail[0],
        DriverEvent::ToolCallCompleted {
            kind: ToolCallKind::ImageGeneration,
            result,
            ..
        } if result.status == ToolCallStatus::Failed
            && matches!(
                &result.final_input,
                Some(ToolCallInput::Generic { title, .. }) if title.is_empty()
            )
            && result.output.as_deref() == Some("Failed: usage limit exceeded (images)")
    ));
}

#[test]
fn codex_context_compaction_deduplicates_deprecated_thread_compacted() {
    let mut translator = CodexTranslator::new();

    // Turn 1: `contextCompaction` item emits neutral `AgentActivity` phases and deduplicates `thread/compacted`.
    let started = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_c1",
                    "item": { "type": "contextCompaction", "id": "cmp_1" }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        started,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_c1").unwrap(),
            activity_id: "cmp_1".to_owned(),
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Active,
            },
        }]
    );

    let completed = translator
        .feed_inbound_line(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_c1",
                    "item": { "type": "contextCompaction", "id": "cmp_1" }
                }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        completed,
        vec![DriverEvent::AgentActivity {
            turn_id: TurnId::try_new("turn_c1").unwrap(),
            activity_id: "cmp_1".to_owned(),
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Completed,
            },
        }]
    );

    let dup = translator
        .feed_inbound_line(
            &json!({
                "method": "thread/compacted",
                "params": { "threadId": "thr_1", "turnId": "turn_c1" }
            })
            .to_string(),
        )
        .unwrap();
    assert!(dup.is_empty());

    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "turn/completed",
                "params": { "turn": { "id": "turn_c1", "status": "completed" } }
            })
            .to_string(),
        )
        .unwrap();

    // Turn 2: standalone deprecated `thread/compacted` emits one Completed compaction activity.
    let legacy = translator
        .feed_inbound_line(
            &json!({
                "method": "thread/compacted",
                "params": { "threadId": "thr_1", "turnId": "turn_c2" }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(legacy.len(), 1);
    assert!(matches!(
        &legacy[0],
        DriverEvent::AgentActivity {
            activity: AgentActivity::ContextCompaction {
                phase: ContextCompactionPhase::Completed,
            },
            ..
        }
    ));

    // Turn 3: interrupted turn marks an active compaction as Interrupted before TurnInterrupted.
    let _ = translator
        .feed_inbound_line(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thr_1",
                    "turnId": "turn_c3",
                    "item": { "type": "contextCompaction", "id": "cmp_3" }
                }
            })
            .to_string(),
        )
        .unwrap();
    let interrupted = translator
        .feed_inbound_line(
            &json!({
                "method": "turn/completed",
                "params": { "turn": { "id": "turn_c3", "status": "interrupted" } }
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        interrupted,
        vec![
            DriverEvent::AgentActivity {
                turn_id: TurnId::try_new("turn_c3").unwrap(),
                activity_id: "cmp_3".to_owned(),
                activity: AgentActivity::ContextCompaction {
                    phase: ContextCompactionPhase::Interrupted,
                },
            },
            DriverEvent::TurnInterrupted {
                turn_id: TurnId::try_new("turn_c3").unwrap(),
                duration_ms: None,
            },
        ]
    );
}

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
