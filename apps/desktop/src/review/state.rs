//! Review inspector runtime state owning Diff snapshots, viewer entity, and inline editor pool.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

#[cfg(any(debug_assertions, test))]
use gpui_kit::component::diff::DiffLineRange;
use gpui_kit::component::diff::{
    DiffEvent, DiffFile, DiffLinePosition, DiffMode, DiffSide as KitDiffSide, DiffState,
};
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, HighlightStyle,
    SharedString, Subscription, Window,
};
#[cfg(any(debug_assertions, test))]
use harn_protocol::{DiffScope, ExpectedAnchor, WorkspaceId};

#[cfg(any(debug_assertions, test))]
use super::cards::InlineCardSnapshot;
use super::cards::{InlineCardAction, InlineEditorKey};
#[cfg(any(debug_assertions, test))]
use super::model::{AddAnnotationCheck, ResolvedAnnotationAnchor, resolve_add_annotation_range};
use super::model::{
    DiffAnchorSide, DiffDocument, DiffFileKey, DiffSelectionSnapshot, SelectionIneligibleReason,
    ViewerPath, resolve_selection_snapshot,
};
use super::panel::{DiffFileMeta, build_diff_file_meta};
#[cfg(any(debug_assertions, test))]
use super::target::{DiffLineTarget, TargetResolution, resolve_diff_target};
use crate::ui::{HarnPalette, highlight_code_4hue};

/// Persistent GPUI editor entity owned outside virtualized diff rows.
struct InlineEditorEntry {
    input: Entity<TextareaState>,
    _subscription: Subscription,
}

/// Stored inline review note rendered beneath its anchored diff line when conservatively verified.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(debug_assertions, test))]
pub(crate) struct InlineNoteRecord {
    /// Stable note identifier.
    pub(crate) id: String,
    /// Stable business key of the owning file.
    pub(crate) file_key: DiffFileKey,
    /// Current disambiguated viewer path inside `DiffState`.
    pub(crate) viewer_path: ViewerPath,
    /// Canonical repository-relative anchor path.
    pub(crate) anchor_path: String,
    /// Diff side of the anchored range.
    pub(crate) side: DiffAnchorSide,
    /// Inclusive 1-based starting line.
    pub(crate) start_line: u32,
    /// Inclusive 1-based ending line beneath which the card mounts.
    pub(crate) end_line: u32,
    /// Original hunk fingerprint captured at creation time for strict Old-side re-matching.
    pub(crate) hunk_fingerprint: Option<String>,
    /// Original captured code evidence used to relocate or withhold the note after refreshes.
    pub(crate) expected_anchor: ExpectedAnchor,
    /// True only when this note uniquely resolved against the active [`DiffDocument`].
    pub(crate) mounted: bool,
    /// Status label displayed on the card header.
    pub(crate) status_label: String,
    /// Markdown comment body.
    pub(crate) body_md: String,
}

/// Active unsaved inline draft anchored beneath a diff line.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(any(debug_assertions, test))]
pub(crate) struct InlineDraftRecord {
    /// Monotonic draft identifier backing [`InlineEditorKey::NewDraft`].
    pub(crate) id: u64,
    /// Captured anchor snapshot.
    pub(crate) anchor: ResolvedAnnotationAnchor,
    /// True when the latest diff refresh invalidated the anchor while preserving unsaved text.
    pub(crate) stale: bool,
    /// True while the draft's anchored viewer path and lines exist in the active document.
    pub(crate) mounted: bool,
    /// Optional inline validation error.
    pub(crate) error: Option<String>,
}

/// Highlighted precision target range drawn with top decoration priority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveTargetHighlight {
    /// Disambiguated viewer path inside `DiffState`.
    pub(crate) viewer_path: ViewerPath,
    /// Target diff side.
    pub(crate) side: DiffAnchorSide,
    /// Inclusive 1-based start line.
    pub(crate) start_line: u32,
    /// Inclusive 1-based end line.
    pub(crate) end_line: u32,
}

/// Encapsulated state for the right Diff inspector panel, active selection snapshot, and stable
/// inline review editor pool.
pub(crate) struct ReviewState {
    document: DiffDocument,
    diff_state: Entity<DiffState>,
    file_meta: Rc<HashMap<String, DiffFileMeta>>,
    parse_error: Option<String>,
    selection: Option<DiffSelectionSnapshot>,
    selection_notice: Option<SelectionIneligibleReason>,
    collapsed_keys: HashSet<DiffFileKey>,
    focus_handle: FocusHandle,
    #[cfg(any(debug_assertions, test))]
    next_draft_id: u64,
    #[cfg(any(debug_assertions, test))]
    next_note_id: u64,
    #[cfg(any(debug_assertions, test))]
    notes: Vec<InlineNoteRecord>,
    #[cfg(any(debug_assertions, test))]
    drafts: Vec<InlineDraftRecord>,
    editors: HashMap<InlineEditorKey, InlineEditorEntry>,
    target_highlight: Option<ActiveTargetHighlight>,
    #[cfg(test)]
    save_dispatches: usize,
}

