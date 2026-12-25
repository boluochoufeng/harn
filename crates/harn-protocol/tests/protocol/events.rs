//! Exhaustive [`harn_protocol::EventPayload`] wire and store split round-trip tests.

use std::collections::BTreeMap;

use harn_protocol::{
    AgentActivity, AgentActivityEvent, ApprovalAction, ApprovalDecision, ApprovalId,
    ApprovalOption, ApprovalOptionKind, ApprovalRequestedEvent, ApprovalResolution,
    ApprovalResolvedEvent, AssistantMessageEvent, AssistantMessagePhase, AuthAction, AuthGuidance,
    CommandAction, ContextCompactionPhase, ErrorEvent, EventAppendedNotification, EventKind,
    EventPayload, EventSeq, FileChangeEntry, FileChangeKind, FiniteF64, HandoffInEvent,
    NonFiniteF64Error, PlanStep, PlanStepStatus, PlanUpdatedEvent, PromptContext,
    QuestionAnsweredEvent, QuestionAskedEvent, QuestionConstraint, QuestionItem, ReasoningEvent,
    SubAgentActivityKind, ThreadEvent, ThreadId, ToolAutoReview, ToolCallEvent, ToolCallInput,
    ToolCallKind, ToolCallStatus, ToolResultEvent, TurnCancelledEvent, TurnCompletedEvent, TurnId,
    TurnStartedEvent, UsageReport, UsageReportedEvent, UsageScope, UserMessageEvent, WorkspaceId,
};
use serde_json::{Value, json};

use crate::common::assert_json_round_trip;

