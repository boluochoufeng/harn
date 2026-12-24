//! Exercises scoped bridge admission, session revocation and the real stdio subprocess.

use super::*;
use futures_util::{SinkExt as _, StreamExt as _};
use harn_agent::{WORKER_BRIDGE_BOOTSTRAP_ENV, WorkerBridgeSpec};
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio_tungstenite::{connect_async, tungstenite::Message};

fn spec(driver: &ScriptedFakeDriver, parent: &Thread) -> WorkerBridgeSpec {
    driver
        .telemetry()
        .start_specs
        .lock()
        .expect("telemetry lock poisoned")
        .iter()
        .rev()
        .find(|s| s.thread_id == parent.id)
        .expect("parent launch recorded before inspecting the spec")
        .worker_bridge
        .clone()
        .expect("root agents receive worker tools")
}

const METHOD_WORKER_BRIDGE_HELLO: &str = "internal.worker_bridge_hello";

fn bridge_hello(token: &str) -> Value {
    json!({
        "protocol_version": PROTOCOL_VERSION,
        "bootstrap_token": token,
    })
}

async fn connect(server: &DaemonServer, token: &str) -> RpcClient {
    let mut client = RpcClient::open(server.socket_path()).await;
    let result: Value = client
        .call(METHOD_WORKER_BRIDGE_HELLO, Some(bridge_hello(token)))
        .await;
    assert_eq!(result, json!({}));
    client
}

