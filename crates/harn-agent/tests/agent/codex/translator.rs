//! Codex translator state-machine edge cases, server-request correlation, and error classification tests.

use std::collections::BTreeMap;
use std::path::Path;

use harn_agent::codex::{
    CodexInboundFrame, CodexOutboundFrame, CodexPermissionMode, CodexTranslator, CodexWireId,
    PendingClientRequest, ThreadPersistence, approval_id_for_server_request,
    build_thread_resume_request, build_thread_start_request, outbound_frame_to_value,
};
use harn_agent::{DriverError, DriverEvent, TurnFailureKind};
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalOptionKind, RPC_CODE_METHOD_NOT_FOUND, TurnId,
};
use serde_json::{Value, json};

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
fn replays_mcp_tool_call_without_item_and_honors_only_advertised_scopes() {
    use ApprovalOptionKind::{AllowAlways, AllowOnce, AllowSession, CancelTurn, DenyOnce};

    let mut translator = CodexTranslator::new();
    translator
        .feed_inbound_line(r#"{"method":"turn/started","params":{"turn":{"id":"t1"}}}"#)
        .unwrap();
    let mut request = json!({
        "method": "mcpServer/elicitation/request", "id": 0,
        "params": {
            "threadId": "thr", "turnId": "t1", "environmentId": null,
            "serverName": "harn_workers", "mode": "form",
            "_meta": {
                "codex_approval_kind": "mcp_tool_call", "tool_name": "worker_cancel",
                "tool_params": {"run_id":"run_1_1"}, "persist": ["session", "always"]
            },
            "message": "Cancel the worker?",
            "requestedSchema": {"type":"object", "properties":{}}
        }
    });
    let events = translator.feed_inbound_line(&request.to_string()).unwrap();
    let [
        DriverEvent::ApprovalRequested {
            approval_id,
            tool_call_id: None,
            options,
            action: ApprovalAction::ToolCall {
                title, raw_input, ..
            },
            ..
        },
    ] = events.as_slice()
    else {
        panic!("expected an unlinked MCP tool approval: {events:?}")
    };
    assert!(
        title.contains("harn_workers")
            && title.contains("worker_cancel")
            && title.contains("Cancel the worker?")
    );
    assert_eq!(*raw_input, Some(json!({"run_id": "run_1_1"})));
    assert_eq!(
        options.iter().map(|option| option.kind).collect::<Vec<_>>(),
        [AllowOnce, AllowSession, AllowAlways, DenyOnce, CancelTurn]
    );
    for (option, expected) in options.iter().zip([
        json!({"action":"accept","content":{}}),
        json!({"action":"accept","content":{},"_meta":{"persist":"session"}}),
        json!({"action":"accept","content":{},"_meta":{"persist":"always"}}),
        json!({"action":"decline","content":null}),
        json!({"action":"cancel","content":null}),
    ]) {
        let decision = ApprovalDecision::SelectOption {
            option_id: option.option_id.clone(),
        };
        let frame = translator
            .encode_approval_response(approval_id, &decision)
            .unwrap();
        assert_eq!(
            outbound_frame_to_value(&frame).unwrap(),
            json!({"id":0, "result":expected})
        );
    }

    request["params"]["turnId"] = Value::Null;
    for (id, persist, allowed) in [
        (1, json!("always"), AllowAlways),
        (2, json!(["session"]), AllowSession),
    ] {
        request["id"] = json!(id);
        request["params"]["_meta"]["persist"] = persist;
        let events = translator.feed_inbound_line(&request.to_string()).unwrap();
        let [
            DriverEvent::ApprovalRequested {
                approval_id,
                options,
                turn_id,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("expected scoped approval")
        };
        assert_eq!(turn_id.as_str(), "t1");
        assert_eq!(
            options.iter().map(|option| option.kind).collect::<Vec<_>>(),
            [AllowOnce, allowed, DenyOnce, CancelTurn]
        );
        let invalid = if allowed == AllowAlways {
            ApprovalDecision::AllowSession
        } else {
            ApprovalDecision::SelectOption {
                option_id: "accept_always".into(),
            }
        };
        assert!(matches!(
            translator.encode_approval_response(approval_id, &invalid),
            Err(DriverError::InvalidApproval { .. })
        ));
    }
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
