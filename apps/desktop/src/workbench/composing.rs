//! Binds a single live editor to versioned drafts, navigation and daemon capabilities.

mod band;
mod controls;
pub(super) use controls::button;
mod delivery;
mod settings;

use super::{PaneId, WorkbenchContent, WorkbenchView};
use crate::composer::{
    SubmitTrigger,
    draft::{Draft, DraftBook, DraftKey, DraftRevision},
    editing,
    submission::Submission,
};
use crate::conversation::{ComposerAction, ComposerView, Selector, SubmitMode};
use crate::daemon::{Brief, SessionGen};
use crate::provider::ProbeKey;
use crate::timeline::ThreadTimeline;
use gpui_kit::component::{
    WindowExt as _,
    input::{InputEvent, TextareaState},
};
use gpui_kit::{App, AppContext as _, Context, Entity, Focusable as _, Subscription, Task, Window};
use harn_protocol::{
    EventPayload, ProbeFreshness, PromptAttachment, ProviderInstanceId, ThreadId, TurnId,
    WorkspaceId,
};
use settings::{Choices, Configuration, DraftAccount};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

/// Bounds a second Escape to the observed turn and the originating window.
const CONFIRM_STOP: Duration = Duration::from_millis(650);

struct Interrupt {
    target: (ThreadId, TurnId),
    deadline: std::time::Instant,
    _timer: Task<()>,
}

struct Mention {
    range: std::ops::Range<usize>,
    revision: DraftRevision,
    paths: Vec<String>,
    selected: usize,
}

/// Owns the editable surface and all per-destination work, including background writes.
pub(super) struct Editor {
    /// Exposes the shared focus target to workbench shortcuts.
    pub(super) view: ComposerView,
    bands: HashMap<ThreadId, band::QueueBand>,
    follow_created: Option<ThreadId>,
    new_thread_on_sync: Option<SessionGen>,
    active: Option<DraftKey>,
    book: DraftBook,
    choices: HashMap<WorkspaceId, Choices>,
    config: Configuration,
    pending: HashMap<DraftKey, delivery::Delivery>,
    recovered: HashMap<DraftKey, Draft>,
    notices: HashMap<DraftKey, String>,
    stopping: HashSet<(ThreadId, TurnId)>,
    escape: Option<Interrupt>,
    selector: Option<Selector>,
    mention: Option<Mention>,
    dismissed: Option<(DraftRevision, usize)>,
    recall: Option<(usize, Draft)>,
    expanded: Option<String>,
    show_all: bool,
    paste: Option<(String, Entity<TextareaState>)>,
    rows: usize,
}

