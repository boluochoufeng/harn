//! Ranks account attention separately from the active destination's quota.

use super::{
    WorkbenchContent, WorkbenchView,
    accounts::{ProviderGuidance, copy_button, pill},
    composing::button,
};
use crate::{daemon::DaemonConnectionState, ui::HarnPalette};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
    relative,
};
use harn_protocol::{
    ProbeFreshness, ProviderInstance, ProviderQuotaSupport, QuotaDisplayState, driver_descriptor,
};

/// Matches the minute precision of relative reset labels.
const COUNTDOWN_TICK: std::time::Duration = std::time::Duration::from_secs(60);

/// Orders account conditions from most urgent to least urgent.
#[derive(PartialEq, Eq, PartialOrd, Ord, Copy, Clone)]
pub(super) enum Attention {
    Disconnected,
    Unavailable,
    Unauthenticated,
    RateLimited,
    ProbeFailed,
    Checking,
    Healthy,
}

impl Attention {
    fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Unavailable => "Unavailable",
            Self::Unauthenticated => "Login required",
            Self::RateLimited => "Rate limited",
            Self::ProbeFailed => "Probe failed",
            Self::Checking => "Checking…",
            Self::Healthy => "Healthy",
        }
    }
    /// Appends only meaningful warnings to model labels.
    pub(super) fn suffix(self) -> String {
        if self == Self::Healthy {
            String::new()
        } else {
            format!(" · {}", self.label())
        }
    }

    /// Selects the palette tone for the most urgent condition.
    fn dot(self, p: HarnPalette) -> Option<Hsla> {
        match self {
            Self::Disconnected | Self::Unavailable | Self::RateLimited => Some(p.error),
            Self::Unauthenticated | Self::ProbeFailed => Some(p.decision),
            _ => None,
        }
    }

    /// Presents one primary status per account.
    pub(super) fn badge(self, p: HarnPalette) -> Div {
        let (fg, bg) = match self {
            Self::Disconnected | Self::Unavailable | Self::RateLimited => (p.error_fg, p.error_bg),
            Self::Unauthenticated | Self::ProbeFailed => (p.decision_fg, p.decision_bg),
            Self::Checking => (p.fg_muted, p.elevated_2),
            Self::Healthy => (p.ready_fg, p.ready_bg),
        };
        pill(self.label(), p).text_color(fg).bg(bg)
    }
}

/// Formats the known reset relative to the local clock, keeping daemon state authoritative.
pub(super) fn countdown(reset: Option<i64>) -> String {
    let Some(reset) = reset else {
        return String::new();
    };
    let left = reset.saturating_sub(chrono::Utc::now().timestamp_millis());
    if left <= 0 {
        return " · Reset due".into();
    }
    let minutes = (left as u64).div_ceil(60_000);
    if minutes < 60 {
        format!(" · Resets in {minutes}m")
    } else {
        format!(" · Resets in {}h {}m", minutes / 60, minutes % 60)
    }
}

fn meter(
    id: String,
    label: String,
    amount: String,
    percent: Option<u32>,
    p: HarnPalette,
) -> impl IntoElement {
    v_flex()
        .id(id)
        .test_support()
        .aria_label(format!("{label} · {amount}"))
        .w_full()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().min_w_0().child(label))
                .child(div().text_color(p.fg).child(amount)),
        )
        .when_some(percent, |el, pct| {
            el.child(
                div()
                    .h(px(4.))
                    .w_full()
                    .rounded_full()
                    .overflow_hidden()
                    .bg(p.border_strong)
                    .child(
                        div()
                            .h_full()
                            .w(relative(pct.min(100) as f32 / 100.))
                            .bg(if pct >= 100 { p.error } else { p.running }),
                    ),
            )
        })
}

