//! Binds persistent inline editors and locked range selection to protected writes.

use super::{
    LiveReview, PaneId, TargetResolution, WorkbenchView, resolve_annotation_in_document,
    writes::Write,
};
use crate::review::{
    AddAnnotationCheck, EditDraftState, InlineCardAction as Action, InlineEditorKey as Key,
    ResolvedAnnotationAnchor, resolve_add_annotation_range, resolve_selection_snapshot,
};
use crate::workbench::navigation::MessageSource;
use gpui_kit::{App, Context, Focusable as _, Window, component::diff::DiffLineRange};
use harn_protocol::{
    AnnotationCreateParams, AnnotationDeleteParams, AnnotationId, AnnotationReanchor,
    AnnotationStatus as Status, AnnotationUpdateParams, DiffAnnotation, DiffScope, DiffSide,
    RPC_CODE_ANCHOR_MISMATCH, RPC_CODE_ANNOTATION_CONFLICT, ThreadId, WorkspaceId,
};

/// Pins a detached revision to the original scope, repository path and side.
pub(super) struct ReanchorMode {
    annotation_id: AnnotationId,
    expected_revision: u64,
    workspace_id: WorkspaceId,
    scope: DiffScope,
    /// Identifies the repository path required by the locked selection.
    pub(super) file_path: String,
    /// Restricts the selection to the original side of the patch.
    pub(super) side: DiffSide,
}

fn create(
    ws: WorkspaceId,
    scope: DiffScope,
    anchor: ResolvedAnnotationAnchor,
    text: String,
) -> AnnotationCreateParams {
    AnnotationCreateParams {
        workspace_id: ws,
        scope,
        file_path: anchor.anchor_path,
        side: anchor.side.to_protocol(),
        start_line: anchor.start_line,
        end_line: anchor.end_line,
        hunk_fingerprint: anchor.hunk_fingerprint,
        expected_anchor: anchor.expected_anchor,
        body_md: text,
    }
}

impl LiveReview {
    /// Looks up the current workspace record behind a card action.
    pub(super) fn find_note(&self, ws: &WorkspaceId, id: &str) -> Option<&DiffAnnotation> {
        self.notes(ws).iter().find(|a| a.id.as_str() == id)
    }

    /// Requires the revalidated draft identity to remain visible in this document.
    pub(super) fn draft_mounts(&self, ws: &WorkspaceId) -> bool {
        self.store
            .new_draft(ws, self.active_scope)
            .is_some_and(|d| {
                let doc = self.view.document();
                self.fetch_error.is_none()
                    && self.view.parse_error().is_none()
                    && doc
                        .meta
                        .as_ref()
                        .is_some_and(|m| &m.workspace_id == ws && m.scope == self.active_scope)
                    && d.anchor.revision == doc.revision
                    && doc.unique_index_by_key(&d.anchor.file_key).is_some()
            })
    }

    /// Rechecks preserved evidence and captures a fresh writable range for a new note.
    pub(super) fn recovery_anchor(&self, a: &DiffAnnotation) -> Option<ResolvedAnnotationAnchor> {
        let doc = self.view.document();
        let TargetResolution::Resolved {
            viewer_path,
            side,
            start_line,
            end_line,
            ..
        } = resolve_annotation_in_document(doc, a)
        else {
            return None;
        };
        let range = DiffLineRange::new(
            viewer_path.to_shared(),
            side.to_kit(),
            start_line as usize,
            end_line as usize,
        );
        match resolve_add_annotation_range(doc, None, &range) {
            AddAnnotationCheck::Eligible(anchor) => Some(*anchor),
            _ => None,
        }
    }

