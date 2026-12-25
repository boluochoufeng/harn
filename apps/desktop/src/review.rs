//! Structured Diff domain model, target resolution, review store, and inline inspector UI.

mod captured_patch;
mod cards;
mod model;
mod panel;
mod state;
mod store;
mod target;

pub(crate) use captured_patch::{
    CapturedLineJumpSpec, CapturedPatchLine, normalize_workspace_relative_path,
    parse_captured_patch,
};
pub(crate) use cards::{InlineCardAction, InlineCardSnapshot, InlineEditorKey};
pub(crate) use model::{
    AddAnnotationCheck, DiffAnchorSide, DiffDocument, DiffFileKey, DiffFileKind, DiffRevision,
    ResolvedAnnotationAnchor, resolve_add_annotation_range, resolve_selection_snapshot,
};
#[cfg(any(debug_assertions, test))]
pub(crate) use model::{DiffFileData, DiffHunkData, DiffLineData, DiffLineKind};
#[cfg(test)]
pub(crate) use model::{
    DiffSelectionKind, DiffSelectionSnapshot, INLINE_DIFF_MAX_LINES, SelectionEligibility,
    SelectionIneligibleReason,
};
pub(crate) use panel::{
    AnnotationPanel, DiffPanelChrome, ReviewPanelAction, TargetBannerDisplay, TargetBannerKind,
    TurnFilterDisplay, render_diff_panel,
};
#[cfg(test)]
pub(crate) use state::InlineNoteRecord;
pub(crate) use state::{ActiveTargetHighlight, ReviewState};
pub(crate) use store::{
    CollapseAction, EditDraftState, EditVersion, LiveReconcileState, NavIntentId, OpenIntent,
    PanelExposure, RequestPlan, RequestSeq, ReviewStore, SubmitGen, SyncState,
    plan_background_refresh, plan_detached_recovery, plan_open,
};
pub(crate) use target::{
    DiffJumpTarget, DiffLineTarget, TargetResolution, UnresolvedReason, format_diff_line_range,
    format_diff_scope_label, resolve_annotation_in_document, resolve_diff_target,
};
