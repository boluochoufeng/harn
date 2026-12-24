//! Owns return history, deferred reading restoration and exact projected turn navigation.

use super::{PaneId, StageView, WorkbenchContent, WorkbenchView, review::InspectorSnapshot};
use crate::{
    conversation::ReadingAnchor,
    daemon::HistoryMode,
    review::NavIntentId,
    timeline::{HistoryCoverage, TurnKey},
};
use gpui_kit::{App, Context, Focusable as _, Window};
use harn_protocol::{EventPayload, EventSeq, ThreadId, TurnId, WorkspaceId};

/// Caps retained inspector snapshots and reading positions per window.
const RETURN_LIMIT: usize = 32;

struct ReturnEntry {
    workspace_id: WorkspaceId,
    thread_id: Option<ThreadId>,
    origin_label: String,
    reading_anchor: Option<ReadingAnchor>,
    inspector_snapshot: InspectorSnapshot,
    focus_pane: PaneId,
    nav_intent_id: NavIntentId,
}

struct PendingReturnRestore {
    thread_id: ThreadId,
    anchor: ReadingAnchor,
    intent: NavIntentId,
    awaiting_layout: bool,
}

/// Identifies which view a receiving message should return to.
pub(super) enum MessageSource {
    /// Continues a foreground review from its pre-inspector reading position.
    Send(EventSeq),
    /// Returns to the inspector containing the backlink or pending delivery.
    Inspect(Option<EventSeq>),
}

/// Distinguishes assignment rows from deliveries requiring a projected user message.
pub(in crate::workbench) enum TurnJumpTarget {
    /// Accepts the worker assignment as soon as its durable row exists.
    WorkerAssignment {
        workspace_id: WorkspaceId,
        thread_id: ThreadId,
        turn_id: TurnId,
    },
    /// Locates a delivery, optionally catching up to a known receipt first.
    ReceivingMessage {
        workspace_id: WorkspaceId,
        thread_id: ThreadId,
        turn_id: TurnId,
        event_seq: Option<EventSeq>,
    },
}

impl TurnJumpTarget {
    fn location(&self) -> (&WorkspaceId, &ThreadId, &TurnId) {
        match self {
            Self::WorkerAssignment {
                workspace_id,
                thread_id,
                turn_id,
            }
            | Self::ReceivingMessage {
                workspace_id,
                thread_id,
                turn_id,
                ..
            } => (workspace_id, thread_id, turn_id),
        }
    }
}

/// Retains window-local history independently of catalog and draft lifetimes.
#[derive(Default)]
pub(super) struct ReturnStack {
    entries: Vec<ReturnEntry>,
    restore: Option<PendingReturnRestore>,
    /// Tracks the latest explicit destination through pagination and recoverable errors.
    pub(super) target: Option<TurnJumpTarget>,
    /// Scopes a dismissible delivery failure to its destination.
    pub(super) unavailable: Option<ThreadId>,
    focus: Option<PaneId>,
}

impl WorkbenchView {
    fn project_priority(&mut self) {
        let thread = self
            .navigation
            .entries
            .iter()
            .rev()
            .find_map(|e| e.thread_id.clone());
        self.daemon.navigation_mut().set_return_priority(thread);
    }

    /// Drops deleted origins before the controller schedules background history.
    pub(super) fn reconcile_navigation(&mut self) {
        let s = self.daemon.status();
        let Some(c) = &s.catalog else { return };
        self.navigation.entries.retain(|e| {
            c.workspace(&e.workspace_id).is_some()
                && e.thread_id.as_ref().is_none_or(|id| {
                    c.thread(id)
                        .is_some_and(|t| t.workspace_id == e.workspace_id)
                })
        });
        self.project_priority();
    }

    /// Cancels a deferred scroll as soon as the user takes control of the reader.
    pub(super) fn cancel_restore(&mut self) {
        self.navigation.restore = None;
    }

    /// Supersedes outstanding navigation without consuming return history.
    pub(super) fn cancel_navigation(&mut self) {
        self.cancel_restore();
        self.navigation.target = None;
        self.navigation.unavailable = None;
        self.navigation.focus = None;
        self.workers.unavailable = None;
    }

    /// Starts an independent chain for a manually selected workspace, tab or draft.
    pub(super) fn reset_navigation(&mut self) {
        self.cancel_navigation();
        self.navigation.entries.clear();
        self.project_priority();
    }

