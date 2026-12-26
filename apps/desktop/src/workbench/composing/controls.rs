//! Renders workspace starters, bounded attachment previews and controlled composer popovers.

use super::*;
use crate::conversation::{ComposerPresentation, attachment_meta};
use crate::ui::{HarnFonts, HarnPalette, render_brand_mark};
use crate::workbench::accounts::{self, ProviderGuidance};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, h_flex, input::Textarea, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, anchored,
    deferred, div, px,
};

/// Renders an action without taking focus from an active text field.
pub(in crate::workbench) fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    p: HarnPalette,
) -> impl gpui_kit::StatefulInteractiveElement
+ gpui_kit::Styled
+ IntoElement
+ gpui_kit::base::A11yDisabledExt {
    let text = label.into();
    h_flex()
        .id(id.into())
        .test_support()
        .aria_label(text.clone())
        .min_w_0()
        .gap_1()
        .rounded(px(6.))
        .px_2()
        .py_1()
        .text_size(px(12.))
        .text_color(p.fg_2)
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover).text_color(p.fg))
        .on_mouse_down(MouseButton::Left, |_, w, cx| {
            w.prevent_default();
            cx.stop_propagation()
        })
        .child(div().min_w_0().truncate().child(text))
}

impl WorkbenchView {
    /// Renders the centered Codex-inspired empty workspace canvas above the fixed composer.
    pub(in crate::workbench) fn new_canvas(
        &self,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = self.daemon.status();
        let c = s
            .catalog
            .as_ref()
            .expect("workspace canvas requires the catalog");
        let Some(ws) = s
            .navigation
            .active_workspace
            .as_ref()
            .and_then(|id| c.workspace(id))
        else {
            return div().into_any_element();
        };
        let mono_font = HarnFonts::global(cx).mono;
        let project = c
            .projects
            .iter()
            .find(|pr| pr.id == ws.project_id)
            .map_or(ws.name.as_str(), |pr| pr.name.as_str());
        let id = ws.id.clone();
        let open_notes = self
            .live_working_tree_header_stats(&ws.id)
            .map_or(0, |stats| stats.open_notes);

        let mut status_pills: Vec<AnyElement> = Vec::new();
        match self.daemon.brief(&ws.id) {
            Some(Brief::Ready(r)) if !r.files.is_empty() || r.is_truncated => {
                let count = r.files.len();
                let noun = if count == 1 { "file" } else { "files" };
                let partial = if r.is_truncated { " · Partial" } else { "" };
                let summary = format!("{count} changed {noun}{partial}");
                let diff_stats = (r.total_additions > 0 || r.total_deletions > 0)
                    .then_some((r.total_additions, r.total_deletions));
                status_pills.push(
                    h_flex()
                        .id("new-canvas-open-diff")
                        .test_support()
                        .aria_label(format!("{summary} · Open Diff"))
                        .h(px(30.))
                        .px_3()
                        .gap(px(6.))
                        .rounded_full()
                        .bg(p.elevated)
                        .border_1()
                        .border_color(p.border)
                        .text_size(px(12.))
                        .cursor_pointer()
                        .hover(move |style| style.bg(p.hover).border_color(p.border_strong))
                        .on_mouse_down(MouseButton::Left, |_, w, cx| {
                            w.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.open_live_diff_with_intent(
                                crate::review::OpenIntent::Review,
                                w,
                                cx,
                            );
                        }))
                        .child(
                            Icon::new(LucideIcon::FileDiff)
                                .size(px(12.5))
                                .text_color(p.fg_muted),
                        )
                        .child(
                            div()
                                .id("workspace-summary")
                                .test_support()
                                .aria_label(summary.clone())
                                .text_color(p.fg_2)
                                .child(summary),
                        )
                        .when_some(diff_stats, |row, (add, del)| {
                            row.child(
                                h_flex()
                                    .gap_1()
                                    .font_family(mono_font.clone())
                                    .text_size(px(11.5))
                                    .child(div().text_color(p.diff_add_fg).child(format!("+{add}")))
                                    .child(
                                        div().text_color(p.diff_del_fg).child(format!("−{del}")),
                                    ),
                            )
                        })
                        .child(div().text_color(p.fg_muted).child("·"))
                        .child(div().font_medium().text_color(p.fg).child("Open Diff"))
                        .into_any_element(),
                );
            }
            Some(Brief::Error(e)) => {
                let summary = format!("Diff unavailable · {e}");
                let retry_id = id.clone();
                status_pills.push(
                    h_flex()
                        .h(px(30.))
                        .pl_3()
                        .pr_1p5()
                        .gap(px(6.))
                        .rounded_full()
                        .bg(p.elevated)
                        .border_1()
                        .border_color(p.border)
                        .text_size(px(12.))
                        .child(
                            div()
                                .id("workspace-summary")
                                .test_support()
                                .aria_label(summary.clone())
                                .text_color(p.fg_muted)
                                .child(summary),
                        )
                        .child(
                            button("retry-summary", "Retry", p)
                                .rounded_full()
                                .px_2()
                                .py(px(2.))
                                .text_color(p.fg)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.daemon.retry_brief(&retry_id);
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            None | Some(Brief::Loading) | Some(Brief::Ready(_)) => {}
        }
        if open_notes > 0 {
            let label = if open_notes == 1 {
                "Review 1 note".to_owned()
            } else {
                format!("Review {open_notes} notes")
            };
            status_pills.push(
                button("new-canvas-review-notes", label, p)
                    .h(px(30.))
                    .px_3()
                    .rounded_full()
                    .bg(p.running_bg)
                    .border_1()
                    .border_color(p.border_strong)
                    .font_medium()
                    .text_color(p.running_fg)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.open_live_diff_with_intent(crate::review::OpenIntent::Review, w, cx);
                    }))
                    .into_any_element(),
            );
        }

