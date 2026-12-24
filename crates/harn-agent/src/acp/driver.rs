//! Live ACP driver for health probing and session initialization.

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema as acp;
use harn_protocol::{DriverKind, ProviderQuotaSupport, QuotaSnapshot};
use tokio::time::timeout;

use crate::redaction::SecretRedactor;
use crate::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, SessionStartSpec,
};

use super::config::{AcpAgent, AcpDriverConfig, AcpVendorPreset};
use super::session::AcpSession;
use super::state::{SessionState, mcp_servers};
use super::transport::{ACP_ERR_AUTH_REQUIRED, Connection, runtime};

/// Live stdio driver for per-instance ACP v1 agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpDriver {
    agent: AcpAgent,
    config: AcpDriverConfig,
}

impl AcpDriver {
    /// Creates a driver for the selected agent using its built-in command.
    #[must_use]
    pub fn new(agent: AcpAgent) -> Self {
        Self::with_config(agent, AcpDriverConfig::default())
    }

    /// Creates a driver with a custom launch override or timeouts.
    #[must_use]
    pub const fn with_config(agent: AcpAgent, config: AcpDriverConfig) -> Self {
        Self { agent, config }
    }

    async fn probe(&self, spec: DriverProbeSpec) -> Result<DriverHealth, DriverError> {
        let launch = self.config.resolve(self.agent);
        let workspace = tempfile::tempdir()
            .map_err(|err| runtime(format!("could not create ACP probe directory: {err}")))?;
        let cwd = workspace
            .path()
            .canonicalize()
            .map_err(|err| runtime(format!("could not canonicalize ACP probe directory: {err}")))?;
        let preset = AcpVendorPreset::for_agent(self.agent);
        let mut connection = Connection::spawn(
            self.kind(),
            &launch,
            &self.config,
            &cwd,
            spec.isolated_home_dir.as_deref(),
            SecretRedactor::default(),
        )?;
        let result = timeout(self.config.handshake_timeout, async {
            let mut state = SessionState::default();
            let init = initialize(&mut connection, &mut state).await?;
            let name = agent_name(&init, &preset.display_name);
            let response = connection
                .call(acp::NewSessionRequest::new(cwd), &mut state)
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
                                    &acp::SessionConfigOptionCategory::Model,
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
                    guidance: crate::build_auth_guidance(
                        self.kind(),
                        spec.isolated_home_dir.as_deref(),
                        Some(&auth_instructions(&init, &name)),
                    ),
                },
                Err(err) => return Err(err),
            };
            let models = state.models(preset.eager_per_model_effort_probe);
            Ok(DriverHealth {
                kind: self.kind(),
                agent_name: Some(name),
                cli_version: init.agent_info.map(|info| info.version),
                supports_system_prompt_append: preset
                    .accepts_system_prompt_append
                    .then(|| super::agy::supports_append(&init.agent_capabilities)),
                quota_support: preset.quota_support,
                tier,
                auth,
                models,
                allowed_permission_modes: state.permission_modes(),
                default_permission_mode: state
                    .default_permission_mode(preset.preferred_default_modes),
                quota: None,
            })
        })
        .await
        .map_err(|_| runtime("ACP health probe timed out"))
        .and_then(|result| result);
        connection.shutdown(result).await
    }

    async fn start(&self, spec: SessionStartSpec) -> Result<AcpSession, DriverError> {
        crate::mcp::validate_mcp_servers(&spec.shared_mcp_servers, spec.worker_bridge.as_ref())?;
        let launch = self.config.resolve(self.agent);
        let preset = AcpVendorPreset::for_agent(self.agent);
        let mut connection = Connection::spawn(
            self.kind(),
            &launch,
            &self.config,
            &spec.workspace_path,
            spec.isolated_home_dir.as_deref(),
            SecretRedactor::for_session(
                &spec.shared_mcp_servers,
                spec.worker_bridge.as_ref(),
                None,
            ),
        )?;
        connection.accounting = preset.prompt_accounting;
        let mut state = SessionState::default();
        let handshake = timeout(self.config.handshake_timeout, async {
            let init = initialize(&mut connection, &mut state).await?;
            let capabilities = init.agent_capabilities.clone();
            let session = setup_session(
                &mut connection,
                &mut state,
                &spec,
                &capabilities,
                preset.accepts_system_prompt_append,
            )
            .await;
            let (id, start_kind) = match session {
                Err(DriverError::ProviderRpc {
                    code: ACP_ERR_AUTH_REQUIRED,
                    message,
                }) => {
                    let name = agent_name(&init, &preset.display_name);
                    return Err(DriverError::Unauthenticated {
                        driver: self.kind(),
                        detail: message,
                        guidance: crate::build_auth_guidance(
                            self.kind(),
                            spec.isolated_home_dir.as_deref(),
                            Some(&auth_instructions(&init, &name)),
                        ),
                    });
                }
                result => result?,
            };
            let configured =
                configure_session(&mut connection, &mut state, &id, &spec, start_kind).await;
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
                preset.dialect,
                &self.config,
            )),
            Err(err) => connection.shutdown(Err(err)).await,
        }
    }
}

impl AgentDriver for AcpDriver {
    fn kind(&self) -> DriverKind {
        self.agent.driver_kind()
    }

