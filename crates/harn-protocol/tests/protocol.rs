use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;

use harn_protocol::{
    AgentActivity, AgentActivityEvent, AnnotationAnchorSnapshot, AnnotationCreateParams,
    AnnotationCreateResult, AnnotationDeleteParams, AnnotationDeleteResult, AnnotationId,
    AnnotationListParams, AnnotationListResult, AnnotationReconcileMode, AnnotationSendBatchParams,
    AnnotationSendBatchResult, AnnotationStatus, AnnotationUpdateParams, AnnotationUpdateResult,
    ApprovalAction, ApprovalDecision, ApprovalId, ApprovalOption, ApprovalOptionKind,
    ApprovalRequestedEvent, ApprovalResolution, ApprovalResolvedEvent, ArtifactId,
    AssistantMessageEvent, AssistantMessagePhase, AuthStatus, CheckpointId, ClientKind,
    CommandAction, ContextCompactionPhase, DiffAnnotation, DiffDetail, DiffFileStatus, DiffHunk,
    DiffLine, DiffLineKind, DiffNoteAttachmentOrigin, DiffNoteAttachmentRef, DiffScope, DiffSide,
    DriverKind, EnvVar, EnvironmentId, ErrorEvent, EventAppendedNotification, EventKind,
    EventPayload, EventSeq, FileChangeEntry, FileChangeKind, FileDiff, FocusCounts,
    FocusCountsChangedNotification, HandoffInEvent, HomeIsolation, HttpHeader, InvalidIdReason,
    JSONRPC_VERSION, MAX_FRAME_BYTES, METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE,
    METHOD_ANNOTATION_LIST, METHOD_ANNOTATION_SEND_BATCH, METHOD_ANNOTATION_UPDATE,
    METHOD_PROJECT_ADD, METHOD_PROJECT_LIST, METHOD_PROJECT_REMOVE, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA,
    METHOD_SYSTEM_HELLO, METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    METHOD_THREAD_ANSWER_QUESTION, METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE,
    METHOD_THREAD_EVENTS, METHOD_THREAD_LIST, METHOD_THREAD_MARK_READ,
    METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_CREATE,
    METHOD_WORKSPACE_DIFF, METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_REGISTER_LOCAL,
    METHOD_WORKSPACE_REMOVE, McpServerSpec, ModelInfo, NOTIF_EVENT_APPENDED,
    NOTIF_FOCUS_COUNTS_CHANGED, NOTIF_QUOTA_UPDATED, NOTIF_THREAD_STATUS_CHANGED, PROTOCOL_VERSION,
    PermissionModeOption, PlanStep, PlanStepStatus, PlanUpdatedEvent, ProbeFreshness, Project,
    ProjectAddParams, ProjectAddResult, ProjectId, ProjectListParams, ProjectListResult,
    ProjectRemoveParams, ProjectRemoveResult, PromptAttachment, PromptContext, ProtocolError,
    ProviderAddInstanceParams, ProviderAddInstanceResult, ProviderHealthStatus, ProviderInstance,
    ProviderInstanceHealth, ProviderInstanceId, ProviderListInstancesResult,
    ProviderProbeHealthParams, ProviderProbeHealthResult, ProviderQuotaEntry,
    ProviderRefreshQuotaParams, ProviderRefreshQuotaResult, QuestionAnsweredEvent,
    QuestionAskedEvent, QuestionItem, QuestionOption, QuotaAvailability, QuotaBucket, QuotaCredits,
    QuotaSnapshot, QuotaUpdatedNotification, QuotaWindow, RPC_CODE_ANNOTATION_DETACHED,
    RPC_CODE_BRANCH_IN_USE, RPC_CODE_CGROUP_OOM, RPC_CODE_DIRTY_WORKSPACE,
    RPC_CODE_DRIVER_UNAVAILABLE, RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_INVALID_REQUEST, RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_METHOD_NOT_FOUND,
    RPC_CODE_NOT_FOUND, RPC_CODE_PARSE_ERROR, RPC_CODE_RATE_LIMITED, RPC_CODE_SSH_BOOTSTRAP_FAILED,
    ReasoningEffortCatalog, ReasoningEffortOption, ReasoningEvent, RemoveMode, RequestId,
    RpcErrorData, RpcErrorKind, RpcErrorObject, RpcFrame, RpcNotification, RpcRequest, RpcResponse,
    SubAgentActivityKind, SystemHelloParams, SystemHelloResult, SystemStatusResult,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult, Thread, ThreadAnswerQuestionParams,
    ThreadAnswerQuestionResult, ThreadCancelTurnParams, ThreadCancelTurnResult, ThreadCreateParams,
    ThreadCreateResult, ThreadEvent, ThreadEventsParams, ThreadEventsResult, ThreadId,
    ThreadListParams, ThreadListResult, ThreadMarkReadParams, ThreadMarkReadResult,
    ThreadResolveApprovalParams, ThreadResolveApprovalResult, ThreadSendMessageParams,
    ThreadSendMessageResult, ThreadStatus, ThreadStatusChangedNotification, ToolAutoReview,
    ToolCallEvent, ToolCallInput, ToolCallKind, ToolCallStatus, ToolResultEvent,
    TurnCancelledEvent, TurnCompletedEvent, TurnId, TurnStartedEvent, UsageReport,
    UsageReportedEvent, UsageScope, UserMessageEvent, VcsHeadRef, VcsKind, VcsSnapshotFacts,
    Workspace, WorkspaceChildPolicy, WorkspaceCreateMode, WorkspaceCreateParams,
    WorkspaceCreateResult, WorkspaceDiffParams, WorkspaceDiffResult, WorkspaceId,
    WorkspaceListParams, WorkspaceListResult, WorkspaceRegisterLocalParams,
    WorkspaceRegisterLocalResult, WorkspaceRemoveParams, WorkspaceRemoveResult, decode_frame,
    encode_frame, encode_ndjson_line,
};
use serde_json::{Value, json};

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
    assert!(!VcsKind::GitBranch.is_managed_worktree());
    assert!(!VcsKind::JjWorkspace.is_managed_worktree());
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

fn assert_rpc_error_case(kind: &RpcErrorKind, constant: i32, raw_code: i32, expected_data: &Value) {
    assert_eq!(constant, raw_code);
    assert_eq!(kind.code(), raw_code);

    let err_obj = RpcErrorObject::from_kind(kind.clone(), "failure");
    assert_eq!(err_obj.code, raw_code);
    assert_eq!(err_obj.kind(), Some(kind));

    let serialized =
        serde_json::to_value(&err_obj).expect("RpcErrorObject serialization should succeed");
    assert_eq!(
        serialized,
        json!({
            "code": raw_code,
            "message": "failure",
            "data": expected_data
        })
    );

    let round_tripped: RpcErrorObject =
        serde_json::from_value(serialized).expect("RpcErrorObject deserialization should succeed");
    assert_eq!(round_tripped, err_obj);
    assert_eq!(round_tripped.kind(), Some(kind));
}

