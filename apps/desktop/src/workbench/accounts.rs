//! Shares account diagnostics, setup actions and executable detection across live surfaces.

use super::{WorkbenchView, composing::button, quota_hud::countdown, settings::Tab};
use crate::{
    daemon::DriverDiscoveryState,
    provider::{ProbeKey, ProbeState},
    ui::HarnPalette,
};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use harn_protocol::{
    AuthAction, AuthGuidance, AuthStatus, DriverAvailability, DriverDescriptor, DriverKind,
    ProbeFreshness, ProviderHealthStatus as Health, ProviderInstance, ProviderInstanceId,
    QuotaDisplayState, RpcErrorData, RpcErrorKind, driver_descriptor,
};

/// Carries account warnings and their actions without re-resolving the draft's account.
pub(super) enum ProviderGuidance {
    NoProviders,
    AccountRemoved {
        label: Option<String>,
    },
    Unauthenticated {
        provider: ProviderInstanceId,
        revision: u64,
        guidance: AuthGuidance,
    },
    DriverUnavailable {
        provider: ProviderInstanceId,
        revision: u64,
        message: String,
        install_hint: String,
        install_command: Option<String>,
    },
    RateLimited {
        reset_at_ms: Option<i64>,
    },
    ProbeFailed {
        provider: ProviderInstanceId,
        revision: u64,
        error: String,
    },
    Checking,
}

impl ProviderGuidance {
    /// Allows an otherwise healthy account to send despite a quota warning.
    pub(super) fn blocks_submission(&self) -> bool {
        !matches!(self, Self::RateLimited { .. })
    }

    /// Describes the issue for both visible text and accessibility.
    pub(super) fn message(&self) -> String {
        match self {
            Self::NoProviders => "No provider configured. Add an account to start a thread.".into(),
            Self::AccountRemoved { label } => format!(
                "Account removed{}. Choose another account to send this draft.",
                label
                    .as_ref()
                    .map(|s| format!(" · {s}"))
                    .unwrap_or_default()
            ),
            Self::Unauthenticated { guidance, .. } => {
                format!("Login required · {}", guidance.instructions)
            }
            Self::DriverUnavailable {
                message,
                install_hint,
                ..
            } => format!("Unavailable · {message} · {install_hint}"),
            Self::RateLimited { reset_at_ms } => format!("Rate limited{}", countdown(*reset_at_ms)),
            Self::ProbeFailed { error, .. } => format!("Probe failed · {error}"),
            Self::Checking => "Checking account…".into(),
        }
    }

    /// Returns the exact command including any isolated environment prefix.
    pub(super) fn command(&self) -> Option<&str> {
        match self {
            Self::Unauthenticated { guidance, .. } => match &guidance.action {
                AuthAction::OpenCli { command } | AuthAction::RunCommand { command } => {
                    Some(command)
                }
                _ => None,
            },
            Self::DriverUnavailable {
                install_command, ..
            } => install_command.as_deref(),
            _ => None,
        }
    }

    /// Targets retries at the revision that produced the diagnostic.
    pub(super) fn retry(&self) -> Option<ProbeKey> {
        match self {
            Self::Unauthenticated {
                provider, revision, ..
            }
            | Self::DriverUnavailable {
                provider, revision, ..
            }
            | Self::ProbeFailed {
                provider, revision, ..
            } => Some(ProbeKey {
                provider: provider.clone(),
                revision: *revision,
                model: None,
            }),
            _ => None,
        }
    }
}

/// Places a compact label on a muted surface.
pub(super) fn pill(text: impl Into<gpui_kit::SharedString>, p: HarnPalette) -> Div {
    div()
        .min_w_0()
        .max_w_full()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .bg(p.elevated_2)
        .text_color(p.fg_2)
        .text_size(px(11.))
        .child(text.into())
}

/// Keeps account panels visually consistent across setup and settings.
pub(super) fn card(p: HarnPalette) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_2()
        .p_3()
        .rounded_lg()
        .bg(p.elevated)
        .border_1()
        .border_color(p.border)
}

/// Copies unmodified text even when the displayed command wraps.
pub(super) fn copy_button(
    id: String,
    label: &'static str,
    value: String,
    p: HarnPalette,
) -> impl IntoElement {
    button(id, label, p)
        .flex_shrink_0()
        .bg(p.elevated_2)
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(value.clone())))
}

/// Selects the entry point and action for a driver row.
#[derive(Clone, Copy)]
pub(super) enum Detection {
    Onboarding,
    List,
    Picker(DriverKind),
}

impl WorkbenchView {
    /// Resolves authentication and installation guidance from either health response shape.
    pub(super) fn provider_guidance(&self, inst: &ProviderInstance) -> Option<ProviderGuidance> {
        use ProviderGuidance as G;
        let revision = inst.revision;
        let provider = &inst.id;
        let failure = |error: String| G::ProbeFailed {
            provider: provider.clone(),
            revision,
            error,
        };
        let login = |guidance: &AuthGuidance| G::Unauthenticated {
            provider: provider.clone(),
            revision,
            guidance: guidance.clone(),
        };
        let issue = match self.daemon.account_probe(inst) {
            ProbeState::Ready(h) => match &h.health {
                Health::Healthy {
                    auth: AuthStatus::Unauthenticated { guidance },
                    ..
                } => return Some(login(guidance)),
                Health::Healthy { .. } => None,
                Health::Unavailable { error } => match &error.data {
                    Some(RpcErrorData::Structured(RpcErrorKind::AuthenticationRequired {
                        guidance,
                    })) => return Some(login(guidance)),
                    Some(RpcErrorData::Structured(RpcErrorKind::DriverUnavailable {
                        install_hint,
                    })) => {
                        let install = driver_descriptor(inst.driver_kind).install;
                        return Some(G::DriverUnavailable {
                            provider: provider.clone(),
                            revision,
                            message: error.message.clone(),
                            install_hint: install_hint.clone().unwrap_or(install.summary),
                            install_command: install.command,
                        });
                    }
                    _ => Some(failure(error.message.clone())),
                },
                _ => Some(failure("Unknown health response".into())),
            },
            ProbeState::Failed(e) => Some(failure(e.clone())),
            _ => Some(G::Checking),
        };
        if let Some(QuotaDisplayState::RateLimited {
            earliest_reset_at_ms,
        }) = self
            .daemon
            .status()
            .catalog
            .as_ref()?
            .quotas
            .get(provider)
            .map(|q| q.state)
        {
            return Some(G::RateLimited {
                reset_at_ms: earliest_reset_at_ms,
            });
        }
        issue
    }

