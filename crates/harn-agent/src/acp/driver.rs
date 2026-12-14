//! Live ACP driver for health probing and session initialization.

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema as acp;
use harn_protocol::{DriverKind, QuotaSnapshot};
use tokio::time::timeout;

use crate::redaction::SecretRedactor;
use crate::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverCapabilities, DriverError,
    DriverHealth, DriverProbeSpec, SessionStartSpec,
};

use super::config::{AcpDriverConfig, AcpLaunch};
use super::session::AcpSession;
use super::state::{SessionState, mcp_servers};
use super::transport::{ACP_ERR_AUTH_REQUIRED, Connection, runtime};

/// Live stdio driver for per-instance ACP v1 agents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpDriver {
    config: AcpDriverConfig,
}

impl AcpDriver {
    /// Creates a driver that resolves each configured ACP registry identifier.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a driver with a custom launch override or timeouts.
    #[must_use]
    pub fn with_config(config: AcpDriverConfig) -> Self {
        Self { config }
    }

    async fn probe(&self, spec: DriverProbeSpec) -> Result<DriverHealth, DriverError> {
        let launch = self.config.resolve(spec.acp_registry_id.as_deref())?;
        let workspace = tempfile::tempdir()
            .map_err(|err| runtime(format!("could not create ACP probe directory: {err}")))?;
        let mut connection = Connection::spawn(
            &launch,
            &self.config,
            workspace.path(),
            spec.isolated_home_dir.as_deref(),
            SecretRedactor::default(),
        )?;
        let result = timeout(self.config.handshake_timeout, async {
            let mut state = SessionState::default();
            let init = initialize(&mut connection, &mut state).await?;
            let name = agent_name(&init, &launch, spec.acp_registry_id.as_deref());
            let response = connection
                .call(acp::NewSessionRequest::new(workspace.path()), &mut state)
                .await;
            let mut tier = None;
            let auth = match response {
                Ok(session) => {
                    tier = super::agy::tier(&init.agent_capabilities, session.meta.as_ref());
                    state.initialize(session.modes, session.config_options);
                    let selection = match &spec.model_id {
                        Some(model) => {
                            state
                                .select(
                                    &mut connection,
                                    &session.session_id,
                                    acp::SessionConfigOptionCategory::Model,
                                    model,
                                )
                                .await
                        }
                        None => Ok(()),
                    };
                    let closed = if init.agent_capabilities.session_capabilities.close.is_some() {
                        connection
                            .call(
                                acp::CloseSessionRequest::new(session.session_id),
                                &mut state,
                            )
                            .await
                            .map(|_| ())
                    } else {
                        Ok(())
                    };
                    selection.and(closed)?;
                    // ACP v1 has no stable account-state query. A successful
                    // session/new can precede authentication at prompt time.
                    AuthStatus::Unknown
                }
                Err(DriverError::ProviderRpc {
                    code: ACP_ERR_AUTH_REQUIRED,
                    ..
                }) => AuthStatus::Unauthenticated {
                    login_hint: login_hint(&init, &name),
                },
                Err(err) => return Err(err),
            };
            Ok(DriverHealth {
                kind: DriverKind::Acp,
                agent_name: Some(name),
                cli_version: init.agent_info.map(|info| info.version),
                supports_system_prompt_append: (spec.acp_registry_id.as_deref() == Some("agy"))
                    .then(|| super::agy::supports_append(&init.agent_capabilities)),
                tier,
                auth,
                models: state.models(),
                allowed_permission_modes: state.permission_modes(),
                default_permission_mode: state.default_permission_mode(),
                quota: None,
            })
        })
        .await
        .map_err(|_| runtime("ACP health probe timed out"))
        .and_then(|result| result);
        connection.shutdown(result).await
    }

