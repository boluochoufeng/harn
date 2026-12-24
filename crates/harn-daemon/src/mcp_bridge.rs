//! Serves the four worker MCP tools over stdio on one authenticated Unix connection.

use std::io;
use std::path::Path;

use harn_agent::{WORKER_BRIDGE_BOOTSTRAP_ENV, WORKER_BRIDGE_SERVER_NAME};
use harn_protocol::{
    BoundedLineReader, MAX_FRAME_BYTES, METHOD_WORKER_CANCEL, METHOD_WORKER_DISPATCH,
    METHOD_WORKER_LIST_TARGETS, METHOD_WORKER_STATUS, PROTOCOL_VERSION, ProviderInstanceId,
    RPC_CODE_METHOD_NOT_FOUND, RpcErrorObject, RpcFrame, RpcRequest, RpcResponse, ThreadId,
    WorkerBatchId, WorkerCancelParams, WorkerDispatchParams, WorkerRunId, WorkerStatusParams,
    WorkerTaskSpec, WorkerTaskTarget, WorkerWakeMode, WorkerWorkspaceMode, decode_frame,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::net::UnixStream;

use crate::framing::{map_protocol_error, read_ndjson_line_bounded, write_rpc_frame};
use crate::ids::next_worker_batch_id;
use crate::rpc::{METHOD_WORKER_BRIDGE_HELLO, WorkerBridgeHelloParams};
use crate::runtime::MAX_WORKERS_PER_BATCH;

/// Selects the MCP revision used by clients that omit protocolVersion.
const DEFAULT_MCP_VERSION: &str = "2025-06-18";

/// Authenticates before reading stdin and serves worker tools until EOF.
///
/// # Errors
///
/// Returns an error on missing credentials, handshake failure, or transport failure.
pub async fn run_worker_bridge(socket: &Path, thread_id: ThreadId) -> io::Result<()> {
    let token = std::env::var(WORKER_BRIDGE_BOOTSTRAP_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing worker bridge credential",
            )
        })?;
    let mut daemon = BufReader::new(UnixStream::connect(socket).await?);
    let hello = RpcRequest::new(
        0_i64.into(),
        METHOD_WORKER_BRIDGE_HELLO,
        Some(json!(WorkerBridgeHelloParams {
            protocol_version: PROTOCOL_VERSION,
            bootstrap_token: token,
        })),
    );
    if let RpcResponse::Err { .. } = exchange(&mut daemon, hello).await? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "worker bridge handshake rejected",
        ));
    }

    let mut input = BoundedLineReader::new(BufReader::new(tokio::io::stdin()), MAX_FRAME_BYTES);
    let mut output = tokio::io::stdout();
    while let Some(line) = input.next_line().await.map_err(io::Error::other)? {
        if line.trim().is_empty() {
            continue;
        }
        let response = match decode_frame(&line) {
            Ok(RpcFrame::Notification(_)) => continue,
            Ok(RpcFrame::Request(request)) => handle(request, &thread_id, &mut daemon).await?,
            Ok(RpcFrame::Response(_)) => RpcResponse::err(
                None,
                RpcErrorObject::invalid_request("expected an MCP request"),
            ),
            Err(error) => RpcResponse::err(None, map_protocol_error(&error)),
        };
        write_rpc_frame(&mut output, &response.into()).await?;
    }
    Ok(())
}

// Only one request is outstanding and the bridge cannot subscribe to notifications.
async fn exchange(
    daemon: &mut BufReader<UnixStream>,
    request: RpcRequest,
) -> io::Result<RpcResponse> {
    let id = request.id.clone();
    write_rpc_frame(daemon.get_mut(), &request.into()).await?;
    let line = read_ndjson_line_bounded(daemon, MAX_FRAME_BYTES)
        .await
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "daemon disconnected"))?;
    match decode_frame(&line) {
        Ok(RpcFrame::Response(response)) if response.id() == Some(&id) => Ok(response),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected daemon response",
        )),
    }
}