    fn push_origin(&mut self, cx: &App) {
        let s = self.daemon.status();
        let Some(workspace_id) = s.navigation.active_workspace.clone() else {
            return;
        };
        let WorkbenchContent::Live { reader, review, .. } = &mut self.content else {
            return;
        };
        let thread_id = s.navigation.active_thread().cloned();
        let origin_label = thread_id
            .as_ref()
            .and_then(|id| s.catalog.as_ref()?.thread(id))
            .map(|t| t.title.trim())
            .filter(|title| !title.is_empty())
            .unwrap_or("Untitled thread")
            .to_owned();
        let entry = ReturnEntry {
            workspace_id,
            reading_anchor: thread_id
                .as_ref()
                .and_then(|id| reader.capture_anchor(id, cx)),
            thread_id,
            origin_label,
            inspector_snapshot: review.snapshot(self.layout.diff()),
            focus_pane: self.layout.focused_pane(),
            nav_intent_id: review.store.allocate_nav_intent(),
        };
        if self.navigation.entries.len() == RETURN_LIMIT {
            self.navigation.entries.remove(0);
        }
        self.navigation.entries.push(entry);
        self.project_priority();
    }

    fn can_return(&self) -> bool {
        !self.navigation.entries.is_empty()
    }

    /// Uses current catalog names even when an origin has since been renamed.
    pub(super) fn return_label(&self) -> Option<String> {
        let entry = self.navigation.entries.last()?;
        let c = self.daemon.status().catalog.as_ref()?;
        let label = match &entry.thread_id {
            None => "New thread",
            Some(id) => c
                .thread(id)
                .map(|t| t.title.trim())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    c.workspace(&entry.workspace_id)
                        .map(|w| w.branch_or_change.trim())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or(&entry.origin_label),
        };
        Some(format!("Back to {label}"))
    }

    /// Starts a same-thread return only when the inspector is the first step.
    pub(super) fn begin_inspector_navigation(&mut self, cx: &App) {
        self.cancel_navigation();
        if !self.can_return() {
            self.push_origin(cx);
        }
    }

    /// Captures the current view before selecting a distinct thread or an exact turn.
    pub(super) fn jump_thread(
        &mut self,
        id: &ThreadId,
        target: Option<TurnJumpTarget>,
        cx: &mut Context<Self>,
    ) {
        if self.daemon.status().navigation.active_thread() == Some(id) && target.is_none() {
            self.cancel_navigation();
            return;
        }
        self.push_origin(cx);
        self.select_jump_destination(id, target, cx);
    }

    /// Keeps a linked inspector and its foreground send together as one return step.
    pub(super) fn jump_to_message(
        &mut self,
        workspace_id: WorkspaceId,
        id: &ThreadId,
        turn_id: TurnId,
        source: MessageSource,
        cx: &mut Context<Self>,
    ) {
        let active = &self.daemon.status().navigation;
        let linked_send = matches!(source, MessageSource::Send(_))
            && self.navigation.entries.last().is_some_and(|e| {
                e.thread_id.as_ref() == active.active_thread()
                    && Some(&e.workspace_id) == active.active_workspace.as_ref()
                    && !e.inspector_snapshot.visibility.is_visible()
            });
        if !linked_send {
            self.push_origin(cx);
        }
        let target = TurnJumpTarget::ReceivingMessage {
            workspace_id,
            thread_id: id.clone(),
            turn_id,
            event_seq: match source {
                MessageSource::Send(seq) => Some(seq),
                MessageSource::Inspect(seq) => seq,
            },
        };
        self.select_jump_destination(id, Some(target), cx);
    }

    fn select_jump_destination(
        &mut self,
        id: &ThreadId,
        target: Option<TurnJumpTarget>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_navigation();
        self.daemon.cancel_search();
        if let Some(reader) = self.reader_mut() {
            reader.close_find(cx);
        }
        if let Some(review) = self.live_review_mut() {
            review.dismiss_controls();
        }
        let _ = self.layout.close_diff();
        self.diff_return_focus = None;
        self.diff_is_overlay = false;
        self.daemon.navigate(
            |c, n| {
                if let Some(t) = c.thread(id) {
                    n.select_thread(t);
                }
            },
            cx,
        );
        self.stage_view = StageView::Conversation;
        self.navigation.target = target;
        self.navigation.focus = Some(PaneId::Stage);
        cx.notify();
    }

