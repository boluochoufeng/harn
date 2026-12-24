//! Live `codex app-server --stdio` implementation of [`AgentDriver`].

use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;

use harn_protocol::{DriverKind, MAX_FRAME_BYTES, QuotaSnapshot, RPC_CODE_METHOD_NOT_FOUND};
use serde_json::Value;
use tokio::io::BufReader;
use tokio::process::{ChildStdin, ChildStdout, Command};

use crate::codex::config::{CodexDriverConfig, CodexLaunchArgs, SecretRedactor};
use crate::codex::frame::{
    CodexInboundFrame, CodexOutboundFrame, CodexRpcError, CodexRpcResponse, CodexWireId,
    decode_inbound_line, write_outbound_frame_with_timeout,
};
use crate::codex::permission::{
    CodexPermissionMode, default_codex_permission_mode, resolve_allowed_permission_modes,
};
use crate::codex::protocol::{
    CodexAccountReadResult, CodexInitializeResult, CodexModelListResult, CodexThreadResumeParams,
    CodexThreadStartParams, ThreadPersistence, build_account_rate_limits_read_request,
    build_account_read_request, build_config_requirements_read_request, build_initialize_request,
    build_initialized_notification, build_model_list_request,
    build_permission_profile_list_request, build_thread_resume_request, build_thread_start_request,
    parse_config_requirements, parse_permission_profile_list, parse_quota_snapshot,
};
use crate::codex::session::{CodexSession, SessionRuntimeParts};
use crate::codex::translator::CodexTranslator;
use crate::driver::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverHealth, DriverInstanceProfile,
    DriverProbeSpec, ModelInfo, SandboxLaunchPolicy, SessionStartSpec,
};
use crate::error::DriverError;
use crate::io::{
    BoundedLineReader, ProcessGroupChild, StderrDrainer, attach_stderr_if_runtime,
    format_exit_diagnostic,
};

/// Guard preventing infinite loops if a malformed `model/list` response repeats pagination cursors.
const MAX_MODEL_LIST_PAGES: usize = 64;

/// Live native driver communicating with `codex app-server --stdio`.
///
/// Never mutates host process environment variables or `~/.codex/config.toml`; isolated account
/// homes (`CODEX_HOME`) and shared MCP overlays (`-c mcp_servers={...}`) are scoped strictly to
/// each spawned child process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexDriver {
    config: CodexDriverConfig,
}

impl CodexDriver {
    /// Creates a [`CodexDriver`] with default configuration (`"codex"` on `PATH`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`CodexDriver`] with custom executable, extra args, client info, or timeouts.
    #[must_use]
    pub const fn with_config(config: CodexDriverConfig) -> Self {
        Self { config }
    }

    /// Returns the active [`CodexDriverConfig`].
    #[must_use]
    pub const fn config(&self) -> &CodexDriverConfig {
        &self.config
    }

    /// Probes CLI availability, version, authentication state, models, permission profiles,
    /// enterprise requirements, and optional quota snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::CliNotInstalled`] if the executable cannot be spawned, or
    /// [`DriverError::Protocol`] / [`DriverError::ProviderRpc`] / [`DriverError::Runtime`] if the
    /// probe handshake fails.
    pub async fn probe_health_codex(
        &self,
        isolated_home: Option<&Path>,
    ) -> Result<DriverHealth, DriverError> {
        self.probe(isolated_home, "health", async |proc, init| {
            run_health_probe(proc, init, isolated_home).await
        })
        .await
    }

    async fn probe<T>(
        &self,
        isolated_home: Option<&Path>,
        label: &str,
        read: impl AsyncFnOnce(&mut SpawnedCodex, CodexInitializeResult) -> Result<T, DriverError>,
    ) -> Result<T, DriverError> {
        let launch_args = CodexLaunchArgs::build(&self.config, isolated_home, &[], None)?;
        let mut proc = spawn_codex_process(&self.config, &launch_args)?;

        let probe_res = tokio::time::timeout(self.config.handshake_timeout(), async {
            let init = initialize_probe(&mut proc, &self.config).await?;
            read(&mut proc, init).await
        })
        .await;

        let exit_status = proc
            .child
            .terminate_gracefully(&mut proc.stdin, self.config.shutdown_timeout())
            .await
            .ok()
            .flatten();
        let stderr_tail = proc.stderr.collect_tail().await;

        match probe_res {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => Err(attach_stderr_if_runtime(err, exit_status, &stderr_tail)),
            Err(_) => Err(DriverError::Runtime {
                message: format!(
                    "codex {label} probe timed out after {:?} ({})",
                    self.config.handshake_timeout(),
                    format_exit_diagnostic(exit_status, &stderr_tail)
                ),
            }),
        }
    }