async fn rejected(server: &DaemonServer, method: &str, params: Value) {
    let mut client = RpcClient::open(server.socket_path()).await;
    let token = params
        .get("bootstrap_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let error = client.call_err(method, Some(&params)).await;
    assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
    if let Some(token) = token {
        assert!(!error.message.contains(&token));
    }
    assert!(client.next_notification_or_eof().await.is_none());
}

#[tokio::test]
async fn pending_hello_is_unix_only_and_cannot_dispatch_until_installation() {
    let temp = ShortTempDir::new("early");
    let config = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_ws_listen("127.0.0.1:0".parse().unwrap())
        .unwrap();
    let (server, driver, mut client, parent) = setup_with_config(&temp, config).await;
    let (entered, release) = driver.pause_next_start();
    let (sent, mut bridge) = tokio::join!(
        send_message(&mut client, &parent.id, "wait_complete"),
        async {
            time::timeout(CHECKPOINT_TIMEOUT, entered.notified())
                .await
                .unwrap();
            let spec = spec(&driver, &parent);
            assert_eq!(spec.command, std::env::current_exe().unwrap());
            assert_eq!(
                spec.args,
                [
                    "mcp-worker-bridge",
                    "--socket",
                    server.socket_path().to_str().unwrap(),
                    "--thread-id",
                    parent.id.as_str()
                ]
            );
            let token = &spec.bootstrap_token;
            let (mut ws, _) = connect_async(format!("ws://{}/ws", server.ws_local_addr().unwrap()))
                .await
                .unwrap();
            let frame = RpcRequest::new(
                1_i64.into(),
                METHOD_WORKER_BRIDGE_HELLO,
                Some(bridge_hello(token)),
            );
            ws.send(Message::Text(encode_frame(&frame.into()).unwrap().into()))
                .await
                .unwrap();
            let response = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(
                matches!(decode_frame(&response).unwrap(), RpcFrame::Response(RpcResponse::Err { error, .. }) if error.code == RPC_CODE_INVALID_REQUEST)
            );
            rejected(
                &server,
                METHOD_SYSTEM_HELLO,
                json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "client_kind": "cli",
                    "bootstrap_token": token,
                }),
            )
            .await;
            rejected(
                &server,
                METHOD_SYSTEM_HELLO,
                json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "client_kind": "worker_bridge",
                    "bootstrap_token": token,
                }),
            )
            .await;
            rejected(
                &server,
                METHOD_WORKER_BRIDGE_HELLO,
                json!({
                    "protocol_version": PROTOCOL_VERSION + 1,
                    "bootstrap_token": token,
                }),
            )
            .await;
            rejected(&server, METHOD_WORKER_BRIDGE_HELLO, bridge_hello("")).await;
            rejected(
                &server,
                METHOD_WORKER_BRIDGE_HELLO,
                json!({
                    "protocol_version": PROTOCOL_VERSION,
                }),
            )
            .await;
            rejected(
                &server,
                METHOD_WORKER_BRIDGE_HELLO,
                json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "bootstrap_token": token,
                    "extra": true,
                }),
            )
            .await;
            let mut bridge = connect(&server, token).await;
            rejected(&server, METHOD_WORKER_BRIDGE_HELLO, bridge_hello(token)).await;
            bridge
                .call_err(METHOD_WORKER_LIST_TARGETS, None::<()>)
                .await;
            bridge
                .call_err(
                    METHOD_WORKER_DISPATCH,
                    Some(request(&parent, WorkerWakeMode::Auto, &["early"])),
                )
                .await;
            release.notify_one();
            bridge
        }
    );
    assert_eq!(
        bridge
            .call_err(METHOD_SYSTEM_SHUTDOWN, None::<()>)
            .await
            .code,
        RPC_CODE_INVALID_REQUEST
    );
    let targets: WorkerListTargetsResult =
        bridge.call(METHOD_WORKER_LIST_TARGETS, None::<()>).await;
    assert_eq!(targets.targets.len(), 1);
    let mut params = request(&parent, WorkerWakeMode::Auto, &["review"]);
    params.idempotency_key = Some("per-turn".into());
    let batch = dispatch(&mut bridge, &params).await;
    assert_eq!(
        batch.origin,
        DispatchOrigin::AgentTurn {
            source_turn_id: sent.turn_id
        }
    );
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Idle).await;
    assert!(
        driver
            .telemetry()
            .start_specs
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.thread_id == *child(&batch, 0) && s.worker_bridge.is_none())
    );
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let later = send_message(&mut client, &parent.id, "wait_complete").await;
    let distinct = dispatch(&mut bridge, &params).await;
    assert_ne!(distinct.batch_id, batch.batch_id);
    assert_eq!(
        distinct.origin,
        DispatchOrigin::AgentTurn {
            source_turn_id: later.turn_id
        }
    );
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_start_revokes_unredeemed_pending_token() {
    let temp = ShortTempDir::new("failedstart");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let (entered, release) = driver.pause_next_start();
    let (_, token) = tokio::join!(
        client.call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: parent.id.clone(),
                text: "failed launch".into(),
                context: None,
                reasoning_effort: None,
            })
        ),
        async {
            time::timeout(CHECKPOINT_TIMEOUT, entered.notified())
                .await
                .unwrap();
            let token = spec(&driver, &parent).bootstrap_token;
            driver
                .telemetry()
                .fail_next_start
                .store(true, Ordering::SeqCst);
            release.notify_one();
            token
        }
    );
    rejected(&server, METHOD_WORKER_BRIDGE_HELLO, bridge_hello(&token)).await;
    server.shutdown().await.unwrap();
}

