//! Projects verified cards, detached excerpts and draft recovery into the live inspector.

use super::{
    HarnPalette, LiveReview, TargetResolution, WorkbenchView, format_diff_line_range,
    format_diff_scope_label,
};
use crate::review::{
    AnnotationPanel, EditDraftState, InlineCardAction as Action, InlineCardSnapshot,
    InlineEditorKey as Key, ReviewPanelAction,
};
use crate::workbench::composing::button;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{Icon, h_flex, input::Textarea, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, InteractiveElement as _, IntoElement as _, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, div, px,
};
use harn_protocol::{
    AnnotationReconcileMode, AnnotationStatus as Status, DiffAnnotation, DiffSide, WorkspaceId,
};

type CardAction = (&'static str, &'static str, Action);

impl LiveReview {
    fn actions(&self, a: &DiffAnnotation) -> Vec<CardAction> {
        let mut actions = Vec::new();
        if let (Some(thread), Some(turn)) = (&a.sent_thread_id, &a.sent_turn_id) {
            actions.push((
                "view",
                "View message ↗",
                Action::View(thread.clone(), turn.clone()),
            ));
        }
        if self.enabled() && !self.occupied(&a.workspace_id, &a.id) {
            let id = a.id.to_string();
            if a.status == Status::Open
                && self.mounted.contains_key(&a.id)
                && self.store.edit_draft(&a.workspace_id, &a.id).is_none()
            {
                actions.push(("edit", "Edit", Action::StartEdit(id.clone())));
            }
            actions.push(if a.status == Status::Resolved {
                ("reopen", "Reopen", Action::Status(id.clone(), Status::Open))
            } else {
                (
                    "resolve",
                    "Resolve",
                    Action::Status(id.clone(), Status::Resolved),
                )
            });
            actions.push(("delete", "Delete", Action::Delete(id)));
        }
        actions
    }

    fn cards(&self, ws: &WorkspaceId) -> Vec<InlineCardSnapshot> {
        let mut cards = Vec::new();
        for a in self.notes(ws) {
            let Some(TargetResolution::Resolved {
                viewer_path,
                side,
                start_line,
                end_line,
                ..
            }) = self.mounted.get(&a.id)
            else {
                continue;
            };
            let key = Key::EditNote(a.id.to_string());
            let draft = self
                .store
                .edit_draft(ws, &a.id)
                .filter(|d| !matches!(d.state, EditDraftState::ConflictRecovery { .. }));
            let editor = draft
                .and_then(|_| self.view.editor_input(&key))
                .map(|e| (key.clone(), e));
            let occupied = self.occupied(ws, &a.id);
            cards.push(InlineCardSnapshot {
                card_id: key.card_id(),
                viewer_path: viewer_path.clone(),
                side: *side,
                start_line: *start_line,
                end_line: *end_line,
                status_label: if occupied {
                    "Pending delivery".into()
                } else {
                    format!("{:?}", a.status).into()
                },
                body_md: a.body_md.clone().into(),
                notice: draft.and_then(|d| d.error.clone()).map(Into::into),
                actions: if editor.is_some() {
                    vec![]
                } else {
                    self.actions(a)
                },
                can_save: self.enabled()
                    && !occupied
                    && draft.is_some_and(|d| d.state == EditDraftState::Editing),
                editor,
            });
        }
        if let Some(d) = self.store.new_draft(ws, self.active_scope)
            && self.draft_mounts(ws)
        {
            let key = Key::NewDraft(d.id.value());
            let a = &d.anchor;
            cards.push(InlineCardSnapshot {
                card_id: key.card_id(),
                viewer_path: a.viewer_path.clone(),
                side: a.side,
                start_line: a.start_line,
                end_line: a.end_line,
                status_label: if d.stale { "Stale draft" } else { "Draft" }.into(),
                body_md: SharedString::default(),
                notice: d.error.clone().map(Into::into),
                actions: vec![],
                editor: self.view.editor_input(&key).map(|e| (key, e)),
                can_save: self.enabled() && !d.stale && !d.submitting,
            });
        }
        cards
    }

