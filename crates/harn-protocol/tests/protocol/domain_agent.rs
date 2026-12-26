//! Domain IDs, enums, system handshake, agent/quota/MCP DTOs, and method-constant tests.

use std::collections::HashMap;
use std::str::FromStr;

use harn_protocol::{
    AnnotationId, ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOption, ApprovalOptionKind,
    ArtifactId, AssistantMessagePhase, CheckpointId, ClientKind, DaemonIdentity, DaemonInstanceId,
    DaemonLogging, DriverKind, EnvVar, EnvironmentId, EventKind, EventSeq, FileChangeEntry,
    FileChangeKind, FocusCounts, HttpHeader, InvalidIdReason, LaunchOrigin, METHOD_PROJECT_ADD,
    METHOD_PROJECT_LIST, METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_LIST_INSTANCES,
    METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_SHUTDOWN, METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    METHOD_THREAD_ANSWER_QUESTION, METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE,
    METHOD_THREAD_DELETE, METHOD_THREAD_EVENTS, METHOD_THREAD_LIST, METHOD_THREAD_MARK_READ,
    METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_LIST,
    METHOD_WORKSPACE_PREFLIGHT_CREATE, McpServerSpec, NOTIF_EVENT_APPENDED,
    NOTIF_FOCUS_COUNTS_CHANGED, NOTIF_QUOTA_UPDATED, NOTIF_THREAD_STATUS_CHANGED, PROTOCOL_VERSION,
    PermissionModeOption, ProjectId, ProtocolError, ProviderInstanceId, QuotaBucket, QuotaCredits,
    QuotaSnapshot, QuotaWindow, RemoveMode, SystemHelloParams, SystemHelloResult,
    SystemShutdownResult, SystemStatusResult, ThreadId, ThreadStatus, TurnId, UsageReport,
    UsageScope, VcsKind, WorkspaceId,
};
use serde_json::json;

macro_rules! assert_id_behavior {
    ($ty:ty, $type_name:literal, $sample:literal) => {{
        let id = <$ty>::try_new($sample).unwrap();
        assert_eq!(id.as_str(), $sample);
        assert_eq!(id.as_ref(), $sample);
        assert_eq!(id.to_string(), $sample);

        let from_owned = <$ty>::try_from(String::from($sample)).unwrap();
        let from_ref = <$ty>::try_from($sample).unwrap();
        let from_str = <$ty>::from_str($sample).unwrap();
        assert_eq!(id, from_owned);
        assert_eq!(id, from_ref);
        assert_eq!(id, from_str);

        let mut map = HashMap::new();
        map.insert(id.clone(), 42u8);
        assert_eq!(map.get($sample), Some(&42));

        let serialized = serde_json::to_string(&id).unwrap();
        assert_eq!(serialized, format!("\"{}\"", $sample));
        let deserialized: $ty = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, id);

        let owned: String = id.clone().into();
        assert_eq!(owned, $sample);
        assert_eq!(id.into_inner(), $sample);

        let invalid_cases = [
            ("", InvalidIdReason::Empty),
            ("   ", InvalidIdReason::WhitespaceOnly),
            (" leading", InvalidIdReason::SurroundingWhitespace),
            ("trailing ", InvalidIdReason::SurroundingWhitespace),
            ("has\nnewline", InvalidIdReason::ControlCharacter),
            ("has\ttab", InvalidIdReason::ControlCharacter),
            ("has\0nul", InvalidIdReason::ControlCharacter),
            ("has\rcr", InvalidIdReason::ControlCharacter),
        ];

        for (bad, expected_reason) in invalid_cases {
            let err = <$ty>::try_new(bad).unwrap_err();
            match err {
                ProtocolError::InvalidId { kind, reason } => {
                    assert_eq!(kind, $type_name, "input {bad:?}");
                    assert_eq!(reason, expected_reason, "input {bad:?}");
                }
                other => panic!("expected InvalidId for {bad:?}, got {other:?}"),
            }

            let json_bad = serde_json::to_string(bad).unwrap();
            let de_err = serde_json::from_str::<$ty>(&json_bad).unwrap_err();
            assert!(
                de_err.to_string().contains($type_name),
                "deser error should name {}: {de_err}",
                $type_name
            );
        }
    }};
}

