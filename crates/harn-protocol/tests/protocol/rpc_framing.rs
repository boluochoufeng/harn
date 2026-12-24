//! JSON-RPC 2.0 error codes, envelope validation, and NDJSON framing limit tests.

use harn_protocol::{
    AnnotationId, JSONRPC_VERSION, MAX_FRAME_BYTES, ProtocolError, RPC_CODE_ANNOTATION_DETACHED,
    RPC_CODE_BRANCH_IN_USE, RPC_CODE_CGROUP_OOM, RPC_CODE_DAEMON_BUSY, RPC_CODE_DIRTY_WORKSPACE,
    RPC_CODE_DRIVER_UNAVAILABLE, RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_INVALID_REQUEST, RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_METHOD_NOT_FOUND,
    RPC_CODE_NOT_FOUND, RPC_CODE_PARSE_ERROR, RPC_CODE_RATE_LIMITED, RPC_CODE_SSH_BOOTSTRAP_FAILED,
    RequestId, RpcErrorData, RpcErrorKind, RpcErrorObject, RpcFrame, RpcNotification, RpcRequest,
    RpcResponse, WorkspaceId, decode_frame, encode_frame, encode_ndjson_line,
};
use serde_json::{Value, json};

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
        &RpcErrorKind::DaemonBusy {
            active_turns: 2,
            active_operations: 3,
        },
        RPC_CODE_DAEMON_BUSY,
        -32003,
        &json!({"kind": "daemon_busy", "active_turns": 2, "active_operations": 3}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::DirtyWorkspace {
            dirty_files: 3,
            dirty_workspace_ids: Vec::new(),
        },
        RPC_CODE_DIRTY_WORKSPACE,
        -32010,
        &json!({"kind": "dirty_workspace", "dirty_files": 3}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::DirtyWorkspace {
            dirty_files: 1,
            dirty_workspace_ids: vec![WorkspaceId::try_new("ws_child_1").unwrap()],
        },
        RPC_CODE_DIRTY_WORKSPACE,
        -32010,
        &json!({
            "kind": "dirty_workspace",
            "dirty_files": 1,
            "dirty_workspace_ids": ["ws_child_1"]
        }),
    );
    assert_rpc_error_case(
        &RpcErrorKind::WorkspacesChanged {
            actual_workspace_ids: vec![WorkspaceId::try_new("ws_current").unwrap()],
        },
        harn_protocol::RPC_CODE_WORKSPACES_CHANGED,
        -32013,
        &json!({"kind": "workspaces_changed", "actual_workspace_ids": ["ws_current"]}),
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
        &RpcErrorKind::AnnotationConflict {
            annotation_ids: vec![AnnotationId::try_new("ann_1").unwrap()],
        },
        harn_protocol::RPC_CODE_ANNOTATION_CONFLICT,
        -32014,
        &json!({"kind": "annotation_conflict", "annotation_ids": ["ann_1"]}),
    );
    assert_rpc_error_case(
        &RpcErrorKind::AnchorMismatch,
        harn_protocol::RPC_CODE_ANCHOR_MISMATCH,
        -32015,
        &json!({"kind":"anchor_mismatch"}),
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
                dirty_workspace_ids: Vec::new(),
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