#[test]
fn rpc_error_kind_exhaustive_section_4_4_codes_and_wire_shapes() {
    assert_rpc_error_case(
        &RpcErrorKind::NotFound,
        RPC_CODE_NOT_FOUND,
        -32001,
        &json!({"kind": "not_found"}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::InvalidStateTransition,
        RPC_CODE_INVALID_STATE_TRANSITION,
        -32002,
        &json!({"kind": "invalid_state_transition"}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::DirtyWorkspace {
            dirty_files: 3,
            child_workspaces: Vec::new(),
        },
        RPC_CODE_DIRTY_WORKSPACE,
        -32010,
        &json!({"kind": "dirty_workspace", "dirty_files": 3}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::DirtyWorkspace {
            dirty_files: 1,
            child_workspaces: vec![WorkspaceId::try_new("ws_child_1").unwrap()],
        },
        RPC_CODE_DIRTY_WORKSPACE,
        -32010,
        &json!({
            "kind": "dirty_workspace",
            "dirty_files": 1,
            "child_workspaces": ["ws_child_1"]
        }),
    );
    assert_rpc_error_case(
        &RpcErrorKind::BranchInUse {
            conflict_path: "/repo/wt-auth".to_owned(),
        },
        RPC_CODE_BRANCH_IN_USE,
        -32011,
        &json!({"kind": "branch_in_use", "conflict_path": "/repo/wt-auth"}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::AnnotationDetached {
            annotation_ids: vec![AnnotationId::try_new("ann_1").unwrap()],
        },
        RPC_CODE_ANNOTATION_DETACHED,
        -32012,
        &json!({"kind": "annotation_detached", "annotation_ids": ["ann_1"]}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::DriverUnavailable {
            install_hint: Some("npm i -g @openai/codex".to_owned()),
        },
        RPC_CODE_DRIVER_UNAVAILABLE,
        -32020,
        &json!({
            "kind": "driver_unavailable",
            "install_hint": "npm i -g @openai/codex"
        }),
    );
    assert_rpc_error_case(
        &RpcErrorKind::DriverUnavailable { install_hint: None },
        RPC_CODE_DRIVER_UNAVAILABLE,
        -32020,
        &json!({"kind": "driver_unavailable"}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::RateLimited {
            reset_at_ms: Some(1_764_800_000_000),
        },
        RPC_CODE_RATE_LIMITED,
        -32021,
        &json!({"kind": "rate_limited", "reset_at_ms": 1_764_800_000_000i64}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::CgroupOom {
            limit_mb: Some(2048),
        },
        RPC_CODE_CGROUP_OOM,
        -32022,
        &json!({"kind": "cgroup_oom", "limit_mb": 2048}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::SshBootstrapFailed {
            stage: "upload_harnd".to_owned(),
            stderr: "No space left on device".to_owned(),
        },
        RPC_CODE_SSH_BOOTSTRAP_FAILED,
        -32030,
        &json!({
            "kind": "ssh_bootstrap_failed",
            "stage": "upload_harnd",
            "stderr": "No space left on device"
        }),
    );
}

#[test]
fn rpc_standard_error_codes_kind_guard_and_raw_data_fallback() {
    assert_eq!(
        RpcErrorObject::parse_error("bad json").code,
        RPC_CODE_PARSE_ERROR
    );
    assert_eq!(
        RpcErrorObject::invalid_request("bad req").code,
        RPC_CODE_INVALID_REQUEST
    );
    assert_eq!(
        RpcErrorObject::method_not_found("unknown.op").code,
        RPC_CODE_METHOD_NOT_FOUND
    );
    assert_eq!(
        RpcErrorObject::invalid_params("bad params").code,
        RPC_CODE_INVALID_PARAMS
    );
    assert_eq!(
        RpcErrorObject::internal_error("boom").code,
        RPC_CODE_INTERNAL_ERROR
    );
    assert_eq!(RPC_CODE_PARSE_ERROR, -32700);
    assert_eq!(RPC_CODE_INVALID_REQUEST, -32600);
    assert_eq!(RPC_CODE_METHOD_NOT_FOUND, -32601);
    assert_eq!(RPC_CODE_INVALID_PARAMS, -32602);
    assert_eq!(RPC_CODE_INTERNAL_ERROR, -32603);

    // Mismatched (code, data.kind) preserves message/code without returning a conflicting kind().
    let mismatched: RpcErrorObject = serde_json::from_value(json!({
        "code": -32001,
        "message": "wrong code",
        "data": {"kind": "branch_in_use", "conflict_path": "/wt"}
    }))
    .unwrap();
    assert_eq!(mismatched.code, RPC_CODE_NOT_FOUND);
    assert_eq!(mismatched.message, "wrong code");
    assert_eq!(mismatched.kind(), None);

    // Forward-compatibility: unrecognized `kind` falls back to `RpcErrorData::Raw`.
    let raw_err: RpcErrorObject = serde_json::from_value(json!({
        "code": -32099,
        "message": "future error",
        "data": {"kind": "future_variant", "detail": 7}
    }))
    .unwrap();
    assert_eq!(raw_err.kind(), None);
    assert_eq!(
        raw_err.data,
        Some(RpcErrorData::Raw(
            json!({"kind": "future_variant", "detail": 7})
        ))
    );
}

#[test]
fn ndjson_frames_match_section_4_1_examples() {
    // Request (object params)
    let req_line = r#"{"jsonrpc":"2.0","id":1,"method":"thread.send_message","params":{"thread_id":"thr_01J","text":"fix race","context_chips":[]}}"#;
    let decoded = decode_frame(req_line).unwrap();
    assert_eq!(
        decoded,
        RpcFrame::Request(RpcRequest::new(
            RequestId::Int(1),
            "thread.send_message",
            Some(json!({"thread_id": "thr_01J", "text": "fix race", "context_chips": []})),
        ))
    );
    let encoded_line = encode_ndjson_line(&decoded).unwrap();
    assert!(encoded_line.ends_with('\n'));
    assert_eq!(decode_frame(&encoded_line).unwrap(), decoded);

    // Request (array params per JSON-RPC §4.2)
    let arr_req_line = r#"{"jsonrpc":"2.0","id":2,"method":"math.add","params":[1,2]}"#;
    let arr_decoded = decode_frame(arr_req_line).unwrap();
    assert_eq!(
        arr_decoded,
        RpcFrame::Request(RpcRequest::new(
            RequestId::Int(2),
            "math.add",
            Some(json!([1, 2])),
        ))
    );
    assert_eq!(
        decode_frame(&encode_frame(&arr_decoded).unwrap()).unwrap(),
        arr_decoded
    );

    // Response (Success)
    let ok_line = r#"{"jsonrpc":"2.0","id":1,"result":{"turn_id":"trn_01J","event_seq":482}}"#;
    let ok_frame = decode_frame(ok_line).unwrap();
    assert_eq!(
        ok_frame,
        RpcFrame::Response(RpcResponse::ok(
            RequestId::Int(1),
            json!({"turn_id": "trn_01J", "event_seq": 482}),
        ))
    );
    assert_eq!(
        decode_frame(&encode_frame(&ok_frame).unwrap()).unwrap(),
        ok_frame
    );

    // Response (Error) — exact §4.1 shape
    let err_line = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32010,"message":"workspace has uncommitted changes","data":{"kind":"dirty_workspace","dirty_files":3}}}"#;
    let err_frame = decode_frame(err_line).unwrap();
    let expected_err = RpcFrame::Response(RpcResponse::err(
        Some(RequestId::Int(1)),
        RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 3,
                child_workspaces: Vec::new(),
            },
            "workspace has uncommitted changes",
        ),
    ));
    assert_eq!(err_frame, expected_err);
    assert_eq!(
        serde_json::from_str::<Value>(&encode_frame(&expected_err).unwrap()).unwrap(),
        serde_json::from_str::<Value>(err_line).unwrap()
    );

    // Response (Parse error with null id)
    let parse_err = RpcFrame::Response(RpcResponse::err(
        None,
        RpcErrorObject::parse_error("unexpected eof"),
    ));
    let parse_err_json = encode_frame(&parse_err).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&parse_err_json).unwrap(),
        json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": null,
            "error": {"code": -32700, "message": "unexpected eof"}
        })
    );
    assert_eq!(decode_frame(&parse_err_json).unwrap(), parse_err);

    // Notification (no id)
    let notif_line =
        r#"{"jsonrpc":"2.0","method":"event.appended","params":{"seq":483,"thread_id":"thr_01J"}}"#;
    let notif_frame = decode_frame(notif_line).unwrap();
    assert_eq!(
        notif_frame,
        RpcFrame::Notification(RpcNotification::new(
            "event.appended",
            Some(json!({"seq": 483, "thread_id": "thr_01J"})),
        ))
    );
    let notif_wire = encode_frame(&notif_frame).unwrap();
    assert!(!notif_wire.contains("\"id\""));
    assert_eq!(decode_frame(&notif_wire).unwrap(), notif_frame);

    // String RequestId & CRLF line ending & escaped newline inside string payload
    let str_req = RpcFrame::Request(RpcRequest::new(
        RequestId::from("req-abc"),
        "system.echo",
        Some(json!({"text": "line1\nline2\r\nline3"})),
    ));
    let mut crlf = encode_frame(&str_req).unwrap();
    assert!(!crlf.contains('\n') && !crlf.contains('\r'));
    crlf.push_str("\r\n");
    assert_eq!(decode_frame(&crlf).unwrap(), str_req);
}