async fn handle(
    request: RpcRequest,
    thread_id: &ThreadId,
    daemon: &mut BufReader<UnixStream>,
) -> io::Result<RpcResponse> {
    let RpcRequest { id, method, params } = request;
    let params = params.unwrap_or(Value::Null);
    let result = match method.as_str() {
        "initialize" => json!({
            "protocolVersion":params["protocolVersion"].as_str().unwrap_or(DEFAULT_MCP_VERSION),
            "capabilities":{"tools":{}},
            "serverInfo":{"name":WORKER_BRIDGE_SERVER_NAME,"version":env!("CARGO_PKG_VERSION")}
        }),
        "ping" => json!({}),
        "tools/list" => tools(),
        "tools/call" => {
            let result = match decode_call(params, thread_id) {
                Ok((method, args)) => {
                    let rpc = RpcRequest::new(id.clone(), method, Some(args));
                    match exchange(daemon, rpc).await? {
                        RpcResponse::Ok { result, .. } if method == METHOD_WORKER_LIST_TARGETS => {
                            let list: harn_protocol::WorkerListTargetsResult =
                                serde_json::from_value(result).map_err(io::Error::other)?;
                            let mut notes = serde_json::Map::new();
                            for target in &list.targets {
                                notes.entry(target.driver_kind.as_str()).or_insert_with(|| {
                                    json!(
                                        harn_protocol::driver_descriptor(target.driver_kind)
                                            .worker_protection
                                    )
                                });
                            }
                            Ok(json!({"targets": list.targets, "worker_protection": notes})
                                .to_string())
                        }
                        RpcResponse::Ok { result, .. } => Ok(result.to_string()),
                        RpcResponse::Err { error, .. } => Err(error.message),
                    }
                }
                Err(error) => Err(error),
            };
            json!({
                "isError": result.is_err(),
                "content": [{"type": "text", "text": result.unwrap_or_else(|message| message)}]
            })
        }
        _ => {
            return Ok(RpcResponse::err(
                Some(id),
                RpcErrorObject::new(RPC_CODE_METHOD_NOT_FOUND, "Method not found"),
            ));
        }
    };
    Ok(RpcResponse::ok(id, result))
}

