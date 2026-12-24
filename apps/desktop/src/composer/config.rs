//! Resolves locked thread settings and per-turn effort from provider capabilities.

use harn_protocol::{
    DriverKind, ModelInfo, PermissionModeOption, ProviderInstance, ProviderInstanceId,
    ReasoningEffortCatalog, Thread,
};

/// Chooses the configured draft account or the first available account for a new thread.
pub(crate) fn new_provider<'a>(
    providers: &'a [ProviderInstance],
    chosen: Option<&ProviderInstanceId>,
) -> Option<&'a ProviderInstance> {
    providers
        .iter()
        .find(|p| Some(&p.id) == chosen)
        .or_else(|| providers.first())
}

/// Distinguishes editable creation settings from immutable thread settings.
pub(crate) enum Settings<'a> {
    /// Carries explicit draft choices.
    New {
        /// Selects a catalog model when available.
        model: Option<&'a str>,
        /// Selects a permitted mode when available.
        permission: Option<&'a str>,
    },
    /// Preserves the original configuration alongside a session override.
    Existing(&'a Thread, Option<&'a ModelInfo>),
}

/// Resolves the values displayed and sent for a single provider.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ComposerConfig<'a> {
    /// Preserves unavailable configured model identifiers.
    pub(crate) model: Option<&'a str>,
    /// Indicates a configured model missing from the provider catalog.
    pub(crate) unavailable: bool,
    /// Supplies the effective permission without guessing from list order.
    pub(crate) permission: Option<&'a str>,
    /// Identifies the single model requiring capability discovery.
    pub(crate) probe: Option<&'a str>,
    /// Captures the displayed level for queued work.
    pub(crate) effort: Option<&'a str>,
    /// Omits inherited session effort for direct ACP submissions.
    pub(crate) direct_effort: Option<&'a str>,
}

/// Resolves a single account's settings without probing or mutating a thread.
pub(crate) fn resolve_composer_config<'a>(
    driver: DriverKind,
    settings: Settings<'a>,
    catalog: Option<&'a [ModelInfo]>,
    modes: &[PermissionModeOption],
    default_permission: Option<&'a str>,
    chosen_effort: Option<&'a str>,
) -> ComposerConfig<'a> {
    let models = catalog.unwrap_or_default();
    let default = models
        .iter()
        .find(|m| m.is_default)
        .or_else(|| models.first());
    let find = |id: &str| models.iter().find(|m| m.id == id);
    let (configured, session, permission) = match settings {
        Settings::New { model, permission } => (
            model.and_then(find).map(|m| m.id.as_str()),
            None,
            permission
                .filter(|id| modes.iter().any(|m| m.id == *id))
                .or(default_permission),
        ),
        Settings::Existing(thread, session) => (
            thread.model_id.as_deref(),
            session,
            thread.permission_mode.as_deref().or(default_permission),
        ),
    };
    let model = session
        .map(|m| m.id.as_str())
        .or(configured)
        .or_else(|| default.map(|m| m.id.as_str()));
    let info = session.or_else(|| model.and_then(find));
    let mut probe = None;
    let (explicit, effort) = match info.map(|m| &m.reasoning_efforts) {
        Some(ReasoningEffortCatalog::Supported { options, default }) => {
            let valid = |id: &&str| options.iter().any(|e| e.id == *id);
            let explicit = chosen_effort.filter(valid);
            (
                explicit,
                explicit
                    .or_else(|| default.as_deref().filter(valid))
                    .or_else(|| options.first().map(|e| e.id.as_str())),
            )
        }
        Some(ReasoningEffortCatalog::RequiresModelProbe) if session.is_none() => {
            probe = model;
            (None, None)
        }
        _ => (None, None),
    };
    ComposerConfig {
        model,
        unavailable: catalog.is_some() && configured.is_some_and(|id| find(id).is_none()),
        permission,
        probe,
        effort,
        direct_effort: if harn_protocol::driver_descriptor(driver).effort_scope
            == harn_protocol::ReasoningEffortScope::Turn
        {
            effort
        } else {
            explicit
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harn_protocol::ReasoningEffortOption;
    #[test]
    fn permissions_require_an_explicit_default_and_acp_inherits_effort() {
        let models = [ModelInfo {
            id: "m".into(),
            display_name: "Model".into(),
            is_default: true,
            reasoning_efforts: ReasoningEffortCatalog::Supported {
                options: vec![ReasoningEffortOption {
                    id: "low".into(),
                    label: None,
                }],
                default: Some("low".into()),
            },
        }];
        let modes = [PermissionModeOption {
            id: "full".into(),
            label: "Full".into(),
            description: None,
            is_read_only_hint: None,
        }];
        let resolve = |driver, effort| {
            resolve_composer_config(
                driver,
                Settings::New {
                    model: Some("invalid"),
                    permission: None,
                },
                Some(&models),
                &modes,
                None,
                effort,
            )
        };
        let acp = resolve(DriverKind::Qwen, None);
        assert_eq!(acp.model, Some("m"));
        assert_eq!(acp.permission, None);
        assert_eq!(acp.effort, Some("low"));
        assert_eq!(acp.direct_effort, None);
        assert_eq!(resolve(DriverKind::Codex, None).direct_effort, Some("low"));
        assert_eq!(
            resolve(DriverKind::Agy, Some("low")).direct_effort,
            Some("low")
        );
        assert!(new_provider(&[], None).is_none());
    }
}