    async fn start(&self, spec: SessionStartSpec) -> Result<AcpSession, DriverError> {
        let launch = self.config.resolve(spec.acp_registry_id.as_deref())?;
        let mut connection = Connection::spawn(
            &launch,
            &self.config,
            &spec.workspace_path,
            spec.isolated_home_dir.as_deref(),
            SecretRedactor::from_mcp_servers(&spec.shared_mcp_servers),
        )?;
        // Agy reports each prompt's own token counts despite ACP v1's cumulative field docs.
        if spec.acp_registry_id.as_deref() == Some("agy") {
            connection.accounting = super::transport::PromptAccounting::AgyTurn;
        }
        let mut state = SessionState::default();
        let handshake = timeout(self.config.handshake_timeout, async {
            let init = initialize(&mut connection, &mut state).await?;
            let capabilities = init.agent_capabilities.clone();
            let session = setup_session(&mut connection, &mut state, &spec, &capabilities).await;
            let id = match session {
                Err(DriverError::ProviderRpc {
                    code: ACP_ERR_AUTH_REQUIRED,
                    message,
                }) => {
                    let name = agent_name(&init, &launch, spec.acp_registry_id.as_deref());
                    return Err(DriverError::Unauthenticated {
                        driver: DriverKind::Acp,
                        detail: message,
                        login_hint: login_hint(&init, &name),
                    });
                }
                result => result?,
            };
            let configured = configure_session(&mut connection, &mut state, &id, &spec).await;
            if configured.is_err() && capabilities.session_capabilities.close.is_some() {
                let _ = connection
                    .call(acp::CloseSessionRequest::new(id.clone()), &mut state)
                    .await;
            }
            configured?;
            Ok((id, capabilities.session_capabilities))
        })
        .await
        .map_err(|_| runtime("ACP session setup timed out"))
        .and_then(|result| result);
        match handshake {
            Ok((id, capabilities)) => Ok(AcpSession::spawn(
                connection,
                id,
                state,
                capabilities,
                &self.config,
            )),
            Err(err) => connection.shutdown(Err(err)).await,
        }
    }
}

impl AgentDriver for AcpDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Acp
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            native_permission_modes: Vec::new(),
            supports_plan_mode: false,
            supports_reasoning_stream: true,
            supports_usage_reporting: true,
        }
    }

    fn probe_health(
        &self,
        spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        Box::pin(self.probe(spec))
    }

    fn refresh_quota(
        &self,
        spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<Option<QuotaSnapshot>, DriverError>> {
        Box::pin(async move {
            if spec.acp_registry_id.as_deref() != Some("agy") {
                return Ok(None);
            }
            let launch = self.config.resolve(spec.acp_registry_id.as_deref())?;
            let command = launch.command(spec.isolated_home_dir.as_deref());
            super::agy::usage(command, self.config.handshake_timeout)
                .await
                .map(Some)
        })
    }

    fn start_session(
        &self,
        spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        Box::pin(async move { Ok(Box::new(self.start(spec).await?) as Box<dyn AgentSession>) })
    }
}

async fn initialize(
    connection: &mut Connection,
    state: &mut SessionState,
) -> Result<acp::InitializeResponse, DriverError> {
    let response = connection
        .call(
            acp::InitializeRequest::new(ProtocolVersion::V1)
                .client_capabilities(
                    acp::ClientCapabilities::new().plan(acp::PlanCapabilities::new()),
                )
                .client_info(
                    acp::Implementation::new("harn", env!("CARGO_PKG_VERSION"))
                        .title("Harn".to_owned()),
                ),
            state,
        )
        .await?;
    if response.protocol_version != ProtocolVersion::V1 {
        return Err(DriverError::protocol(
            "agent does not support ACP protocol version 1",
        ));
    }
    Ok(response)
}

fn agent_name(init: &acp::InitializeResponse, launch: &AcpLaunch, id: Option<&str>) -> String {
    init.agent_info
        .as_ref()
        .map(|info| info.title.as_ref().unwrap_or(&info.name).clone())
        .or_else(|| {
            id.filter(|id| !id.chars().any(char::is_whitespace))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            launch
                .executable
                .file_name()
                .unwrap_or(launch.executable.as_os_str())
                .to_string_lossy()
                .into_owned()
        })
}

fn login_hint(init: &acp::InitializeResponse, name: &str) -> Option<String> {
    let methods: Vec<_> = init
        .auth_methods
        .iter()
        .map(acp::AuthMethod::name)
        .collect();
    if methods.is_empty() {
        Some(format!("Authenticate using the {name} CLI."))
    } else {
        Some(format!("Authenticate using {name}: {}", methods.join(", ")))
    }
}