impl Editor {
    /// Subscribes once to the editor shared across destinations.
    pub(super) fn new(
        w: &mut Window,
        cx: &mut Context<WorkbenchView>,
    ) -> (Box<Self>, Subscription) {
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, 8)
                .placeholder("Ask for a change or a review…")
                .submit_on_enter(true)
        });
        let sub = cx.subscribe_in(&input, w, |v, _, e, w, cx| v.editor_event(e, w, cx));
        (
            Box::new(Self {
                view: ComposerView::new(input),
                bands: HashMap::new(),
                follow_created: None,
                new_thread_on_sync: None,
                active: None,
                book: Default::default(),
                choices: Default::default(),
                config: Default::default(),
                pending: Default::default(),
                recovered: Default::default(),
                notices: Default::default(),
                stopping: Default::default(),
                escape: None,
                selector: None,
                mention: None,
                dismissed: None,
                recall: None,
                expanded: None,
                show_all: false,
                paste: None,
                rows: 8,
            }),
            sub,
        )
    }

    /// Preserves the queue keyboard scope across decision changes.
    pub(super) fn editing_active_queue(&self) -> bool {
        matches!(&self.active,Some(DraftKey::Thread(id)) if self.bands.get(id).is_some_and(band::QueueBand::editing))
    }

    /// Reports the Stop confirmation for a replacement dock.
    pub(super) fn armed(&self) -> bool {
        self.escape.is_some()
    }

    /// Keeps Stop disabled for the exact turn already being cancelled.
    pub(super) fn stopping(&self, id: &ThreadId, turn: &TurnId) -> bool {
        self.stopping.contains(&(id.clone(), turn.clone()))
    }

    /// Retires hidden transient controls without touching the composer draft.
    pub(super) fn hide_controls(&mut self) {
        self.selector = None;
        self.mention = None;
        self.expanded = None;
        self.paste = None;
        self.escape = None;
    }

    /// Reserves the virtual tail only for an existing thread.
    pub(super) fn has_pending(&self) -> bool {
        self.active.as_ref().is_some_and(|k| {
            matches!(k, DraftKey::Thread(_)) && self.pending.get(k).is_some_and(|d| !d.enqueuing())
        })
    }

    fn draft(&self) -> Option<&Draft> {
        Some(&self.book.get(self.active.as_ref()?)?.1)
    }

    fn change(&mut self, f: impl FnOnce(&mut Draft)) {
        let Some(key) = self.active.clone() else {
            return;
        };
        self.book.update(key.clone(), f);
        // Pin the displayed default on first input, before a push can replace it.
        if let DraftKey::New(ws) = key
            && self
                .draft()
                .is_some_and(|d| !d.text.is_empty() || !d.attachments.is_empty())
            && let Some(id) = &self.config.account
            && let Some(choice) = self.choices.get_mut(&ws)
            && choice.account == DraftAccount::Unselected
        {
            choice.account = DraftAccount::Selected(id.clone());
        }
        self.view.guard.on_draft_changed();
        self.recall = None;
        self.mention = None;
        self.dismissed = None;
    }

    fn load(&mut self, w: &mut Window, cx: &mut App) {
        let text = self.draft().map(|d| d.text.clone()).unwrap_or_default();
        // TextareaState suppresses events and clears undo history during set_value.
        self.view.input.update(cx, |s, cx| {
            let end = text.len();
            s.set_value(text, w, cx);
            s.set_selected_range(end..end, cx);
        });
        self.view.guard.on_draft_changed();
        self.mention = None;
        self.recall = None;
        self.selector = None;
        self.dismissed = None;
        self.expanded = None;
        self.show_all = false;
        self.paste = None;
        self.escape = None;
    }

    fn mention(
        &mut self,
        brief: Option<&Brief>,
        history: Option<&ThreadTimeline>,
        w: &Window,
        cx: &App,
    ) {
        let input = self.view.input.read(cx);
        let cursor = input.cursor();
        let previous = self.mention.take();
        if self.selector.is_some()
            || self.paste.is_some()
            || input.is_composing()
            || !input.selected_range().is_empty()
            || !self.view.input.focus_handle(cx).is_focused(w)
        {
            return;
        }
        let Some((revision, draft)) = self.active.as_ref().and_then(|key| self.book.get(key))
        else {
            return;
        };
        if self.dismissed == Some((*revision, cursor)) {
            return;
        }
        let Some(range) = editing::mention(&draft.text, cursor) else {
            return;
        };
        let changed = match brief {
            Some(Brief::Ready(summary)) => summary.files.as_slice(),
            _ => &[],
        };
        let recent = history
            .into_iter()
            .flat_map(ThreadTimeline::recent)
            .filter_map(|e| match &e.payload {
                EventPayload::ToolCall(call) => Some(&call.input),
                _ => None,
            })
            .flat_map(|input| {
                use harn_protocol::{CommandAction, ToolCallInput};
                match input {
                    ToolCallInput::FileChange { changes } => {
                        changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>()
                    }
                    ToolCallInput::Command { actions, .. } => actions
                        .iter()
                        .filter_map(|a| match a {
                            CommandAction::Read { path, .. } => Some(path.as_str()),
                            _ => None,
                        })
                        .collect(),
                    _ => vec![],
                }
            });
        let paths = editing::candidates(
            changed
                .iter()
                .filter_map(|f| f.new_path.as_deref().or(f.old_path.as_deref()))
                .chain(recent),
            &draft.text[range.start + 1..range.end],
        );
        if !paths.is_empty() {
            let selected = previous
                .filter(|m| m.revision == *revision && m.paths == paths)
                .map_or(0, |m| m.selected);
            self.mention = Some(Mention {
                range,
                revision: *revision,
                paths,
                selected,
            });
        }
    }

    fn choose_path(&mut self, revision: DraftRevision, path: String, w: &mut Window, cx: &mut App) {
        let Some(m) = self.mention.take() else { return };
        let Some((rev, draft)) = self.active.as_ref().and_then(|k| self.book.get(k)) else {
            return;
        };
        let input = self.view.input.read(cx);
        if *rev != revision
            || m.revision != revision
            || !m.paths.contains(&path)
            || input.is_composing()
            || !input.selected_range().is_empty()
            || input.cursor() != m.range.end
            || input.value() != draft.text
        {
            return;
        }
        self.view.input.update(cx, |s, cx| {
            s.set_selected_range(m.range, cx);
            s.replace("", w, cx);
        });
        let text = self.view.input.read(cx).value().to_string();
        self.change(|draft| {
            draft.text = text;
            draft.attachments.push(PromptAttachment::File {
                id: chip_id(),
                label: path.clone(),
                payload: String::new(),
                file_path: path,
            });
        });
    }

    fn history(
        &mut self,
        older: bool,
        timeline: Option<&ThreadTimeline>,
        w: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(timeline) = timeline else {
            return false;
        };
        let empty = Draft::default();
        let draft = self.draft().unwrap_or(&empty);
        if self.recall.is_none()
            && (!older || !draft.text.is_empty() || !draft.attachments.is_empty())
        {
            return false;
        }
        let (index, original) = self.recall.clone().unwrap_or_else(|| (0, draft.clone()));
        let index = if older {
            index + 1
        } else {
            index.saturating_sub(1)
        };
        let mut next = if index == 0 {
            original.clone()
        } else {
            let Some(m) = timeline
                .recent()
                .filter_map(|e| match &e.payload {
                    EventPayload::UserMessage(m) => Some(m),
                    _ => None,
                })
                .nth(index - 1)
            else {
                return self.recall.is_some();
            };
            editing::recall(m)
        };
        next.effort = original.effort.clone();
        self.change(|d| *d = next);
        self.load(w, cx);
        self.recall = (index > 0).then_some((index, original));
        true
    }
}

