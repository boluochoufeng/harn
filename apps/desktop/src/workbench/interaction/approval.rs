//! Renders the exact driver proposal and exposes only request-scoped pointer actions.

use super::*;
use gpui_kit::base::StyledExt as _;
use gpui_kit::{assets::IconName, base::TextViewState, component::Icon};
use harn_protocol::{
    ApprovalAction, ApprovalDecision, ApprovalOptionKind, ApprovalRequestedEvent, EventSeq,
    FileChangeKind,
};

/// Keeps optional review controls local to one request.
#[derive(Default)]
pub(super) struct Approval {
    reason: Option<Entity<InputState>>,
    patch: Option<Entity<TextViewState>>,
    show_raw: bool,
}

fn preview(a: &ApprovalAction) -> (&'static str, String) {
    use ApprovalAction::*;
    let mut lines = Vec::new();
    let title = match a {
        CommandExecution {
            command,
            cwd,
            reason,
        } => {
            lines.push(command.clone());
            lines.extend(cwd.iter().map(|s| format!("Working directory · {s}")));
            lines.extend(reason.iter().cloned());
            "Allow command execution?"
        }
        FileChange {
            changes,
            grant_root,
            reason,
        } => {
            for c in changes {
                let kind = match &c.change {
                    FileChangeKind::Create => "Create".to_owned(),
                    FileChangeKind::Delete => "Delete".to_owned(),
                    FileChangeKind::Update {
                        move_path: Some(to),
                    } => format!("Move to {to}"),
                    FileChangeKind::Update { .. } => "Update".to_owned(),
                    FileChangeKind::Other { raw_kind } => raw_kind.clone(),
                    _ => "Change".to_owned(),
                };
                lines.push(format!("{} · {kind}", c.path));
            }
            lines.extend(grant_root.iter().map(|root| format!("Grant root · {root}")));
            lines.extend(reason.iter().cloned());
            "Allow file changes?"
        }
        Permissions {
            cwd,
            requested,
            reason,
        } => {
            lines.push(format!("{requested:#}"));
            lines.extend(cwd.iter().map(|s| format!("Working directory · {s}")));
            lines.extend(reason.iter().cloned());
            "Grant permissions?"
        }
        ToolCall {
            tool_call_id,
            title,
            ..
        } => {
            lines.push(format!("{title} · {tool_call_id}"));
            "Allow tool call?"
        }
        _ => "Approval required",
    };
    (title, lines.join("\n"))
}