    /// Validates the live selection against every locked coordinate before submission.
    pub(super) fn reanchor_update(&self, cx: &App) -> Option<AnnotationUpdateParams> {
        let mode = self.reanchor.as_ref()?;
        let ws = self.active_workspace.as_ref()?;
        if !self.enabled()
            || &mode.workspace_id != ws
            || self.active_scope != mode.scope
            || !self
                .find_note(ws, mode.annotation_id.as_str())
                .is_some_and(|a| {
                    a.status == Status::Detached && a.revision == mode.expected_revision
                })
            || self.occupied(ws, &mode.annotation_id)
            || self.fetch_error.is_some()
        {
            return None;
        }
        let doc = self.view.document();
        let range = self.view.diff_state().read(cx).selected_lines()?;
        let snapshot = resolve_selection_snapshot(doc, &range)?;
        if !snapshot.is_annotation_eligible()
            || snapshot.anchor_path() != Some(mode.file_path.as_str())
        {
            return None;
        }
        let AddAnnotationCheck::Eligible(anchor) = resolve_add_annotation_range(doc, None, &range)
        else {
            return None;
        };
        if anchor.side.to_protocol() != mode.side {
            return None;
        }
        Some(AnnotationUpdateParams {
            annotation_id: mode.annotation_id.clone(),
            expected_revision: mode.expected_revision,
            body_md: None,
            status: Some(Status::Open),
            reanchor: Some(AnnotationReanchor {
                start_line: anchor.start_line,
                end_line: anchor.end_line,
                hunk_fingerprint: anchor.hunk_fingerprint,
                expected_anchor: anchor.expected_anchor,
            }),
        })
    }

    /// Retires only editors whose submitted text is still current.
    pub(super) fn complete_draft(
        &mut self,
        ws: &WorkspaceId,
        write: &Write,
        updated: Option<&DiffAnnotation>,
    ) {
        match write {
            Write::Create(p, key) => {
                match key {
                    Key::NewDraft(id) => {
                        let Some(d) = self
                            .store
                            .new_draft_mut(ws, p.scope)
                            .filter(|d| d.id.value() == *id)
                        else {
                            return;
                        };
                        d.submitting = false;
                        if d.body_md != p.body_md {
                            return;
                        }
                        self.store.discard_new(ws, p.scope);
                    }
                    Key::EditNote(id) => {
                        let Ok(id) = AnnotationId::try_new(id.clone()) else {
                            return;
                        };
                        if !self.store.edit_draft(ws, &id).is_some_and(|d| {
                            matches!(d.state, EditDraftState::ConflictRecovery { .. })
                                && d.body_md == p.body_md
                        }) {
                            return;
                        }
                        self.store.discard_edit(ws, &id);
                    }
                }
                self.view.retire_editor(key);
            }
            Write::Update(p, Some(version)) => {
                if let Some(a) = updated
                    && self.store.complete_edit_draft_save(
                        ws,
                        &p.annotation_id,
                        *version,
                        a.revision,
                    )
                {
                    self.view
                        .retire_editor(&Key::EditNote(p.annotation_id.to_string()));
                }
            }
            _ => {}
        }
    }

    /// Keeps local text available after rejection, interruption or stale evidence.
    pub(super) fn fail_draft(
        &mut self,
        ws: &WorkspaceId,
        write: &Write,
        message: String,
        code: Option<i32>,
    ) {
        match write {
            Write::Create(p, Key::NewDraft(id)) => {
                if let Some(d) = self
                    .store
                    .new_draft_mut(ws, p.scope)
                    .filter(|d| d.id.value() == *id)
                {
                    d.submitting = false;
                    if code == Some(RPC_CODE_ANCHOR_MISMATCH) {
                        d.stale = true;
                        d.error = Some(message);
                    }
                }
            }
            Write::Update(p, Some(_)) => {
                let conflict = (code == Some(RPC_CODE_ANNOTATION_CONFLICT)).then_some({
                    EditDraftState::ConflictRecovery {
                        remote_status: None,
                        remote_body: None,
                    }
                });
                self.store
                    .fail_edit(ws, &p.annotation_id, message, conflict);
            }
            _ => {}
        }
    }