fn chip_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl WorkbenchView {
    fn editor(&self) -> &Editor {
        let WorkbenchContent::Live { editor, .. } = &self.content else {
            unreachable!("only live views mount daemon drafts")
        };
        editor
    }
    fn editor_mut(&mut self) -> &mut Editor {
        let WorkbenchContent::Live { editor, .. } = &mut self.content else {
            unreachable!("only live views mount daemon drafts")
        };
        editor
    }

    fn destination(&self) -> Option<DraftKey> {
        let nav = &self.daemon.status().navigation;
        Some(nav.active_thread().cloned().map_or(
            DraftKey::New(nav.active_workspace.clone()?),
            DraftKey::Thread,
        ))
    }

    /// Opens a local draft without allocating a thread.
    pub(super) fn new_thread(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_navigate(w, cx) {
            return;
        }
        let status = self.daemon.status();
        let Some(id) = status.navigation.active_workspace.clone() else {
            // A native menu reopen can dispatch before the first catalog has arrived.
            self.editor_mut().new_thread_on_sync =
                status.catalog.is_none().then_some(status.session);
            self.quota_popover_open = false;
            cx.notify();
            return;
        };
        self.new_thread_in_workspace(id, w, cx);
    }

    /// Opens a local draft targeting a specific workspace without allocating a thread.
    pub(super) fn new_thread_in_workspace(
        &mut self,
        id: harn_protocol::WorkspaceId,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_navigate(w, cx) {
            return;
        }
        if self
            .daemon
            .status()
            .catalog
            .as_ref()
            .and_then(|c| c.workspace(&id))
            .is_none()
        {
            return;
        }
        self.reset_navigation();
        self.daemon.navigate(|_, n| n.new_thread(id), cx);
        self.sync_decisions(w, cx);

        self.switch_draft(w, cx);
        self.focus_composer(w, cx);
    }

    fn switch_draft(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let dest = self.destination();
        if self.editor().active != dest {
            self.quota_popover_open = false;
            let editor = self.editor_mut();
            // Change events persist every edit, including attachment-only buffers.
            editor.follow_created = None;
            editor.active = dest;
            editor.config = Configuration::default();
            editor.load(w, cx);
        }
    }

    /// Brings the input, capabilities and delivery state to the same frame.
    pub(super) fn sync_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.daemon.status().synced
            && let Some(session) = self.editor_mut().new_thread_on_sync.take()
            && session == self.daemon.status().session
        {
            self.new_thread(w, cx);
        }
        self.sync_bands();
        self.sync_delivery(cx);
        self.switch_draft(w, cx);
        let Some(ws) = self.daemon.status().navigation.active_workspace.clone() else {
            return;
        };
        self.sync_settings(&ws, cx);
        let WorkbenchContent::Live { editor, .. } = &mut self.content else {
            return;
        };
        let rows = (((f32::from(w.viewport_size().height) - crate::ui::PANE_HEADER_HEIGHT_PX)
            * 0.30
            / f32::from(w.line_height()))
        .floor() as usize)
            .clamp(2, 8);
        if editor.rows != rows {
            editor.rows = rows;
            editor
                .view
                .input
                .update(cx, |s, cx| s.set_auto_grow(2, rows, cx));
        }
        let state = self.daemon.status();
        let timeline = state
            .navigation
            .active_thread()
            .and_then(|id| state.timeline.get(id));
        editor.mention(self.daemon.brief(&ws), timeline, w, cx);
        let target = editor.config.turn.as_ref();
        if editor
            .escape
            .as_ref()
            .is_some_and(|armed| Some(&armed.target) != target)
            || !state.synced
            || !w.is_window_active()
            || self.modal.is_some()
            || self.settings.tab.is_some()
            || editor.mention.is_some()
            || editor.paste.is_some()
            || editor.view.input.read(cx).is_composing()
        {
            editor.escape = None;
        }
        editor.stopping.retain(|(t, turn)| {
            state.synced
                && state
                    .catalog
                    .as_ref()
                    .and_then(|c| c.thread(t))
                    .and_then(|t| t.status.active_turn_id())
                    == Some(turn)
        });
    }

    fn editor_event(&mut self, event: &InputEvent, w: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Focus => self.layout.set_focused_pane(PaneId::Composer),
            InputEvent::Blur => self.editor_mut().view.guard.on_blur(),
            InputEvent::Change => {
                let editor = self.editor_mut();
                let text = editor.view.input.read(cx).value().to_string();
                if let Some(k) = &editor.active {
                    editor.notices.remove(k);
                }
                editor.change(|d| d.text = text);
            }
            InputEvent::PressEnter {
                shift: false,
                secondary,
            } => {
                let trigger = if *secondary {
                    SubmitTrigger::SecondaryEnter
                } else {
                    SubmitTrigger::Enter
                };
                self.submit_live(trigger, w, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Routes captured gestures through the current editor guards.
    pub(super) fn editor_action(
        &mut self,
        action: ComposerAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.destination() != self.editor().active {
            return;
        }
        match action {
            ComposerAction::Submit(SubmitMode::Stop(thread, turn), _) => {
                self.cancel_exact(thread, turn, cx)
            }
            ComposerAction::Submit(mode @ SubmitMode::Queue { .. }, trigger) => {
                if self.submit_mode() == mode {
                    self.submit_live(trigger, w, cx);
                }
            }
            ComposerAction::Submit(SubmitMode::Send, trigger) => self.submit_live(trigger, w, cx),
            ComposerAction::Submit(SubmitMode::Disabled, _) => return,
            ComposerAction::Select(selector) => {
                if selector == Selector::Effort && self.editor().config.model_probe.is_some() {
                    return;
                }
                if selector == Selector::Effort
                    && let Some(key) = self.editor().config.effort_retry.clone()
                {
                    self.daemon.probe(key, ProbeFreshness::ForceRefresh, cx);
                } else {
                    let e = self.editor_mut();
                    e.selector = (e.selector != Some(selector)).then_some(selector);
                    e.escape = None;
                }
            }
            ComposerAction::Paste(payload) => {
                let label = format!("Paste · {} bytes", payload.len());
                self.editor_mut().change(|d| {
                    d.attachments.push(PromptAttachment::Paste {
                        id: chip_id(),
                        label,
                        payload,
                    })
                });
            }
        }
        cx.notify();
    }

    /// Attaches quoted text to the source thread or its workspace draft.
    pub(super) fn use_selection(
        &mut self,
        command: crate::conversation::SelectionCommand,
        thread: ThreadId,
        turn: Option<TurnId>,
        text: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::conversation::SelectionCommand;
        match command {
            SelectionCommand::Copy => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                return;
            }
            SelectionCommand::NewTab => self.new_thread(w, cx),
            SelectionCommand::Quote => {}
        }
        self.editor_mut().change(|d| {
            d.attachments.push(PromptAttachment::Quote {
                id: chip_id(),
                label: "Quote".into(),
                payload: text,
                source_thread_id: Some(thread),
                source_turn_id: turn,
            })
        });
        self.focus_composer(w, cx);
    }

    /// Installs window-local navigation before the input handles arrow keys.
    pub(super) fn mount_editor(&mut self, w: &Window, cx: &mut Context<Self>) {
        let id = w.window_handle().window_id();
        let weak = cx.weak_entity();
        self._subscriptions
            .push(cx.intercept_keystrokes(move |event, w, cx| {
                if w.window_handle().window_id() != id {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let mods = event.keystroke.modifiers;
                let submit = key == "enter"
                    && !mods.alt
                    && !mods.shift
                    && if cfg!(target_os = "macos") {
                        mods.platform && !mods.control
                    } else {
                        mods.control && !mods.platform
                    };
                if (submit || !mods.modified())
                    && (matches!(key, "enter" | "left" | "right" | "up" | "down")
                        || matches!(key.as_bytes(), [b'1'..=b'9']))
                    && weak
                        .update(cx, |v, cx| {
                            v.question_key(if submit { "submit" } else { key }, w, cx)
                        })
                        .unwrap_or(false)
                {
                    cx.stop_propagation();
                    return;
                }
                if mods.modified() {
                    return;
                }
                if !matches!(key, "up" | "down" | "tab" | "enter") {
                    return;
                }
                if weak
                    .update(cx, |this, cx| this.editor_key(key, w, cx))
                    .unwrap_or(false)
                {
                    cx.stop_propagation();
                }
            }));
    }

    fn editor_key(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.settings_open()
            || w.has_active_dialog(cx)
            || self.modal.is_some()
            || crate::ui::composing(w, cx)
        {
            return false;
        }
        let WorkbenchContent::Live { editor, .. } = &mut self.content else {
            return false;
        };
        if editor.selector.is_some() {
            return false;
        }
        if !editor.view.input.focus_handle(cx).is_focused(w)
            || editor.view.input.read(cx).is_composing()
        {
            return false;
        }
        if let Some(m) = &mut editor.mention {
            match key {
                "up" => m.selected = (m.selected + m.paths.len() - 1) % m.paths.len(),
                "down" => m.selected = (m.selected + 1) % m.paths.len(),
                "enter" | "tab" => {
                    let (rev, path) = (m.revision, m.paths[m.selected].clone());
                    editor.choose_path(rev, path, w, cx)
                }
                _ => return false,
            }
        } else {
            let state = self.daemon.status();
            if !matches!(key, "up" | "down")
                || !editor.history(
                    key == "up",
                    state
                        .navigation
                        .active_thread()
                        .and_then(|id| state.timeline.get(id)),
                    w,
                    cx,
                )
            {
                return false;
            }
        }
        cx.notify();
        true
    }

    /// Consumes one transient surface before closing find or arming Stop.
    pub(super) fn dismiss_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let WorkbenchContent::Live { editor, reader, .. } = &mut self.content else {
            return false;
        };
        if editor.selector.take().is_some()
            || editor
                .mention
                .take()
                .map(|m| editor.dismissed = Some((m.revision, m.range.end)))
                .is_some()
            || editor.paste.take().is_some()
            || editor.expanded.take().is_some()
            || reader.dismiss_selection()
        {
            editor.escape = None;
            self.focus_composer(w, cx);
            return true;
        }
        false
    }

    /// Keeps deferred menus below modal surfaces.
    pub(super) fn close_composer_selector(&mut self) {
        if let WorkbenchContent::Live { editor, .. } = &mut self.content {
            editor.selector = None;
            editor.escape = None;
        }
    }

    /// Disarms any pending double-Escape Stop confirmation (for example when opening a Diff
    /// overlay drawer or inline review editor) so Escape closes that surface without cancelling.
    pub(super) fn disarm_composer_stop(&mut self) {
        if let WorkbenchContent::Live { editor, .. } = &mut self.content {
            editor.escape = None;
        }
    }

    /// Binds a second Escape to the same visible turn within the confirmation interval.
    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.daemon.status().synced || self.settings_open() {
            return false;
        }
        let WorkbenchContent::Live { editor, .. } = &mut self.content else {
            return false;
        };
        let Some(target) = editor.config.turn.clone() else {
            return false;
        };
        let now = cx.background_executor().now();
        if editor
            .escape
            .take()
            .is_some_and(|armed| armed.target == target && now <= armed.deadline)
        {
            self.cancel_exact(target.0, target.1, cx);
        } else {
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CONFIRM_STOP).await;
                let _ = this.update(cx, |v, cx| {
                    v.editor_mut().escape = None;
                    cx.notify();
                });
            });
            editor.escape = Some(Interrupt {
                target,
                deadline: now + CONFIRM_STOP,
                _timer: task,
            });
        }
        cx.notify();
        true
    }
}