async fn assert_mutations_blocked(bridge: &mut RpcClient, parent: &Thread, run: &WorkerRunId) {
    let params = request(parent, WorkerWakeMode::Auto, &["blocked"]);
    assert_eq!(
        bridge
            .call_err(METHOD_WORKER_DISPATCH, Some(params))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    let cancel = WorkerCancelParams {
        parent_thread_id: parent.id.clone(),
        run_id: run.clone(),
    };
    assert_eq!(
        bridge
            .call_err(METHOD_WORKER_CANCEL, Some(cancel))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
}

#[tokio::test]
async fn cancellation_blocks_mutations_until_the_next_turn_on_the_same_bridge() {
    let temp = ShortTempDir::new("warm");
    let (server, driver, mut client, parent) = setup(&temp).await;
    send_message(&mut client, &parent.id, "delayed_cancel").await;
    let mut bridge = connect(&server, &spec(&driver, &parent).bootstrap_token).await;
    let batch = dispatch(
        &mut bridge,
        &request(&parent, WorkerWakeMode::Auto, &["wait_cancel"]),
    )
    .await;
    let run = &batch.runs[0].run_id;
    let _: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: parent.id.clone(),
            }),
        )
        .await;
    assert_mutations_blocked(&mut bridge, &parent, run).await;
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert_mutations_blocked(&mut bridge, &parent, run).await;

    let next = send_message(&mut client, &parent.id, "wait_complete").await;
    assert_eq!(
        driver
            .telemetry()
            .start_specs
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.thread_id == parent.id)
            .count(),
        1
    );
    let cancelled: WorkerCancelResult = bridge
        .call(
            METHOD_WORKER_CANCEL,
            Some(WorkerCancelParams {
                parent_thread_id: parent.id.clone(),
                run_id: run.clone(),
            }),
        )
        .await;
    assert_eq!(cancelled.run.run_id, *run);
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Idle).await;
    let fresh = dispatch(
        &mut bridge,
        &request(&parent, WorkerWakeMode::Auto, &["review"]),
    )
    .await;
    assert_eq!(
        fresh.origin,
        DispatchOrigin::AgentTurn {
            source_turn_id: next.turn_id
        }
    );
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn bridge_allowlist_parent_binding_manual_isolation_and_stop_all() {
    let temp = ShortTempDir::new("allow");
    let (server, driver, mut client, parent) = setup(&temp).await;
    send_message(&mut client, &parent.id, "delayed_cancel").await;
    let mut bridge = connect(&server, &spec(&driver, &parent).bootstrap_token).await;
    for method in [
        METHOD_SYSTEM_HELLO,
        METHOD_WORKER_BRIDGE_HELLO,
        METHOD_SYSTEM_SUBSCRIBE_EVENTS,
        METHOD_THREAD_RESOLVE_APPROVAL,
        METHOD_THREAD_SEND_MESSAGE,
        METHOD_WORKER_WAKE_NOW,
        METHOD_WORKER_STOP_ALL,
        METHOD_PROVIDER_UPDATE_INSTANCE,
        METHOD_SYSTEM_STATUS,
    ] {
        assert_eq!(
            bridge.call_err(method, None::<()>).await.code,
            RPC_CODE_INVALID_REQUEST,
            "{method}"
        );
    }
    assert_eq!(
        client
            .call_err(METHOD_WORKER_BRIDGE_HELLO, Some(bridge_hello("ignored")))
            .await
            .code,
        RPC_CODE_INVALID_REQUEST
    );
    let manual = request(&parent, WorkerWakeMode::Manual, &["wait_cancel"]);
    assert_eq!(
        bridge
            .call_err(METHOD_WORKER_DISPATCH, Some(&manual))
            .await
            .code,
        RPC_CODE_INVALID_PARAMS
    );
    let manual = dispatch(&mut client, &manual).await;
    let mut auto = request(&parent, WorkerWakeMode::Auto, &["review"]);
    auto.parent_thread_id = child(&manual, 0).clone();
    assert_eq!(
        bridge
            .call_err(METHOD_WORKER_DISPATCH, Some(&auto))
            .await
            .code,
        RPC_CODE_INVALID_PARAMS
    );
    for method in [METHOD_WORKER_STATUS, METHOD_WORKER_CANCEL] {
        assert_eq!(
            bridge
                .call_err(
                    method,
                    Some(
                        json!({"parent_thread_id":child(&manual,0),"run_id":manual.runs[0].run_id})
                    )
                )
                .await
                .code,
            RPC_CODE_INVALID_PARAMS
        );
    }
    let hidden = bridge
        .call_err(
            METHOD_WORKER_STATUS,
            Some(json!({"parent_thread_id":parent.id,"batch_id":manual.batch_id})),
        )
        .await;
    assert_eq!(hidden.code, RPC_CODE_NOT_FOUND);
    assert_eq!(
        bridge
            .call_err(
                METHOD_WORKER_CANCEL,
                Some(json!({"parent_thread_id":parent.id,"run_id":manual.runs[0].run_id}))
            )
            .await
            .code,
        RPC_CODE_NOT_FOUND
    );
    let stopped: WorkerStopAllResult = client
        .call(
            METHOD_WORKER_STOP_ALL,
            Some(WorkerStopAllParams {
                parent_thread_id: parent.id.clone(),
            }),
        )
        .await;
    assert_eq!(stopped.run_ids, [manual.runs[0].run_id.clone()]);
    assert_mutations_blocked(&mut bridge, &parent, &manual.runs[0].run_id).await;
    driver.telemetry().finish.notify_one();
    let idle = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert!(!idle.hold_auto_wake);
    assert_mutations_blocked(&mut bridge, &parent, &manual.runs[0].run_id).await;

    send_message(&mut client, &parent.id, "wait_cancel").await;
    let batch = dispatch(
        &mut bridge,
        &request(&parent, WorkerWakeMode::Auto, &["wait_cancel"]),
    )
    .await;
    let _: WorkerStopAllResult = client
        .call(
            METHOD_WORKER_STOP_ALL,
            Some(WorkerStopAllParams {
                parent_thread_id: parent.id.clone(),
            }),
        )
        .await;
    let held = wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    assert!(held.hold_auto_wake);
    wait_status(&mut client, &parent, child(&batch, 0), ThreadStatus::Idle).await;
    send_message(&mut client, &parent.id, "wait_complete").await;
    auto.parent_thread_id = parent.id.clone();
    let review = dispatch(&mut bridge, &auto).await;
    wait_status(&mut client, &parent, child(&review, 0), ThreadStatus::Idle).await;
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Idle).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_replacement_and_removal_revoke_live_connections() {
    let temp = ShortTempDir::new("stale");
    let (server, driver, mut client, parent) = setup(&temp).await;
    send_message(&mut client, &parent.id, "first").await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let old = spec(&driver, &parent);
    let mut bridge = connect(&server, &old.bootstrap_token).await;
    let auto = request(&parent, WorkerWakeMode::Auto, &["review"]);
    assert_eq!(
        bridge
            .call_err(METHOD_WORKER_DISPATCH, Some(&auto))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    driver
        .telemetry()
        .fail_next_send
        .store(true, Ordering::SeqCst);
    send_message(&mut client, &parent.id, "retry").await;
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let next = spec(&driver, &parent);
    assert!(next.bootstrap_token != old.bootstrap_token);
    bridge
        .call_err(METHOD_WORKER_LIST_TARGETS, None::<()>)
        .await;
    let mut replacement = connect(&server, &next.bootstrap_token).await;
    let _: WorkerListTargetsResult = replacement
        .call(METHOD_WORKER_LIST_TARGETS, None::<()>)
        .await;
    let project_id = server
        .store()
        .get_workspace(&parent.workspace_id)
        .await
        .unwrap()
        .unwrap()
        .project_id;
    let _: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id,
                expected_workspace_ids: vec![parent.workspace_id],
                remove_mode: RemoveMode::Force,
            }),
        )
        .await;
    replacement
        .call_err(METHOD_WORKER_LIST_TARGETS, None::<()>)
        .await;
    server.shutdown().await.unwrap();
}

