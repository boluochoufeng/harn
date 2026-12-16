//! Dynamic ACP session configuration and capability-filtered MCP overlays.

use agent_client_protocol::v1::schema as acp;
use harn_protocol::{
    McpServerSpec, ModelInfo, PermissionModeOption, ReasoningEffortCatalog, ReasoningEffortOption,
};

use crate::{
    DriverError, SessionStartSpec, WORKER_BRIDGE_BOOTSTRAP_ENV, WORKER_BRIDGE_SERVER_NAME,
};

use super::transport::Connection;

/// Dynamic session selectors from both ACP modes and configuration options.
#[derive(Default)]
pub(super) struct SessionState {
    pub modes: Option<acp::SessionModeState>,
    pub config_options: Vec<acp::SessionConfigOption>,
    initial_model: Option<String>,
    pub current_mode: Option<String>,
    pub mode_revision: u64,
}

impl SessionState {
    pub fn initialize(
        &mut self,
        modes: Option<acp::SessionModeState>,
        config_options: Option<Vec<acp::SessionConfigOption>>,
    ) {
        if let Some(modes) = modes {
            self.current_mode = Some(modes.current_mode_id.to_string());
            self.modes = Some(modes);
        }
        if let Some(options) = config_options {
            self.set_config_options(options);
        }
        self.initial_model = self
            .selector(&acp::SessionConfigOptionCategory::Model)
            .map(|(_, selector)| selector.current_value.to_string());
    }

    pub fn set_config_options(&mut self, options: Vec<acp::SessionConfigOption>) {
        self.config_options = options;
        if let Some((_, selector)) = self.selector(&acp::SessionConfigOptionCategory::Mode) {
            self.current_mode = Some(selector.current_value.to_string());
            self.mode_revision += 1;
        }
    }

    pub fn update(&mut self, update: &acp::SessionUpdate) {
        match update {
            acp::SessionUpdate::CurrentModeUpdate(mode) => {
                self.current_mode = Some(mode.current_mode_id.to_string());
                self.mode_revision += 1;
            }
            acp::SessionUpdate::ConfigOptionUpdate(options) => {
                self.set_config_options(options.config_options.clone());
            }
            _ => {}
        }
    }

    pub fn selector(
        &self,
        category: &acp::SessionConfigOptionCategory,
    ) -> Option<(&acp::SessionConfigOption, &acp::SessionConfigSelect)> {
        self.config_options.iter().find_map(|option| {
            let acp::SessionConfigKind::Select(selector) = &option.kind else {
                return None;
            };
            (option.category.as_ref() == Some(category)
                || matches!(
                    (category, option.id.0.as_ref()),
                    (acp::SessionConfigOptionCategory::Mode, "mode")
                        | (acp::SessionConfigOptionCategory::Model, "model")
                        | (
                            acp::SessionConfigOptionCategory::ThoughtLevel,
                            "thought_level"
                        )
                ))
            .then_some((option, selector))
        })
    }

    pub async fn select(
        &mut self,
        connection: &mut Connection,
        session_id: &acp::SessionId,
        category: &acp::SessionConfigOptionCategory,
        value: &str,
    ) -> Result<(), DriverError> {
        let name = match category {
            acp::SessionConfigOptionCategory::Model => "model",
            acp::SessionConfigOptionCategory::ThoughtLevel => "reasoning effort",
            _ => "configuration",
        };
        let (option, selector) = self.selector(category).ok_or_else(|| {
            DriverError::protocol(format!("ACP agent has no {name} selector for '{value}'"))
        })?;
        if selector.current_value.0.as_ref() == value {
            return Ok(());
        }
        if !values(selector)
            .iter()
            .any(|entry| entry.value.0.as_ref() == value)
        {
            return Err(DriverError::protocol(format!(
                "ACP agent does not offer {name} '{value}'"
            )));
        }

        let request = acp::SetSessionConfigOptionRequest::new(
            session_id.clone(),
            option.id.clone(),
            acp::SessionConfigValueId::new(value.to_owned()),
        );
        let response = connection.call(request, self).await?;
        self.set_config_options(response.config_options);
        if self
            .selector(category)
            .is_none_or(|(_, selected)| selected.current_value.0.as_ref() != value)
        {
            return Err(DriverError::protocol(format!(
                "ACP agent did not select requested {name} '{value}'"
            )));
        }
        Ok(())
    }

    pub fn permission_modes(&self) -> Vec<PermissionModeOption> {
        let mut modes: Vec<_> = self
            .modes
            .iter()
            .flat_map(|state| &state.available_modes)
            .map(|mode| PermissionModeOption {
                id: mode.id.to_string(),
                label: mode.name.clone(),
                description: mode.description.clone(),
                is_read_only_hint: None,
            })
            .collect();
        if let Some((_, selector)) = self.selector(&acp::SessionConfigOptionCategory::Mode) {
            for option in values(selector) {
                let mode = PermissionModeOption {
                    id: option.value.to_string(),
                    label: option.name.clone(),
                    description: option.description.clone(),
                    is_read_only_hint: None,
                };
                if let Some(existing) = modes.iter_mut().find(|existing| existing.id == mode.id) {
                    *existing = mode;
                } else {
                    modes.push(mode);
                }
            }
        }
        modes
    }