#[test]
fn only_git_worktrees_have_managed_checkout_directories() {
    assert!(VcsKind::GitWorktree.is_managed_worktree());
    assert!(!VcsKind::ProjectFolder.is_managed_worktree());
    assert!(!VcsKind::PlainDirectory.is_managed_worktree());
    assert!(!VcsKind::JjWorkspace.is_managed_worktree());
    assert!(VcsKind::ProjectFolder.is_project_folder());
    assert!(VcsKind::PlainDirectory.is_project_folder());
    assert!(!VcsKind::ProjectFolder.is_plain_directory());
    assert!(VcsKind::PlainDirectory.is_plain_directory());
    assert_eq!(
        VcsKind::PlainDirectory.as_str().parse::<VcsKind>().unwrap(),
        VcsKind::PlainDirectory
    );
}

#[test]
fn semantic_ids_validate_and_round_trip() {
    assert_id_behavior!(EnvironmentId, "EnvironmentId", "env_local");
    assert_id_behavior!(ProjectId, "ProjectId", "prj_01J");
    assert_id_behavior!(WorkspaceId, "WorkspaceId", "ws_01J");
    assert_id_behavior!(ProviderInstanceId, "ProviderInstanceId", "prv_01J");
    assert_id_behavior!(ThreadId, "ThreadId", "thr_01J");
    assert_id_behavior!(TurnId, "TurnId", "trn_01J");
    assert_id_behavior!(ApprovalId, "ApprovalId", "apr_01J");
    assert_id_behavior!(AnnotationId, "AnnotationId", "ann_01J");
    assert_id_behavior!(CheckpointId, "CheckpointId", "chk_01J");
    assert_id_behavior!(ArtifactId, "ArtifactId", "art_01J");

    assert_eq!(EnvironmentId::local().as_str(), "local");
}

#[test]
fn event_seq_ordering_and_transparent_json() {
    assert_eq!(EventSeq::default(), EventSeq::ZERO);
    assert_eq!(EventSeq::ZERO.as_i64(), 0);
    assert!(EventSeq::new(1) < EventSeq::new(482));
    assert_eq!(EventSeq::from(482).to_string(), "482");
    assert_eq!(i64::from(EventSeq::new(482)), 482);

    let json = serde_json::to_string(&EventSeq::new(482)).unwrap();
    assert_eq!(json, "482");
    let decoded: EventSeq = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, EventSeq::new(482));
}

#[test]
fn domain_enums_and_structs_match_exact_wire_shapes() {
    for (driver, name) in [
        (DriverKind::Codex, "codex"),
        (DriverKind::Agy, "agy"),
        (DriverKind::Qwen, "qwen"),
        (DriverKind::Cursor, "cursor"),
    ] {
        assert_eq!(serde_json::to_value(driver).unwrap(), json!(name));
        assert_eq!(driver.to_string(), name);
        assert_eq!(driver.as_str(), name);
        assert_eq!(name.parse::<DriverKind>().unwrap(), driver);
    }

    let status_cases = [
        (ThreadStatus::Idle, json!({"state": "idle"})),
        (
            ThreadStatus::Running {
                turn_id: TurnId::try_new("trn_01J").unwrap(),
            },
            json!({"state": "running", "turn_id": "trn_01J"}),
        ),
        (
            ThreadStatus::NeedsDecision {
                turn_id: TurnId::try_new("trn_01J").unwrap(),
                approval_id: ApprovalId::try_new("apr_01J").unwrap(),
            },
            json!({
                "state": "needs_decision",
                "turn_id": "trn_01J",
                "approval_id": "apr_01J"
            }),
        ),
        (ThreadStatus::Ready, json!({"state": "ready"})),
        (
            ThreadStatus::Error {
                code: "rate_limited".to_owned(),
                message: "quota exceeded".to_owned(),
            },
            json!({
                "state": "error",
                "code": "rate_limited",
                "message": "quota exceeded"
            }),
        ),
    ];

    for (status, expected_json) in status_cases {
        let actual = serde_json::to_value(&status).unwrap();
        assert_eq!(actual, expected_json);
        let decoded: ThreadStatus = serde_json::from_value(actual).unwrap();
        assert_eq!(decoded, status);
    }

    // Invalid ID nested in ThreadStatus is rejected during deserialization.
    let bad_status = json!({"state": "running", "turn_id": ""});
    assert!(serde_json::from_value::<ThreadStatus>(bad_status).is_err());

    assert_eq!(RemoveMode::default(), RemoveMode::Safe);
    assert_eq!(
        serde_json::to_value(RemoveMode::Safe).unwrap(),
        json!("safe")
    );
    assert_eq!(
        serde_json::to_value(RemoveMode::Force).unwrap(),
        json!("force")
    );

    let counts = FocusCounts {
        needs_decision: 2,
        ready: 3,
        error: 1,
    };
    let counts_json = serde_json::to_value(counts).unwrap();
    assert_eq!(
        counts_json,
        json!({"needs_decision": 2, "ready": 3, "error": 1})
    );
    assert_eq!(
        serde_json::from_value::<FocusCounts>(counts_json).unwrap(),
        counts
    );
}