#[test]
fn ndjson_framing_distinguishes_syntax_from_structural_errors() {
    // Malformed JSON syntax maps to ProtocolError::Json (-32700).
    assert!(matches!(
        decode_frame("{broken"),
        Err(ProtocolError::Json(_))
    ));

    // Missing or wrong jsonrpc version maps to InvalidJsonRpcVersion (-32600).
    assert!(matches!(
        decode_frame(r#"{"id":1,"method":"system.status"}"#),
        Err(ProtocolError::InvalidJsonRpcVersion { actual: None })
    ));
    assert!(matches!(
        decode_frame(r#"{"jsonrpc":"1.0","id":1,"method":"system.status"}"#),
        Err(ProtocolError::InvalidJsonRpcVersion { actual: Some(v) }) if v == "1.0"
    ));
    assert!(matches!(
        decode_frame(r#"{"jsonrpc":2,"id":1,"method":"system.status"}"#),
        Err(ProtocolError::InvalidJsonRpcVersion { actual: Some(v) }) if v == "2"
    ));

    // Embedded newlines
    let two_lines = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"a\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"b\"}";
    assert!(matches!(
        decode_frame(two_lines),
        Err(ProtocolError::EmbeddedNewline)
    ));
    let double_trailing = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"a\"}\n\n";
    assert!(matches!(
        decode_frame(double_trailing),
        Err(ProtocolError::EmbeddedNewline)
    ));
    let bare_cr = "{\"jsonrpc\":\"2.0\",\"id\":1,\r\"method\":\"a\"}";
    assert!(matches!(
        decode_frame(bare_cr),
        Err(ProtocolError::EmbeddedNewline)
    ));
    let pretty = "{\n  \"jsonrpc\": \"2.0\",\n  \"id\": 1,\n  \"method\": \"a\"\n}";
    assert!(matches!(
        decode_frame(pretty),
        Err(ProtocolError::EmbeddedNewline)
    ));

    // Structural & field-type violations on valid JSON return InvalidFrame (-32600), not Json.
    let invalid_frames = [
        "[]",
        r#""hello""#,
        r#"{"jsonrpc":"2.0"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":""}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":123}"#,
        r#"{"jsonrpc":"2.0","id":null,"method":"system.status"}"#,
        r#"{"jsonrpc":"2.0","id":true,"method":"system.status"}"#,
        r#"{"jsonrpc":"2.0","id":1.5,"method":"system.status"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"a","params":null}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"a","params":"scalar"}"#,
        r#"{"jsonrpc":"2.0","method":"n","params":null}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"a","result":true}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":true,"params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":[-32603,"boom"]}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":true,"error":{"code":-32603,"message":"x"}}"#,
        r#"{"jsonrpc":"2.0","result":true}"#,
        r#"{"jsonrpc":"2.0","id":null,"result":true}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":"bad","message":"x"}}"#,
    ];
    for frame in invalid_frames {
        assert!(
            matches!(decode_frame(frame), Err(ProtocolError::InvalidFrame { .. })),
            "expected InvalidFrame for {frame}"
        );
    }
}

#[test]
fn direct_serde_and_outgoing_frame_validation() {
    assert!(matches!(
        encode_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(1),
            "",
            None
        ))),
        Err(ProtocolError::InvalidFrame { .. })
    ));
    assert!(matches!(
        encode_frame(&RpcFrame::Notification(RpcNotification::new("", None))),
        Err(ProtocolError::InvalidFrame { .. })
    ));
    assert!(matches!(
        encode_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(1),
            "system.status",
            Some(Value::Null),
        ))),
        Err(ProtocolError::InvalidFrame { .. })
    ));
    assert!(matches!(
        encode_frame(&RpcFrame::Notification(RpcNotification::new(
            "event.appended",
            Some(json!("scalar")),
        ))),
        Err(ProtocolError::InvalidFrame { .. })
    ));

    // Direct serde deserialization enforces the same invariants as decode_frame.
    assert!(
        serde_json::from_str::<RpcRequest>(r#"{"jsonrpc":"1.0","id":1,"method":"a"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<RpcRequest>(
            r#"{"jsonrpc":"2.0","id":1,"method":"a","params":null}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<RpcResponse>(r#"{"jsonrpc":"2.0","id":null,"result":1}"#).is_err()
    );
    assert!(
        serde_json::from_str::<RpcResponse>(r#"{"jsonrpc":"2.0","id":1,"error":[-32603,"boom"]}"#)
            .is_err()
    );
    assert!(
        serde_json::from_str::<RpcNotification>(r#"{"jsonrpc":"2.0","id":1,"method":"a"}"#)
            .is_err()
    );
    let parsed_resp: RpcResponse =
        serde_json::from_str(r#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#).unwrap();
    assert_eq!(parsed_resp.id(), Some(&RequestId::Int(7)));
}

#[test]
fn ndjson_framing_enforces_max_frame_bytes_limit() {
    let oversized_decode = "x".repeat(MAX_FRAME_BYTES + 1);
    assert!(matches!(
        decode_frame(&oversized_decode),
        Err(ProtocolError::FrameTooLarge { actual, max })
            if actual == MAX_FRAME_BYTES + 1 && max == MAX_FRAME_BYTES
    ));

    let oversized_frame = RpcFrame::Notification(RpcNotification::new(
        "blob.too_big",
        Some(json!({"payload": "a".repeat(MAX_FRAME_BYTES)})),
    ));
    assert!(matches!(
        encode_frame(&oversized_frame),
        Err(ProtocolError::FrameTooLarge { max, .. }) if max == MAX_FRAME_BYTES
    ));

    // Exact MAX_FRAME_BYTES boundary succeeds on both encode and decode with structured object params.
    let prefix = r#"{"jsonrpc":"2.0","method":"boundary","params":{"p":""#;
    let suffix = r#""}}"#;
    let fill_len = MAX_FRAME_BYTES - prefix.len() - suffix.len();
    let boundary_frame = RpcFrame::Notification(RpcNotification::new(
        "boundary",
        Some(json!({"p": "a".repeat(fill_len)})),
    ));
    let encoded_boundary = encode_frame(&boundary_frame).unwrap();
    assert_eq!(encoded_boundary.len(), MAX_FRAME_BYTES);
    assert_eq!(decode_frame(&encoded_boundary).unwrap(), boundary_frame);
}

#[test]
fn system_handshake_and_status_dtos_round_trip() {
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(METHOD_SYSTEM_HELLO, "system.hello");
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

    let hello_result = SystemHelloResult {
        harnd_version: "0.1.0".to_owned(),
        host_arch: "x86_64".to_owned(),
        host_os: "linux".to_owned(),
        latest_event_seq: EventSeq::new(42),
    };
    let hello_val = serde_json::to_value(&hello_result).unwrap();
    assert_eq!(
        hello_val,
        json!({
            "harnd_version": "0.1.0",
            "host_arch": "x86_64",
            "host_os": "linux",
            "latest_event_seq": 42
        })
    );
    assert_eq!(
        serde_json::from_value::<SystemHelloResult>(hello_val).unwrap(),
        hello_result
    );

    let status_result = SystemStatusResult {
        focus_counts: FocusCounts {
            needs_decision: 1,
            ready: 4,
            error: 0,
        },
        active_turns: 2,
        memory_rss_bytes: 28_500_000,
        cgroup_available: true,
    };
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
        id: "ask".to_owned(),
        label: "Ask".to_owned(),
        description: Some("Confirm before commands and edits".to_owned()),
        is_read_only_hint: Some(false),
    };
    let mode_val = serde_json::to_value(&mode).unwrap();
    assert_eq!(
        mode_val,
        json!({
            "id": "ask",
            "label": "Ask",
            "description": "Confirm before commands and edits",
            "is_read_only_hint": false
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
    assert_eq!(METHOD_WORKSPACE_REGISTER_LOCAL, "workspace.register_local");
    assert_eq!(METHOD_PROVIDER_LIST_INSTANCES, "provider.list_instances");
    assert_eq!(METHOD_PROVIDER_ADD_INSTANCE, "provider.add_instance");
    assert_eq!(METHOD_PROVIDER_PROBE_HEALTH, "provider.probe_health");
    assert_eq!(METHOD_PROVIDER_REFRESH_QUOTA, "provider.refresh_quota");
    assert_eq!(METHOD_THREAD_LIST, "thread.list");
    assert_eq!(METHOD_THREAD_CREATE, "thread.create");
    assert_eq!(METHOD_THREAD_SEND_MESSAGE, "thread.send_message");
    assert_eq!(METHOD_THREAD_CANCEL_TURN, "thread.cancel_turn");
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
        VcsKind::GitBranch,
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

fn assert_json_round_trip<T>(value: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let encoded =
        serde_json::to_value(value).expect("protocol DTO must serialize to serde_json::Value");
    let decoded: T =
        serde_json::from_value(encoded).expect("serialized protocol DTO must deserialize cleanly");
    assert_eq!(&decoded, value);
}

fn sample_quota_snapshot() -> QuotaSnapshot {
    QuotaSnapshot {
        model_groups: Vec::new(),
        plan_type: Some("pro".to_owned()),
        ordinary_usage_allowed: Some(true),
        buckets: vec![QuotaBucket {
            limit_id: "codex".to_owned(),
            limit_name: Some("Codex".to_owned()),
            primary: Some(QuotaWindow {
                used_percent: 25,
                window_duration_mins: Some(300),
                resets_at_ms: Some(1_800_000_000_000),
            }),
            secondary: None,
            credits: None,
            spend_control_reached: Some(false),
            plan_type: Some("pro".to_owned()),
            rate_limit_reached_type: None,
        }],
    }
}

#[test]
fn project_workspace_and_subscribe_dtos_round_trip() {
    let project_id = ProjectId::try_new("prj_1").unwrap();
    let workspace_id = WorkspaceId::try_new("ws_1").unwrap();

    assert_json_round_trip(&SystemSubscribeEventsParams {
        after_seq: EventSeq::new(42),
        workspace_id: Some(workspace_id.clone()),
    });
    assert_json_round_trip(&SystemSubscribeEventsResult {
        subscribed: true,
        latest_event_seq: EventSeq::new(45),
    });

    let project = Project {
        id: project_id.clone(),
        environment_id: EnvironmentId::local(),
        name: "harn".to_owned(),
        root_path: "/repos/harn".to_owned(),
        default_base_ref: "master".to_owned(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };
    assert_json_round_trip(&ProjectListParams {
        environment_id: Some(EnvironmentId::local()),
    });
    assert_json_round_trip(&ProjectListResult {
        projects: vec![project.clone()],
    });
    assert_json_round_trip(&ProjectAddParams {
        root_path: "/repos/harn".to_owned(),
        name: Some("harn".to_owned()),
        default_base_ref: Some("master".to_owned()),
    });
    assert_json_round_trip(&ProjectAddResult { project });

    let workspace = Workspace {
        id: workspace_id,
        project_id: project_id.clone(),
        parent_workspace_id: None,
        name: "main".to_owned(),
        vcs_kind: VcsKind::GitBranch,
        path: "/repos/harn".to_owned(),
        branch_or_change: "local".to_owned(),
        base_ref: "master".to_owned(),
        preview_port: Some(5173),
        memory_limit_mb: Some(2048),
        sort_order: 0,
        created_at_ms: 1_100,
        updated_at_ms: 1_100,
    };
    assert_json_round_trip(&WorkspaceListParams {
        project_id: Some(project_id.clone()),
    });
    assert_json_round_trip(&WorkspaceListResult {
        workspaces: vec![workspace.clone()],
    });
    assert_json_round_trip(&WorkspaceRegisterLocalParams {
        project_id,
        path: "/repos/harn".to_owned(),
        name: Some("main".to_owned()),
        branch_or_change: Some("master".to_owned()),
        base_ref: Some("master".to_owned()),
    });
    assert_json_round_trip(&WorkspaceRegisterLocalResult { workspace });
}

#[test]
fn provider_dtos_round_trip() {
    let instance_id = ProviderInstanceId::try_new("prv_1").unwrap();
    let quota = sample_quota_snapshot();
    let instance = ProviderInstance {
        system_prompt_append: None,
        id: instance_id.clone(),
        driver_kind: DriverKind::Codex,
        label: "Work Account".to_owned(),
        isolated_home_dir: Some("/home/u/.harn/accounts/prv_1".to_owned()),
        quota_availability: QuotaAvailability::Available,
        quota_snapshot: Some(quota.clone()),
        quota_updated_at_ms: Some(1_200),
        created_at_ms: 1_200,
        updated_at_ms: 1_200,
    };
    assert_json_round_trip(&HomeIsolation::Managed);
    assert_json_round_trip(&HomeIsolation::HostDefault);
    assert_json_round_trip(&HomeIsolation::Custom {
        path: "/tmp/custom".to_owned(),
    });
    assert_json_round_trip(&ProviderListInstancesResult {
        instances: vec![instance.clone()],
    });
    for driver_kind in [
        DriverKind::Codex,
        DriverKind::Agy,
        DriverKind::Qwen,
        DriverKind::Cursor,
    ] {
        assert_json_round_trip(&ProviderAddInstanceParams {
            driver_kind,
            label: "Work Account".to_owned(),
            isolation: HomeIsolation::Managed,
        });
        assert_json_round_trip(&ProviderAddInstanceResult {
            instance: ProviderInstance {
                driver_kind,
                ..instance.clone()
            },
        });
    }
    assert_json_round_trip(&ProviderProbeHealthParams {
        instance_id: Some(instance_id.clone()),
        model_id: Some("model-a".into()),
        freshness: ProbeFreshness::ForceRefresh,
    });
    let default_probe: ProviderProbeHealthParams = serde_json::from_value(json!({})).unwrap();
    assert_eq!(default_probe.freshness, ProbeFreshness::CachedOrProbe);
    assert_json_round_trip(&ProviderProbeHealthResult {
        instances: vec![
            ProviderInstanceHealth {
                instance_id: instance_id.clone(),
                driver_kind: DriverKind::Codex,
                label: "Work Account".to_owned(),
                health: ProviderHealthStatus::Healthy {
                    supports_system_prompt_append: None,
                    quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                    tier: None,
                    cli_version: Some("0.174.0".to_owned()),
                    auth: AuthStatus::Authenticated {
                        auth_mode: "chatgpt".to_owned(),
                        plan_type: Some("pro".to_owned()),
                    },
                    models: vec![ModelInfo {
                        id: "gpt-5-codex".to_owned(),
                        display_name: "GPT-5 Codex".to_owned(),
                        is_default: true,
                        reasoning_efforts: ReasoningEffortCatalog::Supported {
                            options: vec![ReasoningEffortOption {
                                id: "high".to_owned(),
                                label: None,
                            }],
                            default: Some("high".to_owned()),
                        },
                    }],
                    allowed_permission_modes: vec![PermissionModeOption {
                        id: "ask".to_owned(),
                        label: "Ask".to_owned(),
                        description: None,
                        is_read_only_hint: Some(false),
                    }],
                    default_permission_mode: Some("own".to_owned()),
                },
            },
            ProviderInstanceHealth {
                instance_id: ProviderInstanceId::try_new("prv_2").unwrap(),
                driver_kind: DriverKind::Agy,
                label: "Missing".to_owned(),
                health: ProviderHealthStatus::Unavailable {
                    error: RpcErrorObject::from_kind(
                        RpcErrorKind::DriverUnavailable {
                            install_hint: Some("install cli".to_owned()),
                        },
                        "missing cli",
                    ),
                },
            },
        ],
    });
    assert_json_round_trip(&ProviderRefreshQuotaParams {
        instance_id: Some(instance_id.clone()),
    });
    assert_json_round_trip(&ProviderRefreshQuotaResult {
        quotas: vec![ProviderQuotaEntry {
            refresh_error: None,
            instance_id,
            driver_kind: DriverKind::Codex,
            quota_availability: QuotaAvailability::Available,
            quota_snapshot: Some(quota),
            updated_at_ms: Some(1_250),
        }],
    });
}

#[test]
fn prompt_attachments_require_variant_specific_fields() {
    for invalid in [
        json!({"kind":"file","id":"a","label":"file","payload":"text"}),
        json!({"kind":"diff_note","id":"a","label":"diff","payload":"text"}),
        json!({"kind":"diff_note","id":"a","label":"diff","payload":"text","file_path":"lib.rs"}),
    ] {
        assert!(serde_json::from_value::<PromptAttachment>(invalid).is_err());
    }
}

#[test]
fn thread_dtos_round_trip() {
    let workspace_id = WorkspaceId::try_new("ws_1").unwrap();
    let instance_id = ProviderInstanceId::try_new("prv_1").unwrap();
    let thread_id = ThreadId::try_new("thr_1").unwrap();
    let turn_id = TurnId::try_new("trn_1").unwrap();
    let approval_id = ApprovalId::try_new("apr_1").unwrap();

    let thread = Thread {
        id: thread_id.clone(),
        workspace_id: workspace_id.clone(),
        parent_thread_id: None,
        provider_instance_id: instance_id.clone(),
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("ask".to_owned()),
        provider_session_id: Some("codex_thr_1".to_owned()),
        title: "Build A1.3".to_owned(),
        status: ThreadStatus::NeedsDecision {
            turn_id: turn_id.clone(),
            approval_id: approval_id.clone(),
        },
        total_input_tokens: 1_200,
        total_output_tokens: 450,
        created_at_ms: 1_300,
        updated_at_ms: 1_350,
    };
    assert_json_round_trip(&ThreadListParams {
        workspace_id: Some(workspace_id.clone()),
    });
    assert_json_round_trip(&ThreadListResult {
        threads: vec![thread.clone()],
    });
    assert_json_round_trip(&ThreadCreateParams {
        workspace_id,
        provider_instance_id: instance_id,
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("ask".to_owned()),
        title: Some("Build A1.3".to_owned()),
    });
    assert_json_round_trip(&ThreadCreateResult { thread });
    assert_json_round_trip(&ThreadSendMessageParams {
        thread_id: thread_id.clone(),
        text: "Run cargo test".to_owned(),
        context: None,
        reasoning_effort: Some("high".to_owned()),
    });
    assert_json_round_trip(&ThreadSendMessageResult {
        turn_id: turn_id.clone(),
        event_seq: EventSeq::new(10),
    });
    assert_json_round_trip(&ThreadCancelTurnParams {
        thread_id: thread_id.clone(),
    });
    assert_json_round_trip(&ThreadCancelTurnResult { ok: true });
    assert_json_round_trip(&ThreadMarkReadParams {
        thread_id: thread_id.clone(),
    });
    assert_json_round_trip(&ThreadMarkReadResult { ok: true });
    assert_json_round_trip(&ThreadResolveApprovalParams {
        thread_id: thread_id.clone(),
        approval_id: approval_id.clone(),
        decision: ApprovalDecision::AllowOnce,
    });
    assert_json_round_trip(&ThreadResolveApprovalResult { ok: true });
    assert_json_round_trip(&ThreadAnswerQuestionParams {
        thread_id: thread_id.clone(),
        approval_id: approval_id.clone(),
        answers: BTreeMap::from([("q1".to_owned(), vec!["yes".to_owned()])]),
    });
    assert_json_round_trip(&ThreadAnswerQuestionResult { ok: true });
    assert_json_round_trip(&ThreadEventsParams {
        thread_id: thread_id.clone(),
        after_seq: Some(EventSeq::new(5)),
        limit: Some(50),
    });
    assert_json_round_trip(&ThreadEventsResult {
        events: vec![ThreadEvent {
            seq: EventSeq::new(6),
            thread_id,
            turn_id: Some(turn_id),
            payload: EventPayload::QuestionAsked(QuestionAskedEvent {
                approval_id,
                tool_call_id: None,
                is_blocking: true,
                questions: vec![QuestionItem {
                    id: "q1".to_owned(),
                    header: Some("Confirm".to_owned()),
                    question: "Proceed?".to_owned(),
                    options: vec![QuestionOption {
                        label: "Yes".to_owned(),
                        description: Some("Continue".to_owned()),
                    }],
                    allow_other: false,
                    is_secret: false,
                }],
            }),
            created_at_ms: 1_400,
        }],
    });
}

#[test]
fn catalog_notifications_preserve_empty_collections_and_explicit_prompt_reset() {
    use harn_protocol::{CatalogChangedNotification, CatalogSnapshotNotification};

    let snapshot = CatalogSnapshotNotification {
        projects: vec![],
        workspaces: vec![],
        threads: vec![],
        provider_instances: vec![],
    };
    assert_json_round_trip(&snapshot);
    assert_eq!(
        serde_json::to_value(snapshot).unwrap(),
        json!({
            "projects": [], "workspaces": [], "threads": [], "provider_instances": []
        })
    );

    let change = CatalogChangedNotification::ProviderSystemPromptUpdated {
        instance_id: ProviderInstanceId::try_new("prv_1").unwrap(),
        system_prompt_append: None,
        updated_at_ms: 42,
    };
    assert_json_round_trip(&change);
    assert_eq!(
        serde_json::to_value(change).unwrap(),
        json!({
            "kind": "provider_system_prompt_updated", "instance_id": "prv_1",
            "system_prompt_append": null, "updated_at_ms": 42
        })
    );
}

#[test]
fn notification_dtos_round_trip() {
    let workspace_id = WorkspaceId::try_new("ws_1").unwrap();
    let instance_id = ProviderInstanceId::try_new("prv_1").unwrap();
    let thread_id = ThreadId::try_new("thr_1").unwrap();
    let turn_id = TurnId::try_new("trn_1").unwrap();
    let quota = sample_quota_snapshot();

    assert_json_round_trip(&EventAppendedNotification {
        seq: EventSeq::new(11),
        thread_id: thread_id.clone(),
        workspace_id: workspace_id.clone(),
        turn_id: Some(turn_id),
        payload: EventPayload::AssistantMessage(AssistantMessageEvent::Completed {
            item_id: "msg_1".to_owned(),
            text: "done".to_owned(),
            phase: Some(AssistantMessagePhase::FinalAnswer),
        }),
        created_at_ms: 1_450,
    });
    assert_json_round_trip(&ThreadStatusChangedNotification {
        thread_id,
        workspace_id,
        status: ThreadStatus::Ready,
    });
    let focus = FocusCounts {
        needs_decision: 1,
        ready: 2,
        error: 3,
    };
    let focus_notif = FocusCountsChangedNotification::from(focus);
    assert_eq!(FocusCounts::from(focus_notif), focus);
    assert_json_round_trip(&focus_notif);
    assert_json_round_trip(&QuotaUpdatedNotification {
        provider_instance_id: instance_id,
        quota_availability: QuotaAvailability::Available,
        quota_snapshot: Some(quota),
        updated_at_ms: Some(1_500),
    });
}

#[test]
fn project_and_workspace_lifecycle_dtos_round_trip() {
    assert_eq!(METHOD_PROJECT_REMOVE, "project.remove");
    assert_eq!(METHOD_WORKSPACE_CREATE, "workspace.create");
    assert_eq!(METHOD_WORKSPACE_REMOVE, "workspace.remove");

    let project_id = ProjectId::try_new("prj_1").unwrap();
    let parent_id = WorkspaceId::try_new("ws_parent").unwrap();
    let child_id = WorkspaceId::try_new("ws_child").unwrap();

    // `project.remove` defaults to RemoveMode::Safe when omitted on the wire.
    let decoded_proj_rm: ProjectRemoveParams =
        serde_json::from_value(json!({"project_id": "prj_1"})).unwrap();
    assert_eq!(
        decoded_proj_rm,
        ProjectRemoveParams {
            project_id: project_id.clone(),
            remove_mode: RemoveMode::Safe,
        }
    );
    assert_json_round_trip(&ProjectRemoveParams {
        project_id: project_id.clone(),
        remove_mode: RemoveMode::Force,
    });
    assert_json_round_trip(&ProjectRemoveResult {
        project_id: project_id.clone(),
        removed_workspace_ids: vec![parent_id.clone(), child_id.clone()],
    });

    // `workspace.create` tagged enum variants and wire shapes.
    let new_wt_params = WorkspaceCreateParams {
        project_id: project_id.clone(),
        name: Some("Auth worktree".to_owned()),
        mode: WorkspaceCreateMode::NewWorktree {
            branch_name: "feat/auth".to_owned(),
            base_ref: Some("main".to_owned()),
            parent_workspace_id: Some(parent_id.clone()),
        },
    };
    let new_wt_json = serde_json::to_value(&new_wt_params).unwrap();
    assert_eq!(
        new_wt_json,
        json!({
            "project_id": "prj_1",
            "name": "Auth worktree",
            "mode": {
                "kind": "new_worktree",
                "branch_name": "feat/auth",
                "base_ref": "main",
                "parent_workspace_id": "ws_parent"
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<WorkspaceCreateParams>(new_wt_json).unwrap(),
        new_wt_params
    );

    let existing_branch_params = WorkspaceCreateParams {
        project_id: project_id.clone(),
        name: None,
        mode: WorkspaceCreateMode::ExistingBranch {
            branch_name: "main".to_owned(),
            base_ref: None,
        },
    };
    let existing_json = serde_json::to_value(&existing_branch_params).unwrap();
    assert_eq!(
        existing_json,
        json!({
            "project_id": "prj_1",
            "mode": {
                "kind": "existing_branch",
                "branch_name": "main"
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<WorkspaceCreateParams>(existing_json).unwrap(),
        existing_branch_params
    );

    assert_json_round_trip(&WorkspaceCreateResult {
        workspace: Workspace {
            id: child_id.clone(),
            project_id,
            parent_workspace_id: Some(parent_id.clone()),
            name: "feat/auth".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/tmp/harn/worktrees/prj_1/feat-auth-ws_child".to_owned(),
            branch_or_change: "feat/auth".to_owned(),
            base_ref: "main".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 1,
            created_at_ms: 1_600,
            updated_at_ms: 1_600,
        },
    });

    // `workspace.remove` defaults to Safe + KeepChildren.
    assert_eq!(
        WorkspaceChildPolicy::default(),
        WorkspaceChildPolicy::KeepChildren
    );
    assert_eq!(
        serde_json::to_value(WorkspaceChildPolicy::KeepChildren).unwrap(),
        json!("keep_children")
    );
    assert_eq!(
        serde_json::to_value(WorkspaceChildPolicy::RemoveChildren).unwrap(),
        json!("remove_children")
    );
    let decoded_ws_rm: WorkspaceRemoveParams =
        serde_json::from_value(json!({"workspace_id": "ws_parent"})).unwrap();
    assert_eq!(
        decoded_ws_rm,
        WorkspaceRemoveParams {
            workspace_id: parent_id.clone(),
            remove_mode: RemoveMode::Safe,
            child_policy: WorkspaceChildPolicy::KeepChildren,
        }
    );
    assert_json_round_trip(&WorkspaceRemoveParams {
        workspace_id: parent_id.clone(),
        remove_mode: RemoveMode::Force,
        child_policy: WorkspaceChildPolicy::RemoveChildren,
    });
    assert_json_round_trip(&WorkspaceRemoveResult {
        removed_workspace_ids: vec![parent_id],
        detached_child_ids: vec![child_id],
    });
}

#[test]
fn diff_and_vcs_snapshot_domain_types_round_trip() {
    assert_eq!(DiffScope::default(), DiffScope::WorkingTree);
    for scope in [DiffScope::WorkingTree, DiffScope::AgainstBase] {
        assert_eq!(DiffScope::from_str(scope.as_str()).unwrap(), scope);
        assert_eq!(scope.to_string(), scope.as_str());
        assert_json_round_trip(&scope);
    }
    assert!(DiffScope::from_str("unknown").is_err());

    assert_eq!(DiffSide::default(), DiffSide::New);
    for side in [DiffSide::Old, DiffSide::New] {
        assert_eq!(DiffSide::from_str(side.as_str()).unwrap(), side);
        assert_eq!(side.to_string(), side.as_str());
        assert_json_round_trip(&side);
    }
    assert!(DiffSide::from_str("both").is_err());

    for status in [
        DiffFileStatus::Added,
        DiffFileStatus::Modified,
        DiffFileStatus::Deleted,
        DiffFileStatus::Renamed,
    ] {
        assert_eq!(DiffFileStatus::from_str(status.as_str()).unwrap(), status);
        assert_eq!(status.to_string(), status.as_str());
        assert_json_round_trip(&status);
    }
    assert!(DiffFileStatus::from_str("copied").is_err());

    for kind in [
        DiffLineKind::Context,
        DiffLineKind::Added,
        DiffLineKind::Deleted,
    ] {
        assert_eq!(DiffLineKind::from_str(kind.as_str()).unwrap(), kind);
        assert_eq!(kind.to_string(), kind.as_str());
        assert_json_round_trip(&kind);
    }
    assert!(DiffLineKind::from_str("changed").is_err());

    let diff = FileDiff {
        status: DiffFileStatus::Renamed,
        old_path: Some("src/old.rs".to_owned()),
        new_path: Some("src/new.rs".to_owned()),
        additions: 1,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: vec![DiffHunk {
            header: "@@ -1,2 +1,2 @@ fn demo()".to_owned(),
            old_start: 1,
            old_count: 2,
            new_start: 1,
            new_count: 2,
            hunk_fingerprint: "v1:0123456789abcdef0123456789abcdef".to_owned(),
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(1),
                    new_line: Some(1),
                    content: "fn demo() {".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Deleted,
                    old_line: Some(2),
                    new_line: None,
                    content: "    old();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(2),
                    content: "    new();".to_owned(),
                },
            ],
        }],
    };
    assert_eq!(diff.display_path(), "src/new.rs");
    assert_json_round_trip(&diff);

    let deleted = FileDiff {
        status: DiffFileStatus::Deleted,
        old_path: Some("gone.txt".to_owned()),
        new_path: None,
        additions: 0,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: Vec::new(),
    };
    assert_eq!(deleted.display_path(), "gone.txt");
    let deleted_json = serde_json::to_value(&deleted).unwrap();
    assert!(deleted_json.get("new_path").is_none());

    let branch_head = VcsHeadRef::Branch {
        name: "feat/diff".to_owned(),
        commit: Some("a".repeat(40)),
    };
    assert_eq!(branch_head.branch(), Some("feat/diff"));
    assert_eq!(branch_head.commit(), Some("a".repeat(40).as_str()));
    assert!(!branch_head.is_detached());
    assert_eq!(
        serde_json::to_value(&branch_head).unwrap(),
        json!({"kind": "branch", "name": "feat/diff", "commit": "a".repeat(40)})
    );
    assert_json_round_trip(&branch_head);

    let unborn_head = VcsHeadRef::Branch {
        name: "main".to_owned(),
        commit: None,
    };
    assert_eq!(unborn_head.commit(), None);
    assert!(
        serde_json::to_value(&unborn_head)
            .unwrap()
            .get("commit")
            .is_none()
    );
    assert_json_round_trip(&unborn_head);

    let detached_head = VcsHeadRef::Detached {
        commit: "b".repeat(40),
    };
    assert_eq!(detached_head.branch(), None);
    assert_eq!(detached_head.commit(), Some("b".repeat(40).as_str()));
    assert!(detached_head.is_detached());
    assert_eq!(
        serde_json::to_value(&detached_head).unwrap(),
        json!({"kind": "detached", "commit": "b".repeat(40)})
    );
    assert_json_round_trip(&detached_head);

    let facts = VcsSnapshotFacts {
        head: branch_head,
        base_ref: "main".to_owned(),
        dirty_files: 2,
        diff_stat: "2 files changed, 10 insertions(+), 3 deletions(-)".to_owned(),
        modified_files: vec!["src/new.rs".to_owned(), "README.md".to_owned()],
    };
    assert_json_round_trip(&facts);
}

#[test]
fn annotation_transitions_cover_every_status_pair() {
    use harn_protocol::AnnotationAnchorChange::{Reanchored, Unchanged};
    use harn_protocol::AnnotationStatus::{Detached, Open, Resolved, Sent};
    use harn_protocol::AnnotationTransitionActor::{Reconcile, UserUpdate};
    use harn_protocol::AnnotationTransitionError::{DaemonManagedStatus, NotPermitted};

    let statuses = [Open, Sent, Detached, Resolved];
    for from in statuses {
        for to in statuses {
            for change in [Unchanged, Reanchored] {
                let user_result = if from == to
                    || to == Resolved
                    || (from, to) == (Resolved, Open)
                    || (from, to, change) == (Detached, Open, Reanchored)
                {
                    Ok(())
                } else if matches!(to, Sent | Detached) {
                    Err(DaemonManagedStatus { target: to })
                } else {
                    Err(NotPermitted { from, to })
                };
                assert_eq!(
                    from.validate_transition(to, UserUpdate, change),
                    user_result,
                    "user update {from} -> {to} ({change:?})"
                );
                let reconcile_result = if (from, to) == (Open, Detached) {
                    Ok(())
                } else {
                    Err(NotPermitted { from, to })
                };
                assert_eq!(
                    from.validate_transition(to, Reconcile, change),
                    reconcile_result,
                    "reconcile {from} -> {to} ({change:?})"
                );
            }
        }
    }
}

#[test]
fn workspace_diff_and_annotation_rpc_dtos_round_trip() {
    assert_eq!(METHOD_WORKSPACE_DIFF, "workspace.diff");
    assert_eq!(METHOD_ANNOTATION_LIST, "annotation.list");
    assert_eq!(METHOD_ANNOTATION_CREATE, "annotation.create");
    assert_eq!(METHOD_ANNOTATION_UPDATE, "annotation.update");
    assert_eq!(METHOD_ANNOTATION_DELETE, "annotation.delete");
    assert_eq!(METHOD_ANNOTATION_SEND_BATCH, "annotation.send_batch");

    assert_eq!(AnnotationStatus::default(), AnnotationStatus::Open);
    for status in [
        AnnotationStatus::Open,
        AnnotationStatus::Sent,
        AnnotationStatus::Detached,
        AnnotationStatus::Resolved,
    ] {
        assert_eq!(AnnotationStatus::from_str(status.as_str()).unwrap(), status);
        assert_eq!(status.to_string(), status.as_str());
        assert_json_round_trip(&status);
    }
    assert!(AnnotationStatus::from_str("archived").is_err());

    let ws_id = WorkspaceId::try_new("ws_diff").unwrap();
    let ann_id = AnnotationId::try_new("ann_01").unwrap();
    let thread_id = ThreadId::try_new("thr_01").unwrap();
    let turn_id = TurnId::try_new("trn_01").unwrap();

    // `workspace.diff` defaults `scope` to `working_tree` and `detail` to `full`.
    let diff_params: WorkspaceDiffParams =
        serde_json::from_value(json!({"workspace_id": "ws_diff"})).unwrap();
    assert_eq!(diff_params.scope, DiffScope::WorkingTree);
    assert_eq!(diff_params.detail, DiffDetail::Full);
    for detail in [DiffDetail::Full, DiffDetail::Summary] {
        assert_eq!(DiffDetail::from_str(detail.as_str()).unwrap(), detail);
        assert_eq!(detail.to_string(), detail.as_str());
        assert_json_round_trip(&detail);
    }
    assert!(DiffDetail::from_str("compact").is_err());
    assert_json_round_trip(&WorkspaceDiffParams {
        workspace_id: ws_id.clone(),
        scope: DiffScope::AgainstBase,
        detail: DiffDetail::Summary,
    });
    assert_json_round_trip(&WorkspaceDiffResult {
        workspace_id: ws_id.clone(),
        scope: DiffScope::AgainstBase,
        detail: DiffDetail::Summary,
        base_ref: "main".to_owned(),
        files: Vec::new(),
        total_additions: 0,
        total_deletions: 0,
        is_truncated: false,
    });

    // `annotation.create` defaults `side = new` and `scope = working_tree`.
    let create_params: AnnotationCreateParams = serde_json::from_value(json!({
        "workspace_id": "ws_diff",
        "file_path": "src/lib.rs",
        "start_line": 10,
        "end_line": 12,
        "body_md": "Handle empty input"
    }))
    .unwrap();
    assert_eq!(create_params.side, DiffSide::New);
    assert_eq!(create_params.scope, DiffScope::WorkingTree);
    assert_eq!(create_params.hunk_fingerprint, None);

    let annotation = DiffAnnotation {
        id: ann_id.clone(),
        workspace_id: ws_id.clone(),
        file_path: "src/lib.rs".to_owned(),
        side: DiffSide::Old,
        scope: DiffScope::AgainstBase,
        start_line: 40,
        end_line: 42,
        hunk_fingerprint: "v1:0123456789abcdef0123456789abcdef".to_owned(),
        body_md: "Restore null check".to_owned(),
        status: AnnotationStatus::Open,
        sent_thread_id: None,
        sent_turn_id: None,
        anchor: Some(AnnotationAnchorSnapshot {
            target_lines: vec!["if ptr.is_null() { return; }".to_owned()],
            before_context: vec!["fn check(ptr: *const u8) {".to_owned()],
            after_context: vec!["}".to_owned()],
        }),
        created_at_ms: 1_700,
        updated_at_ms: 1_700,
    };
    assert_json_round_trip(&PromptContext {
        body_text: "Address this note".to_owned(),
        attachments: vec![PromptAttachment::DiffNote {
            id: "ann:ann_diff_1".to_owned(),
            label: "lib.rs:L40-L42 (old)".to_owned(),
            payload: "Restore null check".to_owned(),
            file_path: "src/lib.rs".to_owned(),
            diff_note: DiffNoteAttachmentRef {
                annotation_id: ann_id.clone(),
                scope: DiffScope::AgainstBase,
                side: DiffSide::Old,
                start_line: 40,
                end_line: 42,
                hunk_fingerprint: "v1:0123456789abcdef0123456789abcdef".to_owned(),
                origin: DiffNoteAttachmentOrigin::Batch,
                anchor: annotation.anchor.clone(),
            },
        }],
    });
    assert_json_round_trip(&AnnotationCreateResult {
        annotation: annotation.clone(),
    });
    let default_ann_list: AnnotationListParams =
        serde_json::from_value(json!({"workspace_id": "ws_diff"})).unwrap();
    assert_eq!(default_ann_list.reconcile, AnnotationReconcileMode::Live);
    assert_json_round_trip(&AnnotationListParams {
        workspace_id: ws_id.clone(),
        status: Some(AnnotationStatus::Open),
        file_path: Some("src/lib.rs".to_owned()),
        reconcile: AnnotationReconcileMode::Skip,
    });
    assert_json_round_trip(&AnnotationListResult {
        annotations: vec![annotation.clone()],
    });
    assert_json_round_trip(&AnnotationUpdateParams {
        annotation_id: ann_id.clone(),
        body_md: Some("Updated note".to_owned()),
        status: Some(AnnotationStatus::Resolved),
        start_line: Some(41),
        end_line: Some(43),
        hunk_fingerprint: Some("v1:fedcba9876543210fedcba9876543210".to_owned()),
    });
    assert_json_round_trip(&AnnotationUpdateResult {
        annotation: annotation.clone(),
    });
    assert_json_round_trip(&AnnotationDeleteParams {
        annotation_id: ann_id.clone(),
    });
    assert_json_round_trip(&AnnotationDeleteResult { ok: true });
    assert_json_round_trip(&AnnotationSendBatchParams {
        workspace_id: ws_id,
        annotation_ids: vec![ann_id],
        target_thread_id: thread_id,
        extra_note: Some("Please run tests after fixing.".to_owned()),
    });
    assert_json_round_trip(&AnnotationSendBatchResult {
        turn_id,
        event_seq: EventSeq::new(42),
        sent_count: 1,
        annotations: vec![annotation],
    });
}

#[test]
fn event_payload_all_variants_round_trip_wire_and_store_split() {
    let thread_id = ThreadId::try_new("thr_ev_1").unwrap();
    let workspace_id = WorkspaceId::try_new("ws_ev_1").unwrap();
    let turn_id = TurnId::try_new("trn_ev_1").unwrap();
    let approval_id = ApprovalId::try_new("apr_ev_1").unwrap();

    let cases: Vec<(EventKind, bool, EventPayload)> = vec![
        (
            EventKind::UserMessage,
            false,
            EventPayload::UserMessage(UserMessageEvent {
                text: "hello".to_owned(),
                context: Some(PromptContext {
                    body_text: "hello".to_owned(),
                    attachments: vec![],
                }),
            }),
        ),
        (
            EventKind::AssistantMessage,
            true,
            EventPayload::AssistantMessage(AssistantMessageEvent::Delta {
                item_id: "msg_1".to_owned(),
                delta: "hel".to_owned(),
                phase: Some(AssistantMessagePhase::Commentary),
            }),
        ),
        (
            EventKind::AssistantMessage,
            false,
            EventPayload::AssistantMessage(AssistantMessageEvent::Completed {
                item_id: "msg_1".to_owned(),
                text: "hello".to_owned(),
                phase: Some(AssistantMessagePhase::FinalAnswer),
            }),
        ),
        (
            EventKind::Reasoning,
            true,
            EventPayload::Reasoning(ReasoningEvent::Delta {
                item_id: "rsn_1".to_owned(),
                summary_index: 0,
                delta: "thinking".to_owned(),
            }),
        ),
        (
            EventKind::Reasoning,
            false,
            EventPayload::Reasoning(ReasoningEvent::Completed {
                item_id: "rsn_1".to_owned(),
                summary_parts: vec!["step 1".to_owned()],
            }),
        ),
        (
            EventKind::PlanUpdated,
            false,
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
            false,
            EventPayload::AgentActivity(AgentActivityEvent {
                activity_id: "act_1".to_owned(),
                activity: AgentActivity::ContextCompaction {
                    phase: ContextCompactionPhase::Active,
                },
            }),
        ),
        (
            EventKind::AgentActivity,
            false,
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
            false,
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
            true,
            EventPayload::ToolResult(ToolResultEvent::Delta {
                tool_call_id: "tc_1".to_owned(),
                delta: "ok\n".to_owned(),
            }),
        ),
        (
            EventKind::ToolResult,
            false,
            EventPayload::ToolResult(ToolResultEvent::Completed {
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
                    mode: "own".to_owned(),
                })),
            }),
        ),
        (
            EventKind::ApprovalRequested,
            false,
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
                    mode: "own".to_owned(),
                    trigger: Some("destructive".to_owned()),
                    rationale: None,
                }),
            }),
        ),
        (
            EventKind::ApprovalResolved,
            false,
            EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                approval_id: approval_id.clone(),
                resolution: ApprovalResolution::User {
                    decision: ApprovalDecision::AllowOnce,
                },
            }),
        ),
        (
            EventKind::ApprovalResolved,
            false,
            EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                approval_id: approval_id.clone(),
                resolution: ApprovalResolution::Provider,
            }),
        ),
        (
            EventKind::QuestionAsked,
            false,
            EventPayload::QuestionAsked(QuestionAskedEvent {
                approval_id: approval_id.clone(),
                tool_call_id: Some("tc_q".to_owned()),
                is_blocking: true,
                questions: vec![QuestionItem {
                    id: "q1".to_owned(),
                    header: None,
                    question: "Continue?".to_owned(),
                    options: vec![],
                    allow_other: true,
                    is_secret: false,
                }],
            }),
        ),
        (
            EventKind::QuestionAnswered,
            false,
            EventPayload::QuestionAnswered(QuestionAnsweredEvent {
                approval_id: approval_id.clone(),
                answers: BTreeMap::from([("q1".to_owned(), vec!["yes".to_owned()])]),
            }),
        ),
        (
            EventKind::TurnStarted,
            false,
            EventPayload::TurnStarted(TurnStartedEvent {
                turn_id: turn_id.clone(),
            }),
        ),
        (
            EventKind::TurnCompleted,
            false,
            EventPayload::TurnCompleted(TurnCompletedEvent {
                turn_id: turn_id.clone(),
                duration_ms: Some(1_234),
            }),
        ),
        (
            EventKind::TurnCancelled,
            false,
            EventPayload::TurnCancelled(TurnCancelledEvent {
                turn_id: turn_id.clone(),
                duration_ms: None,
            }),
        ),
        (
            EventKind::HandoffIn,
            false,
            EventPayload::HandoffIn(HandoffInEvent {
                source_thread_title: Some("Original".to_owned()),
                snapshot_path: Some("/tmp/snap.md".to_owned()),
                downgraded_permission_mode: Some("ask".to_owned()),
                summary: Some("Handed off".to_owned()),
            }),
        ),
        (
            EventKind::UsageReported,
            false,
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
            false,
            EventPayload::Error(ErrorEvent {
                code: "rate_limited".to_owned(),
                message: "quota exceeded".to_owned(),
                transient: false,
                additional_details: Some("retry later".to_owned()),
                reset_at_ms: Some(1_764_800_000_000),
                limit_mb: Some(4096),
                install_hint: Some("login again".to_owned()),
            }),
        ),
    ];

    for (idx, (expected_kind, expected_delta, payload)) in cases.into_iter().enumerate() {
        let idx = i64::try_from(idx).unwrap();
        assert_eq!(payload.kind(), expected_kind);
        assert_eq!(payload.is_delta(), expected_delta);

        // Direct EventPayload wire round-trip
        let wire_val = serde_json::to_value(&payload).unwrap();
        assert_eq!(wire_val["kind"], json!(expected_kind.as_str()));
        assert!(wire_val.get("payload").is_some());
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
}
