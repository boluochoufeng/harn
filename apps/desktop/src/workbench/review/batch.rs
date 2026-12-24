//! Freezes the reviewed revisions and binds explicit send and manual chip actions.

use super::{
    HarnPalette, LiveReview, OpenIntent, Operation, TargetResolution, WorkbenchView,
    format_diff_scope_label, writes::Write,
};
use crate::review::{InlineEditorKey, SubmitGen};
use crate::workbench::composing::button;
use crate::workbench::navigation::MessageSource;
use gpui_kit::component::{
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement as _, MouseButton, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window, div, px, relative,
};
use harn_protocol::{
    AnnotationBatchItem as Item, AnnotationId, AnnotationSendBatchParams as Send, AnnotationStatus,
    ClientRequestId, DiffAnnotation, RPC_CODE_ANNOTATION_CONFLICT, RPC_CODE_ANNOTATION_DETACHED,
    ThreadId, ThreadStatus, WorkspaceId,
};
use std::collections::HashMap;

/// Preserves separate confirmation text and selections for each workspace.
#[derive(Default)]
pub(super) struct Batches {
    /// Tracks whether the current workspace owns the foreground confirmation panel.
    pub(super) visible: bool,
    drafts: HashMap<WorkspaceId, Confirmation>,
    next: SubmitGen,
}

struct Confirmation {
    selected: Vec<Item>,
    target: Option<ThreadId>,
    input: Entity<TextareaState>,
    _subscription: Subscription,
    generation: SubmitGen,
    request: Option<ClientRequestId>,
    creating: bool,
    error: Option<String>,
    detached: Vec<AnnotationId>,
    conflict: bool,
}

enum Destination {
    New,
    Chips,
    Send,
}

impl Batches {
    /// Dismisses the overlay without discarding its text on a sync boundary.
    pub(super) fn interrupt(&mut self) {
        self.visible = false;
        for draft in self.drafts.values_mut() {
            draft.creating = false;
        }
    }

    fn active_mut(&mut self, ws: &WorkspaceId) -> Option<&mut Confirmation> {
        self.next = self.next.next();
        let d = self.drafts.get_mut(ws)?;
        d.generation = self.next;
        Some(d)
    }
}

fn item(a: &DiffAnnotation) -> Item {
    Item {
        id: a.id.clone(),
        expected_revision: a.revision,
    }
}

impl LiveReview {
    /// Lists open notes outside every outstanding delivery.
    pub(super) fn sendable<'a>(
        &'a self,
        ws: &'a WorkspaceId,
    ) -> impl Iterator<Item = &'a DiffAnnotation> {
        self.notes(ws)
            .iter()
            .filter(move |a| a.status == AnnotationStatus::Open && !self.occupied(ws, &a.id))
    }

    fn dirty_note(&self, ws: &WorkspaceId, d: &Confirmation) -> Option<&DiffAnnotation> {
        self.notes(ws).iter().find(|a| {
            d.selected.iter().any(|i| i.id == a.id)
                && self
                    .store
                    .edit_draft(ws, &a.id)
                    .is_some_and(|draft| draft.body_md != a.body_md)
        })
    }

    fn selection_ready(&self, ws: &WorkspaceId, d: &Confirmation) -> bool {
        self.enabled()
            && !self.writing(ws)
            && !d.creating
            && !d.conflict
            && d.detached.is_empty()
            && !d.selected.is_empty()
            && self.dirty_note(ws, d).is_none()
            && d.selected.iter().all(|i| {
                self.sendable(ws)
                    .any(|a| a.id == i.id && a.revision == i.expected_revision)
            })
    }

    /// Removes ineligible selections without checking any newly discovered note.
    pub(super) fn refresh_batch(&mut self, ws: &WorkspaceId) {
        let Some(d) = self.batches.drafts.get_mut(ws) else {
            return;
        };
        let Some(cache) = self.store.annotation_cache(ws) else {
            return;
        };
        let notes = &cache.annotations;
        if !d.detached.is_empty() {
            d.detached.retain(|id| {
                notes
                    .iter()
                    .any(|a| a.id == *id && a.status == AnnotationStatus::Detached)
            });
            if d.detached.is_empty() {
                d.error = None;
                self.notice.remove(ws);
            }
        }
        d.selected.retain(|i| {
            notes
                .iter()
                .any(|a| a.id == i.id && a.status == AnnotationStatus::Open)
                && !cache.pending_batches.iter().any(|batch| {
                    Some(&batch.client_request_id) != d.request.as_ref()
                        && batch.annotation_ids.contains(&i.id)
                })
        });
        if d.selected.iter().any(|i| {
            notes
                .iter()
                .any(|a| a.id == i.id && a.revision != i.expected_revision)
        }) {
            d.conflict = true;
        }
    }

    /// Releases a rejected submission and records the server error against its confirmation.
    pub(super) fn reject_batch(
        &mut self,
        p: &Send,
        g: SubmitGen,
        message: String,
        ids: Vec<AnnotationId>,
        code: Option<i32>,
    ) {
        self.delivery.forget(&p.client_request_id);
        if let Some(d) = self.batches.drafts.get_mut(&p.workspace_id) {
            if d.request.as_ref() != Some(&p.client_request_id) {
                return;
            }
            if d.generation == g || self.batches.visible {
                d.error = Some(message);
                d.detached = ids;
                d.conflict = code == Some(RPC_CODE_ANNOTATION_CONFLICT);
            }
            if code == Some(RPC_CODE_ANNOTATION_DETACHED) && d.detached.is_empty() {
                d.detached = p.items.iter().map(|i| i.id.clone()).collect();
            }
        }
    }
}

