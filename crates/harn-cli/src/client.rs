//! Minimal Unix socket NDJSON JSON-RPC 2.0 client with cancel-safe framing and push support.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use harn_protocol::{
    BoundedLineReader, ClientKind, EventSeq, MAX_FRAME_BYTES, METHOD_PROJECT_ADD,
    METHOD_PROJECT_LIST, METHOD_PROJECT_REMOVE, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA,
    METHOD_PROVIDER_REMOVE_INSTANCE, METHOD_SYSTEM_HELLO, METHOD_SYSTEM_STATUS,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_ANSWER_QUESTION, METHOD_THREAD_CANCEL_TURN,
    METHOD_THREAD_CREATE, METHOD_THREAD_DELETE, METHOD_THREAD_EVENTS, METHOD_THREAD_LIST,
    METHOD_THREAD_MARK_READ, METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE,
    METHOD_WORKER_CANCEL, METHOD_WORKER_DISPATCH, METHOD_WORKER_LIST_TARGETS, METHOD_WORKER_STATUS,
    METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_REMOVE, PROTOCOL_VERSION,
    ProjectAddParams, ProjectAddResult, ProjectListParams, ProjectListResult, ProjectRemoveParams,
    ProjectRemoveResult, ProviderAddInstanceParams, ProviderAddInstanceResult,
    ProviderListInstancesResult, ProviderProbeHealthParams, ProviderProbeHealthResult,
    ProviderRefreshQuotaParams, ProviderRefreshQuotaResult, ProviderRemoveInstanceParams,
    ProviderRemoveInstanceResult, RequestId, RpcErrorKind, RpcErrorObject, RpcFrame,
    RpcNotification, RpcRequest, RpcResponse, SystemHelloParams, SystemHelloResult,
    SystemStatusResult, SystemSubscribeEventsParams, SystemSubscribeEventsResult,
    ThreadAnswerQuestionParams, ThreadAnswerQuestionResult, ThreadCancelTurnParams,
    ThreadCancelTurnResult, ThreadCreateParams, ThreadCreateResult, ThreadDeleteParams,
    ThreadDeleteResult, ThreadEventsParams, ThreadEventsResult, ThreadListParams, ThreadListResult,
    ThreadMarkReadParams, ThreadMarkReadResult, ThreadResolveApprovalParams,
    ThreadResolveApprovalResult, ThreadSendMessageParams, ThreadSendMessageResult,
    WorkerCancelParams, WorkerCancelResult, WorkerDispatchParams, WorkerDispatchResult,
    WorkerListTargetsResult, WorkerStatusParams, WorkerStatusResult, WorkspaceCreateParams,
    WorkspaceCreateResult, WorkspaceId, WorkspaceListParams, WorkspaceListResult,
    WorkspaceRemoveParams, WorkspaceRemoveResult, decode_frame, encode_ndjson_line,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time;

/// Timeout for fast local control-plane RPCs.
const RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// Extended timeout for RPCs that may spawn or communicate with an external agent driver.
const DRIVER_RPC_TIMEOUT: Duration = Duration::from_secs(60);

/// Extended timeout for VCS lifecycle RPCs (`GitVcs` 30s command timeout plus active session teardown).
const VCS_RPC_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) struct DaemonClient {
    reader: BoundedLineReader<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    next_id: i64,
    buffered_notifications: VecDeque<RpcNotification>,
}

impl DaemonClient {
    pub(crate) async fn connect(socket_path: &Path) -> Result<(Self, SystemHelloResult)> {
        let stream = time::timeout(RPC_TIMEOUT, UnixStream::connect(socket_path))
            .await
            .with_context(|| {
                format!(
                    "timed out connecting to harnd socket at {}",
                    socket_path.display()
                )
            })?
            .with_context(|| {
                format!(
                    "failed to connect to harnd at {} (is harnd running?)",
                    socket_path.display()
                )
            })?;

        let (read_half, write_half) = stream.into_split();
        let mut client = Self {
            reader: BoundedLineReader::new(BufReader::new(read_half), MAX_FRAME_BYTES),
            writer: write_half,
            next_id: 1,
            buffered_notifications: VecDeque::new(),
        };

        let hello: SystemHelloResult = client
            .call(
                METHOD_SYSTEM_HELLO,
                Some(&SystemHelloParams {
                    bootstrap_token: None,
                    protocol_version: PROTOCOL_VERSION,
                    client_kind: ClientKind::Cli,
                }),
                RPC_TIMEOUT,
            )
            .await
            .context("system.hello handshake failed")?;

        Ok((client, hello))
    }