impl WorkbenchView {
    /// Keeps reset labels current while a timed account is visible.
    pub(super) fn sync_quota_clock(&mut self, cx: &mut Context<Self>) {
        let timed = self.daemon.status().catalog.as_ref().is_some_and(|c| {
            c.quotas.values().any(|q| {
                matches!(
                    q.state,
                    QuotaDisplayState::RateLimited {
                        earliest_reset_at_ms: Some(_)
                    }
                ) || ((self.quota_popover_open || self.settings_open()) && q.snapshot.is_some())
            })
        });
        if !timed {
            self.quota_clock = None;
        } else if self.quota_clock.is_none() {
            self.quota_clock = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COUNTDOWN_TICK).await;
                let _ = this.update(cx, |v, cx| {
                    v.quota_clock = None;
                    cx.notify()
                });
            }));
        }
    }

    /// Ranks provider diagnostics in the same order for every account surface.
    pub(super) fn attention(&self, inst: &ProviderInstance) -> Attention {
        use ProviderGuidance as G;
        if matches!(
            self.daemon.status().connection(),
            DaemonConnectionState::Disconnected | DaemonConnectionState::Error(_)
        ) {
            return Attention::Disconnected;
        }
        match self.provider_guidance(inst) {
            Some(G::DriverUnavailable { .. }) => Attention::Unavailable,
            Some(G::Unauthenticated { .. }) => Attention::Unauthenticated,
            Some(G::RateLimited { .. }) => Attention::RateLimited,
            Some(G::ProbeFailed { .. }) => Attention::ProbeFailed,
            Some(G::Checking) => Attention::Checking,
            _ => Attention::Healthy,
        }
    }

    /// Reports the worst condition even when a different account is selected.
    pub(super) fn global_attention(&self, p: HarnPalette) -> Option<Hsla> {
        if matches!(
            self.daemon.status().connection(),
            DaemonConnectionState::Disconnected | DaemonConnectionState::Error(_)
        ) {
            return Some(p.error);
        }
        self.daemon
            .status()
            .catalog
            .as_ref()?
            .provider_instances
            .iter()
            .map(|i| self.attention(i))
            .min()?
            .dot(p)
    }

    fn active_quota(&self) -> (String, String, Option<u32>) {
        let s = self.daemon.status();
        let Some(c) = s.catalog.as_ref() else {
            return ("Providers".into(), "0".into(), None);
        };
        let active = if let Some(id) = s.navigation.active_thread() {
            c.thread(id)
                .and_then(|t| c.provider(&t.provider_instance_id))
        } else if let Some(ws) = &s.navigation.active_workspace {
            if self.draft_account_removed(ws) {
                return ("Account removed".into(), String::new(), None);
            }
            self.draft_provider(ws)
        } else {
            None
        };
        let Some(inst) = active else {
            return (
                "Providers".into(),
                c.provider_instances.len().to_string(),
                None,
            );
        };
        let primary = c
            .quotas
            .get(&inst.id)
            .and_then(|q| q.snapshot.as_ref())
            .and_then(|s| s.buckets.iter().find_map(|b| b.primary.as_ref()))
            .map(|w| w.used_percent);
        let metric = primary.map_or_else(
            || self.attention(inst).label().to_owned(),
            |pct| format!("{pct}%"),
        );
        (inst.settings.label.clone(), metric, primary)
    }

    /// Requests fresh health and any separately available quota reports.
    pub(super) fn refresh_accounts(&mut self, cx: &mut Context<Self>) {
        self.daemon
            .probe_all_providers(ProbeFreshness::ForceRefresh, cx);
        self.daemon.refresh_all_quotas(cx);
        cx.notify();
    }

    /// Shows every quota window and model pool without inferring account limits from pools.
    pub(super) fn quota_details(&self, inst: &ProviderInstance, p: HarnPalette) -> Div {
        let q = self
            .daemon
            .status()
            .catalog
            .as_ref()
            .and_then(|c| c.quotas.get(&inst.id));
        let status = match q.map(|q| q.state) {
            Some(QuotaDisplayState::RateLimited {
                earliest_reset_at_ms,
            }) => format!("Rate limited{}", countdown(earliest_reset_at_ms)),
            Some(QuotaDisplayState::Available) => "Available".into(),
            Some(QuotaDisplayState::Unsupported) => "Unsupported".into(),
            None if driver_descriptor(inst.driver_kind).quota_support
                == ProviderQuotaSupport::None =>
            {
                "Unsupported".into()
            }
            _ => "Unknown".into(),
        };
        let mut panel = v_flex()
            .w_full()
            .gap_2()
            .text_size(px(12.))
            .text_color(p.fg_2)
            .child(format!("Quota · {status}"));
        if let Some(snapshot) = q.and_then(|q| q.snapshot.as_ref()) {
            for (index, b) in snapshot.buckets.iter().enumerate() {
                let title = b.limit_name.as_ref().unwrap_or(&b.limit_id);
                for (name, w) in [("Primary", &b.primary), ("Secondary", &b.secondary)] {
                    if let Some(w) = w {
                        panel = panel.child(meter(
                            format!("quota-{}-{index}-{name}", inst.id),
                            format!("{title} · {name}{}", countdown(w.resets_at_ms)),
                            format!("{}% used", w.used_percent),
                            Some(w.used_percent),
                            p,
                        ));
                    }
                }
            }
            for (index, g) in snapshot.model_groups.iter().enumerate() {
                panel = panel.child(div().font_medium().text_color(p.fg).child(g.name.clone()));
                for pool in &g.pools {
                    let amount = pool.remaining_basis_points.map_or("Unknown".into(), |bp| {
                        format!("{}% left", f64::from(bp) / 100.)
                    });
                    panel = panel.child(meter(
                        format!("quota-{}-{index}-pool-{}", inst.id, pool.id),
                        format!("{}{}", pool.name, countdown(pool.resets_at_ms)),
                        amount,
                        pool.remaining_basis_points
                            .map(|bp| 100u32.saturating_sub(bp / 100)),
                        p,
                    ));
                }
            }
        }
        panel
    }

    /// Renders the interactive active-account summary in the sidebar footer.
    pub(super) fn render_quota_hud(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings_open = self.settings_open();
        let (title, metric, primary_pct, any_attention) = match &self.content {
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(_) => (
                "Codex (Local)".to_owned(),
                "42%".to_owned(),
                Some(42u32),
                None,
            ),
            WorkbenchContent::Live { .. } => {
                let (title, metric, percent) = self.active_quota();
                (title, metric, percent, self.global_attention(palette))
            }
        };
        let card_aria = if metric.is_empty() {
            title.clone()
        } else {
            format!("{title} · {metric}")
        };

        h_flex()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .gap(px(6.))
            .items_center()
            .border_t_1()
            .border_color(palette.border)
            .child(
                v_flex()
                    .id("quota-hud-card")
                    .aria_label(card_aria)
                    .when(
                        matches!(self.content, WorkbenchContent::Live { .. }),
                        |el| {
                            el.aria_expanded(self.quota_popover_open)
                                .cursor_pointer()
                                .hover(|s| s.bg(palette.hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_composer_selector();
                                    this.quota_popover_open = !this.quota_popover_open;
                                    cx.notify();
                                }))
                        },
                    )
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(42.))
                    .px(px(10.))
                    .py(px(7.))
                    .justify_center()
                    .gap(px(5.))
                    .rounded(px(8.))
                    .bg(palette.elevated)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.))
                                            .font_medium()
                                            .text_color(palette.fg)
                                            .child(title),
                                    )
                                    .when_some(any_attention, |el, color| {
                                        el.child(
                                            div()
                                                .size(px(6.))
                                                .flex_shrink_0()
                                                .rounded_full()
                                                .id("quota-hud-attention")
                                                .test_support()
                                                .bg(color),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap(px(4.))
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(11.))
                                    .text_color(palette.fg_2)
                                    .child(metric)
                                    .child(
                                        Icon::new(IconName::ChevronUp)
                                            .size(px(12.))
                                            .text_color(palette.fg_muted),
                                    ),
                            ),
                    )
                    .when_some(primary_pct, |el, pct| {
                        let fill = if pct >= 95 { palette.error } else { palette.fg };
                        el.child(
                            div()
                                .h(px(4.))
                                .w_full()
                                .rounded_full()
                                .bg(palette.border_strong)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(pct.min(100) as f32 / 100.0))
                                        .rounded_full()
                                        .bg(fill),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .id("quota-settings-btn")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .aria_label("Settings")
                    .test_support()
                    .h(px(42.))
                    .w(px(36.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(if settings_open {
                        palette.active
                    } else {
                        palette.elevated
                    })
                    .border_1()
                    .border_color(if settings_open {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.hover).border_color(palette.border_strong))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_settings(window, cx);
                    }))
                    .child(
                        Icon::new(IconName::Settings)
                            .size(px(15.))
                            .text_color(palette.fg_2),
                    ),
            )
    }
    /// Mounts a bounded scrolling list above the sidebar footer.
    pub(super) fn quota_popover(
        &self,
        height: f32,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.quota_popover_open {
            return None;
        }
        let mut accounts = self
            .daemon
            .status()
            .catalog
            .iter()
            .flat_map(|c| &c.provider_instances)
            .collect::<Vec<_>>();
        accounts.sort_by_key(|i| self.attention(i));
        let mut list = v_flex()
            .id("quota-accounts")
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_2();
        if accounts.is_empty() {
            list = list.child("No provider accounts configured.").child(
                h_flex()
                    .gap_2()
                    .child(
                        button("quota-open-settings", "Open Settings", p)
                            .on_click(cx.listener(|this, _, w, cx| this.manage_providers(w, cx))),
                    )
                    .when(self.daemon.status().synced, |el| {
                        el.child(
                            button("quota-add-provider", "+ Add Provider", p)
                                .bg(p.elevated_2)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.open_add_provider(None, w, cx)
                                })),
                        )
                    }),
            );
        }
        for inst in accounts {
            let attention = self.attention(inst);
            let mut item = super::accounts::card(p)
                .id(format!("quota-account-{}", inst.id))
                .test_support()
                .aria_label(format!("{} · {}", inst.settings.label, attention.label()))
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .min_w_0()
                                .font_medium()
                                .child(inst.settings.label.clone()),
                        )
                        .child(pill(driver_descriptor(inst.driver_kind).display_name, p))
                        .child(attention.badge(p)),
                )
                .child(self.quota_details(inst, p));
            if let Some(issue @ ProviderGuidance::Unauthenticated { .. }) =
                self.provider_guidance(inst)
                && let Some(cmd) = issue.command()
            {
                item = item.child(h_flex().child(copy_button(
                    format!("quota-login-{}", inst.id),
                    "Copy login command",
                    cmd.to_owned(),
                    p,
                )));
            }
            list = list.child(item);
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.quota_popover_open = false;
                        cx.stop_propagation();
                        cx.notify()
                    }),
                )
                .child(
                    v_flex()
                        .id("quota-hud-popover")
                        .test_support()
                        .occlude()
                        .absolute()
                        .left(px(10.))
                        .bottom(px(68.))
                        .w(px(410.))
                        .max_h(px((height - 84.).clamp(0., 600.)))
                        .text_size(px(13.))
                        .bg(p.canvas)
                        .border_1()
                        .border_color(p.border_strong)
                        .rounded_lg()
                        .shadow_lg()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .p_3()
                                .gap_1()
                                .border_b_1()
                                .border_color(p.border)
                                .flex_shrink_0()
                                .child(div().flex_1().font_semibold().child("Quota & Accounts"))
                                .child(button("quota-hud-refresh-btn", "Refresh", p).on_click(
                                    cx.listener(|this, _, _, cx| this.refresh_accounts(cx)),
                                ))
                                .child(
                                    button("quota-hud-manage-btn", "Manage", p)
                                        .bg(p.elevated_2)
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            this.manage_providers(w, cx)
                                        })),
                                ),
                        )
                        .child(list),
                )
                .into_any_element(),
        )
    }
}