    /// Starts or resumes a live [`CodexSession`] according to `spec`.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::CliNotInstalled`] if the executable is unavailable,
    /// [`DriverError::Unauthenticated`] if the target `CODEX_HOME` is not logged in,
    /// [`DriverError::UnsupportedPermissionMode`] if Codex overrides or downgrades a requested
    /// permission axis, or [`DriverError::Protocol`] / [`DriverError::ProviderRpc`] /
    /// [`DriverError::Runtime`] on startup failure.
    pub async fn start_codex_session(
        &self,
        spec: SessionStartSpec,
    ) -> Result<CodexSession, DriverError> {
        match spec.sandbox_scope {
            SandboxLaunchPolicy::Direct => {}
        }

        let target_mode = CodexPermissionMode::resolve_for_session(spec.permission_mode.as_deref());
        let worker_bridge = spec.worker_bridge.as_ref();
        let launch_args = CodexLaunchArgs::build(
            &self.config,
            spec.isolated_home_dir.as_deref(),
            &spec.shared_mcp_servers,
            worker_bridge,
        )?;
        let redactor = SecretRedactor::for_session(&spec.shared_mcp_servers, worker_bridge, None);

        let mut proc = spawn_codex_process(&self.config, &launch_args)?;

        let mut translator = CodexTranslator::new();
        translator.isolated_home = spec.isolated_home_dir.clone();
        let startup_res = tokio::time::timeout(
            self.config.handshake_timeout(),
            run_session_handshake(&mut proc, &mut translator, &self.config, &spec, target_mode),
        )
        .await;

        match startup_res {
            Ok(Ok(())) => {
                let stdin = proc.stdin.take().ok_or(DriverError::SessionClosed)?;
                CodexSession::spawn_from_parts(SessionRuntimeParts {
                    child: proc.child,
                    stdin,
                    stdout: proc.stdout,
                    stderr: proc.stderr,
                    translator,
                    next_client_id: proc.next_client_id,
                    shutdown_timeout: self.config.shutdown_timeout(),
                    write_timeout: self.config.write_timeout(),
                    redactor,
                })
            }
            Ok(Err(err)) => {
                let status = proc
                    .child
                    .terminate_gracefully(&mut proc.stdin, self.config.shutdown_timeout())
                    .await
                    .ok()
                    .flatten();
                let stderr_tail = redactor.redact_str(&proc.stderr.collect_tail().await);
                Err(redactor.redact_error(attach_stderr_if_runtime(err, status, &stderr_tail)))
            }
            Err(_) => {
                let status = proc
                    .child
                    .terminate_gracefully(&mut proc.stdin, self.config.shutdown_timeout())
                    .await
                    .ok()
                    .flatten();
                let stderr_tail = redactor.redact_str(&proc.stderr.collect_tail().await);
                Err(DriverError::Runtime {
                    message: format!(
                        "codex session startup timed out after {:?} ({})",
                        self.config.handshake_timeout(),
                        format_exit_diagnostic(status, &stderr_tail)
                    ),
                })
            }
        }
    }
}

impl AgentDriver for CodexDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Codex
    }

    fn executable(&self) -> std::path::PathBuf {
        self.config.executable().into()
    }
    fn instance_profile(&self) -> DriverInstanceProfile {
        DriverInstanceProfile {
            accepts_system_prompt_append: harn_protocol::driver_descriptor(self.kind())
                .system_prompt
                == harn_protocol::SystemPromptSupport::RequiresAgentAdvertisement,
            supports_model_scoped_probe: harn_protocol::driver_descriptor(self.kind()).model_probe
                == harn_protocol::ModelProbeSupport::PerModel,
            restart_session_after_interrupt: false,
            static_default_permission_mode: Some(CodexPermissionMode::Auto.mode_id()),
        }
    }

    fn probe_health(
        &self,
        spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        Box::pin(async move {
            self.probe_health_codex(spec.isolated_home_dir.as_deref())
                .await
        })
    }

    fn refresh_quota(
        &self,
        spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<Option<QuotaSnapshot>, DriverError>> {
        // Minimal 3-frame probe (`initialize` -> `initialized` -> `account/rateLimits/read`),
        // skipping `account/read`, `model/list`, and permission probes to keep refreshes fast.
        Box::pin(async move {
            self.probe(
                spec.isolated_home_dir.as_deref(),
                "quota",
                async |proc, _| read_quota(proc).await,
            )
            .await
        })
    }

    fn start_session(
        &self,
        spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        Box::pin(async move {
            let session = self.start_codex_session(spec).await?;
            Ok(Box::new(session) as Box<dyn AgentSession>)
        })
    }
}