async fn setup_session(
    connection: &mut Connection,
    state: &mut SessionState,
    spec: &SessionStartSpec,
    capabilities: &acp::AgentCapabilities,
) -> Result<acp::SessionId, DriverError> {
    let servers = mcp_servers(&spec.shared_mcp_servers, &capabilities.mcp_capabilities);
    let meta = super::agy::session_meta(spec, capabilities);
    if meta.is_some() {
        connection.redactor = SecretRedactor::for_session(
            &spec.shared_mcp_servers,
            spec.system_prompt_append.as_deref(),
        );
    }
    let cwd = &spec.workspace_path;
    if let Some(existing) = &spec.existing_session_id {
        let id = acp::SessionId::new(existing.clone());
        if capabilities.session_capabilities.resume.is_some() {
            let response = connection
                .call(
                    acp::ResumeSessionRequest::new(id.clone(), cwd)
                        .mcp_servers(servers)
                        .meta(meta),
                    state,
                )
                .await?;
            state.initialize(response.modes, response.config_options);
            return Ok(id);
        }
        if capabilities.load_session {
            let response = connection
                .call(
                    acp::LoadSessionRequest::new(id.clone(), cwd)
                        .mcp_servers(servers)
                        .meta(meta),
                    state,
                )
                .await?;
            state.initialize(response.modes, response.config_options);
            return Ok(id);
        }
    }
    let response = connection
        .call(
            acp::NewSessionRequest::new(cwd)
                .mcp_servers(servers)
                .meta(meta),
            state,
        )
        .await?;
    state.initialize(response.modes, response.config_options);
    Ok(response.session_id)
}

async fn configure_session(
    connection: &mut Connection,
    state: &mut SessionState,
    id: &acp::SessionId,
    spec: &SessionStartSpec,
) -> Result<(), DriverError> {
    if let Some(model) = &spec.model_id {
        state
            .select(
                connection,
                id,
                acp::SessionConfigOptionCategory::Model,
                model,
            )
            .await?;
    }

    let modes = state.permission_modes();
    let mode = &spec.permission_mode;
    if !modes.is_empty() && !modes.iter().any(|entry| &entry.id == mode) {
        return Err(DriverError::UnsupportedPermissionMode {
            mode: mode.clone(),
            reason: "mode is not advertised by this ACP agent".to_owned(),
        });
    }
    // Explicit mode selection prevents agents such as Qwen from staying in default
    // "auto" mode and bypassing human approval.
    if !modes.is_empty() && state.current_mode.as_ref() != Some(mode) {
        if state.modes.as_ref().is_some_and(|state| {
            state
                .available_modes
                .iter()
                .any(|entry| entry.id.0.as_ref() == mode)
        }) {
            // A successful set_mode may omit an update. A changed revision with
            // a different mode confirms an explicit mismatch.
            let previous_revision = state.mode_revision;
            connection
                .call(
                    acp::SetSessionModeRequest::new(
                        id.clone(),
                        acp::SessionModeId::new(mode.clone()),
                    ),
                    state,
                )
                .await?;
            if state.mode_revision != previous_revision && state.current_mode.as_ref() != Some(mode)
            {
                return Err(DriverError::UnsupportedPermissionMode {
                    mode: mode.clone(),
                    reason: "ACP agent reported a different current mode after session/set_mode"
                        .to_owned(),
                });
            }
            state.current_mode = Some(mode.clone());
        } else if let Some((option, _)) = state.selector(acp::SessionConfigOptionCategory::Mode) {
            let response = connection
                .call(
                    acp::SetSessionConfigOptionRequest::new(
                        id.clone(),
                        option.id.clone(),
                        acp::SessionConfigValueId::new(mode.clone()),
                    ),
                    state,
                )
                .await?;
            state.set_config_options(response.config_options);
            if state.current_mode.as_ref() != Some(mode) {
                return Err(DriverError::UnsupportedPermissionMode {
                    mode: mode.clone(),
                    reason: "ACP agent did not select requested mode".to_owned(),
                });
            }
        }
    }
    Ok(())
}