#[test]
fn approval_decision_wire_shapes_round_trip() {
    assert_eq!(
        serde_json::to_value(ApprovalDecision::AllowOnce).unwrap(),
        json!({"decision": "allow_once"})
    );
    assert_eq!(
        serde_json::to_value(ApprovalDecision::AllowSession).unwrap(),
        json!({"decision": "allow_session"})
    );
    assert_eq!(
        serde_json::to_value(ApprovalDecision::SelectOption {
            option_id: "proceed_always_and_save".to_owned(),
        })
        .unwrap(),
        json!({"decision": "select_option", "option_id": "proceed_always_and_save"})
    );
    assert_eq!(
        serde_json::from_value::<ApprovalDecision>(json!({
            "decision": "select_option",
            "option_id": "proceed_always_and_save"
        }))
        .unwrap(),
        ApprovalDecision::SelectOption {
            option_id: "proceed_always_and_save".to_owned(),
        }
    );
    assert_eq!(
        serde_json::to_value(ApprovalDecision::Deny { reason: None }).unwrap(),
        json!({"decision": "deny"})
    );
    assert_eq!(
        serde_json::from_value::<ApprovalDecision>(json!({"decision": "deny", "reason": null}))
            .unwrap(),
        ApprovalDecision::Deny { reason: None }
    );
    assert_eq!(
        serde_json::to_value(ApprovalDecision::Deny {
            reason: Some("unsafe command".to_owned()),
        })
        .unwrap(),
        json!({"decision": "deny", "reason": "unsafe command"})
    );
}