impl ReviewState {
    /// Initializes Diff viewer state from `initial_doc`, installs syntax highlighting, and
    /// subscribes to viewer selection and collapse events.
    pub(crate) fn new<V: 'static>(
        initial_doc: DiffDocument,
        palette: HarnPalette,
        project: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) -> (Self, Subscription) {
        let (parsed_files, parse_error) = parse_diff_with_timing(&initial_doc);
        let file_meta = build_diff_file_meta(&initial_doc);
        let initial_inline_unit = initial_doc.inline_diff_unit();
        let diff_state = cx.new(|cx| {
            DiffState::new(parsed_files, cx)
                .with_mode(DiffMode::Unified)
                .with_context_lines(None)
                .with_inline_unit(initial_inline_unit)
                .with_syntax_highlighter(make_diff_syntax_highlighter(palette))
        });
        let focus_handle = cx.focus_handle();

        let subscription = cx.subscribe(&diff_state, move |this, _state, event: &DiffEvent, cx| {
            let review = project(this);
            match event {
                DiffEvent::SelectionStarted(range)
                | DiffEvent::SelectionChanged(Some(range))
                | DiffEvent::SelectionEnded(range) => {
                    let snapshot = resolve_selection_snapshot(&review.document, range);
                    tracing::debug!(
                        path = %range.path(),
                        anchor_path = snapshot
                            .as_ref()
                            .and_then(DiffSelectionSnapshot::anchor_path)
                            .unwrap_or(""),
                        revision = review.document.revision.value(),
                        start_side = ?range.side(),
                        start_line = range.start(),
                        end_side = ?range.end_side(),
                        end_line = range.end(),
                        resolved_lines = snapshot.as_ref().map_or(0, |snap| snap.lines.len()),
                        "updated diff selection snapshot"
                    );
                    review.selection_notice = None;
                    review.selection = snapshot;
                    cx.notify();
                }
                DiffEvent::SelectionChanged(None) => {
                    let had_selection = review.selection.take().is_some();
                    let had_notice = review.selection_notice.take().is_some();
                    if had_selection || had_notice {
                        cx.notify();
                    }
                }
                DiffEvent::FileCollapsed(path) => {
                    if let Some((_, _, identity)) = review.document.file_by_viewer_path(path) {
                        review.collapsed_keys.insert(identity.file_key.clone());
                    }
                    tracing::debug!(path = %path, "collapsed diff file");
                }
                DiffEvent::FileExpanded(path) => {
                    if let Some((_, _, identity)) = review.document.file_by_viewer_path(path) {
                        review.collapsed_keys.remove(&identity.file_key);
                    }
                    tracing::debug!(path = %path, "expanded diff file");
                }
                _ => {}
            }
        });

        (
            Self {
                document: initial_doc,
                diff_state,
                file_meta,
                parse_error,
                selection: None,
                selection_notice: None,
                collapsed_keys: HashSet::new(),
                focus_handle,
                #[cfg(any(debug_assertions, test))]
                next_draft_id: 0,
                #[cfg(any(debug_assertions, test))]
                next_note_id: 0,
                #[cfg(any(debug_assertions, test))]
                notes: Vec::new(),
                #[cfg(any(debug_assertions, test))]
                drafts: Vec::new(),
                editors: HashMap::new(),
                target_highlight: None,
                #[cfg(test)]
                save_dispatches: 0,
            },
            subscription,
        )
    }

    /// Replaces the active Diff snapshot without stealing keyboard focus, preserves business-keyed
    /// collapse preferences, conservatively relocates or withholds inline cards, restores the
    /// truly visible source line, and surfaces any parse error visibly.
    pub(crate) fn apply_document(&mut self, next_doc: DiffDocument, cx: &mut App) {
        let started = Instant::now();
        let file_count = next_doc.files.len();
        let line_count = next_doc.total_line_count();
        let revision = next_doc.revision.value();
        let (parsed_files, parse_error) = parse_diff_with_timing(&next_doc);
        let next_inline_unit = next_doc.inline_diff_unit();

        // Capture the truly visible line by comparing `Modified` and `Original` top-visible
        // queries in document patch order: `DiffState::top_visible_line` only falls back strictly
        // upward above the viewport, so the deeper `(file_idx, row_idx)` belongs to the viewport.
        let previous_top = {
            let state = self.diff_state.read(cx);
            let mod_pos = state.top_visible_line(KitDiffSide::Modified);
            let orig_pos = state.top_visible_line(KitDiffSide::Original);
            pick_deeper_visible_line(&self.document, mod_pos, orig_pos)
        };

        // `DiffState::set_files` resets `selected_lines` without emitting `SelectionChanged(None)`.
        self.selection = None;
        self.selection_notice = None;
        self.parse_error = parse_error;
        self.file_meta = build_diff_file_meta(&next_doc);
        self.document = next_doc;

        // Re-resolve saved notes and drafts conservatively against the replacement document while
        // preserving persistent editor entities and unsaved text.
        #[cfg(any(debug_assertions, test))]
        self.remap_inline_entries_after_document_update();

        let collapsed_viewer_paths: Vec<SharedString> = self
            .document
            .viewer_identities()
            .iter()
            .filter(|identity| self.collapsed_keys.contains(&identity.file_key))
            .map(|identity| identity.primary_path.to_shared())
            .collect();

        let restore_position = previous_top.and_then(|(key, side, line)| {
            let idx = self.document.unique_index_by_key(&key)?;
            let vp = self.document.viewer_identity(idx)?.primary_path.to_shared();
            Some(DiffLinePosition::new(vp, side, line))
        });

        self.diff_state.update(cx, |state, cx| {
            if next_inline_unit.is_none() {
                state.set_inline_unit(None, cx);
                state.set_files(parsed_files, cx);
            } else {
                state.set_files(parsed_files, cx);
                state.set_inline_unit(next_inline_unit, cx);
            }
            state.set_all_files_collapsed(false, cx);
            if !collapsed_viewer_paths.is_empty() {
                state.set_files_collapsed(collapsed_viewer_paths, true, cx);
            }
            if let Some(pos) = restore_position
                && state.has_line(&pos)
            {
                state.scroll_to_line(pos, cx);
            }
        });
        tracing::info!(
            revision,
            file_count,
            line_count,
            inline_diff = ?next_inline_unit,
            elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            "applied refreshed diff document"
        );
    }

    /// Clears the rendered diff document, decorations, and transient selection in the same frame
    /// so stale cached snapshots never flash across reconnect/resync boundaries.
    pub(crate) fn clear_for_resync(&mut self, cx: &mut App) {
        let next_rev = self.document.revision.next();
        self.selection = None;
        self.selection_notice = None;
        self.parse_error = None;
        self.target_highlight = None;
        self.document = DiffDocument::empty(next_rev);
        self.file_meta = build_diff_file_meta(&self.document);
        self.diff_state.update(cx, |state, cx| {
            state.set_selected_lines(None, cx);
            state.set_files(Vec::new(), cx);
        });
    }

    /// Clears navigation highlights and selections while keeping the rendered snapshot.
    pub(crate) fn clear_transient(&mut self, cx: &mut App) {
        self.selection = None;
        self.selection_notice = None;
        self.target_highlight = None;
        self.diff_state.update(cx, |state, cx| {
            state.set_selected_lines(None, cx);
        });
    }

    /// Sets or clears the top-priority target line highlight decoration.
    pub(crate) fn set_target_highlight(&mut self, highlight: Option<ActiveTargetHighlight>) {
        self.target_highlight = highlight;
    }

    /// Returns the currently tracked collapsed business keys for this inspector context.
    #[must_use]
    pub(crate) fn collapsed_keys(&self) -> &HashSet<DiffFileKey> {
        &self.collapsed_keys
    }

    /// Resets and restores collapsed state from a saved `(WorkspaceId, DiffScope)` business-key set
    /// so switching workspaces never inherits another workspace's collapsed paths.
    pub(crate) fn set_context_collapsed_keys(&mut self, keys: HashSet<DiffFileKey>, cx: &mut App) {
        self.collapsed_keys = keys;
        let collapsed_viewer_paths: Vec<SharedString> = self
            .document
            .viewer_identities()
            .iter()
            .filter(|identity| self.collapsed_keys.contains(&identity.file_key))
            .map(|identity| identity.primary_path.to_shared())
            .collect();
        self.diff_state.update(cx, |state, cx| {
            state.set_all_files_collapsed(false, cx);
            if !collapsed_viewer_paths.is_empty() {
                state.set_files_collapsed(collapsed_viewer_paths, true, cx);
            }
        });
    }

    /// Expands (if collapsed) and scrolls to the header of the unique file matching `file_key`
    /// without setting any line-level highlight decoration.
    pub(crate) fn scroll_to_file_header(&mut self, file_key: &DiffFileKey, cx: &mut App) -> bool {
        let Some(idx) = self.document.unique_index_by_key(file_key) else {
            return false;
        };
        let Some(identity) = self.document.viewer_identity(idx) else {
            return false;
        };
        let viewer_path = identity.primary_path.as_str().to_owned();
        self.collapsed_keys.remove(file_key);
        self.diff_state.update(cx, |state, cx| {
            state.set_file_collapsed(&viewer_path, false, cx);
            state.scroll_to_file(&viewer_path, cx);
        });
        true
    }

    /// Scrolls to a source line and synchronizes `collapsed_keys` if `DiffState::scroll_to_line`
    /// auto-expanded a collapsed file.
    pub(crate) fn scroll_to_line_and_sync(
        &mut self,
        viewer_path: &ViewerPath,
        side: DiffAnchorSide,
        line: u32,
        cx: &mut App,
    ) -> bool {
        let pos = DiffLinePosition::new(viewer_path.to_shared(), side.to_kit(), line as usize);
        let scrolled = self.diff_state.update(cx, |state, cx| {
            if !state.has_line(&pos) {
                return false;
            }
            state.scroll_to_line(pos, cx);
            true
        });
        if scrolled
            && let Some((_, _, identity)) = self.document.file_by_viewer_path(viewer_path.as_str())
            && !self
                .diff_state
                .read(cx)
                .is_file_collapsed(viewer_path.as_str())
        {
            self.collapsed_keys.remove(&identity.file_key);
        }
        scrolled
    }

    /// Updates the Diff syntax highlighter when the workbench theme appearance changes.
    pub(crate) fn apply_palette(&self, palette: HarnPalette, cx: &mut App) {
        self.diff_state.update(cx, |state, cx| {
            state.set_syntax_highlighter(make_diff_syntax_highlighter(palette), cx);
        });
    }

    /// Returns why the active Diff selection cannot be annotated, checking both the cached
    /// selection snapshot and `DiffState::selected_lines`.
    ///
    /// Used by `render_diff_panel` to disable native `on_add_annotation` while an ineligible
    /// selection is active—preventing Unified Context `+` clicks from clearing an Old-only
    /// selection on mouse-down capture and silently opening a single-line New draft.
    #[must_use]
    pub(crate) fn active_selection_ineligible_reason(
        &self,
        cx: &App,
    ) -> Option<SelectionIneligibleReason> {
        let live_selection = self
            .diff_state
            .read(cx)
            .selected_lines()
            .and_then(|range| resolve_selection_snapshot(&self.document, &range));
        live_selection
            .as_ref()
            .or(self.selection.as_ref())
            .and_then(DiffSelectionSnapshot::ineligible_reason)
    }

    /// Validates a native `Diff::on_add_annotation` callback and opens an inline draft editor when
    /// eligible; records an inline notice when blocked by an ineligible selection.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn handle_add_annotation<V: 'static>(
        &mut self,
        clicked_range: &DiffLineRange,
        window: &mut Window,
        cx: &mut Context<V>,
        on_save: fn(&mut V, InlineCardAction, &mut Window, &mut Context<V>),
    ) -> bool {
        let live_selection = self
            .diff_state
            .read(cx)
            .selected_lines()
            .and_then(|range| resolve_selection_snapshot(&self.document, &range));
        let active_selection = live_selection.as_ref().or(self.selection.as_ref());
        match resolve_add_annotation_range(&self.document, active_selection, clicked_range) {
            AddAnnotationCheck::Eligible(anchor) => {
                self.selection_notice = None;
                self.open_inline_draft(*anchor, window, cx, on_save);
                true
            }
            AddAnnotationCheck::Ineligible(reason) => {
                self.selection_notice = Some(reason);
                cx.notify();
                false
            }
            AddAnnotationCheck::Unavailable => false,
        }
    }

    /// Opens a persistent inline new-note draft beneath `anchor.end_line` without calling
    /// `DiffState::set_files`.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn open_inline_draft<V: 'static>(
        &mut self,
        anchor: ResolvedAnnotationAnchor,
        window: &mut Window,
        cx: &mut Context<V>,
        on_action: fn(&mut V, InlineCardAction, &mut Window, &mut Context<V>),
    ) -> u64 {
        self.next_draft_id = self.next_draft_id.saturating_add(1);
        let draft_id = self.next_draft_id;
        let key = InlineEditorKey::NewDraft(draft_id);
        let input = self.allocate_editor(key, "", "Write a review note…", window, cx, on_action);
        self.drafts.push(InlineDraftRecord {
            id: draft_id,
            anchor,
            stale: false,
            mounted: true,
            error: None,
        });
        window.focus(&input.focus_handle(cx), cx);
        cx.notify();
        draft_id
    }

    /// Adds a saved inline review note directly without calling `DiffState::set_files`.
    #[cfg(test)]
    pub(crate) fn insert_inline_note(&mut self, note: InlineNoteRecord) {
        self.notes.push(note);
    }

    /// Opens inline edit mode for an existing saved note, preserving its persistent `TextareaState`
    /// in the editor pool.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn start_inline_edit<V: 'static>(
        &mut self,
        note_id: &str,
        window: &mut Window,
        cx: &mut Context<V>,
        on_action: fn(&mut V, InlineCardAction, &mut Window, &mut Context<V>),
    ) -> bool {
        let Some(body) = self
            .notes
            .iter()
            .find(|note| note.id == note_id)
            .map(|note| note.body_md.clone())
        else {
            return false;
        };
        let key = InlineEditorKey::EditNote(note_id.to_owned());
        let input = if let Some(entry) = self.editors.get(&key) {
            entry.input.clone()
        } else {
            self.allocate_editor(key, &body, "Edit review note…", window, cx, on_action)
        };
        window.focus(&input.focus_handle(cx), cx);
        cx.notify();
        true
    }

    /// Commits a local inline draft or edit session, validating non-empty body and returning focus
    /// to `diff_state` without invoking `DiffState::set_files`.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn save_inline_editor(
        &mut self,
        key: &InlineEditorKey,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(entry) = self.editors.get(key) else {
            return false;
        };
        let body = entry.input.read(cx).value().to_string();
        if body.trim().is_empty() {
            if let InlineEditorKey::NewDraft(draft_id) = key
                && let Some(draft) = self.drafts.iter_mut().find(|d| d.id == *draft_id)
            {
                draft.error = Some("Review note cannot be empty.".to_owned());
            }
            return false;
        }
        #[cfg(test)]
        {
            self.save_dispatches += 1;
        }
        match key {
            InlineEditorKey::NewDraft(draft_id) => {
                let Some(pos) = self.drafts.iter().position(|d| d.id == *draft_id) else {
                    return false;
                };
                if self.drafts[pos].stale {
                    self.drafts[pos].error =
                        Some("Anchored lines changed; select a new line before saving.".to_owned());
                    return false;
                }
                let draft = self.drafts.remove(pos);
                self.editors.remove(key);
                self.next_note_id = self.next_note_id.saturating_add(1);
                let note_id = format!("local-note-{}", self.next_note_id);
                self.notes.push(InlineNoteRecord {
                    id: note_id,
                    file_key: draft.anchor.file_key,
                    viewer_path: draft.anchor.viewer_path,
                    anchor_path: draft.anchor.anchor_path,
                    side: draft.anchor.side,
                    start_line: draft.anchor.start_line,
                    end_line: draft.anchor.end_line,
                    hunk_fingerprint: draft.anchor.hunk_fingerprint,
                    expected_anchor: draft.anchor.expected_anchor,
                    mounted: true,
                    status_label: "Open".to_owned(),
                    body_md: body,
                });
            }
            InlineEditorKey::EditNote(note_id) => {
                let Some(note) = self.notes.iter_mut().find(|n| n.id == *note_id) else {
                    return false;
                };
                note.body_md = body;
                self.editors.remove(key);
            }
        }
        window.focus(&self.diff_state.focus_handle(cx), cx);
        true
    }

    /// Closes an active inline editor and returns keyboard focus to `diff_state`.
    pub(crate) fn cancel_inline_editor(
        &mut self,
        key: &InlineEditorKey,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let removed_editor = self.editors.remove(key).is_some();
        #[cfg(any(debug_assertions, test))]
        let removed_draft = if let InlineEditorKey::NewDraft(draft_id) = key {
            let before = self.drafts.len();
            self.drafts.retain(|d| d.id != *draft_id);
            self.drafts.len() != before
        } else {
            false
        };
        #[cfg(not(any(debug_assertions, test)))]
        let removed_draft = false;
        if removed_editor || removed_draft {
            window.focus(&self.diff_state.focus_handle(cx), cx);
            true
        } else {
            false
        }
    }

    /// Removes a saved inline note and any open editor attached to it.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn delete_inline_note(&mut self, note_id: &str) -> bool {
        let before = self.notes.len();
        self.notes.retain(|note| note.id != note_id);
        self.editors
            .remove(&InlineEditorKey::EditNote(note_id.to_owned()));
        self.notes.len() != before
    }

    /// Returns the [`InlineEditorKey`] of whichever inline Diff note `TextareaState` currently owns
    /// keyboard focus, if any.
    #[must_use]
    pub(crate) fn focused_inline_editor_key(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<InlineEditorKey> {
        self.editors.iter().find_map(|(key, entry)| {
            entry
                .input
                .focus_handle(cx)
                .is_focused(window)
                .then(|| key.clone())
        })
    }

    /// Returns `true` when any inline Diff note `TextareaState` owns keyboard focus.
    #[must_use]
    pub(crate) fn has_focused_inline_editor(&self, window: &Window, cx: &App) -> bool {
        self.focused_inline_editor_key(window, cx).is_some()
    }

    /// Cancels only the currently focused inline editor (never touching hidden or unfocused drafts)
    /// and returns focus to `diff_state`.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn escape_focused_inline_editor(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(key) = self.focused_inline_editor_key(window, cx) else {
            return false;
        };
        self.cancel_inline_editor(&key, window, cx)
    }

    /// Builds immutable [`InlineCardSnapshot`]s for mounted notes and drafts before `Diff::render`
    /// so `render_annotation` never creates entities or reads mutable state during painting.
    #[must_use]
    #[cfg(any(debug_assertions, test))]
    pub(super) fn inline_card_snapshots(&self) -> Vec<InlineCardSnapshot> {
        let mut cards = Vec::with_capacity(self.notes.len() + self.drafts.len());
        for note in self.notes.iter().filter(|note| note.mounted) {
            let edit_key = InlineEditorKey::EditNote(note.id.clone());
            let editor = self
                .editors
                .get(&edit_key)
                .map(|entry| (edit_key.clone(), entry.input.clone()));
            cards.push(InlineCardSnapshot {
                actions: if editor.is_none() {
                    vec![
                        ("edit", "Edit", InlineCardAction::StartEdit(note.id.clone())),
                        (
                            "delete",
                            "Delete",
                            InlineCardAction::Delete(note.id.clone()),
                        ),
                    ]
                } else {
                    vec![]
                },
                can_save: true,
                card_id: edit_key.card_id(),
                viewer_path: note.viewer_path.clone(),
                side: note.side,
                start_line: note.start_line,
                end_line: note.end_line,
                status_label: SharedString::from(note.status_label.clone()),
                body_md: SharedString::from(note.body_md.clone()),
                notice: None,
                editor,
            });
        }
        for draft in self.drafts.iter().filter(|draft| draft.mounted) {
            let draft_key = InlineEditorKey::NewDraft(draft.id);
            let editor = self
                .editors
                .get(&draft_key)
                .map(|entry| (draft_key.clone(), entry.input.clone()));
            let notice = draft.error.clone().or_else(|| {
                draft.stale.then(|| {
                    "Anchored lines changed after refresh; select a new line to re-anchor."
                        .to_owned()
                })
            });
            cards.push(InlineCardSnapshot {
                actions: vec![],
                can_save: !draft.stale,
                card_id: draft_key.card_id(),
                viewer_path: draft.anchor.viewer_path.clone(),
                side: draft.anchor.side,
                start_line: draft.anchor.start_line,
                end_line: draft.anchor.end_line,
                status_label: SharedString::from(if draft.stale { "Stale draft" } else { "Draft" }),
                body_md: SharedString::default(),
                notice: notice.map(SharedString::from),
                editor,
            });
        }
        cards
    }

    /// Returns the active precision target highlight, if any.
    #[must_use]
    pub(crate) const fn target_highlight(&self) -> Option<&ActiveTargetHighlight> {
        self.target_highlight.as_ref()
    }

    /// Returns the visible parse error banner message when patch parsing failed.
    #[must_use]
    pub(crate) fn parse_error(&self) -> Option<&str> {
        self.parse_error.as_deref()
    }

    /// Returns the latest explicit selection ineligibility notice, if any.
    #[must_use]
    pub(crate) const fn selection_notice(&self) -> Option<SelectionIneligibleReason> {
        self.selection_notice
    }

    /// Returns aggregate `(additions, deletions)` across all files in the current snapshot.
    #[must_use]
    pub(crate) fn total_stats(&self) -> (usize, usize) {
        self.document.total_stats()
    }

    /// Returns the active revisioned Diff document.
    #[must_use]
    pub(crate) const fn document(&self) -> &DiffDocument {
        &self.document
    }

    /// Returns the GPUI Kit Diff state entity.
    #[must_use]
    pub(crate) const fn diff_state(&self) -> &Entity<DiffState> {
        &self.diff_state
    }

    /// Returns cached per-file stats and header metadata keyed by [`ViewerPath`].
    #[must_use]
    pub(super) const fn file_meta(&self) -> &Rc<HashMap<String, DiffFileMeta>> {
        &self.file_meta
    }

    /// Returns the outer focus handle for the Diff inspector panel.
    #[must_use]
    pub(crate) const fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Returns the latest resolved dual-side Diff selection snapshot, if any.
    #[must_use]
    pub(crate) const fn selection(&self) -> Option<&DiffSelectionSnapshot> {
        self.selection.as_ref()
    }

    /// Returns stored inline notes for headless GPUI verification.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn inline_notes(&self) -> &[InlineNoteRecord] {
        &self.notes
    }

    /// Returns active inline drafts for headless GPUI verification.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn inline_drafts(&self) -> &[InlineDraftRecord] {
        &self.drafts
    }

    /// Returns the `TextareaState` entity for `key`, if open in the editor pool.
    #[must_use]
    pub(crate) fn editor_input(&self, key: &InlineEditorKey) -> Option<Entity<TextareaState>> {
        self.editors.get(key).map(|entry| entry.input.clone())
    }

    /// Returns the number of committed inline save dispatches for double-save regression checks.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn save_dispatch_count(&self) -> usize {
        self.save_dispatches
    }

    /// Drops a completed editor without taking focus from another pane.
    pub(crate) fn retire_editor(&mut self, key: &InlineEditorKey) {
        self.editors.remove(key);
    }

    /// Subscribes a persistent editor to changes and keyboard saves.
    pub(crate) fn allocate_editor<V: 'static>(
        &mut self,
        key: InlineEditorKey,
        initial_text: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<V>,
        on_action: fn(&mut V, InlineCardAction, &mut Window, &mut Context<V>),
    ) -> Entity<TextareaState> {
        let placeholder_owned = placeholder.to_owned();
        let initial_owned = initial_text.to_owned();
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder(placeholder_owned);
            if !initial_owned.is_empty() {
                state.set_value(initial_owned, window, cx);
            }
            state
        });
        let sub_key = key.clone();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, emitter, event, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: true, ..
                } if emitter.focus_handle(cx).is_focused(window)
                    && !crate::ui::composing(window, cx) =>
                {
                    on_action(this, InlineCardAction::Save(sub_key.clone()), window, cx);
                }
                InputEvent::Change => {
                    on_action(this, InlineCardAction::Changed(sub_key.clone()), window, cx);
                    cx.notify();
                }
                _ => {}
            },
        );
        self.editors.insert(
            key,
            InlineEditorEntry {
                input: input.clone(),
                _subscription: subscription,
            },
        );
        input
    }

    /// Conservatively re-resolves every saved note and active draft against `self.document`.
    ///
    /// Uniquely confirmed matches relocate their mounted viewer coordinates; unconfirmed or
    /// ambiguous entries are withheld (`mounted = false` / `stale = true`) without losing text or
    /// persistent editor entities.
    #[cfg(any(debug_assertions, test))]
    fn remap_inline_entries_after_document_update(&mut self) {
        let workspace_id = self.document.meta.as_ref().map_or_else(
            || WorkspaceId::try_new("fixture").expect("literal fixture workspace id is valid"),
            |meta| meta.workspace_id.clone(),
        );
        let scope = self
            .document
            .meta
            .as_ref()
            .map_or(DiffScope::WorkingTree, |meta| meta.scope);

        for note in &mut self.notes {
            let target = DiffLineTarget {
                workspace_id: workspace_id.clone(),
                scope,
                file_path: note.anchor_path.clone(),
                alternate_file_path: None,
                side: note.side,
                start_line: note.start_line,
                end_line: note.end_line,
                hunk_fingerprint: note.hunk_fingerprint.clone(),
                evidence: Some(note.expected_anchor.clone()),
                annotation_id: None,
                source_label: None,
                historical_note: Some(note.body_md.clone()),
            };
            match resolve_diff_target(&self.document, &target) {
                TargetResolution::Resolved {
                    file_key,
                    viewer_path,
                    start_line,
                    end_line,
                    ..
                } => {
                    note.file_key = file_key;
                    note.viewer_path = viewer_path;
                    note.start_line = start_line;
                    note.end_line = end_line;
                    note.mounted = true;
                }
                TargetResolution::Awaiting | TargetResolution::Unresolved { .. } => {
                    note.mounted = false;
                }
            }
        }

        for draft in &mut self.drafts {
            let target = DiffLineTarget {
                workspace_id: workspace_id.clone(),
                scope,
                file_path: draft.anchor.anchor_path.clone(),
                alternate_file_path: None,
                side: draft.anchor.side,
                start_line: draft.anchor.start_line,
                end_line: draft.anchor.end_line,
                hunk_fingerprint: draft.anchor.hunk_fingerprint.clone(),
                evidence: Some(draft.anchor.expected_anchor.clone()),
                annotation_id: None,
                source_label: None,
                historical_note: None,
            };
            let TargetResolution::Resolved {
                file_key,
                viewer_path,
                start_line,
                end_line,
                ..
            } = resolve_diff_target(&self.document, &target)
            else {
                draft.stale = true;
                draft.mounted = false;
                continue;
            };
            let valid_writable = super::model::is_writable_anchor_valid(
                &self.document,
                &file_key,
                &viewer_path,
                draft.anchor.side,
                start_line,
                end_line,
                draft.anchor.hunk_fingerprint.as_deref(),
                &draft.anchor.expected_anchor,
            );
            if valid_writable {
                draft.anchor.file_key = file_key;
                draft.anchor.viewer_path = viewer_path;
                draft.anchor.start_line = start_line;
                draft.anchor.end_line = end_line;
                draft.anchor.revision = self.document.revision;
                draft.stale = false;
                draft.mounted = true;
            } else {
                draft.stale = true;
                draft.mounted = false;
            }
        }
    }
}