impl WorkbenchView {
    /// Blocks underlying shortcuts and read receipts while confirmation covers the stage.
    pub(in crate::workbench) fn batch_visible(&self) -> bool {
        self.live_review().is_some_and(|r| r.batches.visible)
    }

    fn launchable(&self, ws: &WorkspaceId, id: &ThreadId) -> bool {
        self.daemon
            .status()
            .catalog
            .as_ref()
            .and_then(|c| c.thread(id))
            .is_some_and(|t| t.workspace_id == *ws && t.status.is_launchable())
    }

    /// Freezes the current open revisions and chooses an available workspace thread.
    pub(super) fn open_batch(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open() || self.modal.is_some() {
            return;
        }
        let Some(ws) = self
            .live_review()
            .filter(|r| r.enabled())
            .and_then(|r| r.active_workspace.clone())
        else {
            return;
        };
        let s = self.daemon.status();
        let target = s
            .navigation
            .active_thread()
            .filter(|id| self.launchable(&ws, id))
            .cloned()
            .or_else(|| {
                s.catalog
                    .as_ref()?
                    .threads
                    .iter()
                    .find(|t| t.workspace_id == ws && t.status.is_launchable())
                    .map(|t| t.id.clone())
            });
        self.disarm_composer_stop();
        let Some(r) = self.live_review_mut() else {
            return;
        };
        let selected: Vec<_> = r.sendable(&ws).map(item).collect();
        if selected.is_empty() {
            return;
        }
        r.batches.visible = true;
        r.batches.next = r.batches.next.next();
        let d = r.batches.drafts.entry(ws.clone()).or_insert_with(|| {
            let input = cx.new(|cx| {
                TextareaState::new(w, cx)
                    .auto_grow(2, 4)
                    .placeholder("Additional instructions (optional)")
            });
            let owner = ws.clone();
            let sub = cx.subscribe(&input, move |v, _, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(r) = v.live_review_mut()
                {
                    r.batches.active_mut(&owner);
                    cx.notify();
                }
            });
            Confirmation {
                selected: vec![],
                target: None,
                input,
                _subscription: sub,
                generation: SubmitGen::default(),
                request: None,
                creating: false,
                error: None,
                detached: vec![],
                conflict: false,
            }
        });
        d.request = None;
        d.generation = r.batches.next;
        d.selected = selected;
        d.target = target;
        d.conflict = false;
        if d.detached.is_empty() {
            d.error = None;
        }
        w.focus(&d.input.focus_handle(cx), cx);
        cx.notify();
    }

    fn batch_mut(&mut self) -> Option<&mut Confirmation> {
        let r = self.live_review_mut()?;
        r.batches.active_mut(r.active_workspace.as_ref()?)
    }

    fn review_dirty_edit(&mut self, a: &DiffAnnotation, w: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut() else {
            return;
        };
        r.batches.visible = false;
        let changed = r.active_scope != a.scope;
        if changed {
            r.select_scope(a.scope, cx);
        }
        r.turn_filter = None;
        r.apply_cached_full_to_view(cx);
        if let Some(TargetResolution::Resolved {
            viewer_path,
            side,
            end_line,
            ..
        }) = r.mounted.get(&a.id)
        {
            r.view
                .scroll_to_line_and_sync(viewer_path, *side, *end_line, cx);
        }
        self.focus_note_editor(
            InlineEditorKey::EditNote(a.id.to_string()),
            &a.body_md,
            w,
            cx,
        );
        if changed {
            self.request_review(OpenIntent::ReadOnlyNavigate, cx);
        }
    }

    fn create_target(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self
            .live_review()
            .filter(|r| r.enabled() && r.batches.visible)
            .and_then(|r| r.active_workspace.clone())
        else {
            return;
        };
        let Some(params) = self.review_thread_params(&ws) else {
            if let Some(d) = self.batch_mut() {
                d.error = Some("Configure a provider to create a thread.".into());
            }
            cx.notify();
            return;
        };
        let Some(r) = self.live_review_mut() else {
            return;
        };
        let token = r.store.context_token();
        let Some(d) = r.batches.drafts.get_mut(&ws).filter(|d| !d.creating) else {
            return;
        };
        d.creating = true;
        let request = self.daemon.request(Operation::Write, move |h| async move {
            h.thread_create(&params).await
        });
        cx.spawn(async move |this, cx| {
            let result = match request {
                Some((_, rx)) => rx.await.ok(),
                None => None,
            };
            let _ = this.update(cx, |v, cx| {
                let Some(r) = v
                    .live_review_mut()
                    .filter(|r| r.store.context_token() == token)
                else {
                    return;
                };
                let Some(d) = r.batches.drafts.get_mut(&ws) else {
                    return;
                };
                d.creating = false;
                match result {
                    Some(Ok(res)) if res.thread.workspace_id == ws => {
                        d.target = Some(res.thread.id.clone());
                        v.daemon.include_created(res.thread);
                    }
                    Some(Err(e)) => d.error = Some(e.to_string()),
                    _ => {
                        d.error =
                            Some("Thread creation interrupted. Check the workspace threads.".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn submit_notes(&mut self, dest: Destination, w: &mut Window, cx: &mut Context<Self>) {
        if crate::ui::composing(w, cx) {
            return;
        }
        let Some(r) = self.live_review().filter(|r| r.batches.visible) else {
            return;
        };
        let Some(ws) = r.active_workspace.clone() else {
            return;
        };
        let Some(d) = r
            .batches
            .drafts
            .get(&ws)
            .filter(|d| r.selection_ready(&ws, d))
        else {
            return;
        };
        let target = match dest {
            Destination::New => None,
            _ => {
                let Some(id) = d.target.clone().filter(|id| self.launchable(&ws, id)) else {
                    return;
                };
                Some(id)
            }
        };
        if let (Destination::Send, Some(target_thread_id)) = (&dest, &target) {
            let text = d.input.read(cx).value().to_string();
            let gen_id = d.generation;
            let params = Send {
                workspace_id: ws.clone(),
                target_thread_id: target_thread_id.clone(),
                items: d.selected.clone(),
                client_request_id: ClientRequestId::try_new(uuid::Uuid::new_v4().to_string())
                    .expect("UUIDs are nonempty printable identifiers"),
                extra_note: (!text.trim().is_empty()).then_some(text),
            };
            if let Some(r) = self.live_review_mut() {
                r.delivery.remember(params.clone(), gen_id);
                r.notice.remove(&ws);
                if let Some(d) = r.batches.drafts.get_mut(&ws) {
                    d.error = None;
                    d.request = Some(params.client_request_id.clone());
                }
            }
            self.enqueue_write(ws, Write::Send(params, gen_id), cx);
        } else {
            let notes = d
                .selected
                .iter()
                .filter_map(|i| r.find_note(&ws, i.id.as_str()).cloned())
                .collect();
            if let Some(r) = self.live_review_mut() {
                r.batches.visible = false;
            }
            self.attach_review_notes(target, notes, w, cx);
        }
    }

    /// Clears only the submitted generation and follows the matching foreground send.
    pub(super) fn sent_batch(
        &mut self,
        p: &Send,
        g: SubmitGen,
        turn: harn_protocol::TurnId,
        seq: harn_protocol::EventSeq,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.live_review_mut() else {
            return;
        };
        r.delivery.forget(&p.client_request_id);
        let ws = &p.workspace_id;
        r.notice.remove(ws);
        let Some(d) = r
            .batches
            .drafts
            .get_mut(ws)
            .filter(|d| d.request.as_ref() == Some(&p.client_request_id))
        else {
            return;
        };
        if d.generation == g {
            r.batches.drafts.remove(ws);
        } else {
            d.request = None;
            d.error = None;
            d.conflict = false;
            d.detached.clear();
        }
        if r.active_workspace.as_ref() == Some(ws) && r.batches.visible {
            r.batches.visible = false;
            self.inspect_thread(&p.target_thread_id, turn, MessageSource::Send(seq), cx);
        }
    }

    /// Renders the controlled confirmation overlay above both inspector presentations.
    pub(in crate::workbench) fn render_batch_dialog(
        &self,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let r = self.live_review().filter(|r| r.batches.visible)?;
        let ws = r.active_workspace.as_ref()?;
        let d = r.batches.drafts.get(ws)?;
        let ready = r.selection_ready(ws, d);
        let valid_target = d.target.as_ref().is_some_and(|id| self.launchable(ws, id));
        let base = self.active_workspace_base_ref(ws);
        let mut body = v_flex()
            .id("batch-items")
            .min_h_0()
            .overflow_y_scroll()
            .gap_1();
        for a in r
            .notes(ws)
            .iter()
            .filter(|a| a.status == AnnotationStatus::Open || d.detached.contains(&a.id))
        {
            let selected = d.selected.iter().any(|i| i.id == a.id);
            let occupied = r.occupied(ws, &a.id);
            let detached = d.detached.contains(&a.id);
            let hidden = r
                .turn_filter
                .as_ref()
                .is_some_and(|paths| !paths.contains(&a.file_path));
            let mut label = format!(
                "{} {} · {}",
                if selected { "☑" } else { "☐" },
                a.file_path,
                format_diff_scope_label(a.scope, base.as_deref())
            );
            if hidden {
                label.push_str(" · Outside turn filter");
            }
            if detached {
                label.push_str(" · Detached");
            }
            if occupied {
                label.push_str(" · Pending delivery");
            }
            let i = item(a);
            body = body.child(
                v_flex()
                    .flex_shrink_0()
                    .child(
                        button(format!("batch-note-{}", a.id), label, p)
                            .when(detached, |s| s.bg(p.error_bg))
                            .when(occupied, |s| s.opacity(0.6))
                            .when(!occupied && !detached, |s| {
                                s.on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(d) = v.batch_mut() {
                                        if d.selected.iter().any(|x| x.id == i.id) {
                                            d.selected.retain(|x| x.id != i.id);
                                        } else {
                                            d.selected.push(i.clone());
                                        }
                                    }
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(
                        div()
                            .px_2()
                            .pb_1()
                            .text_color(p.fg_2)
                            .child(a.body_md.clone()),
                    ),
            );
        }
        body = body.child(div().pt_2().child("Target thread"));
        for t in self
            .daemon
            .status()
            .catalog
            .as_ref()?
            .threads
            .iter()
            .filter(|t| t.workspace_id == *ws)
        {
            let id = t.id.clone();
            let status = match t.status {
                ThreadStatus::Running { .. } => " · Busy",
                ThreadStatus::NeedsDecision { .. } => " · Needs decision",
                _ => "",
            };
            let selected = d.target.as_ref() == Some(&id);
            body = body.child(
                button(
                    format!("batch-target-{id}"),
                    format!("{} {}{status}", if selected { "◉" } else { "○" }, t.title),
                    p,
                )
                .flex_shrink_0()
                .when(selected, |s| s.bg(p.active))
                .when(!t.status.is_launchable(), |s| {
                    s.opacity(0.55).cursor_default()
                })
                .when(t.status.is_launchable(), |s| {
                    s.on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(d) = v.batch_mut() {
                            d.target = Some(id.clone());
                        }
                        cx.notify();
                    }))
                }),
            );
        }
        let mut dialog = v_flex()
            .id("diff-batch-confirm")
            .test_support()
            .w(px(540.))
            .max_w(relative(0.94))
            .max_h(relative(0.94))
            .p_4()
            .gap_2()
            .bg(p.elevated)
            .rounded_lg()
            .shadow_lg()
            .border_1()
            .border_color(p.border_strong)
            .text_size(px(13.))
            .child(
                h_flex()
                    .justify_between()
                    .child("Review notes before sending")
                    .child(button("batch-close", "Close", p).on_click(cx.listener(
                        |v, _, w, cx| {
                            v.escape_review(w, cx);
                        },
                    ))),
            )
            .child(body)
            .child(
                div()
                    .id("batch-extra-note")
                    .test_support()
                    .child(Textarea::new(&d.input)),
            );
        if let Some(error) = d.error.as_ref().or_else(|| r.notice.get(ws)) {
            dialog = dialog.child(
                div()
                    .id("batch-error")
                    .test_support()
                    .aria_label(error.clone())
                    .text_color(p.error_fg)
                    .child(error.clone()),
            );
        }
        if d.conflict {
            let current = r
                .sendable(ws)
                .filter(|a| d.selected.iter().any(|i| i.id == a.id))
                .map(item)
                .collect::<Vec<_>>();
            dialog = dialog.child(
                button(
                    "batch-review-updates",
                    "Notes changed · Confirm reviewed revisions",
                    p,
                )
                .bg(p.decision_bg)
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(r) = v.live_review_mut()
                        && let Some(ws) = r.active_workspace.as_ref()
                    {
                        r.notice.remove(ws);
                    }
                    if let Some(d) = v.batch_mut() {
                        d.selected = current.clone();
                        d.conflict = false;
                        d.error = None;
                    }
                    cx.notify();
                })),
            );
        }
        if let Some(a) = r.dirty_note(ws, d) {
            let note = a.clone();
            dialog = dialog.child(
                button("batch-dirty-edit", "Unsaved edit · Go to draft", p)
                    .bg(p.decision_bg)
                    .on_click(cx.listener(move |v, _, w, cx| v.review_dirty_edit(&note, w, cx))),
            );
        }
        if r.writing(ws) {
            dialog = dialog.child("Waiting for pending changes…");
        }
        if let Some(id) = &d.request
            && let Some(pending) = r.batch_progress(id, p, cx)
        {
            dialog = dialog.child(pending);
        }
        let actions = h_flex()
            .flex_wrap()
            .gap_1()
            .child(
                button(
                    "batch-attach-new-draft",
                    "Attach to new draft (manual chips)",
                    p,
                )
                .when(!ready, |s| s.opacity(0.45).cursor_default())
                .when(ready, |s| {
                    s.on_click(cx.listener(|v, _, w, cx| v.submit_notes(Destination::New, w, cx)))
                }),
            )
            .child(
                button(
                    "batch-create-thread",
                    if d.creating {
                        "Creating…"
                    } else {
                        "Create thread & select as target"
                    },
                    p,
                )
                .when(!d.creating, |s| {
                    s.on_click(cx.listener(|v, _, _, cx| v.create_target(cx)))
                }),
            )
            .when(valid_target, |el| {
                el.child(
                    button("batch-attach-chips", "Attach as chips", p)
                        .when(!ready, |s| s.opacity(0.45).cursor_default())
                        .when(ready, |s| {
                            s.on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.submit_notes(Destination::Chips, w, cx)
                                }),
                            )
                        }),
                )
            })
            .child(
                button(
                    "batch-send-submit",
                    format!("Send {} notes", d.selected.len()),
                    p,
                )
                .bg(p.active)
                .when(!(ready && valid_target), |s| {
                    s.opacity(0.45).cursor_default()
                })
                .when(ready && valid_target, |s| {
                    s.on_click(cx.listener(|v, _, w, cx| v.submit_notes(Destination::Send, w, cx)))
                }),
            );
        Some(
            div()
                .id("batch-scrim")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(p.canvas.opacity(0.6))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(dialog.child(actions))
                .into_any_element(),
        )
    }
}