    /// Restores one surviving origin, including the local new-thread canvas.
    pub(super) fn jump_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_navigate(window, cx) {
            return;
        }
        self.cancel_navigation();
        let Some(entry) = self.navigation.entries.pop() else {
            cx.notify();
            return;
        };
        self.project_priority();
        self.daemon.cancel_search();
        if let Some(reader) = self.reader_mut() {
            reader.close_find(cx);
        }
        self.daemon.navigate(
            |c, n| {
                if let Some(thread) = entry.thread_id.as_ref().and_then(|id| c.thread(id)) {
                    n.select_thread(thread);
                } else {
                    n.new_thread(entry.workspace_id);
                }
            },
            cx,
        );
        self.stage_view = StageView::Conversation;
        self.restore_inspector(entry.inspector_snapshot, cx);
        self.navigation.focus = Some(entry.focus_pane);
        self.navigation.restore =
            entry
                .thread_id
                .zip(entry.reading_anchor)
                .map(|(thread_id, anchor)| PendingReturnRestore {
                    thread_id,
                    anchor,
                    intent: entry.nav_intent_id,
                    awaiting_layout: false,
                });
        cx.notify();
    }

    /// Runs after the editor, reader projection and inspector have switched owners.
    pub(super) fn sync_navigation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stage_view != StageView::Conversation {
            return;
        }
        self.restore_navigation_focus(window, cx);
        self.sync_reading_position(window, cx);
    }

    fn restore_navigation_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.navigation.focus.take() {
            self.layout.set_focused_pane(pane);
            match pane {
                PaneId::Composer if !self.has_questions() => self.focus_composer(window, cx),
                PaneId::Diff if self.layout.diff().is_visible() => {
                    window.focus(&self.review_state().diff_state().focus_handle(cx), cx)
                }
                PaneId::Sidebar if self.layout.sidebar().is_visible() => {
                    window.focus(&self.sidebar_focus, cx)
                }
                _ => self.focus_active_center(window, cx),
            }
        }
    }

    fn sync_reading_position(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.navigation.target.is_none() && self.navigation.restore.is_none() {
            return;
        }
        let WorkbenchContent::Live { reader, .. } = &self.content else {
            return;
        };
        let s = self.daemon.status();
        let active = s.navigation.active_thread();
        if self
            .navigation
            .restore
            .as_ref()
            .is_some_and(|r| Some(&r.thread_id) != active)
            || self.navigation.target.as_ref().is_some_and(|t| {
                let (ws, id, _) = t.location();
                Some(id) != active || Some(ws) != s.navigation.active_workspace.as_ref()
            })
        {
            self.cancel_navigation();
            return;
        }
        let Some(id) = active else { return };
        if !s.synced
            || s.history_error(id).is_some()
            || s.page_mode().is_some()
            || s.is_recovering(id)
        {
            return;
        }
        let timeline = s.timeline.get(id);
        let coverage = timeline.map_or(HistoryCoverage::Unloaded, |t| t.coverage());
        if let Some(target) = &self.navigation.target {
            if let TurnJumpTarget::ReceivingMessage {
                event_seq: Some(seq),
                ..
            } = target
                && !matches!(coverage, HistoryCoverage::Loaded { confirmed_through, .. } if confirmed_through >= *seq)
            {
                self.daemon.align_receipt(&id.clone(), *seq, cx);
                return;
            }
            let key = TurnKey::Turn(target.location().2.clone());
            let row = reader
                .row_for(&key)
                .and_then(|index| reader.projected_row(index));
            if row.is_some_and(|r| {
                matches!(target, TurnJumpTarget::WorkerAssignment { .. })
                    || r.events
                        .iter()
                        .any(|e| matches!(e.payload, EventPayload::UserMessage(_)))
            }) && coverage != HistoryCoverage::Unloaded
            {
                reader.jump(&key, cx);
                self.navigation.target = None;
                return;
            }
        } else if let Some(restore) = &mut self.navigation.restore {
            if restore.awaiting_layout {
                return;
            }
            if reader.apply_anchor(&restore.anchor, cx) {
                // Recheck block geometry after the new split and virtual row have painted.
                restore.awaiting_layout = true;
                let intent = restore.intent;
                let view = cx.entity().downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = view.update(cx, |v, cx| v.finish_return_layout(intent, cx));
                });
                return;
            }
        } else {
            return;
        }
        if coverage == HistoryCoverage::Unloaded {
            return;
        }
        if timeline.is_some_and(|t| t.earlier().is_some()) {
            self.daemon.load_earlier(HistoryMode::Earlier, cx);
            return;
        }
        self.navigation.restore = None;
        match self.navigation.target.take() {
            Some(TurnJumpTarget::WorkerAssignment { thread_id, .. }) => {
                self.workers.unavailable = Some(thread_id)
            }
            Some(TurnJumpTarget::ReceivingMessage { thread_id, .. }) => {
                self.navigation.unavailable = Some(thread_id)
            }
            None => {}
        }
    }

    fn finish_return_layout(&mut self, intent: NavIntentId, cx: &mut Context<Self>) {
        let Some(restore) = self
            .navigation
            .restore
            .as_mut()
            .filter(|r| r.intent == intent)
        else {
            return;
        };
        let WorkbenchContent::Live { reader, .. } = &self.content else {
            return;
        };
        let status = self.daemon.status();
        if status.navigation.active_thread() == Some(&restore.thread_id)
            && status.synced
            && !status.is_recovering(&restore.thread_id)
            && reader.apply_anchor(&restore.anchor, cx)
        {
            self.navigation.restore = None;
        } else {
            restore.awaiting_layout = false;
            cx.notify();
        }
    }
}
