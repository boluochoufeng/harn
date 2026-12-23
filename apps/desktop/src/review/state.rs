//! Review inspector runtime state owning the active Diff snapshot, viewer entity, and selection.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::component::diff::{DiffEvent, DiffFile, DiffMode, DiffState};
use gpui_kit::{App, AppContext as _, Context, Entity, FocusHandle, HighlightStyle, Subscription};

use super::model::{DiffDocument, DiffSelectionSnapshot, resolve_selection_snapshot};
use super::panel::{DiffFileMeta, build_diff_file_meta};
use crate::ui::{HarnPalette, highlight_code_4hue};

/// Encapsulated state for the right Diff inspector panel and active selection snapshot.
pub(crate) struct ReviewState {
    document: DiffDocument,
    diff_state: Entity<DiffState>,
    file_meta: Rc<HashMap<String, DiffFileMeta>>,
    selection: Option<DiffSelectionSnapshot>,
    focus_handle: FocusHandle,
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
        let parsed_files = parse_diff_with_timing(&initial_doc);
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
                    review.selection = snapshot;
                    cx.notify();
                }
                DiffEvent::SelectionChanged(None) => {
                    if review.selection.take().is_some() {
                        cx.notify();
                    }
                }
                DiffEvent::FileCollapsed(path) => {
                    tracing::debug!(path = %path, "collapsed diff file");
                }
                DiffEvent::FileExpanded(path) => {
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
                selection: None,
                focus_handle,
            },
            subscription,
        )
    }

    /// Replaces the active Diff snapshot without stealing keyboard focus and clears any stale
    /// selection from the previous revision.
    pub(crate) fn apply_document(&mut self, next_doc: DiffDocument, cx: &mut App) {
        let started = Instant::now();
        let file_count = next_doc.files.len();
        let line_count = next_doc.total_line_count();
        let revision = next_doc.revision.value();
        let parsed_files = parse_diff_with_timing(&next_doc);
        let next_inline_unit = next_doc.inline_diff_unit();

        // `DiffState::set_files` resets `selected_lines` without emitting `SelectionChanged(None)`.
        self.selection = None;
        self.file_meta = build_diff_file_meta(&next_doc);
        self.document = next_doc;
        self.diff_state.update(cx, |state, cx| {
            if next_inline_unit.is_none() {
                // Downgrade before `set_files` so installing a large snapshot never kicks off a
                // background word-diff pass for the new files.
                state.set_inline_unit(None, cx);
                state.set_files(parsed_files, cx);
            } else {
                // Replace files first when upgrading from a large snapshot to a small one so
                // `set_inline_unit` never starts a word-diff pass on the outgoing large snapshot.
                state.set_files(parsed_files, cx);
                state.set_inline_unit(next_inline_unit, cx);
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

    /// Updates the Diff syntax highlighter when the workbench theme appearance changes.
    pub(crate) fn apply_palette(&self, palette: HarnPalette, cx: &mut App) {
        self.diff_state.update(cx, |state, cx| {
            state.set_syntax_highlighter(make_diff_syntax_highlighter(palette), cx);
        });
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

    /// Returns cached per-file stats and truncation metadata for rendered headers and notices.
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
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn selection(&self) -> Option<&DiffSelectionSnapshot> {
        self.selection.as_ref()
    }
}

fn parse_diff_with_timing(doc: &DiffDocument) -> Vec<DiffFile> {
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
            files
        }
        Err(err) => {
            tracing::error!(
                revision,
                file_count,
                line_count,
                patch_line = err.line(),
                message = %err.message(),
                "failed to parse structured diff snapshot"
            );
            Vec::new()
        }
    }
}

fn make_diff_syntax_highlighter(
    palette: HarnPalette,
) -> impl Fn(&str, &str) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync + 'static {
    move |lang, text| highlight_code_4hue(Some(lang), text, &palette)
}