/// Selects whichever of `mod_pos` / `orig_pos` sits deeper in unified document patch order.
///
/// Because `DiffState::top_visible_line` scans downward inside the viewport and falls back only
/// upward into preceding rows, a fallback into an earlier file or earlier run always compares
/// strictly less than an actually visible line on the other side.
fn pick_deeper_visible_line(
    doc: &DiffDocument,
    mod_pos: Option<DiffLinePosition>,
    orig_pos: Option<DiffLinePosition>,
) -> Option<(DiffFileKey, KitDiffSide, usize)> {
    let score =
        |pos: DiffLinePosition| -> Option<((usize, usize), DiffFileKey, KitDiffSide, usize)> {
            let side = DiffAnchorSide::from(pos.side());
            let line_u32 = u32::try_from(pos.line()).ok()?;
            let rank = doc.patch_order_position(pos.path().as_str(), side, line_u32)?;
            let (_, _, identity) = doc.file_by_viewer_path(pos.path().as_str())?;
            Some((rank, identity.file_key.clone(), pos.side(), pos.line()))
        };
    match (mod_pos.and_then(score), orig_pos.and_then(score)) {
        (Some(m), Some(o)) => {
            if o.0 > m.0 {
                Some((o.1, o.2, o.3))
            } else {
                Some((m.1, m.2, m.3))
            }
        }
        (Some(m), None) => Some((m.1, m.2, m.3)),
        (None, Some(o)) => Some((o.1, o.2, o.3)),
        (None, None) => None,
    }
}

fn parse_diff_with_timing(doc: &DiffDocument) -> (Vec<DiffFile>, Option<String>) {
    let started = Instant::now();
    let file_count = doc.files.len();
    let line_count = doc.total_line_count();
    let revision = doc.revision.value();
    let inline_diff = doc.inline_diff_unit();
    match doc.parse_for_viewer() {
        Ok(files) => {
            tracing::info!(
                revision,
                file_count,
                line_count,
                inline_diff = ?inline_diff,
                parse_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "parsed structured diff snapshot"
            );
            (files, None)
        }
        Err(err) => {
            let message = format!(
                "Failed to render diff snapshot (line {}): {}",
                err.line(),
                err.message()
            );
            tracing::error!(
                revision,
                file_count,
                line_count,
                patch_line = err.line(),
                message = %err.message(),
                "failed to parse structured diff snapshot"
            );
            (Vec::new(), Some(message))
        }
    }
}

fn make_diff_syntax_highlighter(
    palette: HarnPalette,
) -> impl Fn(&str, &str) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync + 'static {
    move |lang, text| highlight_code_4hue(Some(lang), text, &palette)
}