#[test]
fn event_payload_all_variants_round_trip_wire_and_store_split() {
    let thread_id = ThreadId::try_new("thr_ev_1").unwrap();
    let workspace_id = WorkspaceId::try_new("ws_ev_1").unwrap();
    let turn_id = TurnId::try_new("trn_ev_1").unwrap();
    let approval_id = ApprovalId::try_new("apr_ev_1").unwrap();

    let cases: Vec<(EventKind, EventPayload)> = vec![
        (
            EventKind::UserMessage,
            EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: "hello".to_owned(),
                context: Some(PromptContext {
                    body_text: "hello".to_owned(),
                    attachments: vec![],
                }),
            }),
        ),
        (
            EventKind::AssistantMessage,
            EventPayload::AssistantMessage(AssistantMessageEvent {
                incomplete: false,
                item_id: "msg_1".to_owned(),
                text: "hello".to_owned(),
                phase: Some(AssistantMessagePhase::FinalAnswer),
            }),
        ),
        (
            EventKind::Reasoning,
            EventPayload::Reasoning(ReasoningEvent {
                item_id: "rsn_1".to_owned(),
                summary_parts: vec!["step 1".to_owned()],
                duration_ms: Some(1_500),
            }),
        ),
        (
            EventKind::PlanUpdated,
            EventPayload::PlanUpdated(PlanUpdatedEvent {
                steps: vec![PlanStep {
                    step: "audit".to_owned(),
                    status: PlanStepStatus::InProgress,
                }],
                explanation: Some("checking".to_owned()),
            }),
        ),
        (
            EventKind::AgentActivity,
            EventPayload::AgentActivity(AgentActivityEvent {
                activity_id: "act_1".to_owned(),
                activity: AgentActivity::ContextCompaction {
                    phase: ContextCompactionPhase::Active,
                },
            }),
        ),
        (
            EventKind::AgentActivity,
            EventPayload::AgentActivity(AgentActivityEvent {
                activity_id: "act_2".to_owned(),
                activity: AgentActivity::SubAgent {
                    agent_path: "reviewer".to_owned(),
                    agent_thread_id: Some("sub_1".to_owned()),
                    activity: SubAgentActivityKind::Started,
                    model: Some("gpt-5".to_owned()),
                    reasoning_effort: Some("high".to_owned()),
                },
            }),
        ),
        (
            EventKind::ToolCall,
            EventPayload::ToolCall(ToolCallEvent {
                tool_call_id: "tc_1".to_owned(),
                kind: ToolCallKind::CommandExecution,
                input: ToolCallInput::Command {
                    command: "cargo test".to_owned(),
                    cwd: Some("/repo".to_owned()),
                    description: Some("run tests".to_owned()),
                    actions: vec![
                        CommandAction::Read {
                            name: Some("lib.rs".to_owned()),
                            path: "src/lib.rs".to_owned(),
                            command: Some("cat src/lib.rs".to_owned()),
                        },
                        CommandAction::ListFiles {
                            path: Some("src".to_owned()),
                            command: None,
                        },
                        CommandAction::Search {
                            query: Some("EventPayload".to_owned()),
                            path: Some("crates".to_owned()),
                            command: None,
                        },
                        CommandAction::Run {
                            command: "cargo test".to_owned(),
                        },
                    ],
                },
            }),
        ),
        (
            EventKind::ToolResult,
            EventPayload::ToolResult(ToolResultEvent {
                tool_call_id: "tc_1".to_owned(),
                kind: ToolCallKind::FileChange,
                status: ToolCallStatus::Completed,
                output: Some("patched".to_owned()),
                exit_code: Some(0),
                duration_ms: Some(42),
                file_changes: vec![FileChangeEntry {
                    path: "src/lib.rs".to_owned(),
                    change: FileChangeKind::Update { move_path: None },
                    diff: Some("+line".to_owned()),
                }],
                input: Some(Box::new(ToolCallInput::FileChange {
                    changes: vec![FileChangeEntry {
                        path: "src/lib.rs".to_owned(),
                        change: FileChangeKind::Update { move_path: None },
                        diff: None,
                    }],
                })),
                auto_review: Some(Box::new(ToolAutoReview::Approved {
                    mode: "auto".to_owned(),
                })),
            }),
        ),
        (
            EventKind::ApprovalRequested,
            EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                approval_id: approval_id.clone(),
                tool_call_id: Some("tc_1".to_owned()),
                action: ApprovalAction::CommandExecution {
                    command: "rm -rf /tmp/x".to_owned(),
                    cwd: None,
                    reason: Some("cleanup".to_owned()),
                },
                options: vec![ApprovalOption {
                    option_id: "accept".to_owned(),
                    label: "Allow once".to_owned(),
                    kind: ApprovalOptionKind::AllowOnce,
                }],
                auto_review: Some(ToolAutoReview::Escalated {
                    mode: "auto".to_owned(),
                    trigger: Some("destructive".to_owned()),
                    rationale: None,
                }),
            }),
        ),
        (
            EventKind::ApprovalResolved,
            EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                approval_id: approval_id.clone(),
                resolution: ApprovalResolution::User {
                    decision: ApprovalDecision::AllowOnce,
                },
            }),
        ),
        (
            EventKind::ApprovalResolved,
            EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                approval_id: approval_id.clone(),
                resolution: ApprovalResolution::Provider,
            }),
        ),
        (
            EventKind::QuestionAsked,
            EventPayload::QuestionAsked(QuestionAskedEvent {
                approval_id: approval_id.clone(),
                tool_call_id: Some("tc_q".to_owned()),
                message: Some("Configure prompt".to_owned()),
                is_blocking: true,
                questions: vec![QuestionItem {
                    id: "q1".to_owned(),
                    header: None,
                    question: "Continue?".to_owned(),
                    options: vec![],
                    allow_other: true,
                    allow_multiple: false,
                    is_secret: false,
                    required: Some(true),
                    constraint: Some(QuestionConstraint::Text {
                        min_length: Some(1),
                        max_length: Some(16),
                    }),
                }],
            }),
        ),
        (
            EventKind::QuestionAnswered,
            EventPayload::QuestionAnswered(QuestionAnsweredEvent {
                approval_id: approval_id.clone(),
                answers: BTreeMap::from([("q1".to_owned(), vec!["yes".to_owned()])]),
            }),
        ),
        (
            EventKind::TurnStarted,
            EventPayload::TurnStarted(TurnStartedEvent {
                turn_id: turn_id.clone(),
            }),
        ),
        (
            EventKind::TurnCompleted,
            EventPayload::TurnCompleted(TurnCompletedEvent {
                turn_id: turn_id.clone(),
                duration_ms: Some(1_234),
            }),
        ),
        (
            EventKind::TurnCancelled,
            EventPayload::TurnCancelled(TurnCancelledEvent {
                turn_id: turn_id.clone(),
                duration_ms: None,
            }),
        ),
        (
            EventKind::HandoffIn,
            EventPayload::HandoffIn(HandoffInEvent {
                source_thread_title: Some("Original".to_owned()),
                snapshot_path: Some("/tmp/snap.md".to_owned()),
                downgraded_permission_mode: Some("read-only".to_owned()),
                summary: Some("Handed off".to_owned()),
            }),
        ),
        (
            EventKind::UsageReported,
            EventPayload::UsageReported(UsageReportedEvent {
                provider_session_id: Some("sess_1".to_owned()),
                usage: UsageReport {
                    scope: UsageScope::Cumulative,
                    input_tokens: Some(100),
                    output_tokens: Some(50),
                    ..UsageReport::default()
                },
                delta_input_tokens: 100,
                delta_output_tokens: 50,
            }),
        ),
        (
            EventKind::Error,
            EventPayload::Error(ErrorEvent {
                auth_guidance: None,
                code: "rate_limited".to_owned(),
                message: "quota exceeded".to_owned(),
                transient: false,
                additional_details: Some("retry later".to_owned()),
                reset_at_ms: Some(1_764_800_000_000),
                limit_mb: Some(4096),
                install_hint: None,
            }),
        ),
        (
            EventKind::Error,
            EventPayload::Error(ErrorEvent {
                code: "driver_unavailable".into(),
                message: "Codex CLI missing".into(),
                transient: false,
                additional_details: None,
                reset_at_ms: None,
                limit_mb: None,
                install_hint: Some("Install the Codex CLI.".into()),
                auth_guidance: None,
            }),
        ),
        (
            EventKind::Error,
            EventPayload::Error(ErrorEvent {
                code: "authentication_required".into(),
                message: "Login required".into(),
                transient: false,
                additional_details: None,
                reset_at_ms: None,
                limit_mb: None,
                install_hint: None,
                auth_guidance: Some(AuthGuidance {
                    instructions: "Sign in to Codex.".into(),
                    action: AuthAction::RunCommand {
                        command: "codex login".into(),
                    },
                }),
            }),
        ),
    ];

    for (idx, (expected_kind, payload)) in cases.into_iter().enumerate() {
        let idx = i64::try_from(idx).unwrap();
        assert_eq!(payload.kind(), expected_kind);

        // Direct EventPayload wire round-trip
        let wire_val = serde_json::to_value(&payload).unwrap();
        assert_eq!(wire_val["kind"], json!(expected_kind.as_str()));
        assert!(wire_val.get("payload").is_some());
        assert!(wire_val["payload"].get("stage").is_none());
        assert!(wire_val["payload"].get("incomplete").is_none());
        assert_eq!(
            serde_json::from_value::<EventPayload>(wire_val).unwrap(),
            payload
        );

        // Store (kind, payload_json) split/join round-trip
        let (kind, payload_json) = payload.to_kind_and_json().unwrap();
        assert_eq!(kind, expected_kind);
        let joined = EventPayload::from_kind_and_json(kind, &payload_json).unwrap();
        assert_eq!(joined, payload);

        // Flattened ThreadEvent round-trip (both Value and JSON string)
        let thread_ev = ThreadEvent {
            seq: EventSeq::new(idx + 1),
            thread_id: thread_id.clone(),
            turn_id: Some(turn_id.clone()),
            payload: payload.clone(),
            created_at_ms: 10_000 + idx,
        };
        assert_eq!(thread_ev.kind(), expected_kind);
        let ev_str = serde_json::to_string(&thread_ev).unwrap();
        let ev_val: Value = serde_json::from_str(&ev_str).unwrap();
        assert_eq!(ev_val["kind"], json!(expected_kind.as_str()));
        assert!(ev_val.get("payload").is_some());
        assert_eq!(
            serde_json::from_str::<ThreadEvent>(&ev_str).unwrap(),
            thread_ev
        );
        assert_eq!(
            serde_json::from_value::<ThreadEvent>(ev_val).unwrap(),
            thread_ev
        );

        // Flattened EventAppendedNotification round-trip
        let notif = EventAppendedNotification {
            seq: EventSeq::new(idx + 1),
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id: Some(turn_id.clone()),
            payload,
            created_at_ms: 10_000 + idx,
        };
        assert_eq!(notif.kind(), expected_kind);
        assert_json_round_trip(&notif);
    }

    // `QuestionAsked.is_blocking` is required (no silent default drift).
    assert!(
        EventPayload::from_kind_and_json(
            EventKind::QuestionAsked,
            r#"{"approval_id":"apr_1","questions":[]}"#,
        )
        .is_err()
    );
    // Mismatched kind/payload is rejected.
    assert!(
        EventPayload::from_kind_and_json(EventKind::TurnStarted, r#"{"text":"wrong"}"#).is_err()
    );
    // `ReasoningEvent.duration_ms` defaults to `None` when absent and is omitted on wire.
    let no_duration = EventPayload::from_kind_and_json(
        EventKind::Reasoning,
        r#"{"item_id":"rsn_legacy","summary_parts":["step"]}"#,
    )
    .unwrap();
    assert_eq!(
        no_duration,
        EventPayload::Reasoning(ReasoningEvent {
            item_id: "rsn_legacy".to_owned(),
            summary_parts: vec!["step".to_owned()],
            duration_ms: None,
        })
    );
    assert!(
        !serde_json::to_string(&no_duration)
            .unwrap()
            .contains("duration_ms")
    );
}