    pub(crate) async fn status(&mut self) -> Result<SystemStatusResult> {
        self.call_no_params(METHOD_SYSTEM_STATUS, RPC_TIMEOUT).await
    }

    pub(crate) async fn subscribe_events(
        &mut self,
        after_seq: EventSeq,
        workspace_id: Option<WorkspaceId>,
    ) -> Result<SystemSubscribeEventsResult> {
        self.call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(&SystemSubscribeEventsParams {
                after_seq,
                workspace_id,
            }),
            RPC_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn next_notification(&mut self) -> Result<Option<RpcNotification>> {
        if let Some(notif) = self.buffered_notifications.pop_front() {
            return Ok(Some(notif));
        }
        let Some(line) = self
            .reader
            .next_line()
            .await
            .context("failed to read notification frame from harnd")?
        else {
            return Ok(None);
        };
        match decode_frame(&line).context("received invalid rpc frame from harnd")? {
            RpcFrame::Notification(notif) => Ok(Some(notif)),
            RpcFrame::Response(resp) => {
                bail!("received unexpected response while streaming notifications: {resp:?}");
            }
            RpcFrame::Request(req) => {
                bail!("received unexpected server request: {req:?}");
            }
        }
    }

    pub(crate) async fn project_list(
        &mut self,
        params: &ProjectListParams,
    ) -> Result<ProjectListResult> {
        self.call(METHOD_PROJECT_LIST, Some(params), RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn project_add(
        &mut self,
        params: &ProjectAddParams,
    ) -> Result<ProjectAddResult> {
        self.call(METHOD_PROJECT_ADD, Some(params), VCS_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn project_remove(
        &mut self,
        params: &ProjectRemoveParams,
    ) -> Result<ProjectRemoveResult> {
        self.call(METHOD_PROJECT_REMOVE, Some(params), VCS_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn workspace_list(
        &mut self,
        params: &WorkspaceListParams,
    ) -> Result<WorkspaceListResult> {
        self.call(METHOD_WORKSPACE_LIST, Some(params), RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn workspace_create(
        &mut self,
        params: &WorkspaceCreateParams,
    ) -> Result<WorkspaceCreateResult> {
        self.call(METHOD_WORKSPACE_CREATE, Some(params), VCS_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn workspace_remove(
        &mut self,
        params: &WorkspaceRemoveParams,
    ) -> Result<WorkspaceRemoveResult> {
        self.call(METHOD_WORKSPACE_REMOVE, Some(params), VCS_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn provider_list_instances(&mut self) -> Result<ProviderListInstancesResult> {
        self.call_no_params(METHOD_PROVIDER_LIST_INSTANCES, RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn provider_add_instance(
        &mut self,
        params: &ProviderAddInstanceParams,
    ) -> Result<ProviderAddInstanceResult> {
        self.call(METHOD_PROVIDER_ADD_INSTANCE, Some(params), RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn provider_remove_instance(
        &mut self,
        params: &ProviderRemoveInstanceParams,
    ) -> Result<ProviderRemoveInstanceResult> {
        self.call(METHOD_PROVIDER_REMOVE_INSTANCE, Some(params), RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn provider_probe_health(
        &mut self,
        params: &ProviderProbeHealthParams,
    ) -> Result<ProviderProbeHealthResult> {
        self.call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(params),
            DRIVER_RPC_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn provider_refresh_quota(
        &mut self,
        params: &ProviderRefreshQuotaParams,
    ) -> Result<ProviderRefreshQuotaResult> {
        self.call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(params),
            DRIVER_RPC_TIMEOUT,
        )
        .await
    }

    /// Lists worker targets with their current driver capabilities.
    pub(crate) async fn worker_list_targets(&mut self) -> Result<WorkerListTargetsResult> {
        self.call_no_params(METHOD_WORKER_LIST_TARGETS, DRIVER_RPC_TIMEOUT)
            .await
    }

    /// Dispatches a batch that may provision isolated worktrees.
    pub(crate) async fn worker_dispatch(
        &mut self,
        params: &WorkerDispatchParams,
    ) -> Result<WorkerDispatchResult> {
        self.call(METHOD_WORKER_DISPATCH, Some(params), VCS_RPC_TIMEOUT)
            .await
    }

    /// Reads batches belonging to the specified parent.
    pub(crate) async fn worker_status(
        &mut self,
        params: &WorkerStatusParams,
    ) -> Result<WorkerStatusResult> {
        self.call(METHOD_WORKER_STATUS, Some(params), RPC_TIMEOUT)
            .await
    }

    /// Requests cancellation and returns the current run snapshot.
    pub(crate) async fn worker_cancel(
        &mut self,
        params: &WorkerCancelParams,
    ) -> Result<WorkerCancelResult> {
        self.call(METHOD_WORKER_CANCEL, Some(params), DRIVER_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn thread_list(
        &mut self,
        params: &ThreadListParams,
    ) -> Result<ThreadListResult> {
        self.call(METHOD_THREAD_LIST, Some(params), RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn thread_create(
        &mut self,
        params: &ThreadCreateParams,
    ) -> Result<ThreadCreateResult> {
        // Creating an ACP thread with an omitted permission_mode may join a live driver probe.
        self.call(METHOD_THREAD_CREATE, Some(params), DRIVER_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn thread_send_message(
        &mut self,
        params: &ThreadSendMessageParams,
    ) -> Result<ThreadSendMessageResult> {
        self.call(METHOD_THREAD_SEND_MESSAGE, Some(params), DRIVER_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn thread_events(
        &mut self,
        params: &ThreadEventsParams,
    ) -> Result<ThreadEventsResult> {
        self.call(METHOD_THREAD_EVENTS, Some(params), RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn thread_resolve_approval(
        &mut self,
        params: &ThreadResolveApprovalParams,
    ) -> Result<ThreadResolveApprovalResult> {
        self.call(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(params),
            DRIVER_RPC_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn thread_answer_question(
        &mut self,
        params: &ThreadAnswerQuestionParams,
    ) -> Result<ThreadAnswerQuestionResult> {
        self.call(
            METHOD_THREAD_ANSWER_QUESTION,
            Some(params),
            DRIVER_RPC_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn thread_cancel_turn(
        &mut self,
        params: &ThreadCancelTurnParams,
    ) -> Result<ThreadCancelTurnResult> {
        self.call(METHOD_THREAD_CANCEL_TURN, Some(params), DRIVER_RPC_TIMEOUT)
            .await
    }

    /// Waits for bounded driver shutdown after deleting an idle thread.
    pub(crate) async fn thread_delete(
        &mut self,
        params: &ThreadDeleteParams,
    ) -> Result<ThreadDeleteResult> {
        self.call(METHOD_THREAD_DELETE, Some(params), DRIVER_RPC_TIMEOUT)
            .await
    }

    pub(crate) async fn thread_mark_read(
        &mut self,
        params: &ThreadMarkReadParams,
    ) -> Result<ThreadMarkReadResult> {
        self.call(METHOD_THREAD_MARK_READ, Some(params), RPC_TIMEOUT)
            .await
    }

    async fn call_no_params<R: DeserializeOwned>(
        &mut self,
        method: &str,
        timeout: Duration,
    ) -> Result<R> {
        let value = self
            .call_value(method, None, timeout)
            .await
            .with_context(|| format!("{method} request failed"))?;
        serde_json::from_value(value)
            .with_context(|| format!("failed to decode {method} result payload"))
    }

    async fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Option<&P>,
        timeout: Duration,
    ) -> Result<R> {
        let params_val = params
            .map(|p| {
                serde_json::to_value(p)
                    .with_context(|| format!("failed to serialize {method} params"))
            })
            .transpose()?;
        let value = self
            .call_value(method, params_val, timeout)
            .await
            .with_context(|| format!("{method} request failed"))?;
        serde_json::from_value(value)
            .with_context(|| format!("failed to decode {method} result payload"))
    }

    async fn call_value(
        &mut self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let request_id = RequestId::Int(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .context("request id counter overflowed")?;

        let frame = RpcFrame::Request(RpcRequest::new(request_id.clone(), method, params));
        let encoded = encode_ndjson_line(&frame)
            .with_context(|| format!("failed to encode {method} request"))?;

        time::timeout(timeout, async {
            self.writer.write_all(encoded.as_bytes()).await?;
            self.writer.flush().await
        })
        .await
        .with_context(|| format!("timed out writing {method} request"))?
        .with_context(|| format!("failed to write {method} request to harnd"))?;

        let deadline = time::Instant::now() + timeout;
        let response = loop {
            let remaining = deadline.saturating_duration_since(time::Instant::now());
            let line = time::timeout(remaining, self.reader.next_line())
                .await
                .with_context(|| format!("timed out waiting for {method} response"))?
                .with_context(|| format!("failed to read {method} response from harnd"))?
                .ok_or_else(|| {
                    anyhow::anyhow!("harnd closed connection before responding to {method}")
                })?;

            match decode_frame(&line)
                .with_context(|| format!("received invalid rpc frame in response to {method}"))?
            {
                RpcFrame::Response(resp) => break resp,
                RpcFrame::Notification(notif) => {
                    self.buffered_notifications.push_back(notif);
                }
                other @ RpcFrame::Request(_) => {
                    bail!("expected rpc response for {method}, received {other:?}")
                }
            }
        };

        match response {
            RpcResponse::Ok { id, result } => {
                if id != request_id {
                    bail!("mismatched response id for {method}: expected {request_id}, got {id}");
                }
                Ok(result)
            }
            RpcResponse::Err { id, error } => {
                if let Some(resp_id) = id
                    && resp_id != request_id
                {
                    bail!(
                        "mismatched error response id for {method}: expected {request_id}, got {resp_id}"
                    );
                }
                bail!("{}", format_rpc_error(method, &error));
            }
        }
    }
}

fn format_rpc_error(method: &str, error: &RpcErrorObject) -> String {
    let mut out = format!("harnd returned error ({}): {}", error.code, error.message);
    match error.kind() {
        Some(RpcErrorKind::DirtyWorkspace {
            dirty_files,
            dirty_workspace_ids,
        }) => {
            if *dirty_files > 0 {
                let _ = write!(out, "\n  dirty_files: {dirty_files}");
            }
            if !dirty_workspace_ids.is_empty() {
                let ids: Vec<&str> = dirty_workspace_ids
                    .iter()
                    .map(WorkspaceId::as_str)
                    .collect();
                let _ = write!(out, "\n  dirty_workspaces: {}", ids.join(", "));
            }
            out.push_str("\n  hint: retry with `--force` to discard changes and override locked worktrees and initialized submodules");
        }
        Some(RpcErrorKind::WorkspacesChanged {
            actual_workspace_ids,
        }) => {
            let ids = actual_workspace_ids
                .iter()
                .map(WorkspaceId::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let retry = if method == METHOD_PROJECT_REMOVE {
                "harn project rm"
            } else {
                "harn ws rm --remove-children"
            };
            let _ = write!(
                out,
                "\n  actual_workspaces: {}\n  hint: review `harn ws ls` and retry `{retry}`",
                if ids.is_empty() { "(none)" } else { &ids }
            );
        }
        Some(RpcErrorKind::BranchInUse { conflict_path }) => {
            let _ = write!(out, "\n  conflict_path: {conflict_path}");
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use harn_protocol::{RpcErrorObject, RpcResponse};
    use tokio::net::UnixListener;

    use super::*;

    #[test]
    fn changed_workspaces_show_snapshot_and_retry_command() {
        for (method, hint) in [
            (METHOD_PROJECT_REMOVE, "harn project rm"),
            (METHOD_WORKSPACE_REMOVE, "--remove-children"),
        ] {
            for ids in [vec![], vec![WorkspaceId::try_new("ws_new").unwrap()]] {
                let expected = if ids.is_empty() { "(none)" } else { "ws_new" };
                let err = RpcErrorObject::from_kind(
                    RpcErrorKind::WorkspacesChanged {
                        actual_workspace_ids: ids,
                    },
                    "changed",
                );
                let msg = format_rpc_error(method, &err);
                assert!(msg.contains(&format!("actual_workspaces: {expected}")));
                assert!(msg.contains(hint) && msg.contains("harn ws ls"));
            }
        }
    }

    #[tokio::test]
    async fn bounded_reader_rejects_oversized_response_line() {
        let payload = vec![b'z'; 128];
        let mut reader =
            BoundedLineReader::new(BufReader::with_capacity(32, Cursor::new(payload)), 16);
        let err = reader.next_line().await.unwrap_err();
        assert!(err.to_string().contains("exceeds maximum size"));
    }

    #[tokio::test]
    async fn client_surfaces_server_error_and_id_mismatch() {
        let sock_path = std::env::temp_dir().join(format!("hc-unit-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let (r1, mut w1) = s1.split();
            let mut br1 = BoundedLineReader::new(BufReader::new(r1), MAX_FRAME_BYTES);
            let _ = br1.next_line().await.unwrap();
            let err_frame = RpcFrame::Response(RpcResponse::err(
                Some(RequestId::Int(1)),
                RpcErrorObject::invalid_params("unsupported protocol_version"),
            ));
            let line = encode_ndjson_line(&err_frame).unwrap();
            w1.write_all(line.as_bytes()).await.unwrap();
            w1.flush().await.unwrap();

            let (mut s2, _) = listener.accept().await.unwrap();
            let (r2, mut w2) = s2.split();
            let mut br2 = BoundedLineReader::new(BufReader::new(r2), MAX_FRAME_BYTES);
            let _ = br2.next_line().await.unwrap();
            let mismatch_frame =
                RpcFrame::Response(RpcResponse::ok(RequestId::Int(999), serde_json::json!({})));
            let line = encode_ndjson_line(&mismatch_frame).unwrap();
            w2.write_all(line.as_bytes()).await.unwrap();
            w2.flush().await.unwrap();
        });

        let Err(err1) = DaemonClient::connect(&sock_path).await else {
            panic!("expected server error response to fail connect");
        };
        assert!(
            format!("{err1:#}").contains("unsupported protocol_version"),
            "unexpected error chain: {err1:#}"
        );

        let Err(err2) = DaemonClient::connect(&sock_path).await else {
            panic!("expected mismatched response id to fail connect");
        };
        assert!(
            format!("{err2:#}").contains("mismatched response id"),
            "unexpected error chain: {err2:#}"
        );

        server.await.unwrap();
        let _ = std::fs::remove_file(&sock_path);
    }

    #[test]
    fn thread_delete_errors_preserve_reasons() {
        for (kind, code) in [
            (RpcErrorKind::NotFound, "-32001"),
            (RpcErrorKind::InvalidStateTransition, "-32002"),
        ] {
            let message = format_rpc_error(
                METHOD_THREAD_DELETE,
                &RpcErrorObject::from_kind(kind, "thread deletion rejected"),
            );
            assert!(
                message.contains(code)
                    && message.contains("thread deletion rejected")
                    && !message.contains("--force")
            );
        }
    }

    #[test]
    fn formats_structured_workspace_rpc_errors_with_details_and_hints() {
        let dirty_ws = RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 3,
                dirty_workspace_ids: vec![
                    WorkspaceId::try_new("ws_child_1").unwrap(),
                    WorkspaceId::try_new("ws_child_2").unwrap(),
                ],
            },
            "workspace `parent` has 3 uncommitted or untracked file(s) across 2 managed worktrees",
        );
        let ws_msg = format_rpc_error(METHOD_WORKSPACE_REMOVE, &dirty_ws);
        assert!(ws_msg.contains("harnd returned error (-32010):"));
        assert!(ws_msg.contains("dirty_files: 3"));
        assert!(ws_msg.contains("dirty_workspaces: ws_child_1, ws_child_2"));
        assert!(ws_msg.contains("--force"));
        assert!(ws_msg.contains("locked worktrees"));

        let dirty_only_ws = RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 2,
                dirty_workspace_ids: Vec::new(),
            },
            "workspace `leaf` has 2 uncommitted or untracked file(s)",
        );
        let leaf_msg = format_rpc_error(METHOD_WORKSPACE_REMOVE, &dirty_only_ws);
        assert!(leaf_msg.contains("dirty_files: 2"));
        assert!(!leaf_msg.contains("dirty_workspaces:"));
        assert!(leaf_msg.contains("--force"));
        assert!(!leaf_msg.contains("--remove-children"));

        let dirty_project = RpcErrorObject::from_kind(
            RpcErrorKind::DirtyWorkspace {
                dirty_files: 1,
                dirty_workspace_ids: vec![WorkspaceId::try_new("ws_dirty").unwrap()],
            },
            "project `demo` has 1 uncommitted or untracked file(s) across managed worktrees",
        );
        let proj_msg = format_rpc_error(METHOD_PROJECT_REMOVE, &dirty_project);
        assert!(proj_msg.contains("dirty_files: 1"));
        assert!(proj_msg.contains("dirty_workspaces: ws_dirty"));
        assert!(proj_msg.contains("--force"));
        assert!(!proj_msg.contains("--remove-children"));

        let branch_in_use = RpcErrorObject::from_kind(
            RpcErrorKind::BranchInUse {
                conflict_path: "/tmp/wt/feat-auth".to_owned(),
            },
            "branch `feat/auth` is already checked out",
        );
        let conflict_msg = format_rpc_error(METHOD_WORKSPACE_CREATE, &branch_in_use);
        assert!(conflict_msg.contains("harnd returned error (-32011):"));
        assert!(conflict_msg.contains("conflict_path: /tmp/wt/feat-auth"));

        let plain = RpcErrorObject::invalid_params("bad field");
        assert_eq!(
            format_rpc_error(METHOD_WORKSPACE_CREATE, &plain),
            "harnd returned error (-32602): bad field"
        );
    }
}
