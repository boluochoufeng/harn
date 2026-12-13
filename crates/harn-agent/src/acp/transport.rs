//! Typed ACP JSON-RPC framing and subprocess lifecycle management.

use std::io::ErrorKind;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::{JsonRpcMessage, JsonRpcRequest, JsonRpcResponse};
use agent_client_protocol_schema::v1::Response;
use harn_protocol::{MAX_FRAME_BYTES, UsageReport, UsageScope};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::time::timeout;

use crate::DriverError;
use crate::io::{BoundedLineReader, StderrDrainer, attach_stderr_if_runtime};
use crate::redaction::SecretRedactor;

use super::config::{AcpDriverConfig, AcpLaunch, unavailable};
use super::state::SessionState;

/// ACP v1 JSON-RPC `auth_required` error code.
pub(super) const ACP_ERR_AUTH_REQUIRED: i32 = -32000;

pub(super) enum Frame {
    Update(acp::SessionNotification),
    Permission(acp::RequestId, acp::RequestPermissionRequest),
    UnsupportedRequest(acp::RequestId),
    Response(Response<Value>),
    Notification,
}

pub(super) struct PromptOutcome {
    pub stop_reason: acp::StopReason,
    pub usage: Option<UsageReport>,
}

/// Defines the counter scope and cache accounting of a prompt response.
pub(super) enum PromptAccounting {
    /// Reports cumulative totals with cache reads included in input.
    Session,
    /// Reports one turn with cache reads and writes separate from input.
    AgyTurn,
}

pub(super) struct Connection {
    /// Interprets prompt usage independently of context occupancy updates.
    pub(super) accounting: PromptAccounting,
    child: Child,
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
    stdin: Option<ChildStdin>,
    stdout: BoundedLineReader<BufReader<ChildStdout>>,
    stderr: StderrDrainer,
    next_id: i64,
    write_timeout: Duration,
    shutdown_timeout: Duration,
    pub(super) redactor: SecretRedactor,
}