#[test]
fn finite_f64_and_question_constraints_round_trip_and_reject_non_finite() {
    assert!(FiniteF64::try_new(f64::NAN).is_none());
    assert!(FiniteF64::try_new(f64::INFINITY).is_none());
    assert!(FiniteF64::try_new(f64::NEG_INFINITY).is_none());
    let err: Box<dyn std::error::Error + Send + Sync> =
        FiniteF64::try_from(f64::NAN).unwrap_err().into();
    assert_eq!(err.to_string(), NonFiniteF64Error.to_string());
    assert_eq!(FiniteF64::try_from(f64::NAN), Err(NonFiniteF64Error));
    let neg_zero = FiniteF64::try_new(-0.0).unwrap();
    let pos_zero = FiniteF64::try_new(0.0).unwrap();
    assert_eq!(neg_zero, pos_zero);
    assert_eq!(neg_zero.value().to_bits(), 0.0_f64.to_bits());
    assert!(serde_json::from_str::<FiniteF64>("1e500").is_err());

    let event = EventPayload::QuestionAsked(QuestionAskedEvent {
        approval_id: ApprovalId::try_new("apr_meta").unwrap(),
        tool_call_id: None,
        message: Some("Configure deployment".to_owned()),
        is_blocking: true,
        questions: vec![
            QuestionItem {
                id: "pass".to_owned(),
                header: Some("Password".to_owned()),
                question: "Enter password".to_owned(),
                options: vec![],
                allow_other: true,
                allow_multiple: false,
                is_secret: true,
                required: Some(true),
                constraint: Some(QuestionConstraint::Text {
                    min_length: Some(2),
                    max_length: Some(8),
                }),
            },
            QuestionItem {
                id: "count".to_owned(),
                header: Some("Count".to_owned()),
                question: "Retries".to_owned(),
                options: vec![],
                allow_other: true,
                allow_multiple: false,
                is_secret: false,
                required: Some(true),
                constraint: Some(QuestionConstraint::Integer {
                    min: Some(1),
                    max: Some(3),
                }),
            },
            QuestionItem {
                id: "ratio".to_owned(),
                header: Some("Ratio".to_owned()),
                question: "Sample ratio".to_owned(),
                options: vec![],
                allow_other: true,
                allow_multiple: false,
                is_secret: false,
                required: Some(false),
                constraint: Some(QuestionConstraint::Number {
                    min: FiniteF64::try_new(0.5),
                    max: FiniteF64::try_new(1.5),
                }),
            },
            QuestionItem {
                id: "tags".to_owned(),
                header: Some("Tags".to_owned()),
                question: "Pick tags".to_owned(),
                options: vec![],
                allow_other: false,
                allow_multiple: true,
                is_secret: false,
                required: Some(false),
                constraint: Some(QuestionConstraint::Selection {
                    min_items: Some(2),
                    max_items: Some(2),
                }),
            },
        ],
    });
    assert_json_round_trip(&event);

    let (kind, payload) = event.to_kind_and_json().unwrap();
    for field in ["allow_other", "allow_multiple", "is_secret"] {
        let mut value: Value = serde_json::from_str(&payload).unwrap();
        value["questions"][0]
            .as_object_mut()
            .unwrap()
            .remove(field)
            .unwrap();
        assert!(
            EventPayload::from_kind_and_json(kind, &value.to_string()).is_err(),
            "missing {field}"
        );
    }
}