#[test]
fn system_handshake_and_status_dtos_round_trip() {
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(METHOD_SYSTEM_HELLO, "system.hello");
    assert_eq!(METHOD_SYSTEM_SHUTDOWN, "system.shutdown");
    assert_eq!(METHOD_SYSTEM_STATUS, "system.status");

    let hello_params = SystemHelloParams {
        protocol_version: PROTOCOL_VERSION,
        client_kind: ClientKind::Desktop,
    };
    let params_val = serde_json::to_value(&hello_params).unwrap();
    assert_eq!(
        params_val,
        json!({"protocol_version": 1, "client_kind": "desktop"})
    );
    assert_eq!(
        serde_json::from_value::<SystemHelloParams>(params_val).unwrap(),
        hello_params
    );

    let cli_params = SystemHelloParams {
        protocol_version: PROTOCOL_VERSION,
        client_kind: ClientKind::Cli,
    };
    assert_eq!(
        serde_json::to_value(&cli_params).unwrap(),
        json!({"protocol_version": 1, "client_kind": "cli"})
    );

    let web_params = SystemHelloParams {
        protocol_version: PROTOCOL_VERSION,
        client_kind: ClientKind::Web,
    };
    let web_val = serde_json::to_value(&web_params).unwrap();
    assert_eq!(
        web_val,
        json!({"protocol_version": 1, "client_kind": "web"})
    );
    assert_eq!(
        serde_json::from_value::<SystemHelloParams>(web_val).unwrap(),
        web_params
    );

    assert!(
        serde_json::from_value::<SystemHelloParams>(json!({
            "protocol_version": 1,
            "client_kind": "worker_bridge"
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<SystemHelloParams>(json!({
            "protocol_version": 1,
            "client_kind": "cli",
            "bootstrap_token": "secret"
        }))
        .is_err()
    );

    let hello_result = SystemHelloResult {
        daemon: DaemonIdentity {
            instance_id: DaemonInstanceId::try_new("dmon_1").unwrap(),
            pid: 123,
            version: "0.1.0".into(),
            host_arch: "x86_64".into(),
            host_os: "linux".into(),
            data_dir: "/state".into(),
            socket_path: "/state/run/harnd.sock".into(),
            executable_path: "/bin/harnd".into(),
            ws_listen: None,
            launch_origin: LaunchOrigin::Desktop,
            logging: DaemonLogging::RollingFile {
                path: "/state/log".into(),
                max_bytes: 512,
                retained_files: 3,
            },
        },
        latest_event_seq: EventSeq::new(42),
    };
    let hello_val = serde_json::to_value(&hello_result).unwrap();
    assert_eq!(
        hello_val,
        json!({
            "daemon": {
                "instance_id": "dmon_1", "pid": 123, "version": "0.1.0",
                "host_arch": "x86_64", "host_os": "linux", "data_dir": "/state",
                "socket_path": "/state/run/harnd.sock", "executable_path": "/bin/harnd",
                "ws_listen": null, "launch_origin": "desktop",
                "logging": {"kind":"rolling_file", "path":"/state/log","max_bytes":512,"retained_files":3}
            },
            "latest_event_seq": 42
        })
    );
    assert_eq!(
        serde_json::from_value::<SystemHelloResult>(hello_val).unwrap(),
        hello_result
    );

    let shutdown = SystemShutdownResult {
        instance_id: hello_result.daemon.instance_id,
        pid: hello_result.daemon.pid,
    };
    let value = serde_json::to_value(&shutdown).unwrap();
    assert_eq!(value, json!({"instance_id":"dmon_1","pid":123}));
    assert_eq!(
        serde_json::from_value::<SystemShutdownResult>(value).unwrap(),
        shutdown
    );

    let status_result = SystemStatusResult {
        focus_counts: FocusCounts {
            needs_decision: 1,
            ready: 4,
            error: 0,
        },
        active_turns: 2,
        memory_rss_bytes: Some(28_500_000),
        cgroup_available: Some(true),
    };
    let unsupported = serde_json::to_value(SystemStatusResult {
        memory_rss_bytes: None,
        cgroup_available: None,
        ..status_result.clone()
    })
    .unwrap();
    assert_eq!(unsupported.get("memory_rss_bytes"), Some(&json!(null)));
    assert_eq!(unsupported.get("cgroup_available"), Some(&json!(null)));
    assert_eq!(
        serde_json::to_value(LaunchOrigin::default()).unwrap(),
        "manual"
    );
    assert_eq!(
        serde_json::to_value(DaemonLogging::Stderr).unwrap(),
        json!({"kind":"stderr"})
    );
    let status_val = serde_json::to_value(&status_result).unwrap();
    assert_eq!(
        status_val,
        json!({
            "focus_counts": {
                "needs_decision": 1,
                "ready": 4,
                "error": 0
            },
            "active_turns": 2,
            "memory_rss_bytes": 28_500_000u64,
            "cgroup_available": true
        })
    );
    assert_eq!(
        serde_json::from_value::<SystemStatusResult>(status_val).unwrap(),
        status_result
    );
}

#[test]
fn agent_mode_approval_and_usage_dtos_round_trip() {
    let mode = PermissionModeOption {
        id: "read-only".to_owned(),
        label: "Read-only".to_owned(),
        description: Some("Confirm before commands and edits".to_owned()),
        is_read_only_hint: Some(true),
    };
    let mode_val = serde_json::to_value(&mode).unwrap();
    assert_eq!(
        mode_val,
        json!({
            "id": "read-only",
            "label": "Read-only",
            "description": "Confirm before commands and edits",
            "is_read_only_hint": true
        })
    );
    assert_eq!(
        serde_json::from_value::<PermissionModeOption>(mode_val).unwrap(),
        mode
    );

    let option = ApprovalOption {
        option_id: "proceed_always_and_save".to_owned(),
        label: "Always allow \"python3\"".to_owned(),
        kind: ApprovalOptionKind::AllowAlways,
    };
    let option_val = serde_json::to_value(&option).unwrap();
    assert_eq!(
        option_val,
        json!({
            "option_id": "proceed_always_and_save",
            "label": "Always allow \"python3\"",
            "kind": "allow_always"
        })
    );
    assert_eq!(
        serde_json::from_value::<ApprovalOption>(option_val).unwrap(),
        option
    );

    assert_eq!(
        serde_json::to_value(AssistantMessagePhase::Commentary).unwrap(),
        json!("commentary")
    );
    assert_eq!(
        serde_json::to_value(AssistantMessagePhase::FinalAnswer).unwrap(),
        json!("final_answer")
    );

    let empty_usage = UsageReport::default();
    assert!(empty_usage.is_empty());
    assert_eq!(
        serde_json::to_value(&empty_usage).unwrap(),
        json!({"scope": "incremental"})
    );

    let populated_usage = UsageReport {
        scope: UsageScope::Cumulative,
        input_tokens: Some(18_552),
        cached_input_tokens: Some(13_696),
        cache_write_input_tokens: Some(0),
        output_tokens: Some(53),
        reasoning_output_tokens: Some(38),
        total_tokens: Some(18_605),
        context_used_tokens: Some(18_605),
        context_window_tokens: Some(475_000),
    };
    assert!(!populated_usage.is_empty());
    let usage_val = serde_json::to_value(&populated_usage).unwrap();
    assert_eq!(
        serde_json::from_value::<UsageReport>(usage_val).unwrap(),
        populated_usage
    );

    let reviews = [
        (
            harn_protocol::ToolAutoReview::Approved {
                mode: "auto".to_owned(),
            },
            json!({ "decision": "approved", "mode": "auto" }),
        ),
        (
            harn_protocol::ToolAutoReview::Escalated {
                mode: "auto".to_owned(),
                trigger: Some("risk_high".to_owned()),
                rationale: Some("Modifies files outside workspace".to_owned()),
            },
            json!({
                "decision": "escalated",
                "mode": "auto",
                "trigger": "risk_high",
                "rationale": "Modifies files outside workspace"
            }),
        ),
        (
            harn_protocol::ToolAutoReview::Denied {
                mode: "auto".to_owned(),
                reason: Some("risk_critical".to_owned()),
                rationale: Some("Destructive shell command".to_owned()),
            },
            json!({
                "decision": "denied",
                "mode": "auto",
                "reason": "risk_critical",
                "rationale": "Destructive shell command"
            }),
        ),
    ];
    for (review, expected_json) in reviews {
        let encoded = serde_json::to_value(&review).unwrap();
        assert_eq!(encoded, expected_json);
        assert_eq!(
            serde_json::from_value::<harn_protocol::ToolAutoReview>(encoded).unwrap(),
            review
        );
    }

    let activities = [
        (
            harn_protocol::AgentActivity::ContextCompaction {
                phase: harn_protocol::ContextCompactionPhase::Active,
            },
            json!({ "kind": "context_compaction", "phase": "active" }),
        ),
        (
            harn_protocol::AgentActivity::SubAgent {
                agent_path: "reviewer".to_owned(),
                agent_thread_id: Some("thr_sub_1".to_owned()),
                activity: harn_protocol::SubAgentActivityKind::Started,
                model: Some("gpt-5.4".to_owned()),
                reasoning_effort: Some("high".to_owned()),
            },
            json!({
                "kind": "sub_agent",
                "agent_path": "reviewer",
                "agent_thread_id": "thr_sub_1",
                "activity": "started",
                "model": "gpt-5.4",
                "reasoning_effort": "high"
            }),
        ),
    ];
    for (activity, expected_json) in activities {
        let encoded = serde_json::to_value(&activity).unwrap();
        assert_eq!(encoded, expected_json);
        assert_eq!(
            serde_json::from_value::<harn_protocol::AgentActivity>(encoded).unwrap(),
            activity
        );
    }
}

#[test]
fn quota_sparse_merge_preserves_read_fields() {
    let mut quota = QuotaSnapshot {
        model_groups: Vec::new(),
        plan_type: Some("pro".to_owned()),
        ordinary_usage_allowed: Some(true),
        buckets: vec![QuotaBucket {
            limit_id: "codex".to_owned(),
            limit_name: None,
            primary: Some(QuotaWindow {
                used_percent: 2,
                window_duration_mins: Some(10_080),
                resets_at_ms: Some(1_796_888_118_000),
            }),
            secondary: None,
            credits: Some(QuotaCredits {
                has_credits: true,
                unlimited: false,
                balance: Some("100.00".to_owned()),
            }),
            spend_control_reached: Some(false),
            plan_type: Some("pro".to_owned()),
            rate_limit_reached_type: None,
        }],
    };
    quota.merge_sparse(QuotaSnapshot {
        model_groups: Vec::new(),
        plan_type: Some("pro".to_owned()),
        ordinary_usage_allowed: None,
        buckets: vec![QuotaBucket {
            limit_id: "codex".to_owned(),
            limit_name: None,
            primary: Some(QuotaWindow {
                used_percent: 100,
                window_duration_mins: None,
                resets_at_ms: None,
            }),
            secondary: None,
            credits: Some(QuotaCredits {
                has_credits: false,
                unlimited: false,
                balance: Some("0.00".to_owned()),
            }),
            spend_control_reached: None,
            plan_type: Some("pro".to_owned()),
            rate_limit_reached_type: Some("rate_limit_reached".to_owned()),
        }],
    });
    assert_eq!(quota.ordinary_usage_allowed, Some(true));
    assert_eq!(quota.buckets[0].spend_control_reached, Some(false));
    let primary = quota.buckets[0].primary.as_ref().unwrap();
    assert_eq!(primary.used_percent, 100);
    assert_eq!(primary.window_duration_mins, Some(10_080));
    assert_eq!(primary.resets_at_ms, Some(1_796_888_118_000));
    assert_eq!(
        quota.buckets[0].rate_limit_reached_type.as_deref(),
        Some("rate_limit_reached")
    );
    assert_eq!(quota.earliest_reset_at_ms(), Some(1_796_888_118_000));
}

#[test]
fn mcp_redaction_and_approval_action_round_trip() {
    let env = EnvVar {
        name: "OPENAI_API_KEY".to_owned(),
        value: "sk-secret-value".to_owned(),
    };
    assert!(!format!("{env:?}").contains("sk-secret-value"));
    assert!(format!("{env:?}").contains("[REDACTED]"));

    let header = HttpHeader {
        name: "Authorization".to_owned(),
        value: "Bearer top-secret".to_owned(),
    };
    assert!(!format!("{header:?}").contains("top-secret"));
    assert!(format!("{header:?}").contains("[REDACTED]"));

    let mcp_specs = [
        McpServerSpec::Stdio {
            name: "filesystem".to_owned(),
            command: "npx".to_owned(),
            args: vec![
                "-y".to_owned(),
                "@modelcontextprotocol/server-fs".to_owned(),
            ],
            env: vec![env],
        },
        McpServerSpec::Http {
            name: "docs".to_owned(),
            url: "https://mcp.example.com/http".to_owned(),
            headers: vec![header],
        },
        McpServerSpec::Sse {
            name: "events".to_owned(),
            url: "https://mcp.example.com/sse".to_owned(),
            headers: Vec::new(),
        },
    ];
    for spec in &mcp_specs {
        let encoded = serde_json::to_value(spec).unwrap();
        let decoded: McpServerSpec = serde_json::from_value(encoded).unwrap();
        assert_eq!(&decoded, spec);
        assert_eq!(decoded.name(), spec.name());
    }

    let action = ApprovalAction::FileChange {
        changes: vec![FileChangeEntry {
            path: "/workspace/demo-repo/notes.txt".to_owned(),
            change: FileChangeKind::Update { move_path: None },
            diff: Some("@@ -1 +1,2 @@\n Line 1\n+Line 2\n".to_owned()),
        }],
        grant_root: None,
        reason: None,
    };
    let action_val = serde_json::to_value(&action).unwrap();
    assert_eq!(
        serde_json::from_value::<ApprovalAction>(action_val).unwrap(),
        action
    );
}

#[test]
fn domain_enums_and_method_constants_round_trip() {
    assert_eq!(METHOD_SYSTEM_SUBSCRIBE_EVENTS, "system.subscribe_events");
    assert_eq!(METHOD_PROJECT_LIST, "project.list");
    assert_eq!(METHOD_PROJECT_ADD, "project.add");
    assert_eq!(METHOD_WORKSPACE_LIST, "workspace.list");
    assert_eq!(
        METHOD_WORKSPACE_PREFLIGHT_CREATE,
        "workspace.preflight_create"
    );
    assert_eq!(METHOD_PROVIDER_LIST_INSTANCES, "provider.list_instances");
    assert_eq!(METHOD_PROVIDER_ADD_INSTANCE, "provider.add_instance");
    assert_eq!(METHOD_PROVIDER_PROBE_HEALTH, "provider.probe_health");
    assert_eq!(METHOD_PROVIDER_REFRESH_QUOTA, "provider.refresh_quota");
    assert_eq!(METHOD_THREAD_LIST, "thread.list");
    assert_eq!(METHOD_THREAD_CREATE, "thread.create");
    assert_eq!(METHOD_THREAD_SEND_MESSAGE, "thread.send_message");
    assert_eq!(METHOD_THREAD_CANCEL_TURN, "thread.cancel_turn");
    assert_eq!(METHOD_THREAD_DELETE, "thread.delete");
    assert_eq!(METHOD_THREAD_MARK_READ, "thread.mark_read");
    assert_eq!(METHOD_THREAD_RESOLVE_APPROVAL, "thread.resolve_approval");
    assert_eq!(METHOD_THREAD_ANSWER_QUESTION, "thread.answer_question");
    assert_eq!(METHOD_THREAD_EVENTS, "thread.events");
    assert_eq!(NOTIF_EVENT_APPENDED, "event.appended");
    assert_eq!(NOTIF_THREAD_STATUS_CHANGED, "thread.status_changed");
    assert_eq!(NOTIF_FOCUS_COUNTS_CHANGED, "focus.counts_changed");
    assert_eq!(NOTIF_QUOTA_UPDATED, "quota.updated");

    for unsupported in ["acp", "opencode", "claude"] {
        assert!(unsupported.parse::<DriverKind>().is_err());
        assert!(serde_json::from_value::<DriverKind>(json!(unsupported)).is_err());
    }

    for vcs in [
        VcsKind::GitWorktree,
        VcsKind::ProjectFolder,
        VcsKind::JjWorkspace,
    ] {
        let parsed: VcsKind = vcs.as_str().parse().unwrap();
        assert_eq!(parsed, vcs);
        assert_eq!(vcs.to_string(), vcs.as_str());
        let encoded = serde_json::to_value(vcs).unwrap();
        assert_eq!(serde_json::from_value::<VcsKind>(encoded).unwrap(), vcs);
    }
    assert!("svn".parse::<VcsKind>().is_err());

    let all_event_kinds = [
        EventKind::UserMessage,
        EventKind::AssistantMessage,
        EventKind::Reasoning,
        EventKind::PlanUpdated,
        EventKind::AgentActivity,
        EventKind::ToolCall,
        EventKind::ToolResult,
        EventKind::ApprovalRequested,
        EventKind::ApprovalResolved,
        EventKind::QuestionAsked,
        EventKind::QuestionAnswered,
        EventKind::TurnStarted,
        EventKind::TurnCompleted,
        EventKind::TurnCancelled,
        EventKind::HandoffIn,
        EventKind::UsageReported,
        EventKind::Error,
    ];
    for kind in all_event_kinds {
        let parsed: EventKind = kind.as_str().parse().unwrap();
        assert_eq!(parsed, kind);
        assert_eq!(kind.to_string(), kind.as_str());
        let encoded = serde_json::to_value(kind).unwrap();
        assert_eq!(serde_json::from_value::<EventKind>(encoded).unwrap(), kind);
    }
    assert!("bogus".parse::<EventKind>().is_err());
}
