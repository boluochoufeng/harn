//! Resolves the active account and merges only the requested model's effort catalog.

use super::*;
use crate::composer::config::{Settings, new_provider, resolve_composer_config};
use crate::provider::ProbeState;
use harn_protocol::{
    AuthStatus, DriverKind, ModelInfo, ProviderHealthStatus as Health,
    ReasoningEffortCatalog as Efforts, RpcErrorData, RpcErrorKind,
};

/// Retains explicit creation choices per workspace.
#[derive(Default)]
pub(super) struct Choices {
    /// Identifies the configured account.
    pub(super) account: Option<ProviderInstanceId>,
    /// Identifies a native model when explicitly known.
    pub(super) model: Option<String>,
    /// Preserves the native permission identifier without assuming list order.
    pub(super) permission: Option<String>,
}

/// Captures the semantic choice independently of menu ordering.
#[derive(Clone)]
pub(super) enum Pick {
    /// Selects an account and its optional model together.
    Model(ProviderInstanceId, Option<String>),
    /// Selects a native permission identifier for a new thread.
    Permission(String),
    /// Overrides the reasoning level on this draft.
    Effort(String),
}

/// Supplies the visible controls and the exact values eligible for submission.
#[derive(Default)]
pub(super) struct Configuration {
    /// Identifies the configured account.
    pub(super) account: Option<ProviderInstanceId>,
    /// Keeps the selected effort across direct Codex submissions.
    pub(super) codex: bool,
    /// Identifies a native model when explicitly known.
    pub(super) model: Option<String>,
    /// Preserves the native permission identifier without assuming list order.
    pub(super) permission: Option<String>,
    /// Freezes the displayed level for managed messages.
    pub(super) effective: Option<String>,
    /// Omits inherited ACP effort from the wire.
    pub(super) direct: Option<String>,
    /// Combines account, model and quota information.
    pub(super) model_label: String,
    /// Displays the configured mode or the driver default.
    pub(super) permission_label: String,
    /// Hides the effort selector for unsupported models.
    pub(super) effort_label: Option<String>,
    /// Targets only the failed model probe.
    pub(super) effort_retry: Option<ProbeKey>,
    /// Requests capabilities for the active model without a session override.
    pub(super) model_probe: Option<ProbeKey>,
    /// Reports a blocking account or model issue.
    pub(super) warning: Option<String>,
    /// Requires a synced and launchable destination.
    pub(super) enabled: bool,
    /// Captures the identity for precise cancellation.
    pub(super) turn: Option<(ThreadId, TurnId)>,
    /// Reports known context occupancy in percent.
    pub(super) usage: Option<u64>,
    /// Lists configured accounts and their advertised models.
    pub(super) models: Vec<(String, Pick)>,
    /// Lists native creation modes.
    pub(super) permissions: Vec<(String, Pick)>,
    /// Lists valid levels for this model.
    pub(super) efforts: Vec<(String, Pick)>,
}

fn health(state: &ProbeState) -> Option<&Health> {
    match state {
        ProbeState::Ready(r) => Some(&r.health),
        _ => None,
    }
}

fn issue(state: &ProbeState) -> Option<String> {
    match health(state) {
        Some(Health::Unavailable { error }) => {
            let hint = match &error.data {
                Some(RpcErrorData::Structured(RpcErrorKind::DriverUnavailable {
                    install_hint,
                })) => install_hint.as_deref(),
                _ => None,
            };
            Some(format!(
                "Unavailable · {} {}",
                error.message,
                hint.unwrap_or_default()
            ))
        }
        Some(Health::Healthy {
            auth: AuthStatus::Unauthenticated { guidance },
            ..
        }) => Some(format!(
            "Login needed · {}",
            match &guidance.action {
                harn_protocol::AuthAction::OpenCli { command }
                | harn_protocol::AuthAction::RunCommand { command } =>
                    format!("{} · {command}", guidance.instructions),
                _ => guidance.instructions.clone(),
            }
        )),
        Some(Health::Healthy { .. }) => None,
        _ => Some(match state {
            ProbeState::Failed(e) => format!("Probe failed · {e}"),
            _ => "Checking account…".into(),
        }),
    }
}

fn format_effort_label(effort: &str) -> String {
    let trimmed = effort.trim();
    if trimmed.eq_ignore_ascii_case("xhigh") {
        return "Extra High".into();
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return "Effort".into();
    };
    let mut out = first.to_uppercase().to_string();
    out.push_str(chars.as_str());
    out
}

fn model_name(m: &ModelInfo) -> &str {
    if m.display_name.is_empty() {
        &m.id
    } else {
        &m.display_name
    }
}