    fn executable(&self) -> std::path::PathBuf {
        self.config.resolve(self.agent).executable
    }
    fn instance_profile(&self) -> DriverInstanceProfile {
        let preset = AcpVendorPreset::for_agent(self.agent);
        DriverInstanceProfile {
            accepts_system_prompt_append: preset.accepts_system_prompt_append,
            restart_session_after_interrupt: preset.dialect.restart_runtime_after_interrupt,
            supports_model_scoped_probe: harn_protocol::driver_descriptor(self.kind()).model_probe
                == harn_protocol::ModelProbeSupport::PerModel,
            static_default_permission_mode: None,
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
            if AcpVendorPreset::for_agent(self.agent).quota_support
                != ProviderQuotaSupport::Independent
            {
                return Ok(None);
            }
            let launch = self.config.resolve(self.agent);
            let command = launch.command(self.kind(), spec.isolated_home_dir.as_deref());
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
                    acp::ClientCapabilities::new()
                        .plan(acp::PlanCapabilities::new())
                        .elicitation(
                            acp::ElicitationCapabilities::new()
                                .form(acp::ElicitationFormCapabilities::new()),
                        ),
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

fn agent_name(init: &acp::InitializeResponse, display_name: &str) -> String {
    init.agent_info.as_ref().map_or_else(
        || display_name.to_owned(),
        |info| info.title.as_ref().unwrap_or(&info.name).clone(),
    )
}

fn auth_instructions(init: &acp::InitializeResponse, name: &str) -> String {
    let methods: Vec<_> = init
        .auth_methods
        .iter()
        .map(acp::AuthMethod::name)
        .collect();
    if methods.is_empty() {
        format!("Authenticate using the {name} CLI.")
    } else {
        format!("Authenticate using {name}: {}", methods.join(", "))
    }
}

#[derive(PartialEq, Eq)]
enum SessionStartKind {
    Created,
    Resumed,
}

async fn setup_session(
    connection: &mut Connection,
    state: &mut SessionState,
    spec: &SessionStartSpec,
    capabilities: &acp::AgentCapabilities,
    accepts_system_prompt_append: bool,
) -> Result<(acp::SessionId, SessionStartKind), DriverError> {
    let servers = mcp_servers(spec, &capabilities.mcp_capabilities);
    let meta = super::agy::session_meta(spec, capabilities, accepts_system_prompt_append);
    if meta.is_some() {
        connection.redactor = SecretRedactor::for_session(
            &spec.shared_mcp_servers,
            spec.worker_bridge.as_ref(),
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
            return Ok((id, SessionStartKind::Resumed));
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
            return Ok((id, SessionStartKind::Resumed));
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
    Ok((response.session_id, SessionStartKind::Created))
}

async fn configure_session(
    connection: &mut Connection,
    state: &mut SessionState,
    id: &acp::SessionId,
    spec: &SessionStartSpec,
    start_kind: SessionStartKind,
) -> Result<(), DriverError> {
    if let Some(model) = &spec.model_id {
        state
            .select(
                connection,
                id,
                &acp::SessionConfigOptionCategory::Model,
                model,
            )
            .await?;
    }

    let modes = state.permission_modes();
    let Some(mode) = &spec.permission_mode else {
        if modes.is_empty() {
            return Ok(());
        }
        return Err(DriverError::UnsupportedPermissionMode {
            mode: "<default>".to_owned(),
            reason: "this ACP agent requires an explicit permission mode".to_owned(),
        });
    };
    if !modes.iter().any(|entry| &entry.id == mode) {
        return Err(DriverError::UnsupportedPermissionMode {
            mode: mode.clone(),
            reason: "mode is not advertised by this ACP agent".to_owned(),
        });
    }
    // Resume and load can report a stale mode while the agent resets to auto-approval.
    if start_kind == SessionStartKind::Created && state.current_mode.as_ref() == Some(mode) {
        return Ok(());
    }
    if let Some((option, selector)) = state.selector(&acp::SessionConfigOptionCategory::Mode)
        && super::state::values(selector)
            .iter()
            .any(|entry| entry.value.0.as_ref() == mode)
    {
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
        // Only the response can confirm selection, even after a matching update.
        state.current_mode = None;
        state.set_config_options(response.config_options);
        if state.current_mode.as_ref() != Some(mode) {
            return Err(DriverError::UnsupportedPermissionMode {
                mode: mode.clone(),
                reason: "ACP agent did not select requested mode".to_owned(),
            });
        }
    } else {
        // A successful set_mode may omit an update. A changed revision with
        // a different mode confirms an explicit mismatch.
        let previous_revision = state.mode_revision;
        connection
            .call(
                acp::SetSessionModeRequest::new(id.clone(), acp::SessionModeId::new(mode.clone())),
                state,
            )
            .await?;
        if state.mode_revision != previous_revision && state.current_mode.as_ref() != Some(mode) {
            return Err(DriverError::UnsupportedPermissionMode {
                mode: mode.clone(),
                reason: "ACP agent reported a different current mode after session/set_mode"
                    .to_owned(),
            });
        }
        state.current_mode = Some(mode.clone());
    }
    Ok(())
}