fn patch(request: &ApprovalRequestedEvent) -> String {
    let ApprovalAction::FileChange { changes, .. } = &request.action else {
        return String::new();
    };
    changes
        .iter()
        .filter_map(|c| c.diff.as_deref().filter(|s| !s.trim().is_empty()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone, Copy)]
enum Toggle {
    Patch,
    Reason,
    Raw,
}

impl WorkbenchView {
    fn toggle_review(
        &mut self,
        key: &Key,
        control: Toggle,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = self.mounted_mut().filter(|m| &m.key == key) else {
            return;
        };
        let (Surface::Approval(card), EventPayload::ApprovalRequested(a)) =
            (&mut m.surface, &m.event.payload)
        else {
            return;
        };
        match control {
            Toggle::Reason => {
                if card.reason.take().is_none() {
                    let input = cx
                        .new(|cx| InputState::new(w, cx).placeholder("Optional reason for denial"));
                    w.focus(&input.focus_handle(cx), cx);
                    card.reason = Some(input);
                }
            }
            Toggle::Raw => card.show_raw = !card.show_raw,
            Toggle::Patch => {
                if card.patch.take().is_none() {
                    let source = crate::conversation::drawer_source(&patch(a));
                    card.patch = Some(cx.new(|cx| TextViewState::markdown(&source, cx)));
                }
            }
        }
        if let Some(reader) = self.reader_mut() {
            reader.invalidate(&TurnKey::Turn(key.turn.clone()), cx);
        }
        cx.notify();
    }

    fn approve(&mut self, key: &Key, index: Option<usize>, w: &mut Window, cx: &mut Context<Self>) {
        if crate::ui::composing(w, cx) {
            return;
        }
        let Some(m) = self.mounted().filter(|m| &m.key == key) else {
            return;
        };
        let (Surface::Approval(card), EventPayload::ApprovalRequested(a)) =
            (&m.surface, &m.event.payload)
        else {
            return;
        };
        let reason = card
            .reason
            .as_ref()
            .map(|i| i.read(cx).value())
            .unwrap_or_default();
        let decision = if let Some(option) = index.and_then(|i| a.options.get(i)) {
            decision::choice(&a.options, option, &reason)
        } else {
            ApprovalDecision::Deny {
                reason: (!reason.trim().is_empty()).then(|| reason.trim().to_owned()),
            }
        };
        self.respond(
            key.clone(),
            Response::Approval(ThreadResolveApprovalParams {
                thread_id: key.thread.clone(),
                approval_id: key.approval.clone(),
                decision,
            }),
            w,
            cx,
        );
    }

    /// Supplies a single inline control to the matching virtual row.
    pub(in crate::workbench) fn approval_card(
        &self,
        index: usize,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<(EventSeq, AnyElement)> {
        let WorkbenchContent::Live { reader, .. } = &self.content else {
            return None;
        };
        let m = self.mounted()?;
        let (Surface::Approval(card), EventPayload::ApprovalRequested(a)) =
            (&m.surface, &m.event.payload)
        else {
            return None;
        };
        if reader.row_for(&TurnKey::Turn(m.key.turn.clone())) != Some(index) {
            return None;
        }
        let key = &m.key;
        let busy = self.submitting(key);
        let (title, text) = preview(&a.action);
        let mut panel = v_flex()
            .id("decision-card")
            .test_support()
            .aria_label(format!("{title} · {text}"))
            .w_full()
            .rounded(px(12.))
            .bg(p.elevated)
            .border_1()
            .border_color(p.decision_bd)
            .p(px(14.))
            .gap(px(10.))
            .text_size(px(13.))
            .child(
                h_flex()
                    .gap_2()
                    .text_color(p.decision_fg)
                    .font_semibold()
                    .child(Icon::new(IconName::Zap).size(px(13.)))
                    .child(title),
            )
            .children(
                a.auto_review
                    .as_ref()
                    .map(|review| crate::conversation::tool_review_note(review, p)),
            )
            .child(
                div()
                    .id("approval-preview")
                    .w_full()
                    .max_h(px(150.))
                    .overflow_y_scroll()
                    .rounded(px(8.))
                    .bg(p.code_bg)
                    .p_2()
                    .font_family(crate::ui::HarnFonts::global(cx).mono)
                    .text_size(px(12.))
                    .child(text),
            );
        let toggle = |name: &'static str, label: &'static str, kind: Toggle| {
            let target = key.clone();
            button(name, label, p).when(!busy, |el| {
                el.on_click(cx.listener(move |v, _, w, cx| v.toggle_review(&target, kind, w, cx)))
            })
        };
        match &a.action {
            ApprovalAction::FileChange { changes, .. } => {
                if changes
                    .iter()
                    .any(|c| c.diff.as_ref().is_some_and(|s| !s.trim().is_empty()))
                {
                    panel = panel.child(toggle(
                        "approval-patch-toggle",
                        if card.patch.is_some() {
                            "Hide patch"
                        } else {
                            "Show patch"
                        },
                        Toggle::Patch,
                    ));
                    if let Some(view) = &card.patch {
                        panel = panel.child(
                            div()
                                .id("approval-patch")
                                .test_support()
                                .aria_label(patch(a))
                                .max_h(px(220.))
                                .overflow_y_scroll()
                                .bg(p.code_bg)
                                .rounded(px(8.))
                                .child(crate::ui::read_only_diff_drawer(view, &p)),
                        );
                    }
                } else {
                    panel = panel.child(
                        div()
                            .id("approval-no-patch")
                            .test_support()
                            .text_color(p.fg_muted)
                            .child("No patch preview provided by driver"),
                    );
                }
            }
            ApprovalAction::ToolCall {
                raw_input: Some(raw),
                ..
            } => {
                panel = panel.child(toggle(
                    "approval-raw",
                    if card.show_raw {
                        "Hide input"
                    } else {
                        "Show input"
                    },
                    Toggle::Raw,
                ));
                if card.show_raw {
                    panel = panel.child(
                        div()
                            .id("approval-input")
                            .max_h(px(180.))
                            .overflow_y_scroll()
                            .bg(p.code_bg)
                            .p_2()
                            .child(format!("{raw:#}")),
                    );
                }
            }
            _ => {}
        }
        if let Some(reason) = &card.reason {
            panel = panel.child(Input::new(reason).disabled(busy));
        }
        let mut allow_actions = h_flex().flex_wrap().gap_2();
        let mut deny_actions = h_flex().flex_wrap().gap_2();
        let primary = decision::primary(&a.options);
        let mut reason = false;
        let mut denial = false;
        for (i, o) in a.options.iter().enumerate() {
            let target = key.clone();
            let reject = matches!(
                o.kind,
                ApprovalOptionKind::DenyOnce
                    | ApprovalOptionKind::DenyAlways
                    | ApprovalOptionKind::CancelTurn
            );
            denial |= reject;
            reason |= matches!(
                decision::choice(&a.options, o, ""),
                ApprovalDecision::Deny { .. }
            );
            let id = if primary == Some(i) {
                "approval-primary".to_owned()
            } else {
                format!("approval-option-{i}")
            };
            let btn = button(id, o.label.clone(), p)
                .h(px(30.))
                .border_1()
                .border_color(p.border_strong)
                .when(primary == Some(i), |el| {
                    el.bg(p.ink_bg).text_color(p.ink_fg)
                })
                .when(reject, |el| {
                    el.text_color(p.error_fg).border_color(p.error_bd)
                })
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |v, _, w, cx| v.approve(&target, Some(i), w, cx)))
                });
            if reject {
                deny_actions = deny_actions.child(btn);
            } else {
                allow_actions = allow_actions.child(btn);
            }
        }
        let mut right_actions = h_flex().flex_wrap().items_center().gap_2();
        if reason || !denial {
            right_actions = right_actions.child(toggle(
                "approval-reason",
                if card.reason.is_some() {
                    "− Reason"
                } else {
                    "+ Reason"
                },
                Toggle::Reason,
            ));
        }
        right_actions = right_actions.child(deny_actions);
        if !denial {
            let target = key.clone();
            right_actions = right_actions.child(
                button("approval-deny", "Deny", p)
                    .h(px(30.))
                    .border_1()
                    .border_color(p.error_bd)
                    .text_color(p.error_fg)
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |v, _, w, cx| v.approve(&target, None, w, cx)))
                    }),
            );
        }
        let mut actions = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .when(busy, |el| el.opacity(0.55))
            .child(allow_actions)
            .child(right_actions);
        if busy {
            actions = actions.child("Submitting…");
        }
        if m.failed {
            panel = panel.child(
                div()
                    .text_color(p.error_fg)
                    .child("Approval failed. Review the request and retry."),
            );
        }
        Some((
            m.event.seq,
            div()
                .id(SharedString::from(format!(
                    "approval-{}-{}-{}",
                    key.thread, key.turn, key.approval
                )))
                .w_full()
                .child(panel.child(actions))
                .into_any_element(),
        ))
    }
}
