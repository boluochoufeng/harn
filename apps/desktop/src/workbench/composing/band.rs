//! Presents versioned queue operations above either bottom editor.

use super::controls::button;
use super::*;
use crate::{
    daemon::Operation,
    queue::{self, Band, QueueEditDraft},
    ui::HarnPalette,
};
use gpui_kit::component::{h_flex, input::Textarea, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use harn_protocol::{QueueAction, ThreadQueueParams};

/// Retains independent edits across navigation and rejects stale completions.
#[derive(Default)]
pub(super) struct QueueBand {
    state: Band,
    input: Option<(Entity<TextareaState>, Subscription)>,
    busy: Option<crate::catalog::DaemonOpId>,
    error: Option<&'static str>,
}

impl QueueBand {
    /// Identifies the editor that owns queue keystrokes.
    pub(super) fn editing(&self) -> bool {
        self.input.is_some()
    }

    fn close(&mut self) {
        self.state.edit = None;
        self.input = None;
        self.error = None;
    }
}

impl WorkbenchView {
    /// Rechecks edited revisions even when the queue becomes empty.
    pub(super) fn sync_bands(&mut self) {
        let s = self.daemon.status();
        let WorkbenchContent::Live { editor, .. } = &mut self.content else {
            return;
        };
        editor.bands.retain(|id, b| {
            if !s.synced {
                b.busy = None;
                return true;
            }
            let Some(c) = &s.catalog else { return true };
            if let Some(d) = &mut b.state.edit {
                d.observe(c.queue(id).map(|q| q.revision));
            }
            c.thread(id).is_some()
        });
    }

    /// Serializes writes against one queue snapshot.
    pub(super) fn queue_busy(&self, id: &ThreadId) -> bool {
        self.editor()
            .bands
            .get(id)
            .is_some_and(|b| b.busy.is_some() || b.state.edit.is_some())
    }

    /// Isolates the inline editor from the questionnaire's keyboard scope.
    pub(in crate::workbench) fn editing_queue(&self) -> bool {
        let WorkbenchContent::Live { editor, .. } = &self.content else {
            return false;
        };
        self.daemon
            .status()
            .navigation
            .active_thread()
            .and_then(|id| editor.bands.get(id))
            .is_some_and(|b| b.input.is_some())
    }

    /// Leaves a conflicted draft intact until Cancel is explicitly clicked.
    pub(in crate::workbench) fn escape_queue(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editing_queue() {
            return false;
        }
        let Some(id) = self.daemon.status().navigation.active_thread().cloned() else {
            return false;
        };
        if let Some(b) = self.editor_mut().bands.get_mut(&id) {
            if b.busy.is_some()
                || b.state
                    .edit
                    .as_ref()
                    .is_some_and(QueueEditDraft::conflicted)
            {
                return true;
            }
            b.close();
        }
        self.focus_composer(w, cx);
        true
    }

    fn edit_queue(
        &mut self,
        id: ThreadId,
        revision: u64,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = self.daemon.status();
        if !s.synced || s.navigation.active_thread() != Some(&id) || self.queue_busy(&id) {
            return;
        }
        let Some(edit) = s
            .catalog
            .as_ref()
            .and_then(|c| c.queue(&id))
            .filter(|q| q.revision == revision)
            .and_then(|q| QueueEditDraft::begin(id.clone(), q, index))
        else {
            return;
        };
        let input = cx.new(|cx| TextareaState::new(w, cx).auto_grow(2, 3));
        input.update(cx, |s, cx| s.set_value(edit.edited_body.clone(), w, cx));
        w.focus(&input.focus_handle(cx), cx);
        let owner = id.clone();
        let sub = cx.subscribe(&input, move |this, field, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(edit) = this
                    .editor_mut()
                    .bands
                    .get_mut(&owner)
                    .and_then(|b| b.state.edit.as_mut())
            {
                edit.edited_body = field.read(cx).value().to_string();
                cx.notify();
            }
        });
        let b = self.editor_mut().bands.entry(id).or_default();
        b.state.edit = Some(edit);
        b.input = Some((input, sub));
        cx.notify();
    }

    /// Fetches the server's authoritative revision without replaying the rejected operation.
    pub(super) fn refresh_queue(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.queue_request(id, 0, QueueAction::Get, cx);
    }

    fn queue_request(
        &mut self,
        id: ThreadId,
        revision: u64,
        action: QueueAction,
        cx: &mut Context<Self>,
    ) {
        let get = matches!(action, QueueAction::Get);
        let save = matches!(action, QueueAction::Edit { .. });
        let s = self.daemon.status();
        if !s.synced
            || self
                .editor()
                .bands
                .get(&id)
                .is_some_and(|b| b.busy.is_some())
            || (!get
                && (s.navigation.active_thread() != Some(&id)
                    || s.catalog
                        .as_ref()
                        .and_then(|c| c.queue(&id))
                        .is_none_or(|q| q.revision != revision)))
        {
            return;
        }
        let session = s.session;
        let params = ThreadQueueParams {
            thread_id: id.clone(),
            revision,
            action,
        };
        let Some((op, rx)) = self.daemon.request(
            if get {
                Operation::Query
            } else {
                Operation::Write
            },
            move |h| async move { h.thread_queue(&params).await },
        ) else {
            return;
        };
        let b = self.editor_mut().bands.entry(id.clone()).or_default();
        b.busy = Some(op);
        if !get {
            b.error = None;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |v, cx| {
                if v.daemon.status().session != session {
                    return;
                }
                let Some(b) = v
                    .editor_mut()
                    .bands
                    .get_mut(&id)
                    .filter(|b| b.busy == Some(op))
                else {
                    return;
                };
                b.busy = None;
                match result {
                    Ok(Ok(queue)) => {
                        if save {
                            b.close();
                        }
                        v.daemon.merge_queue(id, queue);
                    }
                    Ok(Err(e))
                        if !get
                            && e.rpc_error().is_some_and(|e| {
                                e.code == harn_protocol::RPC_CODE_INVALID_STATE_TRANSITION
                            }) =>
                    {
                        if let Some(edit) = &mut b.state.edit {
                            edit.observe(None);
                        } else {
                            b.error = Some("Queue changed. Review the latest messages.");
                        }
                        v.refresh_queue(id, cx);
                    }
                    _ => b.error = Some("Queue update failed. Check the latest messages."),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Keeps queue navigation available during offline editing and blocking questions.
    pub(in crate::workbench) fn queue_band(
        &self,
        p: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let s = self.daemon.status();
        let id = s.navigation.active_thread()?;
        let c = s.catalog.as_ref()?;
        let empty = Default::default();
        let q = c.queue(id).unwrap_or(&empty);
        let band = self.editor().bands.get(id);
        let edit = band.and_then(|b| b.state.edit.as_ref());
        let expanded = band.is_some_and(|b| b.state.expanded);
        let busy = band.is_some_and(|b| b.busy.is_some())
            || self
                .editor()
                .pending
                .get(&DraftKey::Thread(id.clone()))
                .is_some_and(delivery::Delivery::enqueuing);
        if q.items.is_empty() && edit.is_none() {
            return None;
        }
        let rev = q.revision;
        let enabled = s.synced && !busy && edit.is_none();
        let target = id.clone();
        let title = queue::title(q, c.worker_batches(id));
        let mut header = h_flex().w_full().gap_1().child(
            button(
                "queue-toggle",
                format!("{} {title}", if expanded { "⌄" } else { "›" }),
                p,
            )
            .on_click(cx.listener(move |v, _, _, cx| {
                v.editor_mut()
                    .bands
                    .entry(target.clone())
                    .or_default()
                    .state
                    .expanded = !expanded;
                cx.notify();
            })),
        );
        let op = |name: String, label: &'static str, action: QueueAction, cx: &Context<Self>| {
            let owner = id.clone();
            let resuming = matches!(action, QueueAction::Resume);
            let enabled = enabled
                && !(resuming
                    && c.thread(id)
                        .and_then(|t| t.status.active_turn_id())
                        .is_some_and(|turn| self.editor().stopping(id, turn)));
            button(name, label, p)
                .when(!enabled, |el| el.opacity(0.45))
                .when(enabled, |el| {
                    el.on_click(cx.listener(move |v, _, _, cx| {
                        v.queue_request(owner.clone(), rev, action.clone(), cx)
                    }))
                })
        };
        let mut rows = v_flex()
            .id("queue-items")
            .w_full()
            .max_h(px(if self.has_questions() { 82. } else { 138. }))
            .overflow_y_scroll()
            .gap_1();
        for (i, message) in
            q.items
                .iter()
                .enumerate()
                .take(if expanded { q.items.len() } else { 1 })
        {
            let owner = id.clone();
            let preview = queue::body(message)
                .trim()
                .lines()
                .next()
                .unwrap_or("Attached context");
            let mut row = h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .when(expanded, |el| el.child(format!("{}", i + 1)))
                .child(
                    div()
                        .id(SharedString::from(format!("queued-{i}")))
                        .test_support()
                        .aria_label(preview.to_owned())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(preview.to_owned()),
                );
            if expanded && i > 0 {
                row = row.child(op(
                    format!("queue-up-{i}"),
                    "↑",
                    QueueAction::Move {
                        index: i,
                        to: i - 1,
                    },
                    cx,
                ));
            }
            if expanded && i + 1 < q.items.len() {
                row = row.child(op(
                    format!("queue-down-{i}"),
                    "↓",
                    QueueAction::Move {
                        index: i,
                        to: i + 1,
                    },
                    cx,
                ));
            }
            row = row
                .child(
                    button(format!("queue-edit-{i}"), "Edit", p)
                        .when(!enabled, |el| el.opacity(0.45))
                        .when(enabled, |el| {
                            el.on_click(cx.listener(move |v, _, w, cx| {
                                v.edit_queue(owner.clone(), rev, i, w, cx)
                            }))
                        }),
                )
                .child(op(
                    format!("queue-remove-{i}"),
                    "Remove",
                    QueueAction::Remove { index: i },
                    cx,
                ));
            if expanded {
                rows = rows.child(row.w_full().flex_none());
            } else {
                header = header.child(row);
            }
        }
        if expanded {
            header = header.child(div().flex_1());
        }
        header = header.child(op(
            "queue-pause".into(),
            if q.paused { "Resume" } else { "Pause" },
            if q.paused {
                QueueAction::Resume
            } else {
                QueueAction::Pause
            },
            cx,
        ));
        let mut panel = v_flex()
            .id(SharedString::from(format!("band-{id}-{rev}")))
            .w_full()
            .max_w(px(760.))
            .p_1()
            .gap_1()
            .rounded(px(10.))
            .border_1()
            .border_color(p.border)
            .bg(p.elevated)
            .text_color(p.fg_2)
            .text_size(px(12.))
            .child(header)
            .when(expanded && edit.is_none(), |el| el.child(rows));
        if let Some(err) = band.and_then(|b| b.error) {
            panel = panel.child(div().text_color(p.error_fg).child(err));
        }
        if let Some(edit) = edit
            && let Some((input, _)) = band.and_then(|b| b.input.as_ref())
        {
            let owner = edit.thread_id.clone();
            let cancel = owner.clone();
            let revision = edit.base_revision;
            let can_save = s.synced && !busy && edit.saveable() && !input.read(cx).is_composing();
            if edit.conflicted() {
                panel = panel.child(
                    div()
                        .id("queue-conflict")
                        .test_support()
                        .text_color(p.error_fg)
                        .child("Queue changed. Copy your edit before closing."),
                );
            }
            panel = panel
                .child(Textarea::new(input).w_full().disabled(busy || !s.synced))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(button("queue-cancel", "Cancel", p).on_click(cx.listener(
                            move |v, _, w, cx| {
                                if let Some(b) = v.editor_mut().bands.get_mut(&cancel) {
                                    b.close();
                                }
                                v.focus_composer(w, cx);
                            },
                        )))
                        .child(
                            button("queue-save", "Save", p)
                                .when(!can_save, |el| el.opacity(0.4))
                                .when(can_save, |el| {
                                    el.on_click(cx.listener(move |v, _, w, cx| {
                                        if crate::ui::composing(w, cx) {
                                            return;
                                        }
                                        if let Some(action) = v
                                            .editor()
                                            .bands
                                            .get(&owner)
                                            .and_then(|b| b.state.edit.as_ref())
                                            .and_then(QueueEditDraft::action)
                                        {
                                            v.queue_request(owner.clone(), revision, action, cx);
                                        }
                                    }))
                                }),
                        ),
                );
        }
        Some(
            v_flex()
                .w_full()
                .px(px(28.))
                .items_center()
                .flex_shrink_0()
                .child(panel)
                .into_any_element(),
        )
    }
}