    /// Pairs a wrapped command or credential path with a copy action.
    pub(super) fn copy_line(&self, id: String, text: &str, p: HarnPalette) -> Div {
        h_flex()
            .w_full()
            .gap_2()
            .p_1()
            .bg(p.code_bg)
            .rounded_md()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(11.5))
                    .text_color(p.fg_2)
                    .child(text.to_owned()),
            )
            .child(copy_button(id, "Copy", text.to_owned(), p))
    }

    /// Shows recovery next to an account in Settings or onboarding.
    pub(super) fn account_help(
        &self,
        inst: &ProviderInstance,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let issue = self.provider_guidance(inst)?;
        let key = issue.retry()?;
        let message = issue.message();
        Some(
            v_flex()
                .id(format!("provider-help-{}", inst.id))
                .test_support()
                .aria_label(message.clone())
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(p.decision_bg)
                .text_color(p.decision_fg)
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().min_w_0().child(message))
                        .child(
                            button(format!("provider-recheck-{}", inst.id), "Re-check", p)
                                .flex_shrink_0()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.daemon.probe(
                                        key.clone(),
                                        ProbeFreshness::ForceRefresh,
                                        cx,
                                    );
                                    cx.notify()
                                })),
                        ),
                )
                .when_some(issue.command(), |el, cmd| {
                    el.child(self.copy_line(format!("provider-login-copy-{}", inst.id), cmd, p))
                })
                .into_any_element(),
        )
    }

    /// Opens the shared account list from the active surface.
    pub(super) fn manage_providers(&mut self, w: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        self.open_settings(Tab::Providers, w, cx);
    }

    /// Shows detection and install information for one descriptor in registry order.
    pub(super) fn driver_row(
        &self,
        d: DriverDescriptor,
        mode: Detection,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kind = d.kind;
        let mut installed = false;
        let mut missing = false;
        let status = match self.daemon.driver_discovery() {
            DriverDiscoveryState::Idle | DriverDiscoveryState::Loading => "Checking…".into(),
            DriverDiscoveryState::Error(e) => format!("Error · {e}"),
            DriverDiscoveryState::Ready(list) => match list
                .iter()
                .find(|e| e.driver_kind == kind)
                .map(|e| &e.availability)
            {
                Some(DriverAvailability::Available { version, .. }) => {
                    installed = true;
                    version
                        .as_ref()
                        .map_or("Installed".to_owned(), |v| format!("Installed {v}"))
                }
                Some(DriverAvailability::NotInstalled) => {
                    missing = true;
                    "Not installed".into()
                }
                Some(DriverAvailability::Error { message }) => format!("Error · {message}"),
                _ => "Not detected".into(),
            },
        };
        let selected = matches!(mode, Detection::Picker(k) if k == kind);
        let mut row = h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .child(
                div()
                    .font_medium()
                    .text_color(p.fg)
                    .child(d.display_name.clone()),
            )
            .child(
                pill(status.clone(), p)
                    .when(installed, |el| el.bg(p.ready_bg).text_color(p.ready_fg)),
            )
            .child(div().flex_1());
        match mode {
            Detection::Picker(_) => {
                row = row.child(
                    button(
                        format!("provider-driver-{kind}"),
                        if selected { "Selected" } else { "Select" },
                        p,
                    )
                    .bg(if selected { p.active } else { p.elevated_2 })
                    .on_click(cx.listener(move |this, _, w, cx| this.select_driver(kind, w, cx))),
                )
            }
            Detection::Onboarding if !installed => {}
            other => {
                let (id, label) = if matches!(other, Detection::Onboarding) {
                    (
                        format!("onboarding-configure-{kind}"),
                        "+ Configure".to_string(),
                    )
                } else {
                    (
                        format!("providers-add-{kind}"),
                        format!("+ Add {}", d.display_name),
                    )
                };
                row = row.child(button(id, label, p).bg(p.elevated_2).on_click(
                    cx.listener(move |this, _, w, cx| this.open_add_provider(Some(kind), w, cx)),
                ));
            }
        }
        v_flex()
            .id(format!("driver-row-{kind}"))
            .test_support()
            .aria_label(format!("{} · {status}", d.display_name))
            .w_full()
            .gap_1()
            .py_2()
            .px_2()
            .rounded_md()
            .text_size(px(12.))
            .text_color(p.fg_muted)
            .when(selected, |el| el.bg(p.active))
            .child(row)
            .when(missing, |el| {
                el.child(d.install.summary)
                    .when_some(d.install.command, |el, cmd| {
                        el.child(self.copy_line(format!("driver-install-{kind}"), &cmd, p))
                    })
            })
            .into_any_element()
    }
}