    fn mirror_editor(&mut self, ws: &WorkspaceId, key: &Key, cx: &App) {
        let Some(input) = self.view.editor_input(key) else {
            return;
        };
        let text = input.read(cx).value().to_string();
        match key {
            Key::NewDraft(id) => {
                if self
                    .store
                    .new_draft(ws, self.active_scope)
                    .is_some_and(|d| d.id.value() == *id && d.body_md != text)
                {
                    self.store
                        .update_new_draft_body(ws, self.active_scope, text);
                }
            }
            Key::EditNote(id) => {
                if let Ok(id) = AnnotationId::try_new(id.clone())
                    && self
                        .store
                        .edit_draft(ws, &id)
                        .is_some_and(|d| d.body_md != text)
                {
                    self.store.update_edit_draft_body(ws, &id, text);
                }
            }
        }
    }

    fn save(&mut self, ws: &WorkspaceId, key: Key, cx: &App) -> Option<Write> {
        self.mirror_editor(ws, &key, cx);
        let scope = self.active_scope;
        match &key {
            Key::NewDraft(id) => {
                if !self.draft_mounts(ws) {
                    return None;
                }
                let d = self.store.new_draft_mut(ws, scope)?;
                if d.id.value() != *id || d.stale || d.submitting {
                    return None;
                }
                if d.body_md.trim().is_empty() {
                    self.notice
                        .insert(ws.clone(), "Enter a note before saving.".into());
                    return None;
                }
                d.submitting = true;
                Some(Write::Create(
                    create(ws.clone(), scope, d.anchor.clone(), d.body_md.clone()),
                    key,
                ))
            }
            Key::EditNote(id) => {
                let id = AnnotationId::try_new(id.clone()).ok()?;
                let d = self.store.edit_draft(ws, &id)?;
                if self.occupied(ws, &id) || !matches!(d.state, EditDraftState::Editing) {
                    return None;
                }
                if d.body_md.trim().is_empty() {
                    self.notice
                        .insert(ws.clone(), "Enter a note before saving.".into());
                    return None;
                }
                let version = d.edit_version;
                let p = AnnotationUpdateParams {
                    annotation_id: id.clone(),
                    expected_revision: d.original_revision,
                    body_md: Some(d.body_md.clone()),
                    status: None,
                    reanchor: None,
                };
                self.store.mark_edit_draft_saving(ws, &id, version);
                Some(Write::Update(p, Some(version)))
            }
        }
    }

    fn discard(&mut self, ws: &WorkspaceId, key: &Key, w: &mut Window, cx: &mut App) {
        match key {
            Key::NewDraft(id) => {
                if !self
                    .store
                    .new_draft(ws, self.active_scope)
                    .is_some_and(|d| d.id.value() == *id && !d.submitting)
                {
                    return;
                }
                self.store.discard_new(ws, self.active_scope);
            }
            Key::EditNote(id) => {
                let Ok(id) = AnnotationId::try_new(id.clone()) else {
                    return;
                };
                if self
                    .store
                    .edit_draft(ws, &id)
                    .is_some_and(|d| matches!(d.state, EditDraftState::Saving { .. }))
                {
                    return;
                }
                self.store.discard_edit(ws, &id);
            }
        }
        self.view.cancel_inline_editor(key, w, cx);
    }

    fn dismiss_interaction(&mut self, w: &mut Window, cx: &mut App) -> bool {
        if self.batches.visible {
            self.batches.visible = false;
            w.focus(&self.view.diff_state().focus_handle(cx), cx);
            return true;
        }
        if self.delivery.cancel_confirmation() || self.close_scope_menu() {
            return true;
        }
        if let Some(key) = self.view.focused_inline_editor_key(w, cx)
            && let Some(ws) = self.active_workspace.clone()
        {
            if let Key::EditNote(id) = &key
                && self.store.edits(&ws).any(|d| {
                    d.annotation_id.as_str() == id
                        && matches!(d.state, EditDraftState::ConflictRecovery { .. })
                })
            {
                w.focus(&self.view.diff_state().focus_handle(cx), cx);
            } else {
                self.discard(&ws, &key, w, cx);
            }
        } else if self.reanchor.take().is_none() {
            return false;
        }
        true
    }
}