        let context_label = format!("{project} / {} · Local", ws.branch_or_change);
        let mut hero = v_flex()
            .id("new-canvas-hero")
            .test_support()
            .aria_label(context_label)
            .w_full()
            .max_w(px(560.))
            .items_center()
            .gap(px(12.))
            .child(render_brand_mark(p))
            .child(
                v_flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(26.))
                            .line_height(px(32.))
                            .font_semibold()
                            .text_color(p.fg)
                            .child("Let's build"),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .justify_center()
                            .items_baseline()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_medium()
                                    .text_color(p.fg_2)
                                    .child(project.to_owned()),
                            )
                            .child(div().text_size(px(13.5)).text_color(p.fg_muted).child("/"))
                            .child(
                                div()
                                    .font_family(mono_font)
                                    .text_size(px(13.5))
                                    .font_medium()
                                    .text_color(p.fg_2)
                                    .child(ws.branch_or_change.clone()),
                            )
                            .child(div().text_size(px(12.5)).text_color(p.fg_muted).child("·"))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(p.fg_muted)
                                    .child("Local"),
                            ),
                    ),
            );
        if !status_pills.is_empty() {
            hero = hero.child(
                h_flex()
                    .mt_1()
                    .flex_wrap()
                    .justify_center()
                    .items_center()
                    .gap_2()
                    .children(status_pills),
            );
        }
        if c.provider_instances.is_empty() && s.synced {
            let summary = match self.daemon.driver_discovery() {
                crate::daemon::DriverDiscoveryState::Ready(drivers) => {
                    let installed = drivers
                        .iter()
                        .filter(|d| {
                            matches!(
                                d.availability,
                                harn_protocol::DriverAvailability::Available { .. }
                            )
                        })
                        .map(|d| harn_protocol::driver_descriptor(d.driver_kind).display_name)
                        .collect::<Vec<_>>();
                    if installed.is_empty() {
                        "No agent CLIs detected".into()
                    } else {
                        format!("Detected · {}", installed.join(", "))
                    }
                }
                crate::daemon::DriverDiscoveryState::Error(e) => format!("Detection failed · {e}"),
                _ => "Checking installed CLIs…".into(),
            };
            hero = hero.child(
                accounts::card(p)
                    .id("new-canvas-add-provider")
                    .test_support()
                    .aria_label(summary.clone())
                    .mt_2()
                    .max_w(px(460.))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().text_color(p.fg).child(summary))
                            .child(
                                button("new-canvas-add-btn", "+ Add Provider", p)
                                    .flex_shrink_0()
                                    .bg(p.ink_bg)
                                    .text_color(p.ink_fg)
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.open_add_provider(None, w, cx)
                                    })),
                            ),
                    ),
            );
        }

        v_flex()
            .id("live-empty-workspace")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .min_h_full()
                    .items_center()
                    .justify_center()
                    .px(px(28.))
                    .pt(px(24.))
                    .pb(px(56.))
                    .child(hero),
            )
            .into_any_element()
    }

    /// Combines the shared input shell with the selected draft and recovery actions.
    pub(in crate::workbench) fn live_composer(
        &self,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let e = self.editor();
        let Some(key) = &e.active else {
            return div().into_any_element();
        };
        let cfg = &e.config;
        let pending = e.pending.get(key);
        let state = self.daemon.status();
        let mode = self.submit_mode();
        let attachments = e.draft().map_or(&[][..], |d| d.attachments.as_slice());
        let mut shell = v_flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .text_color(p.fg_2)
            .text_size(px(12.));
        let mut header_stack = v_flex().w_full().max_w(px(760.)).relative().gap_1();
        if pending.is_some_and(delivery::Delivery::enqueuing) {
            header_stack = header_stack.child(
                div()
                    .id("enqueuing")
                    .test_support()
                    .child("Adding to queue…"),
            );
        }
        if let Some(warning) = &cfg.warning {
            use ProviderGuidance as G;
            let message = warning.message();
            let mut actions = h_flex().flex_wrap().gap_1();
            if let Some(key) = warning.retry()
                && state.synced
            {
                actions = actions.child(button("provider-retry", "Retry", p).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.daemon
                            .probe(key.clone(), ProbeFreshness::ForceRefresh, cx);
                        cx.notify();
                    }),
                ));
            }
            if matches!(warning, G::NoProviders) {
                actions = actions.child(
                    button("provider-guidance-add-btn", "Add Provider", p).on_click(
                        cx.listener(|this, _, w, cx| this.open_add_provider(None, w, cx)),
                    ),
                );
            }
            if matches!(warning, G::AccountRemoved { .. }) {
                actions = actions.child(
                    button("provider-guidance-choose-btn", "Choose Account", p).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.editor_mut().selector = Some(Selector::Model);
                            cx.notify();
                        }),
                    ),
                );
            }
            if matches!(
                warning,
                G::AccountRemoved { .. }
                    | G::Unauthenticated { .. }
                    | G::DriverUnavailable { .. }
                    | G::RateLimited { .. }
            ) {
                actions = actions.child(
                    button(
                        "provider-guidance-settings-btn",
                        if matches!(warning, G::Unauthenticated { .. }) {
                            "Manage"
                        } else {
                            "Open Providers"
                        },
                        p,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.manage_providers(w, cx))),
                );
            }
            let line = v_flex()
                .id("provider-guidance")
                .test_support()
                .aria_label(message.clone())
                .w_full()
                .max_h(px(118.))
                .overflow_y_scroll()
                .rounded(px(8.))
                .px_3()
                .py_1()
                .gap_1()
                .when(!matches!(warning, G::Checking), |el| {
                    el.border_1()
                        .border_color(p.decision_bd)
                        .bg(p.decision_bg)
                        .text_color(p.decision_fg)
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .child(div().flex_1().min_w_0().child(message))
                        .child(actions.flex_shrink_0())
                        .flex_shrink_0(),
                )
                .when_some(warning.command(), |el, cmd| {
                    el.child(
                        self.copy_line("provider-guidance-copy-btn".into(), cmd, p)
                            .flex_shrink_0(),
                    )
                });
            header_stack = header_stack.child(line);
        }
        if let Some(message) = e.notices.get(key) {
            header_stack = header_stack.child(
                div()
                    .id("composer-notice")
                    .test_support()
                    .aria_label(message.clone())
                    .text_color(p.error_fg)
                    .px_1()
                    .max_w_full()
                    .truncate()
                    .child(message.clone()),
            );
        }
        if pending.is_some_and(delivery::Delivery::failed) && state.synced {
            header_stack = header_stack.child(
                button("retry-verification", "Retry verification", p).on_click(cx.listener(
                    |this, _, _, cx| {
                        let e = this.editor_mut();
                        if let Some(d) = e.active.as_ref().and_then(|k| e.pending.get_mut(k)) {
                            d.retry();
                            cx.notify();
                        }
                    },
                )),
            );
        }
        if e.recovered.contains_key(key) {
            let key = key.clone();
            header_stack = header_stack.child(
                button("restore-unsent", "Restore unsent draft", p)
                    .bg(p.decision_bg)
                    .border_1()
                    .border_color(p.decision_bd)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        let e = this.editor_mut();
                        if e.active.as_ref() != Some(&key) {
                            return;
                        }
                        if let Some(previous) = e.recovered.remove(&key) {
                            let current = e.draft().cloned().unwrap_or_default();
                            if current != Draft::default() {
                                e.recovered.insert(key.clone(), current);
                            }
                            e.change(|d| *d = previous);
                            e.load(w, cx);
                            this.focus_composer(w, cx);
                        }
                    })),
            );
        }
        if e.escape.is_some() {
            header_stack = header_stack.child(
                div()
                    .id("stop-confirm")
                    .test_support()
                    .px_1()
                    .child("Press Esc again to stop this turn"),
            );
        }
        if !attachments.is_empty() {
            header_stack = header_stack.child(self.chips(attachments, p, cx));
        }
        if !self.settings_open()
            && !self.quota_popover_open
            && let Some(popover) = self.popover(p, cx)
        {
            header_stack = header_stack.child(popover);
        }
        shell = shell.child(
            v_flex()
                .w_full()
                .px(px(28.))
                .items_center()
                .child(header_stack),
        );
        shell
            .child(e.view.render(
                ComposerPresentation {
                    model: &cfg.model_label,
                    effort: cfg.effort_label.as_deref(),
                    permission:
                        (!cfg.permission_label.is_empty()).then_some(cfg.permission_label.as_str()),
                    mode,
                    attachments,
                    focused: self.layout.focused_pane() == PaneId::Composer,
                    editable: matches!(key, DraftKey::New(_)),
                    usage: cfg.usage,
                    live: true,
                },
                p,
                Self::editor_action,
                cx,
            ))
            .into_any_element()
    }

    fn chips(
        &self,
        items: &[PromptAttachment],
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let e = self.editor();
        let mut row = h_flex().w_full().flex_wrap().gap_1();
        let mut pane = v_flex()
            .id("composer-attachments")
            .test_support()
            .w_full()
            .max_w(px(760.))
            .max_h(px(126.))
            .overflow_y_scroll()
            .px_3()
            .gap_1();
        for (i, item) in items
            .iter()
            .enumerate()
            .take(if e.show_all { items.len() } else { 4 })
        {
            let meta = attachment_meta(item);
            let id = meta.id.to_owned();
            let open = e.expanded.as_ref() == Some(&id);
            let remove = id.clone();
            row = row.child(
                h_flex()
                    .rounded(px(6.))
                    .bg(if open { p.active } else { p.elevated_2 })
                    .border_1()
                    .border_color(p.border)
                    .pl_1()
                    .child(Icon::new(meta.icon).size(px(12.)))
                    .child(
                        button(format!("chip-{i}"), meta.label.to_owned(), p)
                            .max_w(px(190.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let e = this.editor_mut();
                                e.expanded = (!open).then(|| id.clone());
                                e.paste = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        button(format!("delete-chip-{i}"), "×", p).on_click(cx.listener(
                            move |this, _, _, cx| {
                                let e = this.editor_mut();
                                e.change(|d| {
                                    d.attachments.retain(|a| attachment_meta(a).id != remove)
                                });
                                e.expanded = None;
                                e.paste = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        if items.len() > 4 {
            row = row.child(
                button(
                    "more-chips",
                    if e.show_all {
                        "Show less".into()
                    } else {
                        format!("+{} more", items.len() - 4)
                    },
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let e = this.editor_mut();
                    e.show_all = !e.show_all;
                    cx.notify();
                })),
            );
        }
        pane = pane.child(row);
        if let Some(a) = items
            .iter()
            .find(|a| Some(attachment_meta(a).id) == e.expanded.as_deref())
        {
            let meta = attachment_meta(a);
            if let Some((_, input)) = &e.paste {
                pane = pane.child(Textarea::new(input).w_full()).child(
                    button("save-paste", "Save paste", p).on_click(cx.listener(
                        |this, _, w, cx| {
                            let e = this.editor_mut();
                            if let Some((id, input)) = e.paste.take() {
                                let text = input.read(cx).value().to_string();
                                e.change(|d| {
                                    for a in &mut d.attachments {
                                        if let PromptAttachment::Paste {
                                            id: target,
                                            payload,
                                            label,
                                        } = a
                                            && *target == id
                                        {
                                            *label = format!("Paste · {} bytes", text.len());
                                            *payload = text;
                                            break;
                                        }
                                    }
                                });
                            }
                            this.focus_composer(w, cx);
                        },
                    )),
                );
            } else {
                if let PromptAttachment::Paste { id, .. } = a {
                    let id = id.clone();
                    pane = pane.child(button("edit-paste", "Edit paste", p).on_click(cx.listener(
                        move |this, _, w, cx| {
                            let e = this.editor_mut();
                            let Some(a) = e.draft().and_then(|d| {
                                d.attachments.iter().find(|a| attachment_meta(a).id == id)
                            }) else {
                                return;
                            };
                            let text = attachment_meta(a).payload.to_owned();
                            let input = cx.new(|cx| TextareaState::new(w, cx).auto_grow(2, 3));
                            input.update(cx, |s, cx| s.set_value(text, w, cx));
                            w.focus(&input.focus_handle(cx), cx);
                            e.paste = Some((id.clone(), input));
                            cx.notify();
                        },
                    )));
                }
                pane = pane.child(
                    div().w_full().child(
                        if meta.payload.is_empty() {
                            meta.file_path.unwrap_or_default()
                        } else {
                            meta.payload
                        }
                        .to_owned(),
                    ),
                );
            }
        }
        pane.into_any_element()
    }

    fn popover(&self, p: HarnPalette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let e = self.editor();
        let mut list = v_flex()
            .id("composer-popover")
            .test_support()
            .w(px(300.))
            .max_h(px(210.))
            .overflow_y_scroll()
            .p_1()
            .rounded(px(9.))
            .shadow_lg()
            .bg(p.elevated)
            .border_1()
            .border_color(p.border)
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                let e = this.editor_mut();
                e.selector = None;
                if let Some(m) = e.mention.take() {
                    e.dismissed = Some((m.revision, m.range.end));
                }
                cx.notify();
            }));
        let mut anchor = anchored().anchor(Anchor::BottomLeft).snap_to_window();
        if let Some(m) = &e.mention {
            if let Some(bounds) = e.view.input.read(cx).range_to_bounds(&m.range) {
                anchor = anchor.position(bounds.origin);
            }
            for (i, path) in m.paths.iter().enumerate() {
                let rev = m.revision;
                let path = path.clone();
                list = list.child(
                    button(format!("mention-{i}"), path.clone(), p)
                        .when(i == m.selected, |el| el.bg(p.active))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.editor_mut().choose_path(rev, path.clone(), w, cx);
                            this.focus_composer(w, cx);
                        })),
                );
            }
        } else {
            let options = match e.selector? {
                Selector::Model => &e.config.models,
                Selector::Permission => &e.config.permissions,
                Selector::Effort => &e.config.efforts,
            };
            if options.is_empty() {
                list = list.child(div().p_2().child("No choices available"));
            }
            for (i, (label, pick)) in options.iter().enumerate() {
                let pick = pick.clone();
                list =
                    list.child(button(format!("choice-{i}"), label.clone(), p).on_click(
                        cx.listener(move |this, _, w, cx| this.pick(pick.clone(), w, cx)),
                    ));
            }
        }
        Some(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .child(deferred(anchor.child(list)).with_priority(2))
                .into_any_element(),
        )
    }

    /// Renders the frozen draft independently of any subsequent typing.
    pub(in crate::workbench) fn pending_prompt(&self, p: HarnPalette) -> Option<AnyElement> {
        let e = self.editor();
        let key = e.active.as_ref()?;
        if e.pending.get(key)?.enqueuing() {
            return None;
        }
        let prompt = e.pending.get(key)?.draft()?;
        let status = match key {
            DraftKey::New(_) => "Creating thread…",
            DraftKey::Thread(_) => "Sending…",
        };
        let mut bubble = v_flex()
            .id("pending-prompt")
            .test_support()
            .aria_label(format!("{} · {status}", prompt.text))
            .max_w(px(680.))
            .rounded(px(12.))
            .bg(p.elevated_2)
            .gap_1()
            .p_3();
        for a in &prompt.attachments {
            bubble = bubble.child(attachment_meta(a).label.to_owned());
        }
        Some(
            v_flex()
                .w_full()
                .items_end()
                .px_6()
                .gap_1()
                .child(bubble.child(prompt.text.clone()))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.fg_muted)
                        .child(status),
                )
                .into_any_element(),
        )
    }
}