impl WorkbenchView {
    /// Schedules missing capabilities and derives controls from the committed catalog.
    pub(super) fn sync_settings(&mut self, ws: &WorkspaceId, cx: &mut Context<Self>) {
        let Some(c) = self.daemon.status().catalog.as_ref() else {
            return;
        };
        let id = self.daemon.status().navigation.active_thread();
        let account = if let Some(id) = id {
            c.thread(id).map(|t| t.provider_instance_id.clone())
        } else {
            new_provider(
                &c.provider_instances,
                self.editor()
                    .choices
                    .get(ws)
                    .and_then(|s| s.account.as_ref()),
            )
            .map(|p| p.id.clone())
        };
        let revision = account
            .as_ref()
            .and_then(|id| c.provider(id))
            .map(|p| p.revision);
        let needs_brief = id.is_none()
            || self.editor().draft().is_some_and(|d| {
                editing::mention(&d.text, self.editor().view.input.read(cx).cursor()).is_some()
            });
        if needs_brief
            && !self
                .live_review()
                .is_some_and(|review| review.fetching_working_tree(ws))
        {
            self.daemon.load_brief(ws.clone(), cx);
        }
        if let (Some(revision), Some(provider)) = (revision, &account) {
            self.daemon.probe(
                ProbeKey {
                    revision,
                    provider: provider.clone(),
                    model: None,
                },
                ProbeFreshness::CachedOrProbe,
                cx,
            );
        }
        let config =
            self.configuration(ws, account, self.daemon.status().navigation.active_thread());
        if let Some(key) = &config.model_probe {
            self.daemon
                .probe(key.clone(), ProbeFreshness::CachedOrProbe, cx);
        }
        self.editor_mut().config = config;
    }

    /// Resolves workspace choices independently of any active thread session.
    pub(in crate::workbench) fn review_thread_params(
        &self,
        ws: &WorkspaceId,
    ) -> Option<harn_protocol::ThreadCreateParams> {
        let catalog = self.daemon.status().catalog.as_ref()?;
        let provider = new_provider(
            &catalog.provider_instances,
            self.editor()
                .choices
                .get(ws)
                .and_then(|s| s.account.as_ref()),
        )?;
        let config = self.configuration(ws, Some(provider.id.clone()), None);
        Some(harn_protocol::ThreadCreateParams {
            workspace_id: ws.clone(),
            client_request_id: Some(
                harn_protocol::ClientRequestId::try_new(uuid::Uuid::new_v4().to_string())
                    .expect("UUIDs are nonempty printable identifiers"),
            ),
            provider_instance_id: config.account?,
            model_id: config.model,
            permission_mode: config.permission,
            title: Some("Review notes".into()),
        })
    }