struct Mcp {
    stdin: ChildStdin,
    stdout: BoundedLineReader<BufReader<ChildStdout>>,
    id: i64,
}

impl Mcp {
    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let frame = RpcRequest::new(self.id.into(), method, Some(params));
        self.stdin
            .write_all(
                encode_ndjson_line(&frame.into())
                    .expect("test MCP request is valid")
                    .as_bytes(),
            )
            .await
            .expect("bridge accepts requests until EOF");
        let line = time::timeout(CHECKPOINT_TIMEOUT, self.stdout.next_line())
            .await
            .expect("bridge responds before the checkpoint deadline")
            .expect("MCP responses fit the frame limit")
            .expect("bridge stays connected across requests");
        let response: Value =
            serde_json::from_str(&line).expect("stdout contains only JSON-RPC frames");
        assert_eq!(response["id"], self.id);
        assert_eq!(response["jsonrpc"], "2.0");
        response
    }

    async fn tool(&mut self, name: &str, args: Value) -> Value {
        let response = self
            .request("tools/call", json!({"name":name,"arguments":args}))
            .await;
        tool_result(&response)
    }
}

fn tool_result(response: &Value) -> Value {
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{response}");
    assert_eq!(result["content"][0]["type"], "text");
    serde_json::from_str(
        result["content"][0]["text"]
            .as_str()
            .expect("tool results use text content"),
    )
    .expect("successful tool calls contain JSON")
}

