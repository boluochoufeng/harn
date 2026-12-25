//! Resolves the active account and merges only the requested model's effort catalog.

use super::*;
use crate::composer::config::{Settings, new_provider, resolve_composer_config};
use crate::provider::ProbeState;
use harn_protocol::{ModelInfo, ProviderHealthStatus as Health, ReasoningEffortCatalog as Efforts};

use crate::workbench::accounts::ProviderGuidance;

/// Keeps the user's destination even after its catalog entry disappears.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum DraftAccount {
    #[default]
    Unselected,
    Selected(ProviderInstanceId),
    Removed {
        id: ProviderInstanceId,
        label: Option<String>,
    },
}

/// Retains explicit creation choices per workspace.
#[derive(Default)]
pub(super) struct Choices {
    /// Identifies the configured account.
    pub(super) account: DraftAccount,
    /// Retains the last visible name when the catalog drops an account.
    pub(super) label: Option<String>,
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
    /// Keeps the selected effort across submissions when it applies per turn.
    pub(super) turn_scoped_effort: bool,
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
    /// Reports an account, model or quota warning.
    pub(super) warning: Option<ProviderGuidance>,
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
    /// Distinguishes a removed destination from an empty catalog.
    pub(in crate::workbench) fn draft_account_removed(&self, ws: &WorkspaceId) -> bool {
        self.editor()
            .choices
            .get(ws)
            .is_some_and(|s| matches!(s.account, DraftAccount::Removed { .. }))
    }

    /// Resolves only unselected drafts through the catalog default.
    pub(in crate::workbench) fn draft_provider(
        &self,
        ws: &WorkspaceId,
    ) -> Option<&harn_protocol::ProviderInstance> {
        let c = self.daemon.status().catalog.as_ref()?;
        match self.editor().choices.get(ws).map(|s| &s.account) {
            Some(DraftAccount::Selected(id)) => c.provider(id),
            Some(DraftAccount::Removed { .. }) => None,
            _ => new_provider(&c.provider_instances, None),
        }
    }

    /// Reconciles inactive drafts as well as the currently visible workspace.
    pub(in crate::workbench) fn reconcile_draft_accounts(&mut self) {
        let state = self.daemon.status();
        let Some(c) = state.catalog.as_ref().filter(|_| state.synced) else {
            return;
        };
        let WorkbenchContent::Live { editor, .. } = &mut self.content else {
            return;
        };
        for choice in editor.choices.values_mut() {
            if let DraftAccount::Selected(id) = &choice.account {
                if let Some(instance) = c.provider(id) {
                    choice.label = Some(instance.settings.label.clone());
                } else {
                    choice.account = DraftAccount::Removed {
                        id: id.clone(),
                        label: choice.label.take(),
                    };
                }
            }
        }
    }

    /// Schedules missing capabilities and derives controls from the committed catalog.
    pub(super) fn sync_settings(&mut self, ws: &WorkspaceId, cx: &mut Context<Self>) {
        let state = self.daemon.status();
        let Some(c) = state.catalog.as_ref() else {
            return;
        };
        let id = state.navigation.active_thread();
        let account = if let Some(id) = id {
            c.thread(id).map(|t| t.provider_instance_id.clone())
        } else {
            self.draft_provider(ws).map(|p| p.id.clone())
        };
        let needs_brief = id.is_none()
            || self.editor().draft().is_some_and(|d| {
                editing::mention(&d.text, self.editor().view.input.read(cx).cursor()).is_some()
            });
        if id.is_none()
            && let Some(inst) = account.as_ref().and_then(|id| c.provider(id))
        {
            let label = inst.settings.label.clone();
            let provider = inst.id.clone();
            let editor = self.editor_mut();
            let started = editor
                .draft()
                .is_some_and(|d| !d.text.is_empty() || !d.attachments.is_empty());
            let choice = editor.choices.entry(ws.clone()).or_default();
            choice.label = Some(label);
            if started {
                choice.account = DraftAccount::Selected(provider);
            }
        }
        if needs_brief
            && !self
                .live_review()
                .is_some_and(|review| review.fetching_working_tree(ws))
        {
            self.daemon.load_brief(ws.clone(), cx);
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
        let provider = self.draft_provider(ws)?;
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
                let probe = self.daemon.account_probe(p);
                let suffix = self.attention(p).suffix();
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
            if thread.is_none()
                && let Some(DraftAccount::Removed { label, .. }) =
                    self.editor().choices.get(ws).map(|s| &s.account)
            {
                cfg.model_label = "Account removed".into();
                cfg.warning = Some(ProviderGuidance::AccountRemoved {
                    label: label.clone(),
                });
            } else {
                cfg.model_label = "No provider".into();
                cfg.warning = Some(ProviderGuidance::NoProviders);
            }
            return cfg;
        };
        cfg.turn_scoped_effort = harn_protocol::driver_descriptor(p.driver_kind).effort_scope
            == harn_protocol::ReasoningEffortScope::Turn;
        cfg.account = account;
        let base = self.daemon.account_probe(p);
        cfg.warning = self.provider_guidance(p);
        let probe_healthy = matches!(health(base), Some(Health::Healthy { .. }))
            && !cfg
                .warning
                .as_ref()
                .is_some_and(ProviderGuidance::blocks_submission);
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
            && probe_healthy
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
        if resolved.unavailable && probe_healthy {
            cfg.model_label.push_str(" · Unavailable");
            cfg.warning = Some(ProviderGuidance::ProbeFailed {
                provider: p.id.clone(),
                revision: p.revision,
                error: format!(
                    "Configured model {} is unavailable",
                    t.and_then(|t| t.model_id.as_deref()).unwrap_or(model)
                ),
            });
        }
        if c.quotas
            .get(&p.id)
            .is_some_and(|q| q.state.is_rate_limited())
        {
            cfg.model_label.push_str(" · Rate limited");
        }
        cfg.enabled = probe_healthy
            && !resolved.unavailable
            && t.is_none_or(|t| t.status.is_launchable())
            && state.synced;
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
        let label = match &pick {
            Pick::Model(id, _) => self
                .daemon
                .status()
                .catalog
                .as_ref()
                .and_then(|c| c.provider(id))
                .map(|p| p.settings.label.clone()),
            _ => None,
        };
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
                        if !matches!(&choice.account, DraftAccount::Selected(id) if *id == account)
                        {
                            choice.permission = None;
                        }
                        choice.account = DraftAccount::Selected(account);
                        choice.label = label;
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