struct SpawnedCodex {
    child: ProcessGroupChild,
    stdin: Option<ChildStdin>,
    stdout: BoundedLineReader<BufReader<ChildStdout>>,
    stderr: StderrDrainer,
    next_client_id: i64,
    write_timeout: std::time::Duration,
}

impl SpawnedCodex {
    const fn allocate_client_id(&mut self) -> CodexWireId {
        let id = self.next_client_id;
        self.next_client_id = self.next_client_id.saturating_add(1);
        CodexWireId::Int(id)
    }

    async fn send_frame(&mut self, frame: &CodexOutboundFrame) -> Result<(), DriverError> {
        let Some(stdin) = &mut self.stdin else {
            return Err(DriverError::SessionClosed);
        };
        write_outbound_frame_with_timeout(stdin, frame, self.write_timeout).await
    }

    async fn call_raw_rpc(
        &mut self,
        request_id: &CodexWireId,
        frame: &CodexOutboundFrame,
        method_label: &str,
    ) -> Result<Value, DriverError> {
        self.send_frame(frame).await?;
        loop {
            let Some(line) = self.stdout.next_line().await.map_err(DriverError::from)? else {
                return Err(DriverError::Runtime {
                    message: format!(
                        "codex app-server exited before responding to `{method_label}`"
                    ),
                });
            };
            match decode_inbound_line(&line)? {
                CodexInboundFrame::ServerNotification(_) => {}
                CodexInboundFrame::ServerRequest(req) => {
                    let reply = CodexOutboundFrame::ServerRequestError {
                        id: req.id,
                        error: CodexRpcError {
                            code: RPC_CODE_METHOD_NOT_FOUND,
                            message: format!(
                                "unsupported Codex server request during startup: {}",
                                req.method
                            ),
                            data: None,
                        },
                    };
                    self.send_frame(&reply).await?;
                }
                CodexInboundFrame::ClientResponse(resp) => {
                    if resp.id() != Some(request_id) {
                        continue;
                    }
                    return match resp {
                        CodexRpcResponse::Ok { result, .. } => Ok(result),
                        CodexRpcResponse::Err { error, .. } => Err(DriverError::ProviderRpc {
                            code: error.code,
                            message: error.message,
                        }),
                    };
                }
            }
        }
    }

    async fn call_translated_rpc(
        &mut self,
        translator: &mut CodexTranslator,
        request_id: &CodexWireId,
        frame: &CodexOutboundFrame,
        method_label: &str,
    ) -> Result<(), DriverError> {
        translator.register_outbound_frame(frame, None)?;
        self.send_frame(frame).await?;
        loop {
            let Some(line) = self.stdout.next_line().await.map_err(DriverError::from)? else {
                return Err(DriverError::Runtime {
                    message: format!(
                        "codex app-server exited before responding to `{method_label}`"
                    ),
                });
            };
            let decoded = decode_inbound_line(&line)?;
            let matched = matches!(
                &decoded,
                CodexInboundFrame::ClientResponse(resp) if resp.id() == Some(request_id)
            );
            let feed_res = translator.feed_inbound_frame(decoded);
            for outbound in translator.drain_outbound_responses() {
                self.send_frame(&outbound).await?;
            }
            feed_res?;
            if matched {
                return Ok(());
            }
        }
    }
}

fn spawn_codex_process(
    config: &CodexDriverConfig,
    launch_args: &CodexLaunchArgs,
) -> Result<SpawnedCodex, DriverError> {
    let mut cmd = Command::new(config.executable());
    cmd.args(launch_args.as_slice())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for (name, value) in &launch_args.mcp_env {
        cmd.env(name, value);
    }
    if let Some(spec) = &launch_args.isolation {
        for var in spec.env_vars() {
            cmd.env(var.name(), var.value());
        }
    }

    tracing::debug!(
        executable = %config.executable().display(),
        args = ?launch_args,
        isolated_home = launch_args.isolation.is_some(),
        "spawning codex app-server subprocess"
    );

    let mut child = ProcessGroupChild::spawn(cmd).map_err(|err| match err.kind() {
        ErrorKind::NotFound | ErrorKind::PermissionDenied => DriverError::CliNotInstalled {
            driver: DriverKind::Codex,
            detail: format!(
                "failed to launch `{}`: {err}",
                config.executable().display()
            ),
            install_hint: Some(
                harn_protocol::driver_descriptor(DriverKind::Codex)
                    .install
                    .summary,
            ),
        },
        _ => DriverError::Runtime {
            message: format!("failed to spawn `{}`: {err}", config.executable().display()),
        },
    })?;

    let stdin = child.take_stdin().ok_or_else(|| DriverError::Runtime {
        message: "spawned codex child missing piped stdin".to_owned(),
    })?;
    let stdout = child.take_stdout().ok_or_else(|| DriverError::Runtime {
        message: "spawned codex child missing piped stdout".to_owned(),
    })?;
    let stderr = child.take_stderr().ok_or_else(|| DriverError::Runtime {
        message: "spawned codex child missing piped stderr".to_owned(),
    })?;

    Ok(SpawnedCodex {
        child,
        stdin: Some(stdin),
        stdout: BoundedLineReader::new(BufReader::new(stdout), MAX_FRAME_BYTES),
        stderr: StderrDrainer::spawn(stderr),
        next_client_id: 1,
        write_timeout: config.write_timeout(),
    })
}