    fn configuration(
        &self,
        ws: &WorkspaceId,
        account: Option<ProviderInstanceId>,
        thread: Option<&ThreadId>,
    ) -> Configuration {
        let state = self.daemon.status();
        let c = state
            .catalog
            .as_ref()
            .expect("settings require a selected workspace");
        let t = thread.and_then(|id| c.thread(id));
        let mut cfg = Configuration {
            turn: t.and_then(|t| Some((t.id.clone(), t.status.active_turn_id()?.clone()))),
            ..Default::default()
        };
        cfg.usage = t
            .and_then(|t| state.timeline.get(&t.id))
            .and_then(ThreadTimeline::context_percent);
        if self.editor().selector == Some(Selector::Model) {
            for p in &c.provider_instances {
                let key = ProbeKey {
                    revision: p.revision,
                    provider: p.id.clone(),
                    model: None,
                };
                let probe = self.daemon.probe_state(&key);
                let suffix = if c
                    .quotas
                    .get(&p.id)
                    .is_some_and(|q| q.state.is_rate_limited())
                {
                    " · Rate limited".to_owned()
                } else if matches!(probe, ProbeState::Unknown) {
                    String::new()
                } else {
                    issue(probe).map(|s| format!(" · {s}")).unwrap_or_default()
                };
                if let Some(Health::Healthy { models, .. }) = health(probe)
                    && !models.is_empty()
                {
                    for m in models {
                        cfg.models.push((
                            format!("{} · {}{suffix}", p.settings.label, model_name(m)),
                            Pick::Model(p.id.clone(), Some(m.id.clone())),
                        ));
                    }
                } else {
                    cfg.models.push((
                        format!("{}{suffix}", p.settings.label),
                        Pick::Model(p.id.clone(), None),
                    ));
                }
            }
        }
        let Some(p) = account.as_ref().and_then(|id| c.provider(id)) else {
            cfg.model_label = account
                .as_ref()
                .map_or_else(|| "No provider".into(), |id| format!("{id} · Unavailable"));
            cfg.warning = Some("No provider · Configure an account with harn provider add".into());
            return cfg;
        };
        cfg.codex = p.driver_kind == DriverKind::Codex;
        cfg.account = account;
        let base = self.daemon.probe_state(&ProbeKey {
            revision: p.revision,
            provider: p.id.clone(),
            model: None,
        });
        cfg.warning = issue(base);
        let (models, modes, default) = match health(base) {
            Some(Health::Healthy {
                models,
                allowed_permission_modes,
                default_permission_mode,
                ..
            }) => (
                Some(models.as_slice()),
                allowed_permission_modes.as_slice(),
                default_permission_mode.as_deref(),
            ),
            _ => (None, &[][..], None),
        };
        let choices = self.editor().choices.get(ws);
        let session = t.and_then(|t| c.session_model(&t.id));
        let settings = || {
            t.map_or_else(
                || Settings::New {
                    model: choices.and_then(|s| s.model.as_deref()),
                    permission: choices.and_then(|s| s.permission.as_deref()),
                },
                |t| Settings::Existing(t, session),
            )
        };
        let chosen = self.editor().draft().and_then(|d| d.effort.as_deref());
        let mut resolved =
            resolve_composer_config(p.driver_kind, settings(), models, modes, default, chosen);
        let mut selected = session.or_else(|| {
            models?
                .iter()
                .find(|m| Some(m.id.as_str()) == resolved.model)
        });
        if let Some(id) = resolved.probe
            && cfg.warning.is_none()
        {
            let key = ProbeKey {
                revision: p.revision,
                provider: p.id.clone(),
                model: Some(id.to_owned()),
            };
            let probe = self.daemon.probe_state(&key);
            match health(probe) {
                Some(Health::Healthy { models: single, .. })
                    if single.iter().any(|m| {
                        m.id == id && !matches!(m.reasoning_efforts, Efforts::RequiresModelProbe)
                    }) =>
                {
                    // The account list and permission defaults stay authoritative.
                    selected = single.iter().find(|m| m.id == id);
                    resolved = resolve_composer_config(
                        p.driver_kind,
                        settings(),
                        selected.map(std::slice::from_ref),
                        modes,
                        default,
                        chosen,
                    );
                }
                _ if matches!(probe, ProbeState::Unknown | ProbeState::Loading(_)) => {
                    cfg.model_probe = Some(key);
                    cfg.effort_label = Some("Loading effort…".into());
                }
                _ => {
                    cfg.effort_retry = Some(key);
                    cfg.effort_label = Some("Effort unavailable · Retry".into());
                }
            }
        }
        cfg.model = resolved.model.map(str::to_owned);
        cfg.permission = resolved.permission.map(str::to_owned);
        cfg.effective = resolved.effort.map(str::to_owned);
        cfg.direct = resolved.direct_effort.map(str::to_owned);
        let model = selected
            .map(model_name)
            .or(resolved.model)
            .unwrap_or("Driver default");
        cfg.model_label = format!("{} · {model}", p.settings.label);
        if resolved.unavailable && cfg.warning.is_none() {
            cfg.model_label.push_str(" · Unavailable");
            cfg.warning = Some(format!(
                "Configured model {} is unavailable",
                t.and_then(|t| t.model_id.as_deref()).unwrap_or(model)
            ));
        }
        if c.quotas
            .get(&p.id)
            .is_some_and(|q| q.state.is_rate_limited())
        {
            cfg.model_label.push_str(" · Rate limited");
        }
        cfg.enabled =
            cfg.warning.is_none() && t.is_none_or(|t| t.status.is_launchable()) && state.synced;
        cfg.permission_label = modes
            .iter()
            .find(|m| Some(m.id.as_str()) == resolved.permission)
            .map(|m| m.label.as_str())
            .or(resolved.permission)
            .unwrap_or("Driver default")
            .to_owned();
        cfg.permissions = modes
            .iter()
            .map(|m| (m.label.clone(), Pick::Permission(m.id.clone())))
            .collect();
        if let Some(Efforts::Supported { options, .. }) = selected.map(|m| &m.reasoning_efforts) {
            for effort in options {
                let label = effort
                    .label
                    .clone()
                    .unwrap_or_else(|| format_effort_label(&effort.id));
                if Some(effort.id.as_str()) == resolved.effort {
                    cfg.effort_label = Some(label.clone());
                }
                cfg.efforts.push((label, Pick::Effort(effort.id.clone())));
            }
        }
        cfg
    }

    /// Applies a local selection and returns focus to the draft.
    pub(super) fn pick(&mut self, pick: Pick, w: &mut Window, cx: &mut Context<Self>) {
        let e = self.editor_mut();
        match pick {
            Pick::Effort(id) => e.change(|d| d.effort = Some(id)),
            other => {
                let Some(DraftKey::New(ws)) = &e.active else {
                    return;
                };
                let choice = e.choices.entry(ws.clone()).or_default();
                match other {
                    Pick::Model(account, model) => {
                        if choice.account.as_ref() != Some(&account) {
                            choice.permission = None;
                        }
                        choice.account = Some(account);
                        choice.model = model;
                        e.change(|d| d.effort = None);
                    }
                    Pick::Permission(id) => {
                        choice.permission = Some(id);
                        e.view.guard.on_draft_changed();
                    }
                    Pick::Effort(_) => unreachable!(),
                }
            }
        }
        e.selector = None;
        self.focus_composer(w, cx);
    }
}