impl WorkbenchView {
    /// Dismisses the foreground confirmation or active diff interaction first.
    pub(in crate::workbench) fn escape_review(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(r) = self.live_review_mut() else {
            return false;
        };
        if !r.dismiss_interaction(w, cx) {
            return false;
        }
        self.disarm_composer_stop();
        cx.notify();
        true
    }

    /// Opens one persistent new-note editor per workspace and scope.
    pub(super) fn add_note(
        &mut self,
        range: &DiffLineRange,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self
            .live_review_mut()
            .filter(|r| r.enabled() && r.reanchor.is_none())
        else {
            return;
        };
        let Some(ws) = r.active_workspace.clone() else {
            return;
        };
        let doc = r.view.document();
        if r.view.active_selection_ineligible_reason(cx).is_some() {
            return;
        }
        let AddAnnotationCheck::Eligible(a) = resolve_add_annotation_range(doc, None, range) else {
            return;
        };
        let scope = r.active_scope;
        let id = if let Some(d) = r.store.new_draft(&ws, scope) {
            let anchor = d.anchor.clone();
            let id = d.id.value();
            if !r.draft_mounts(&ws) {
                r.notice
                    .insert(ws, "Copy or discard your existing draft first.".into());
                cx.notify();
                return;
            }
            r.view
                .scroll_to_line_and_sync(&anchor.viewer_path, anchor.side, anchor.end_line, cx);
            id
        } else {
            r.store.start_new_draft(ws, scope, *a).id.value()
        };
        self.focus_note_editor(Key::NewDraft(id), "", w, cx);
    }

    /// Focuses the stable editor entity and disarms the composer stop shortcut.
    pub(super) fn focus_note_editor(
        &mut self,
        key: Key,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.disarm_composer_stop();
        self.layout.set_focused_pane(PaneId::Diff);
        let view = self.review_state_mut();
        let input = view.editor_input(&key).unwrap_or_else(|| {
            view.allocate_editor(key, text, "Write a review note…", w, cx, Self::live_card)
        });
        w.focus(&input.focus_handle(cx), cx);
        cx.notify();
    }

    /// Dispatches editor and status actions against the active workspace cache.
    pub(super) fn live_card(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut() else {
            return;
        };
        let Some(ws) = r.active_workspace.clone() else {
            return;
        };
        cx.notify();
        match action {
            Action::Changed(key) => r.mirror_editor(&ws, &key, cx),
            Action::Cancel(key) => r.discard(&ws, &key, w, cx),
            Action::View(thread, turn) => {
                self.inspect_thread(&thread, turn, MessageSource::Inspect(None), cx)
            }
            _ if !r.enabled() => {}
            Action::Save(key) => {
                if let Some(write) = r.save(&ws, key, cx) {
                    self.enqueue_write(ws, write, cx);
                }
            }
            Action::StartEdit(ref id) | Action::Status(ref id, _) | Action::Delete(ref id) => {
                let Some(a) = r
                    .find_note(&ws, id)
                    .filter(|a| !r.occupied(&ws, &a.id))
                    .cloned()
                else {
                    return;
                };
                let expected_revision = a.revision;
                match action {
                    Action::StartEdit(_) if a.status == Status::Open => {
                        if r.store.edit_draft(&ws, &a.id).is_none() {
                            r.store.start_edit_draft(&a);
                        }
                        self.focus_note_editor(Key::EditNote(a.id.to_string()), &a.body_md, w, cx);
                    }
                    Action::Delete(_) => self.enqueue_write(
                        ws,
                        Write::Delete(AnnotationDeleteParams {
                            annotation_id: a.id,
                            expected_revision,
                        }),
                        cx,
                    ),
                    Action::Status(_, status) => self.enqueue_write(
                        ws,
                        Write::Update(
                            AnnotationUpdateParams {
                                annotation_id: a.id,
                                expected_revision,
                                status: Some(status),
                                body_md: None,
                                reanchor: None,
                            },
                            None,
                        ),
                        cx,
                    ),
                    _ => {}
                }
            }
        }
    }