async fn initialize_probe(
    proc: &mut SpawnedCodex,
    config: &CodexDriverConfig,
) -> Result<CodexInitializeResult, DriverError> {
    let init_id = proc.allocate_client_id();
    let init_req = build_initialize_request(init_id.clone(), config.client_info());
    let init_val = proc.call_raw_rpc(&init_id, &init_req, "initialize").await?;
    let init_info: CodexInitializeResult = serde_json::from_value(init_val)
        .map_err(|err| DriverError::protocol_json("failed to decode initialize result", err))?;
    proc.send_frame(&build_initialized_notification()).await?;
    Ok(init_info)
}

async fn run_health_probe(
    proc: &mut SpawnedCodex,
    init_info: CodexInitializeResult,
    isolated_home: Option<&Path>,
) -> Result<DriverHealth, DriverError> {
    let cli_version = extract_cli_version(init_info.user_agent.as_deref());

    let acct_id = proc.allocate_client_id();
    let acct_req = build_account_read_request(acct_id.clone());
    let acct_val = proc
        .call_raw_rpc(&acct_id, &acct_req, "account/read")
        .await?;
    let acct_result: CodexAccountReadResult = serde_json::from_value(acct_val)
        .map_err(|err| DriverError::protocol_json("failed to decode account/read result", err))?;
    let auth = acct_result.to_auth_status(isolated_home);

    let models = fetch_all_models(proc).await?;

    let prof_id = proc.allocate_client_id();
    let prof_req = build_permission_profile_list_request(prof_id.clone());
    let prof_val = proc
        .call_raw_rpc(&prof_id, &prof_req, "permissionProfile/list")
        .await?;
    let profiles = parse_permission_profile_list(prof_val)?;

    let reqs_id = proc.allocate_client_id();
    let reqs_req = build_config_requirements_read_request(reqs_id.clone());
    let reqs_val = proc
        .call_raw_rpc(&reqs_id, &reqs_req, "configRequirements/read")
        .await?;
    let requirements = parse_config_requirements(reqs_val)?;

    // Unauthenticated accounts reject rate-limit reads with RPC error -32600.
    let quota = if matches!(auth, AuthStatus::Unauthenticated { .. }) {
        None
    } else {
        read_quota(proc).await?
    };

    let allowed_permission_modes =
        resolve_allowed_permission_modes(&profiles, requirements.as_ref());
    let default_permission_mode = default_codex_permission_mode(&allowed_permission_modes);

    Ok(DriverHealth {
        supports_system_prompt_append: None,
        quota_support: harn_protocol::driver_descriptor(DriverKind::Codex).quota_support,
        tier: None,
        kind: DriverKind::Codex,
        agent_name: Some(harn_protocol::driver_descriptor(DriverKind::Codex).display_name),
        cli_version,
        auth,
        models,
        allowed_permission_modes,
        default_permission_mode,
        quota,
    })
}

async fn fetch_all_models(proc: &mut SpawnedCodex) -> Result<Vec<ModelInfo>, DriverError> {
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;

    for _ in 0..MAX_MODEL_LIST_PAGES {
        let req_id = proc.allocate_client_id();
        let req = build_model_list_request(req_id.clone(), cursor.as_deref());
        let val = proc.call_raw_rpc(&req_id, &req, "model/list").await?;
        let page: CodexModelListResult = serde_json::from_value(val)
            .map_err(|err| DriverError::protocol_json("failed to decode model/list result", err))?;
        models.extend(page.to_model_infos());

        match page.next_cursor {
            Some(next) if !next.is_empty() && cursor.as_deref() != Some(next.as_str()) => {
                cursor = Some(next);
            }
            _ => break,
        }
    }

    Ok(models)
}