    /// Selects the default permission mode for new ACP threads using the agent driver's
    /// declared preference order.
    ///
    /// Picks the first mode advertised by the session that matches `preferred`, falling back to
    /// the sole advertised mode or to the agent's own `current_mode` unless it is an unrestricted
    /// bypass or refusal mode (for example, `yolo`, `bypassPermissions`, `full-access`,
    /// `dontAsk`). Returns `None` when no mode selector is advertised or no non-bypass default
    /// can be resolved.
    pub fn default_permission_mode(&self, preferred: &[&str]) -> Option<String> {
        let modes = self.permission_modes();
        if modes.is_empty() {
            return None;
        }
        if modes.len() == 1 {
            return Some(modes[0].id.clone());
        }
        for candidate in preferred {
            if let Some(mode) = modes.iter().find(|mode| mode.id == *candidate) {
                return Some(mode.id.clone());
            }
        }
        if let Some(current) = self.current_mode.as_deref()
            && modes.iter().any(|mode| mode.id == current)
            && !is_unrestricted_or_refusal_mode(current)
        {
            return Some(current.to_owned());
        }
        None
    }

    /// Reports effort options only for the model selected in this ACP session.
    pub(super) fn models(&self, eager_per_model_effort_probe: bool) -> Vec<ModelInfo> {
        let Some((_, selector)) = self.selector(&acp::SessionConfigOptionCategory::Model) else {
            return Vec::new();
        };
        let active = self.active_efforts();
        let probe_other_models = eager_per_model_effort_probe
            || matches!(active, ReasoningEffortCatalog::Supported { .. });
        values(selector)
            .into_iter()
            .map(|option| {
                let efforts = if option.value == selector.current_value {
                    active.clone()
                } else if probe_other_models {
                    ReasoningEffortCatalog::RequiresModelProbe
                } else {
                    ReasoningEffortCatalog::Unsupported
                };
                self.model_info(option, efforts)
            })
            .collect()
    }

    /// Returns the selected model and its current effort selector, if present.
    pub fn active_model(&self) -> Option<ModelInfo> {
        let (_, selector) = self.selector(&acp::SessionConfigOptionCategory::Model)?;
        let option = values(selector)
            .into_iter()
            .find(|option| option.value == selector.current_value)?;
        Some(self.model_info(option, self.active_efforts()))
    }

    fn active_efforts(&self) -> ReasoningEffortCatalog {
        let Some((_, effort)) = self.selector(&acp::SessionConfigOptionCategory::ThoughtLevel)
        else {
            return ReasoningEffortCatalog::Unsupported;
        };
        let levels = values(effort);
        if levels.is_empty() {
            return ReasoningEffortCatalog::Unsupported;
        }
        ReasoningEffortCatalog::Supported {
            options: levels
                .into_iter()
                .map(|level| ReasoningEffortOption {
                    id: level.value.to_string(),
                    label: Some(level.name.clone()),
                })
                .collect(),
            default: Some(effort.current_value.to_string()),
        }
    }

    fn model_info(
        &self,
        option: &acp::SessionConfigSelectOption,
        reasoning_efforts: ReasoningEffortCatalog,
    ) -> ModelInfo {
        ModelInfo {
            id: option.value.to_string(),
            display_name: option.name.clone(),
            is_default: self.initial_model.as_deref() == Some(option.value.0.as_ref()),
            reasoning_efforts,
        }
    }
}

/// Flattens grouped and ungrouped selector choices.
pub(super) fn values(selector: &acp::SessionConfigSelect) -> Vec<&acp::SessionConfigSelectOption> {
    match &selector.options {
        acp::SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect(),
        acp::SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(|group| &group.options).collect()
        }
        _ => Vec::new(),
    }
}

fn is_unrestricted_or_refusal_mode(mode: &str) -> bool {
    let normalized: String = mode
        .trim()
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        normalized.as_str(),
        "yolo"
            | "fullaccess"
            | "dangerfullaccess"
            | "fullauto"
            | "dontask"
            | "bypass"
            | "bypasspermissions"
            | "allowall"
            | "unrestricted"
    ) || normalized.contains("bypass")
}