    fn excerpt(
        &self,
        a: &DiffAnnotation,
        base: Option<&str>,
        p: HarnPalette,
        cx: &mut Context<WorkbenchView>,
    ) -> AnyElement {
        let occupied = self.occupied(&a.workspace_id, &a.id);
        let label = format!(
            "{} · {:?} · {} {}{}",
            format_diff_scope_label(a.scope, base),
            a.status,
            a.file_path,
            format_diff_line_range(a.side.into(), a.start_line, a.end_line),
            if occupied { " · Pending delivery" } else { "" }
        );
        let mut row = h_flex().flex_wrap().gap_1();
        if a.status == Status::Detached && self.enabled() && !occupied {
            let note = a.clone();
            row = row.child(
                button(format!("diff-note-{}-reanchor", a.id), "Re-anchor", p)
                    .on_click(cx.listener(move |v, _, w, cx| v.begin_reanchor(&note, w, cx))),
            );
        }
        for (suffix, label, action) in self.actions(a) {
            row = row.child(
                button(format!("diff-note-{}-{suffix}", a.id), label, p)
                    .on_click(cx.listener(move |v, _, w, cx| v.live_card(action.clone(), w, cx))),
            );
        }
        let mut card = v_flex()
            .id(SharedString::from(format!("diff-outside-{}", a.id)))
            .test_support()
            .aria_label(label.clone())
            .gap_1()
            .border_t_1()
            .border_color(p.border)
            .p_2()
            .child(div().text_color(p.fg_muted).child(label));
        if let Some(anchor) = &a.anchor
            && !anchor.target_lines.is_empty()
        {
            let code = anchor
                .target_lines
                .iter()
                .map(|line| {
                    if a.side == DiffSide::Old {
                        format!("- {line}")
                    } else {
                        line.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            card = card.child(div().bg(p.canvas).p_1().text_color(p.fg_2).child(code));
        }
        card.child(a.body_md.clone()).child(row).into_any_element()
    }

    fn recovery(
        &self,
        ws: &WorkspaceId,
        p: HarnPalette,
        cx: &mut Context<WorkbenchView>,
    ) -> Vec<AnyElement> {
        let mut items = vec![];
        if let Some(d) = self.store.new_draft(ws, self.active_scope)
            && !self.draft_mounts(ws)
        {
            let text = d.body_md.clone();
            let key = Key::NewDraft(d.id.value());
            let label = format!(
                "{} · {}",
                if d.stale {
                    "Anchored lines changed. Draft preserved"
                } else {
                    "Draft outside current diff"
                },
                text.chars().take(140).collect::<String>()
            );
            items.push(
                v_flex()
                    .id("diff-unmounted-draft-bar")
                    .test_support()
                    .aria_label(label.clone())
                    .p_2()
                    .bg(p.decision_bg)
                    .child(label)
                    .child(
                        h_flex()
                            .flex_wrap()
                            .child(button("diff-copy-draft", "Copy draft", p).on_click(
                                move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                                },
                            ))
                            .child(button("diff-discard-draft", "Discard draft", p).on_click(
                                cx.listener(move |v, _, w, cx| {
                                    v.live_card(Action::Cancel(key.clone()), w, cx)
                                }),
                            ))
                            .when(self.turn_filter.is_some(), |el| {
                                el.child(
                                    button("diff-show-all-draft", "Show all files", p).on_click(
                                        cx.listener(|v, _, w, cx| {
                                            v.handle_live_review_action(
                                                ReviewPanelAction::ClearTurnFilter,
                                                w,
                                                cx,
                                            )
                                        }),
                                    ),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }
        for draft in self.store.edits(ws) {
            let id = draft.annotation_id.clone();
            let key = Key::EditNote(id.to_string());
            let cancel = key.clone();
            let mut row = h_flex().flex_wrap().child(
                button(format!("diff-discard-{id}"), "Discard", p).on_click(cx.listener(
                    move |v, _, w, cx| v.live_card(Action::Cancel(cancel.clone()), w, cx),
                )),
            );
            let mut card = v_flex()
                .id(SharedString::from(format!("diff-recovery-{id}")))
                .test_support()
                .gap_1()
                .bg(p.decision_bg)
                .p_2();
            if let EditDraftState::ConflictRecovery {
                remote_status,
                remote_body,
            } = &draft.state
            {
                let text = draft.body_md.clone();
                let remote = remote_status.map_or_else(
                    || "Remote note deleted or unavailable".into(),
                    |s| {
                        format!(
                            "Remote · {s:?}\n{}",
                            remote_body.as_deref().unwrap_or_default()
                        )
                    },
                );
                let label = format!(
                    "Unsaved edit · {}\n{text}\n{remote}",
                    draft.original.file_path
                );
                card = card.aria_label(label.clone()).child(label);
                row = row.child(
                    button(format!("diff-copy-{id}"), "Copy my text", p).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                        },
                    ),
                );
                if self.enabled()
                    && !self.occupied(ws, &id)
                    && !self.writing(ws)
                    && self.recovery_anchor(&draft.original).is_some()
                {
                    row = row.child(
                        button(format!("diff-recover-{id}"), "Save as new note", p)
                            .on_click(cx.listener(move |v, _, _, cx| v.recover_edit(&id, cx))),
                    );
                }
            } else if !self.mounted.contains_key(&id)
                && let Some(input) = self.view.editor_input(&key)
            {
                card = card
                    .child(format!(
                        "Editing outside current diff · {}",
                        draft.original.file_path
                    ))
                    .child(Textarea::new(&input));
                if self.enabled() && !self.occupied(ws, &id) {
                    row = row.child(button(format!("diff-save-{id}"), "Save", p).on_click(
                        cx.listener(move |v, _, w, cx| {
                            v.live_card(Action::Save(key.clone()), w, cx)
                        }),
                    ));
                }
            } else {
                continue;
            }
            items.push(card.child(row).into_any_element());
        }
        items
    }
}

impl WorkbenchView {
    /// Builds the toolbar, recovery sections and verified cards for the active inspector.
    pub(super) fn annotation_panel(
        &self,
        r: &LiveReview,
        base: Option<&str>,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnnotationPanel {
        let mut header = v_flex().w_full().flex_shrink_0().text_size(px(12.));
        let Some(ws) = r.active_workspace.as_ref() else {
            return AnnotationPanel {
                header: header.into_any_element(),
                footer: div().into_any_element(),
                cards: vec![],
            };
        };
        if r.enabled() {
            let count = r.sendable(ws).count();
            let owner = ws.clone();
            header = header.child(
                h_flex()
                    .px_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        button("diff-reconcile-btn", "Reconcile", p).on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.request_workspace_diff(harn_protocol::DiffDetail::Full, cx);
                                v.list_annotations(
                                    owner.clone(),
                                    AnnotationReconcileMode::Live,
                                    cx,
                                );
                            },
                        )),
                    )
                    .when(count > 0, |el| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .child(Icon::new(Lucide::Send).size(px(13.)))
                                .child(
                                    button("diff-send-notes-btn", format!("Send {count} notes"), p)
                                        .bg(p.active)
                                        .on_click(cx.listener(|v, _, w, cx| v.open_batch(w, cx))),
                                ),
                        )
                    }),
            );
        }
        if let Some(message) = r.notice.get(ws) {
            let owner = ws.clone();
            header = header.child(
                h_flex()
                    .id("diff-annotation-notice")
                    .test_support()
                    .aria_label(message.clone())
                    .px_2()
                    .bg(p.decision_bg)
                    .child(div().flex_1().child(message.clone()))
                    .child(
                        button("diff-dismiss-notice", "Dismiss", p).on_click(cx.listener(
                            move |v, _, _, cx| {
                                if let Some(r) = v.live_review_mut() {
                                    r.notice.remove(&owner);
                                }
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        if let Some(mode) = &r.reanchor {
            let valid = r.reanchor_update(cx).is_some();
            let label = format!(
                "Re-anchor · {} · {:?} · Select 1–200 eligible lines on this side{}",
                mode.file_path,
                mode.side,
                if valid {
                    " · Ready"
                } else {
                    " in the same file and scope."
                }
            );
            header = header.child(
                v_flex()
                    .id("diff-reanchor-banner")
                    .test_support()
                    .aria_label(label.clone())
                    .bg(p.decision_bg)
                    .p_2()
                    .child(label)
                    .child(
                        h_flex()
                            .child(
                                button("diff-reanchor-confirm", "Confirm re-anchor", p)
                                    .when(!valid, |s| s.opacity(0.45).cursor_default())
                                    .when(valid, |s| {
                                        s.on_click(
                                            cx.listener(|v, _, _, cx| v.confirm_reanchor(cx)),
                                        )
                                    }),
                            )
                            .child(button("diff-reanchor-cancel", "Cancel", p).on_click(
                                cx.listener(|v, _, _, cx| {
                                    if let Some(r) = v.live_review_mut() {
                                        r.reanchor = None;
                                    }
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }
        let mut items = r.recovery(ws, p, cx);
        items.extend(r.pending_cards(ws, p, cx));
        for (detached, title, collapsed, suffix) in [
            (true, "Detached notes", r.detached_collapsed, "detached"),
            (
                false,
                "Notes outside current diff",
                r.outside_collapsed,
                "outside",
            ),
        ] {
            let notes = r
                .notes(ws)
                .iter()
                .filter(|a| {
                    (a.status == Status::Detached) == detached && !r.mounted.contains_key(&a.id)
                })
                .collect::<Vec<_>>();
            if notes.is_empty() {
                continue;
            }
            items.push(
                button(
                    format!("diff-{suffix}-notes"),
                    format!(
                        "{} {title} ({})",
                        if collapsed { "▸" } else { "▾" },
                        notes.len()
                    ),
                    p,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(r) = v.live_review_mut() {
                        if detached {
                            r.detached_collapsed = !collapsed;
                        } else {
                            r.outside_collapsed = !collapsed;
                        }
                    }
                    cx.notify();
                }))
                .into_any_element(),
            );
            if !collapsed {
                items.extend(notes.into_iter().map(|a| r.excerpt(a, base, p, cx)));
            }
        }
        let footer = v_flex()
            .id("diff-review-notes")
            .text_size(px(12.))
            .bg(p.elevated)
            .max_h(px(210.))
            .overflow_y_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(items);
        AnnotationPanel {
            header: header.into_any_element(),
            footer: footer.into_any_element(),
            cards: r.cards(ws),
        }
    }
}