async fn read_quota(proc: &mut SpawnedCodex) -> Result<Option<QuotaSnapshot>, DriverError> {
    let req_id = proc.allocate_client_id();
    let req = build_account_rate_limits_read_request(req_id.clone());
    match proc
        .call_raw_rpc(&req_id, &req, "account/rateLimits/read")
        .await
    {
        Ok(val) => Ok(Some(parse_quota_snapshot(val)?)),
        // Accounts without plan quotas (unauthenticated or API-key) reject this RPC (e.g. -32600);
        // treat provider RPC rejections as absent quota while propagating transport/protocol errors.
        Err(DriverError::ProviderRpc { code, message }) => {
            tracing::debug!(
                code,
                message = %message,
                "account/rateLimits/read unavailable during probe; continuing with quota=None"
            );
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

async fn run_session_handshake(
    proc: &mut SpawnedCodex,
    translator: &mut CodexTranslator,
    config: &CodexDriverConfig,
    spec: &SessionStartSpec,
    permission_mode: CodexPermissionMode,
) -> Result<(), DriverError> {
    // 1. initialize -> initialized
    let init_id = proc.allocate_client_id();
    let init_req = build_initialize_request(init_id.clone(), config.client_info());
    proc.call_translated_rpc(translator, &init_id, &init_req, "initialize")
        .await?;
    proc.send_frame(&build_initialized_notification()).await?;

    // 2. Pre-flight account/read to fail fast on unauthenticated instances (Spike 1 §5.3).
    let acct_id = proc.allocate_client_id();
    let acct_req = build_account_read_request(acct_id.clone());
    proc.call_translated_rpc(translator, &acct_id, &acct_req, "account/read")
        .await?;
    if let Some(AuthStatus::Unauthenticated { guidance }) = translator.auth_status() {
        return Err(DriverError::Unauthenticated {
            driver: DriverKind::Codex,
            detail: "Codex account is not authenticated for this home directory".to_owned(),
            guidance: guidance.clone(),
        });
    }

    // 3. thread/resume or thread/start (translator enforces three-axis permission verification).
    let thread_req_id = proc.allocate_client_id();
    let (method_label, thread_req) = if let Some(existing_id) = spec.existing_session_id.as_deref()
    {
        (
            "thread/resume",
            build_thread_resume_request(
                thread_req_id.clone(),
                &CodexThreadResumeParams {
                    provider_thread_id: existing_id,
                    cwd: &spec.workspace_path,
                    model: spec.model_id.as_deref(),
                    permission_mode,
                },
            ),
        )
    } else {
        (
            "thread/start",
            build_thread_start_request(
                thread_req_id.clone(),
                &CodexThreadStartParams {
                    cwd: &spec.workspace_path,
                    model: spec.model_id.as_deref(),
                    permission_mode,
                    persistence: ThreadPersistence::Persistent,
                },
            ),
        )
    };
    proc.call_translated_rpc(translator, &thread_req_id, &thread_req, method_label)
        .await?;

    if translator.provider_thread_id().is_none() {
        return Err(DriverError::protocol(format!(
            "codex `{method_label}` response did not establish a provider thread id"
        )));
    }
    Ok(())
}

/// Extracts a concise CLI version token from Codex's `initialize.userAgent` string (for example,
/// `"harn/0.174.0 (Ubuntu ...)"` -> `"0.174.0"`).
#[must_use]
fn extract_cli_version(user_agent: Option<&str>) -> Option<String> {
    let trimmed = user_agent?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let first_token = trimmed.split_whitespace().next()?;
    if let Some((_, version)) = first_token.split_once('/')
        && !version.is_empty()
    {
        return Some(version.to_owned());
    }
    Some(trimmed.to_owned())
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CodexDriver>();
};

#[cfg(test)]
mod tests {
    use super::extract_cli_version;

    #[test]
    fn extracts_cli_version_from_user_agent() {
        assert_eq!(
            extract_cli_version(Some("harn/0.174.0 (Ubuntu 26.4.0; x86_64) dumb")),
            Some("0.174.0".to_owned())
        );
        assert_eq!(
            extract_cli_version(Some("codex-cli/0.173.0")),
            Some("0.173.0".to_owned())
        );
        assert_eq!(
            extract_cli_version(Some("custom-agent")),
            Some("custom-agent".to_owned())
        );
        assert_eq!(extract_cli_version(Some("   ")), None);
        assert_eq!(extract_cli_version(None), None);
    }
}