impl Connection {
    pub fn spawn(
        launch: &AcpLaunch,
        config: &AcpDriverConfig,
        cwd: &Path,
        isolated_home: Option<&Path>,
        redactor: SecretRedactor,
    ) -> Result<Self, DriverError> {
        let mut command = launch.command(isolated_home);
        command
            .args(&launch.args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                unavailable(format!(
                    "could not launch ACP executable {}: {err}",
                    launch.executable.display()
                ))
            } else {
                runtime(format!("could not launch ACP process: {err}"))
            }
        })?;
        #[cfg(unix)]
        let group = child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id.cast_signed()));
        let stdin = child
            .stdin
            .take()
            .expect("ACP process spawned with piped stdin");
        let stdout = child
            .stdout
            .take()
            .expect("ACP process spawned with piped stdout");
        let stderr = child
            .stderr
            .take()
            .expect("ACP process spawned with piped stderr");
        Ok(Self {
            accounting: PromptAccounting::Session,
            child,
            #[cfg(unix)]
            group,
            stdin: Some(stdin),
            stdout: BoundedLineReader::new(BufReader::new(stdout), MAX_FRAME_BYTES),
            stderr: StderrDrainer::spawn(stderr),
            next_id: 0,
            write_timeout: config.write_timeout,
            shutdown_timeout: config.shutdown_timeout,
            redactor,
        })
    }

    pub async fn send_request<R: JsonRpcRequest + Serialize>(
        &mut self,
        request: R,
    ) -> Result<acp::RequestId, DriverError> {
        self.next_id += 1;
        let id = acp::RequestId::Number(self.next_id);
        let params = self.encode(&request, "could not encode ACP request")?;
        self.write(json!({"jsonrpc":"2.0","id":id,"method":request.method(),"params":params}))
            .await?;
        Ok(id)
    }

    pub async fn notify<N: agent_client_protocol::JsonRpcNotification + Serialize>(
        &mut self,
        notification: N,
    ) -> Result<(), DriverError> {
        let params = self.encode(&notification, "could not encode ACP notification")?;
        self.write(json!({"jsonrpc":"2.0","method":notification.method(),"params":params}))
            .await
    }

    pub async fn permission_response(
        &mut self,
        id: &acp::RequestId,
        outcome: acp::RequestPermissionOutcome,
    ) -> Result<(), DriverError> {
        let result = self.encode(
            acp::RequestPermissionResponse::new(outcome),
            "could not encode ACP permission response",
        )?;
        self.write(json!({"jsonrpc":"2.0","id":id,"result":result}))
            .await
    }

    pub async fn unsupported_request(&mut self, id: &acp::RequestId) -> Result<(), DriverError> {
        self.write(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unsupported client method"}})).await
    }

    async fn write(&mut self, value: Value) -> Result<(), DriverError> {
        let mut line = serde_json::to_vec(&value)
            .map_err(|source| self.json_error("could not encode ACP frame", source))?;
        line.push(b'\n');
        let stdin = self.stdin.as_mut().ok_or(DriverError::SessionClosed)?;
        timeout(self.write_timeout, async {
            stdin.write_all(&line).await?;
            stdin.flush().await
        })
        .await
        .map_err(|_| runtime("ACP stdin write timed out"))?
        .map_err(|err| match err.kind() {
            ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset => {
                DriverError::SessionClosed
            }
            _ => runtime(format!("ACP stdin write failed: {err}")),
        })
    }

    pub async fn read(&mut self) -> Result<Frame, DriverError> {
        let line = self
            .stdout
            .next_line()
            .await
            .map_err(DriverError::from)?
            .ok_or_else(|| runtime("ACP process closed stdout"))?;
        let frame: Value = serde_json::from_str(&line)
            .map_err(|source| self.json_error("invalid ACP JSON frame", source))?;
        if frame.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(DriverError::protocol("invalid ACP JSON-RPC version"));
        }
        if let Some(method) = frame.get("method").and_then(Value::as_str) {
            let params = frame.get("params").unwrap_or(&Value::Null);
            if let Some(id) = frame.get("id") {
                let id = self.decode(id.clone())?;
                return if acp::RequestPermissionRequest::matches_method(method) {
                    Ok(Frame::Permission(id, self.decode(params.clone())?))
                } else {
                    Ok(Frame::UnsupportedRequest(id))
                };
            }
            if acp::SessionNotification::matches_method(method) {
                return self.session_update(params);
            }
            return Ok(Frame::Notification);
        }
        Ok(Frame::Response(self.decode(frame)?))
    }

    fn session_update(&self, params: &Value) -> Result<Frame, DriverError> {
        let source = match serde_json::from_value::<acp::SessionNotification>(params.clone()) {
            Ok(notification) => return Ok(Frame::Update(notification)),
            Err(source) => source,
        };
        if let Some(tag) = params["update"]["sessionUpdate"].as_str()
            && !tag.trim().is_empty()
            // Match the enabled SessionUpdate variants in ACP schema 1.22.0.
            // Malformed payloads for known tags remain protocol errors.
            && !matches!(
                tag,
                "user_message_chunk"
                    | "agent_message_chunk"
                    | "agent_thought_chunk"
                    | "tool_call"
                    | "tool_call_update"
                    | "plan"
                    | "plan_update"
                    | "plan_removed"
                    | "available_commands_update"
                    | "current_mode_update"
                    | "config_option_update"
                    | "session_info_update"
                    | "usage_update"
                    | "notice"
                    | "compaction_update"
                    | "compaction_summary_chunk"
                    | "subagent_update"
                    | "session_message"
                    | "session_message_chunk"
            )
        {
            let session: acp::SessionId = self.decode(params["sessionId"].clone())?;
            if !session.0.is_empty() {
                tracing::debug!(update = tag, "ignoring unknown ACP session update");
                return Ok(Frame::Notification);
            }
        }
        Err(self.json_error("invalid ACP session update", source))
    }

    pub fn response<R: JsonRpcResponse + DeserializeOwned>(
        &self,
        result: Response<Value>,
        method: &str,
    ) -> Result<R, DriverError> {
        match result {
            Response::Result { result, .. } => serde_json::from_value(result).map_err(|source| {
                self.json_error(format!("invalid ACP {method} response"), source)
            }),
            Response::Error { error, .. } => Err(DriverError::ProviderRpc {
                code: error.code.into(),
                message: self.redactor.redact_str(&error.message),
            }),
        }
    }

    pub fn prompt_response(&self, response: Response<Value>) -> Result<PromptOutcome, DriverError> {
        let prompt: acp::PromptResponse = self.response(response, "session/prompt")?;
        let usage = prompt.usage.map(|usage| {
            let (scope, input_tokens) = match self.accounting {
                PromptAccounting::Session => (UsageScope::Cumulative, usage.input_tokens),
                // Agy separates cached input, while Harn prices it as a subset of input.
                PromptAccounting::AgyTurn => (
                    UsageScope::Incremental,
                    usage.total_tokens.saturating_sub(usage.output_tokens),
                ),
            };
            UsageReport {
                scope,
                input_tokens: Some(input_tokens),
                output_tokens: Some(usage.output_tokens),
                total_tokens: Some(usage.total_tokens),
                reasoning_output_tokens: usage.thought_tokens,
                cached_input_tokens: usage.cached_read_tokens,
                cache_write_input_tokens: usage.cached_write_tokens,
                ..Default::default()
            }
        });
        Ok(PromptOutcome {
            stop_reason: prompt.stop_reason,
            usage,
        })
    }

    /// Handshake and close requests run when no prompt is active.
    pub async fn call<R: JsonRpcRequest + Serialize>(
        &mut self,
        request: R,
        state: &mut SessionState,
    ) -> Result<R::Response, DriverError>
    where
        R::Response: DeserializeOwned,
    {
        let method = request.method().to_owned();
        let id = self.send_request(request).await?;
        loop {
            match self.read().await? {
                Frame::Response(response) if response_id(&response) == &id => {
                    return self.response(response, &method);
                }
                Frame::Update(update) => state.update(&update.update),
                Frame::Permission(id, _) => {
                    self.permission_response(&id, acp::RequestPermissionOutcome::Cancelled)
                        .await?
                }
                Frame::UnsupportedRequest(id) => self.unsupported_request(&id).await?,
                _ => {}
            }
        }
    }

    /// Finish process cleanup and enrich failures with redacted subprocess diagnostics.
    pub async fn shutdown<T>(&mut self, result: Result<T, DriverError>) -> Result<T, DriverError> {
        let exit = self.reap().await;
        let status = exit.as_ref().ok().copied();
        let stderr = self.stderr.collect_tail().await;
        result.and_then(|value| exit.map(|_| value)).map_err(|err| {
            self.redactor
                .redact_error(attach_stderr_if_runtime(err, status, &stderr))
        })
    }

    async fn reap(&mut self) -> Result<ExitStatus, DriverError> {
        self.stdin.take();
        let exit = match timeout(self.shutdown_timeout, self.child.wait()).await {
            Ok(result) => result,
            Err(_) => {
                self.kill();
                timeout(self.shutdown_timeout, self.child.wait())
                    .await
                    .map_err(|_| runtime("ACP child did not exit after termination"))?
            }
        };
        let status = exit.map_err(|err| runtime(format!("could not reap ACP child: {err}")))?;
        // Once the leader has been reaped, its process-group ID may be reused.
        #[cfg(unix)]
        {
            self.group = None;
        }
        Ok(status)
    }

    pub fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        if self.child.id().is_some() {
            let _ = self.child.start_kill();
        }
    }

    fn json_error(&self, message: impl Into<String>, source: serde_json::Error) -> DriverError {
        self.redactor
            .redact_error(DriverError::protocol_json(message, source))
    }

    fn decode<T: DeserializeOwned>(&self, value: Value) -> Result<T, DriverError> {
        serde_json::from_value(value)
            .map_err(|source| self.json_error("invalid ACP frame payload", source))
    }

    fn encode<T: Serialize>(&self, value: T, message: &str) -> Result<Value, DriverError> {
        serde_json::to_value(value).map_err(|source| self.json_error(message, source))
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.kill();
    }
}

pub(super) fn response_id(response: &Response<Value>) -> &acp::RequestId {
    match response {
        Response::Result { id, .. } | Response::Error { id, .. } => id,
    }
}

pub(super) fn runtime(message: impl Into<String>) -> DriverError {
    DriverError::Runtime {
        message: message.into(),
    }
}