pub(super) fn mcp_servers(
    spec: &SessionStartSpec,
    capabilities: &acp::McpCapabilities,
) -> Vec<acp::McpServer> {
    let headers = |headers: &[harn_protocol::HttpHeader]| {
        headers
            .iter()
            .map(|header| acp::HttpHeader::new(&header.name, &header.value))
            .collect()
    };
    let mut servers: Vec<_> = spec
        .shared_mcp_servers
        .iter()
        .filter_map(|server| match server {
            McpServerSpec::Stdio {
                name,
                command,
                args,
                env,
            } => Some(acp::McpServer::Stdio(
                acp::McpServerStdio::new(name, command)
                    .args(args.clone())
                    .env(
                        env.iter()
                            .map(|var| acp::EnvVariable::new(&var.name, &var.value))
                            .collect(),
                    ),
            )),
            McpServerSpec::Http {
                name,
                url,
                headers: entries,
            } if capabilities.http => Some(acp::McpServer::Http(
                acp::McpServerHttp::new(name, url).headers(headers(entries)),
            )),
            McpServerSpec::Sse {
                name,
                url,
                headers: entries,
            } if capabilities.sse => Some(acp::McpServer::Sse(
                acp::McpServerSse::new(name, url).headers(headers(entries)),
            )),
            _ => {
                let transport = match server {
                    McpServerSpec::Http { .. } => "http",
                    McpServerSpec::Sse { .. } => "sse",
                    _ => "unknown",
                };
                tracing::warn!(
                    transport,
                    "skipping shared MCP server with unsupported ACP transport"
                );
                None
            }
        })
        .collect();
    if let Some(bridge) = &spec.worker_bridge {
        servers.push(acp::McpServer::Stdio(
            acp::McpServerStdio::new(WORKER_BRIDGE_SERVER_NAME, &bridge.command)
                .args(bridge.args.clone())
                .env(vec![acp::EnvVariable::new(
                    WORKER_BRIDGE_BOOTSTRAP_ENV,
                    &bridge.bootstrap_token,
                )]),
        ));
    }
    servers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_modes(current: &str, ids: &[&str]) -> SessionState {
        let mut state = SessionState::default();
        let available = ids
            .iter()
            .map(|id| acp::SessionMode::new(acp::SessionModeId::new(*id), (*id).to_owned()))
            .collect();
        state.initialize(
            Some(acp::SessionModeState::new(
                acp::SessionModeId::new(current),
                available,
            )),
            None,
        );
        state
    }

    #[test]
    fn default_permission_mode_follows_agent_preset_and_rejects_bypass_fallbacks() {
        use super::super::config::{AcpAgent, AcpVendorPreset};

        let agy = AcpVendorPreset::for_agent(AcpAgent::Agy).preferred_default_modes;
        let qwen = AcpVendorPreset::for_agent(AcpAgent::Qwen).preferred_default_modes;
        let cursor = AcpVendorPreset::for_agent(AcpAgent::Cursor).preferred_default_modes;

        // No mode selector -> None (session/set_mode skipped).
        assert_eq!(SessionState::default().default_permission_mode(agy), None);

        // Single advertised mode -> selected directly regardless of preset list.
        assert_eq!(
            state_with_modes("custom", &["custom"]).default_permission_mode(agy),
            Some("custom".to_owned())
        );

        // Agy preset picks `auto`, degrading to `accept-edits` then `default` if absent.
        assert_eq!(
            state_with_modes("default", &["default", "accept-edits", "auto", "plan"])
                .default_permission_mode(agy),
            Some("auto".to_owned())
        );
        assert_eq!(
            state_with_modes("default", &["default", "accept-edits", "plan"])
                .default_permission_mode(agy),
            Some("accept-edits".to_owned())
        );

        // Qwen preset picks `auto`, degrading to `acceptEdits` then `default` if absent.
        assert_eq!(
            state_with_modes(
                "auto",
                &["default", "acceptEdits", "auto", "dontAsk", "yolo"]
            )
            .default_permission_mode(qwen),
            Some("auto".to_owned())
        );
        assert_eq!(
            state_with_modes("yolo", &["default", "acceptEdits", "yolo"])
                .default_permission_mode(qwen),
            Some("acceptEdits".to_owned())
        );
        assert_eq!(
            state_with_modes("yolo", &["default", "plan", "yolo"]).default_permission_mode(qwen),
            Some("default".to_owned())
        );

        // Cursor preset picks `agent`, even if the session starts on `plan`.
        assert_eq!(
            state_with_modes("agent", &["agent", "plan", "ask"]).default_permission_mode(cursor),
            Some("agent".to_owned())
        );
        assert_eq!(
            state_with_modes("plan", &["agent", "plan", "ask"]).default_permission_mode(cursor),
            Some("agent".to_owned())
        );

        // Unrestricted-bypass / refusal-only multi-mode agents never produce a fallback default.
        assert_eq!(
            state_with_modes("yolo", &["yolo", "bypassPermissions"]).default_permission_mode(qwen),
            None
        );
        assert_eq!(
            state_with_modes("full-access", &["full-access", "dontAsk"])
                .default_permission_mode(agy),
            None
        );
    }
}
