//! Presents the ordered provider catalog and keeps account drafts alive across tab switches.

mod form;
mod removal;

use super::super::accounts::Detection;
use super::*;
use crate::{
    daemon::QuotaRefreshState,
    provider::{ProbeKey, ProbeState},
};
use form::{AddProviderDraft, ProviderEditor};
use harn_protocol::{
    AuthStatus, ProbeFreshness, ProviderHealthStatus, ProviderQuotaSupport, driver_descriptor,
};
pub(super) use removal::RemoveProviderReview;

/// Selects a single mounted account surface inside Settings.
#[derive(Default)]
pub(super) enum ProvidersView {
    #[default]
    List,
    Add(AddProviderDraft),
    Edit(Box<ProviderEditor>),
}

impl WorkbenchView {
    /// Routes the settings pane without recreating the form input entities.
    pub(super) fn provider_settings(
        &self,
        instances: &[ProviderInstance],
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !matches!(self.settings.providers, ProvidersView::List) {
            return self.provider_form(instances, p, cx);
        }
        let mut list = v_flex().w_full().gap_3().child(
            h_flex()
                .w_full()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .flex_1()
                        .text_color(p.fg_muted)
                        .child(format!("{} configured", instances.len())),
                )
                .child(
                    button("providers-refresh-all-btn", "Refresh All", p)
                        .bg(p.elevated_2)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this
                                .daemon
                                .status()
                                .catalog
                                .as_ref()
                                .is_some_and(|c| c.provider_instances.is_empty())
                            {
                                this.daemon.load_driver_discovery(true, cx);
                            }
                            this.refresh_accounts(cx)
                        })),
                )
                .child(
                    button("providers-add-btn", "+ Add Provider", p)
                        .bg(p.ink_bg)
                        .text_color(p.ink_fg)
                        .on_click(
                            cx.listener(|this, _, w, cx| this.open_add_provider(None, w, cx)),
                        ),
                ),
        );
        if instances.is_empty() {
            if !self.daemon.status().synced {
                return div()
                    .child("Connect to harnd to view provider accounts.")
                    .into_any_element();
            }
            return list
                .child(
                    card(p)
                        .child(div().font_medium().child("Choose a local agent CLI"))
                        .children(
                            driver_descriptors()
                                .into_iter()
                                .map(|d| self.driver_row(d, Detection::List, p, cx)),
                        ),
                )
                .into_any_element();
        }
        for d in driver_descriptors() {
            let accounts = group(instances, d.kind);
            if accounts.is_empty() {
                continue;
            }
            list = list.child(div().mt_1().font_semibold().child(d.display_name));
            for inst in accounts {
                list = list.child(self.provider_card(inst, p, cx));
            }
        }
        list.into_any_element()
    }

    fn provider_card(
        &self,
        inst: &ProviderInstance,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = &inst.id;
        let key = ProbeKey::account(inst);
        let edit = inst.clone();
        let remove = id.clone();
        let descriptor = driver_descriptor(inst.driver_kind);
        let status = self.attention(inst);
        let mut panel = card(p)
            .id(format!("provider-card-{id}"))
            .test_support()
            .aria_label(format!(
                "{} · {} · rev {}{}",
                inst.settings.label,
                isolation(inst),
                inst.revision,
                status.suffix()
            ))
            .when(self.settings.highlight.as_ref() == Some(id), |el| {
                el.border_color(p.ready)
            })
            .child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .font_semibold()
                            .child(inst.settings.label.clone()),
                    )
                    .child(status.badge(p)),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(pill(descriptor.display_name, p))
                    .child(pill(isolation(inst), p))
                    .child(pill(format!("rev {}", inst.revision), p))
                    .child(div().flex_1())
                    .child(button(format!("provider-probe-{id}"), "Probe", p).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.daemon
                                .probe(key.clone(), ProbeFreshness::ForceRefresh, cx);
                            cx.notify()
                        }),
                    ))
                    .child(button(format!("provider-edit-{id}"), "Edit", p).on_click(
                        cx.listener(move |this, _, w, cx| this.edit_provider(edit.clone(), w, cx)),
                    ))
                    .child(
                        button(format!("provider-remove-{id}"), "Remove", p)
                            .text_color(p.error_fg)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.review_removal(remove.clone(), cx)
                            })),
                    ),
            );
        if let Some(review) = &self.settings.remove_review
            && review.instance_id == *id
        {
            panel = panel.child(self.removal_panel(review, p, cx));
        }
        if let ProbeState::Ready(h) = self.daemon.account_probe(inst)
            && let ProviderHealthStatus::Healthy {
                cli_version,
                tier,
                auth,
                ..
            } = &h.health
        {
            let mut details = Vec::new();
            if let Some(version) = cli_version {
                details.push(format!("CLI {version}"));
            }
            if let Some(tier) = tier {
                details.push(tier.name.clone());
            }
            if let AuthStatus::Authenticated {
                auth_mode,
                plan_type,
            } = auth
            {
                details.push(auth_mode.clone());
                details.extend(plan_type.iter().cloned());
            }
            if !details.is_empty() {
                panel = panel.child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.fg_muted)
                        .child(details.join(" · ")),
                );
            }
        }
        if let ProviderIsolation::Managed { home_dir } = &inst.isolation {
            panel = panel.child(self.copy_line(format!("provider-home-copy-{id}"), home_dir, p));
        }
        panel = panel.children(self.account_help(inst, p, cx)).child(
            self.quota_details(inst, p)
                .pt_2()
                .border_t_1()
                .border_color(p.border),
        );
        if descriptor.quota_support != ProviderQuotaSupport::None {
            let refresh = self.daemon.quota_refresh_state(id);
            let loading = matches!(refresh, QuotaRefreshState::Loading);
            let target = id.clone();
            panel = panel.child(
                h_flex().child(
                    button(
                        format!("provider-quota-refresh-{id}"),
                        if loading {
                            "Refreshing…"
                        } else {
                            "Refresh Quota"
                        },
                        p,
                    )
                    .bg(p.elevated_2)
                    .when(!loading, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.daemon.refresh_provider_quota(target.clone(), cx);
                            cx.notify()
                        }))
                    })
                    .when(loading, |el| el.opacity(0.5))
                    .a11y_disabled(loading),
                ),
            );
            if let QuotaRefreshState::Error(e) = refresh {
                panel = panel.child(div().text_color(p.error_fg).child(e.clone()));
            }
        }
        panel.into_any_element()
    }
}
