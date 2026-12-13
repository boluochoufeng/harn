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
    ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOptionKind, AssistantMessagePhase,
    FileChangeKind, TurnId, UsageScope,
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