impl WorkbenchView {
    /// Appends snapshots to a composer without consuming a prompt or changing its settings.
    pub(super) fn attach_review_notes(
        &mut self,
        target: Option<ThreadId>,
        notes: Vec<harn_protocol::DiffAnnotation>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use harn_protocol::{DiffNoteAttachmentOrigin, DiffNoteAttachmentRef};
        let _ = self.layout.close_diff();
        if let Some(id) = target {
            self.cancel_navigation();
            self.daemon.select_thread(&id, cx);

            self.switch_draft(w, cx);
            self.focus_composer(w, cx);
        } else {
            self.new_thread(w, cx);
        }
        self.editor_mut().change(|draft| {
            draft.attachments.extend(notes.into_iter().map(|a| {
                let label = format!(
                    "{} · {}",
                    a.file_path,
                    crate::review::format_diff_line_range(a.side.into(), a.start_line, a.end_line)
                );
                PromptAttachment::DiffNote {
                    id: chip_id(),
                    label,
                    file_path: a.file_path,
                    payload: a.body_md,
                    diff_note: DiffNoteAttachmentRef {
                        annotation_id: a.id,
                        scope: a.scope,
                        side: a.side,
                        start_line: a.start_line,
                        end_line: a.end_line,
                        hunk_fingerprint: a.hunk_fingerprint,
                        origin: DiffNoteAttachmentOrigin::Manual,
                        anchor: a.anchor,
                    },
                }
            }));
        });
        cx.notify();
    }
}