    /// Creates a separate note without overwriting the remote revision.
    pub(super) fn recover_edit(&mut self, id: &AnnotationId, cx: &mut Context<Self>) {
        let Some(r) = self.live_review().filter(|r| r.enabled()) else {
            return;
        };
        let Some(ws) = r.active_workspace.clone() else {
            return;
        };
        let Some(d) = r.store.edit_draft(&ws, id) else {
            return;
        };
        if !matches!(d.state, EditDraftState::ConflictRecovery { .. })
            || d.body_md.trim().is_empty()
            || r.writing(&ws)
            || r.occupied(&ws, id)
        {
            return;
        }
        let Some(anchor) = r.recovery_anchor(&d.original) else {
            return;
        };
        let p = create(ws.clone(), r.active_scope, anchor, d.body_md.clone());
        self.enqueue_write(ws, Write::Create(p, Key::EditNote(id.to_string())), cx);
    }

    /// Locks a detached note and clears any selection from the previous interaction.
    pub(super) fn begin_reanchor(
        &mut self,
        a: &DiffAnnotation,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self
            .live_review_mut()
            .filter(|r| r.enabled() && r.active_workspace.as_ref() == Some(&a.workspace_id))
        else {
            return;
        };
        if r.occupied(&a.workspace_id, &a.id) || a.status != Status::Detached {
            return;
        }
        if r.active_scope != a.scope {
            r.select_scope(a.scope, cx);
            r.apply_cached_full_to_view(cx);
        } else if r.turn_filter.take().is_some() {
            r.apply_cached_full_to_view(cx);
        }
        r.view.clear_transient(cx);
        r.reanchor = Some(ReanchorMode {
            annotation_id: a.id.clone(),
            expected_revision: a.revision,
            workspace_id: a.workspace_id.clone(),
            scope: a.scope,
            file_path: a.file_path.clone(),
            side: a.side,
        });
        w.focus(&r.view.diff_state().focus_handle(cx), cx);
        let load = r.view.document().meta.is_none();
        self.disarm_composer_stop();
        if load {
            self.request_review(super::OpenIntent::ReadOnlyNavigate, cx);
        }
        cx.notify();
    }

    /// Submits only an eligible selection matching the active lock.
    pub(super) fn confirm_reanchor(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.live_review_mut() else {
            return;
        };
        let Some(p) = r.reanchor_update(cx) else {
            return;
        };
        let Some(mode) = r.reanchor.take() else {
            return;
        };
        self.enqueue_write(mode.workspace_id, Write::Update(p, None), cx);
    }

    /// Follows a persisted backlink or receipt after validating its catalog destination.
    pub(super) fn inspect_thread(
        &mut self,
        id: &ThreadId,
        turn_id: harn_protocol::TurnId,
        source: MessageSource,
        cx: &mut Context<Self>,
    ) {
        if let Some(thread) = self
            .daemon
            .status()
            .catalog
            .as_ref()
            .and_then(|c| c.thread(id))
        {
            self.jump_to_message(thread.workspace_id.clone(), id, turn_id, source, cx);
        } else if let Some(r) = self.live_review_mut()
            && let Some(ws) = r.active_workspace.clone()
        {
            r.notice
                .insert(ws, "The target thread is no longer available.".into());
        }
        cx.notify();
    }
}