#[tokio::test]
async fn stdio_bridge_dispatches_replays_reviews_cancels_and_wakes_parent() {
    let temp = ShortTempDir::new("stdio");
    let (server, driver, mut client, parent) = setup(&temp).await;
    send_message(&mut client, &parent.id, "wait_complete").await;
    let spec = spec(&driver, &parent);
    let mut process = Command::new(env!("CARGO_BIN_EXE_harnd"))
        .args(spec.args)
        .env(WORKER_BRIDGE_BOOTSTRAP_ENV, &spec.bootstrap_token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut mcp = Mcp {
        stdin: process.stdin.take().unwrap(),
        stdout: BoundedLineReader::new(
            BufReader::new(process.stdout.take().unwrap()),
            MAX_FRAME_BYTES,
        ),
        id: 0,
    };
    assert_eq!(
        mcp.request("server/discover", json!({})).await["error"]["code"],
        RPC_CODE_METHOD_NOT_FOUND
    );
    let init = mcp
        .request("initialize", json!({"protocolVersion":"2025-06-18"}))
        .await;
    assert_eq!(
        init["result"],
        json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"harn_workers","version":env!("CARGO_PKG_VERSION")}})
    );
    mcp.stdin
        .write_all(b"\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    let list = mcp.request("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);
    for (tool, (name, read, destructive, idempotent)) in tools.iter().zip([
        ("worker_list_targets", true, false, true),
        ("worker_dispatch", false, false, false),
        ("worker_status", true, false, true),
        ("worker_cancel", false, true, true),
    ]) {
        assert_eq!(tool["name"], name);
        assert_eq!(
            tool["annotations"],
            json!({"readOnlyHint":read,"destructiveHint":destructive,"idempotentHint":idempotent,"openWorldHint":false})
        );
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
    let targets = mcp.tool("worker_list_targets", json!({})).await;
    assert_eq!(targets["targets"][0]["quota_state"]["state"], "available");
    assert_eq!(
        targets["worker_protection"]["codex"],
        json!(harn_protocol::driver_descriptor(harn_protocol::DriverKind::Codex).worker_protection)
    );
    assert_eq!(
        targets["targets"][0]["provider_instance_id"],
        json!(parent.provider_instance_id)
    );
    let bad = mcp
        .request(
            "tools/call",
            json!({"name":"worker_dispatch","arguments":{"tasks":[{"brief":"bad"}]}}),
        )
        .await;
    assert_eq!(bad["result"]["isError"], true);
    let manual = dispatch(
        &mut client,
        &request(&parent, WorkerWakeMode::Manual, &["human"]),
    )
    .await;
    wait_status(&mut client, &parent, child(&manual, 0), ThreadStatus::Ready).await;
    let call = json!({
        "name": "worker_dispatch",
        "_meta": {"callId": "once"},
        "arguments": {"tasks": [{"provider_instance_id": parent.provider_instance_id, "brief": "first review"}]}
    });
    let mut blank_key = call.clone();
    blank_key["arguments"]["idempotency_key"] = json!(" ");
    let rejected = mcp.request("tools/call", blank_key).await;
    assert_eq!(rejected["result"]["isError"], true);
    let first: WorkerDispatchResult =
        serde_json::from_value(tool_result(&mcp.request("tools/call", call.clone()).await))
            .unwrap();
    let batch = first.batch;
    let worker = child(&batch, 0);
    wait_status(&mut client, &parent, worker, ThreadStatus::Idle).await;
    let replay = tool_result(&mcp.request("tools/call", call).await);
    assert_eq!(replay["batch"]["batch_id"], json!(batch.batch_id));
    let review = mcp
        .tool(
            "worker_dispatch",
            json!({"tasks":[{"worker_thread_id":worker,"brief":"wait_cancel_in_approval"}]}),
        )
        .await;
    assert_eq!(
        review["batch"]["runs"][0]["worker_thread_id"],
        json!(worker)
    );
    wait_for_thread_status(&mut client, &parent.workspace_id, worker, |status| {
        matches!(status, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    let run = &review["batch"]["runs"][0]["run_id"];
    let batches: WorkerStatusResult =
        serde_json::from_value(mcp.tool("worker_status", json!({})).await).unwrap();
    assert_eq!(batches.batches.len(), 2);
    assert!(
        batches
            .batches
            .iter()
            .all(|b| b.wake_mode == WorkerWakeMode::Auto)
    );
    assert_eq!(
        mcp.tool("worker_cancel", json!({"run_id":run})).await["run"]["run_id"],
        *run
    );
    wait_status(&mut client, &parent, worker, ThreadStatus::Idle).await;
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let merged = wakes(&server, &parent).await;
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].len(), 2);
    let denied = mcp
        .request(
            "tools/call",
            json!({"name":"worker_cancel","arguments":{"run_id":run}}),
        )
        .await;
    assert_eq!(denied["result"]["isError"], true);
    assert_eq!(mcp.request("ping", json!({})).await["result"], json!({}));
    drop(mcp.stdin);
    let output = time::timeout(CHECKPOINT_TIMEOUT, process.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains(&spec.bootstrap_token));
    assert!(mcp.stdout.next_line().await.unwrap().is_none());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn delete_revokes_unused_tokens_and_connected_bridges() {
    for connected in [false, true] {
        let temp = ShortTempDir::new("delbridge");
        let (server, driver, mut client, parent) = setup(&temp).await;
        send_message(&mut client, &parent.id, "first").await;
        wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
        let token = spec(&driver, &parent).bootstrap_token;
        let params = ThreadDeleteParams {
            thread_id: parent.id,
        };
        let mut bridge = if connected {
            let mut bridge = connect(&server, &token).await;
            bridge.call_err(METHOD_THREAD_DELETE, Some(&params)).await;
            Some(bridge)
        } else {
            None
        };
        let _: ThreadDeleteResult = client.call(METHOD_THREAD_DELETE, Some(&params)).await;
        if let Some(bridge) = bridge.as_mut() {
            bridge
                .call_err(METHOD_WORKER_LIST_TARGETS, None::<()>)
                .await;
        } else {
            rejected(&server, METHOD_WORKER_BRIDGE_HELLO, bridge_hello(&token)).await;
        }
        server.shutdown().await.unwrap();
        assert_eq!(
            driver.telemetry().closed_sessions.load(Ordering::Acquire),
            1
        );
        assert!(
            driver
                .telemetry()
                .cancelled_turns
                .lock()
                .unwrap()
                .is_empty()
        );
    }
}