fn tools() -> Value {
    let read = json!({
        "readOnlyHint": true, "destructiveHint": false,
        "idempotentHint": true, "openWorldHint": false
    });
    let string = json!({"type": "string"});
    let task = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["brief"],
        "if": {"required": ["branch_name"]},
        "then": {"required": ["workspace_mode"], "properties": {"workspace_mode": {"const": "new_child"}}},
        "oneOf": [
            {"required": ["provider_instance_id"], "not": {"required": ["worker_thread_id"]}},
            {
                "required": ["worker_thread_id"],
                "not": {"anyOf": [
                    {"required": ["provider_instance_id"]}, {"required": ["model_id"]},
                    {"required": ["workspace_mode"]}, {"required": ["branch_name"]}
                ]}
            }
        ],
        "properties": {
            "provider_instance_id": string,
            "model_id": string,
            "workspace_mode": {"type": "string", "enum": ["inherit", "new_child"]},
            "branch_name": {"type": "string", "description": "Optional branch only for new_child."},
            "worker_thread_id": string,
            "brief": string,
            "paths": {"type": "array", "items": string},
            "reasoning_effort": string
        }
    });
    json!({"tools": [
        {
            "name": "worker_list_targets",
            "description": "List worker accounts, models, quota states and driver protection notes.",
            "annotations": read,
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "worker_dispatch",
            "description": "Start parallel workers or continue existing conversations. New workers default to read-only review. Use new_child for edits in a Git worktree from the parent's committed HEAD, excluding uncommitted changes. Worktrees provide no OS/shell sandbox. Results return automatically.",
            "annotations": {
                "readOnlyHint": false, "destructiveHint": false,
                "idempotentHint": false, "openWorldHint": false
            },
            "inputSchema": {
                "type": "object", "additionalProperties": false, "required": ["tasks"],
                "properties": {
                    "idempotency_key": string,
                    "tasks": {
                        "type": "array", "items": task,
                        "minItems": 1, "maxItems": MAX_WORKERS_PER_BATCH
                    }
                }
            }
        },
        {
            "name": "worker_status",
            "description": "Inspect automatic worker batches without consuming their results.",
            "annotations": read,
            "inputSchema": {
                "type": "object", "additionalProperties": false,
                "properties": {"batch_id": string}
            }
        },
        {
            "name": "worker_cancel",
            "description": "Cancel one automatic worker run.",
            "annotations": {
                "readOnlyHint": false, "destructiveHint": true,
                "idempotentHint": true, "openWorldHint": false
            },
            "inputSchema": {
                "type": "object", "additionalProperties": false,
                "properties": {"run_id": string}, "required": ["run_id"]
            }
        }
    ]})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchArgs {
    tasks: Vec<FlatTask>,
    idempotency_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FlatWorkspaceMode {
    Inherit,
    NewChild,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlatTask {
    workspace_mode: Option<FlatWorkspaceMode>,
    branch_name: Option<String>,
    provider_instance_id: Option<ProviderInstanceId>,
    model_id: Option<String>,
    worker_thread_id: Option<ThreadId>,
    brief: String,
    #[serde(default)]
    paths: Vec<String>,
    reasoning_effort: Option<String>,
}

impl TryFrom<FlatTask> for WorkerTaskSpec {
    type Error = String;

    fn try_from(task: FlatTask) -> Result<Self, String> {
        let target =
            match (
                task.provider_instance_id,
                task.worker_thread_id,
                task.model_id,
            ) {
                (Some(provider_instance_id), None, model_id) => WorkerTaskTarget::NewThread {
                    provider_instance_id,
                    model_id,
                    workspace: match task.workspace_mode {
                        Some(FlatWorkspaceMode::NewChild) => WorkerWorkspaceMode::NewChild {
                            branch_name: task.branch_name,
                        },
                        _ if task.branch_name.is_some() => {
                            return Err("branch_name requires new_child".into());
                        }
                        _ => WorkerWorkspaceMode::Inherit {},
                    },
                },
                (None, Some(worker_thread_id), None)
                    if task.workspace_mode.is_none() && task.branch_name.is_none() =>
                {
                    WorkerTaskTarget::ExistingWorker { worker_thread_id }
                }
                _ => return Err(
                    "select provider_instance_id with optional model_id, workspace_mode and branch_name, or worker_thread_id alone"
                        .into(),
                ),
            };
        Ok(Self {
            target,
            brief: task.brief,
            paths: task.paths,
            reasoning_effort: task.reasoning_effort,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    batch_id: Option<WorkerBatchId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    run_id: WorkerRunId,
}

fn decode_call(mut params: Value, parent: &ThreadId) -> Result<(&'static str, Value), String> {
    let args = params
        .get_mut("arguments")
        .filter(|args| !args.is_null())
        .map(Value::take)
        .unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return Err("expected an arguments object".into());
    }
    let parent_thread_id = parent.clone();
    let invalid = |err: serde_json::Error| err.to_string();
    match params["name"].as_str() {
        Some("worker_list_targets") if args == json!({}) => Ok((METHOD_WORKER_LIST_TARGETS, args)),
        Some("worker_dispatch") => {
            let args: DispatchArgs = serde_json::from_value(args).map_err(invalid)?;
            let tasks = args
                .tasks
                .into_iter()
                .map(WorkerTaskSpec::try_from)
                .collect::<Result<_, _>>()?;
            let key = args
                .idempotency_key
                .or_else(|| {
                    params["_meta"]["callId"]
                        .as_str()
                        .filter(|id| !id.trim().is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| next_worker_batch_id().to_string());
            Ok((
                METHOD_WORKER_DISPATCH,
                json!(WorkerDispatchParams {
                    parent_thread_id,
                    tasks,
                    wake_mode: WorkerWakeMode::Auto,
                    idempotency_key: Some(key),
                }),
            ))
        }
        Some("worker_status") => {
            let StatusArgs { batch_id } = serde_json::from_value(args).map_err(invalid)?;
            Ok((
                METHOD_WORKER_STATUS,
                json!(WorkerStatusParams {
                    parent_thread_id,
                    batch_id
                }),
            ))
        }
        Some("worker_cancel") => {
            let CancelArgs { run_id } = serde_json::from_value(args).map_err(invalid)?;
            Ok((
                METHOD_WORKER_CANCEL,
                json!(WorkerCancelParams {
                    parent_thread_id,
                    run_id
                }),
            ))
        }
        _ => Err("unknown worker tool or invalid arguments".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_worker_schema_excludes_new_thread_fields() {
        let catalog = tools();
        let dispatch = catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "worker_dispatch")
            .unwrap();
        let task = &dispatch["inputSchema"]["properties"]["tasks"]["items"];
        assert_eq!(
            task["oneOf"][1],
            json!({
                "required": ["worker_thread_id"],
                "not": {"anyOf": [
                    {"required": ["provider_instance_id"]}, {"required": ["model_id"]},
                    {"required": ["workspace_mode"]}, {"required": ["branch_name"]}
                ]}
            })
        );
    }

    #[test]
    fn null_arguments_match_omitted_arguments() {
        let parent = ThreadId::try_new("parent").unwrap();
        for name in ["worker_list_targets", "worker_status"] {
            let omitted = decode_call(json!({"name":name}), &parent).unwrap();
            assert_eq!(
                decode_call(json!({"name":name,"arguments":null}), &parent).unwrap(),
                omitted
            );
            assert!(decode_call(json!({"name":name,"arguments":[]}), &parent).is_err());
        }
    }

    #[test]
    fn dispatch_requires_one_flat_target_and_scopes_retries() {
        let parent = ThreadId::try_new("parent").unwrap();
        let mut call = json!({"name":"worker_dispatch","arguments":{"tasks":[{"brief":"review"}]}});
        for task in [
            json!({"brief":"missing"}),
            json!({"brief":"reuse","worker_thread_id":"t","workspace_mode":"inherit"}),
            json!({"brief":"reuse","worker_thread_id":"t","branch_name":"topic"}),
            json!({"brief":"review","provider_instance_id":"p","branch_name":"topic"}),
            json!({"brief":"both","provider_instance_id":"p","worker_thread_id":"t"}),
            json!({"brief":"override","worker_thread_id":"t","model_id":"m"}),
        ] {
            call["arguments"]["tasks"][0] = task;
            assert!(decode_call(call.clone(), &parent).is_err());
        }
        call["arguments"]["tasks"] = json!([{"brief":"review","provider_instance_id":"p","model_id":"m"},{"brief":"again","worker_thread_id":"t"}]);
        let dispatch = |call: &Value| -> WorkerDispatchParams {
            serde_json::from_value(decode_call(call.clone(), &parent).unwrap().1).unwrap()
        };
        let first = dispatch(&call);
        call["arguments"]["tasks"][0]["workspace_mode"] = json!("inherit");
        assert_eq!(dispatch(&call).tasks, first.tasks);
        call["arguments"]["tasks"][0]["workspace_mode"] = json!("new_child");
        call["arguments"]["tasks"][0]["branch_name"] = json!("topic");
        assert!(
            matches!(&dispatch(&call).tasks[0].target,WorkerTaskTarget::NewThread{workspace:WorkerWorkspaceMode::NewChild{branch_name:Some(name)},..} if name=="topic")
        );
        assert_eq!(first.parent_thread_id, parent);
        assert_eq!(first.wake_mode, WorkerWakeMode::Auto);
        assert!(first.idempotency_key.is_some());
        assert_ne!(first.idempotency_key, dispatch(&call).idempotency_key);
        call["_meta"] = json!({"callId":"   "});
        let generated = dispatch(&call).idempotency_key.unwrap();
        assert!(!generated.trim().is_empty());
        assert_ne!(Some(generated), dispatch(&call).idempotency_key);
        call["_meta"] = json!({"callId":"retry"});
        assert_eq!(dispatch(&call).idempotency_key.as_deref(), Some("retry"));
        call["arguments"]["idempotency_key"] = json!("explicit");
        assert_eq!(dispatch(&call).idempotency_key.as_deref(), Some("explicit"));
    }
}
