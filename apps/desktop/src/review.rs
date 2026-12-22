//! Structured Diff domain model, virtualized inspector state, and review panel presentation.

mod model;
mod panel;
mod state;

#[cfg(test)]
pub(crate) use model::{
    DiffAnchorSide, DiffSelectionKind, DiffSelectionSnapshot, INLINE_DIFF_MAX_LINES,
    resolve_selection_snapshot,
};
pub(crate) use model::{
    DiffDocument, DiffFileData, DiffFileKind, DiffHunkData, DiffLineData, DiffLineKind,
    DiffRevision,
};
pub(crate) use panel::{ReviewPanelAction, render_diff_panel};
pub(crate) use state::ReviewState;
