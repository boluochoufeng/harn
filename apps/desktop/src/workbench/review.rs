//! Coordinates live diffs, review writes, delivery recovery and read-only navigation.

mod annotations;
mod batch;
mod delivery;
mod notes;
mod writes;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::editor::OpenTarget;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{AnyElement, App, Context, Focusable as _, IntoElement as _, Task, Window};
use harn_protocol::{
    AnnotationId, AnnotationStatus, DiffAnnotation, DiffDetail, DiffScope, WorkspaceDiffParams,
    WorkspaceId,
};

use super::layout::{DiffPresentation, PaneId, PanelVisibility};
use super::{WorkbenchContent, WorkbenchView};
use crate::daemon::{Brief, Operation, ProjectionGen, SessionGen};
use crate::review::{
    ActiveTargetHighlight, CollapseAction, DiffDocument, DiffFileKey, DiffFileKind, DiffJumpTarget,
    DiffPanelChrome, DiffRevision, LiveReconcileState, NavIntentId, OpenIntent, PanelExposure,
    RequestPlan, RequestSeq, ReviewPanelAction, ReviewState, ReviewStore, SyncState,
    TargetBannerDisplay, TargetBannerKind, TargetResolution, TurnFilterDisplay, UnresolvedReason,
    format_diff_line_range, format_diff_scope_label, plan_background_refresh, plan_open,
    render_diff_panel, resolve_annotation_in_document, resolve_diff_target,
};
use crate::ui::HarnPalette;

/// Debounce window coalescing bursts of file-change and turn-completion invalidations into a
/// single workspace diff refresh.
const DIRTY_REFRESH_COALESCE: Duration = Duration::from_millis(80);

/// Header Diff statistics shared by `StageHeader` and `NewThreadCanvas` across Live and Fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DiffHeaderStats {
    /// Total added lines reported for the authoritative working-tree diff.
    pub(super) additions: usize,
    /// Total deleted lines reported for the authoritative working-tree diff.
    pub(super) deletions: usize,
    /// True when the aggregate workspace diff hit server size or file caps (lower bound).
    pub(super) is_truncated: bool,
    /// Count of open review notes cached for the workspace.
    pub(super) open_notes: usize,
}

/// Active precision jump target tracked until resolved, degraded, or explicitly dismissed.
#[derive(Debug, Clone)]
struct ActiveDiffTarget {
    target: DiffJumpTarget,
    resolution: TargetResolution,
    banner: TargetBannerDisplay,
}

/// Retains the inspector view without duplicating editor entities or note drafts.
pub(super) struct InspectorSnapshot {
    /// Determines whether returning should expose the saved inspector.
    pub(super) visibility: PanelVisibility,
    scope: DiffScope,
    turn_filter: Option<HashSet<String>>,
    target: Option<DiffJumpTarget>,
}

/// Live-mode Diff state embedded inside `WorkbenchContent::Live`.
pub(super) struct LiveReview {
    /// Retains scoped documents and workspace notes across navigation.
    pub(super) store: ReviewStore,
    /// Owns the single active inspector and its viewer subscription state.
    pub(super) view: ReviewState,
    writes: writes::Writes,
    batches: batch::Batches,
    delivery: delivery::Delivery,
    reanchor: Option<notes::ReanchorMode>,
    mounted: HashMap<AnnotationId, TargetResolution>,
    notice: HashMap<WorkspaceId, String>,
    detached_collapsed: bool,
    outside_collapsed: bool,
    active_workspace: Option<WorkspaceId>,
    active_scope: DiffScope,
    scope_menu_open: bool,
    turn_filter: Option<HashSet<String>>,
    active_target: Option<ActiveDiffTarget>,
    last_daemon_scope: (SessionGen, ProjectionGen),
    nav_intent_id: NavIntentId,
    in_flight: Option<RequestSeq>,
    fetch_error: Option<String>,
    pending_dirty_workspaces: HashSet<WorkspaceId>,
    dirty_refresh_task: Option<Task<()>>,
}

impl LiveReview {
    /// Creates an empty live review controller paired with a `DiffState` subscription.
    pub(super) fn new(
        palette: HarnPalette,
        cx: &mut Context<WorkbenchView>,
    ) -> (Box<Self>, gpui_kit::Subscription) {
        let (view, sub) = ReviewState::new(
            DiffDocument::empty(DiffRevision::initial()),
            palette,
            |this: &mut WorkbenchView| {
                let WorkbenchContent::Live { review, .. } = &mut this.content else {
                    unreachable!("live review subscription only fires on live views")
                };
                &mut review.view
            },
            cx,
        );
        (
            Box::new(Self {
                store: ReviewStore::new(),
                view,
                writes: Default::default(),
                batches: Default::default(),
                delivery: Default::default(),
                reanchor: None,
                mounted: HashMap::new(),
                notice: HashMap::new(),
                detached_collapsed: false,
                outside_collapsed: false,
                active_workspace: None,
                active_scope: DiffScope::WorkingTree,
                scope_menu_open: false,
                turn_filter: None,
                active_target: None,
                last_daemon_scope: (SessionGen::default(), ProjectionGen::default()),
                nav_intent_id: NavIntentId::default(),
                in_flight: None,
                fetch_error: None,
                pending_dirty_workspaces: HashSet::new(),
                dirty_refresh_task: None,
            }),
            sub,
        )
    }

    /// Ends transient review interactions without discarding any inline draft.
    pub(super) fn dismiss_controls(&mut self) {
        self.scope_menu_open = false;
        self.reanchor = None;
        self.delivery.cancel_confirmation();
    }

    fn close_scope_menu(&mut self) -> bool {
        let was_open = self.scope_menu_open;
        self.scope_menu_open = false;
        was_open
    }

    /// Reports whether the visible inspector is already fetching discovery data for this workspace.
    pub(super) fn fetching_working_tree(&self, ws: &WorkspaceId) -> bool {
        self.active_workspace.as_ref() == Some(ws)
            && self.active_scope == DiffScope::WorkingTree
            && self.in_flight.is_some()
    }

    /// Captures the logical inspector independently of the current viewport width.
    pub(super) fn snapshot(&self, visibility: PanelVisibility) -> InspectorSnapshot {
        InspectorSnapshot {
            visibility,
            scope: self.active_scope,
            turn_filter: self.turn_filter.clone(),
            target: self.active_target.as_ref().map(|t| t.target.clone()),
        }
    }

    fn begin_navigation(&mut self) {
        self.dismiss_controls();
        self.nav_intent_id = self.store.allocate_nav_intent();
        self.in_flight = None;
        self.fetch_error = None;
        self.clear_active_target();
    }

    fn set_target(
        &mut self,
        target: DiffJumpTarget,
        resolution: TargetResolution,
        base_ref: Option<&str>,
    ) {
        let banner = build_target_banner(&target, &resolution, base_ref);
        self.active_target = Some(ActiveDiffTarget {
            target,
            resolution,
            banner,
        });
    }

    fn reset_target(&mut self, resolution: TargetResolution) {
        self.view.set_target_highlight(None);
        if let Some(active) = self.active_target.take() {
            self.set_target(active.target, resolution, None);
        }
    }

    fn select_scope(&mut self, scope: DiffScope, cx: &mut App) {
        self.begin_navigation();
        self.persist_current_collapsed_keys();
        self.turn_filter = None;
        self.active_scope = scope;
        self.view.clear_for_resync(cx);
        self.mounted.clear();
        self.restore_collapsed_keys_for_active(cx);
    }

    fn clear_active_target(&mut self) {
        self.active_target = None;
        self.view.set_target_highlight(None);
    }

    fn persist_current_collapsed_keys(&mut self) {
        let Some(ws) = self.active_workspace.clone() else {
            return;
        };
        let scope = self.active_scope;
        let current_keys = self.view.collapsed_keys().clone();
        let previous_keys = self
            .store
            .collapsed_keys(&ws, scope)
            .cloned()
            .unwrap_or_default();
        for key in &current_keys {
            if !previous_keys.contains(key) {
                self.store
                    .set_file_collapsed(&ws, scope, key.clone(), CollapseAction::Collapse);
            }
        }
        for key in &previous_keys {
            if !current_keys.contains(key) {
                self.store
                    .set_file_collapsed(&ws, scope, key.clone(), CollapseAction::Expand);
            }
        }
    }

    fn restore_collapsed_keys_for_active(&mut self, cx: &mut App) {
        let keys = self
            .active_workspace
            .as_ref()
            .and_then(|ws| self.store.collapsed_keys(ws, self.active_scope))
            .cloned()
            .unwrap_or_default();
        self.view.set_context_collapsed_keys(keys, cx);
    }

    fn cached_full(&self) -> Option<&DiffDocument> {
        self.store
            .diff_cache(self.active_workspace.as_ref()?, self.active_scope)
            .filter(|cache| cache.detail == Some(DiffDetail::Full))
            .and_then(|cache| cache.document.as_ref())
    }

    fn apply_cached_full_to_view(&mut self, cx: &mut App) {
        let Some(doc) = self.cached_full() else {
            return;
        };
        let visible = match &self.turn_filter {
            Some(paths) => doc.filter_preserving_identities(paths),
            None => doc.clone(),
        };
        if self.view.document().meta.is_some() && visible.revision != self.view.document().revision
        {
            self.reanchor = None;
        }
        self.view.apply_document(visible, cx);
        self.project_notes();
    }

    fn enabled(&self) -> bool {
        self.store.is_synced()
    }

    fn notes(&self, ws: &WorkspaceId) -> &[DiffAnnotation] {
        self.store
            .annotation_cache(ws)
            .map_or(&[], |c| c.annotations.as_slice())
    }

    fn project_notes(&mut self) {
        self.mounted.clear();
        let Some(ws) = self.active_workspace.as_ref() else {
            return;
        };
        let doc = self.view.document();
        if doc.meta.is_none() || self.view.parse_error().is_some() || self.fetch_error.is_some() {
            return;
        }
        self.mounted = self
            .notes(ws)
            .iter()
            .filter(|a| a.status != AnnotationStatus::Detached && a.scope == self.active_scope)
            .filter_map(|a| {
                let r = resolve_annotation_in_document(doc, a);
                matches!(r, TargetResolution::Resolved { .. }).then(|| (a.id.clone(), r))
            })
            .collect();
    }

    fn reveal_file(&mut self, file_key: &DiffFileKey, cx: &mut App) {
        if self.turn_filter.is_some()
            && self.view.document().unique_index_by_key(file_key).is_none()
        {
            self.turn_filter = None;
            self.apply_cached_full_to_view(cx);
        }
    }
}

impl WorkbenchView {
    /// Prevents background questions from taking focus or handling review keystrokes.
    pub(super) fn review_owns_keys(&self) -> bool {
        self.layout.focused_pane() == PaneId::Diff || self.batch_visible() || self.diff_is_overlay()
    }

    /// Rebinds the inspector after a return without triggering annotation reconciliation.
    pub(super) fn restore_inspector(
        &mut self,
        snapshot: InspectorSnapshot,
        cx: &mut Context<Self>,
    ) {
        let _ = self.layout.close_diff();
        self.sync_review(cx);
        let synced = self.daemon.status().synced;
        let Some(review) = self.live_review_mut() else {
            return;
        };
        review.select_scope(snapshot.scope, cx);
        review.turn_filter = snapshot.turn_filter;
        review.apply_cached_full_to_view(cx);
        if let Some(target) = snapshot.target {
            review.set_target(
                target,
                if synced {
                    TargetResolution::Awaiting
                } else {
                    disconnected()
                },
                None,
            );
        }
        if snapshot.visibility.is_visible() {
            self.layout.open_diff();
            if synced {
                self.request_review(OpenIntent::ReadOnlyNavigate, cx);
            }
        }
    }

    /// Returns live review state if this workbench is running in Live mode.
    pub(super) fn live_review(&self) -> Option<&LiveReview> {
        match &self.content {
            WorkbenchContent::Live { review, .. } => Some(review),
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(_) => None,
        }
    }

    /// Returns mutable live review state if this workbench is running in Live mode.
    pub(super) fn live_review_mut(&mut self) -> Option<&mut LiveReview> {
        match &mut self.content {
            WorkbenchContent::Live { review, .. } => Some(review),
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(_) => None,
        }
    }

    /// Returns shared `ReviewState` across both Live and Fixture workbench modes.
    pub(super) fn review_state(&self) -> &ReviewState {
        match &self.content {
            WorkbenchContent::Live { review, .. } => &review.view,
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(f) => &f.review,
        }
    }

    /// Returns mutable shared `ReviewState` across both Live and Fixture workbench modes.
    pub(super) fn review_state_mut(&mut self) -> &mut ReviewState {
        match &mut self.content {
            WorkbenchContent::Live { review, .. } => &mut review.view,
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(f) => &mut f.review,
        }
    }

    /// Returns authoritative working-tree Diff stats for `StageHeader` and `NewThreadCanvas`.
    ///
    /// Never reads `AgainstBase` caches and never triggers unsolicited RPCs during render.
    pub(super) fn live_working_tree_header_stats(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Option<DiffHeaderStats> {
        let review = self.live_review()?;
        let open_notes = review.store.open_annotation_count(workspace_id);
        if let Some(Brief::Ready(summary)) = self.daemon.brief(workspace_id) {
            return Some(DiffHeaderStats {
                additions: usize::try_from(summary.total_additions).unwrap_or(usize::MAX),
                deletions: usize::try_from(summary.total_deletions).unwrap_or(usize::MAX),
                is_truncated: summary.is_truncated,
                open_notes,
            });
        }
        (open_notes > 0).then_some(DiffHeaderStats {
            additions: 0,
            deletions: 0,
            is_truncated: false,
            open_notes,
        })
    }

    /// Synchronizes live Diff caches, connection/resync boundaries, workspace switches, and
    /// sibling-thread diff invalidations.
    pub(super) fn sync_review(&mut self, cx: &mut Context<Self>) {
        let daemon_scope = self.daemon.scope();
        let synced = self.daemon.status().synced;
        let active_ws = self.daemon.status().navigation.active_workspace.clone();
        let diff_visible = self.layout.diff().is_visible();
        let dirty_workspaces = self.daemon.take_dirty_diff_workspaces();

        let Some(review) = self.live_review_mut() else {
            return;
        };
        let connection_changed =
            review.last_daemon_scope != daemon_scope || review.store.is_synced() != synced;
        if connection_changed {
            review.reanchor = None;
            review.delivery.reset_checks();
            review.batches.interrupt();
            review.interrupt_writes(daemon_scope.0);
            review.in_flight = None;
            review.fetch_error = None;
            review.dirty_refresh_task = None;
            review.pending_dirty_workspaces.clear();
            review.scope_menu_open = false;
            review.last_daemon_scope = daemon_scope;
            if synced {
                // Resync may start and finish within a single bridge batch.
                if review.store.is_synced() {
                    review.store.reset_for_projection();
                } else {
                    review.store.set_synced(SyncState::Synced);
                }
                review.reset_target(TargetResolution::Awaiting);
            } else {
                review.store.set_synced(SyncState::Unsynced);
                review.view.clear_transient(cx);
                review.reset_target(disconnected());
            }
        }

        let workspace_changed = review.active_workspace != active_ws;
        if workspace_changed {
            review.persist_current_collapsed_keys();
            review.begin_navigation();
            review.batches.visible = false;
            review.active_workspace = active_ws;
            review.active_scope = DiffScope::WorkingTree;
            review.turn_filter = None;
        }
        if workspace_changed || (connection_changed && synced) {
            review.view.clear_for_resync(cx);
            review.mounted.clear();
            if workspace_changed {
                review.restore_collapsed_keys_for_active(cx);
            }
        }
        if !synced
            && (workspace_changed || connection_changed)
            && review.view.document().meta.is_none()
        {
            review.apply_cached_full_to_view(cx);
        }

        for ws in dirty_workspaces {
            review.store.mark_workspace_dirty(&ws);
            review.pending_dirty_workspaces.insert(ws);
        }
        let schedule_dirty = synced
            && !review.pending_dirty_workspaces.is_empty()
            && review.dirty_refresh_task.is_none();
        if (connection_changed || workspace_changed) && synced && diff_visible {
            if review.active_target.is_some()
                || review
                    .active_workspace
                    .as_ref()
                    .is_some_and(|ws| review.writing(ws))
            {
                self.request_review(OpenIntent::ReadOnlyNavigate, cx);
            } else {
                self.apply_review_plan(plan_background_refresh(PanelExposure::Visible), cx);
            }
        }
        if connection_changed && synced {
            self.resume_annotation_recovery(cx);
        }
        if schedule_dirty {
            self.schedule_dirty_diff_refresh(cx);
        }
    }

    fn schedule_dirty_diff_refresh(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DIRTY_REFRESH_COALESCE).await;
            let _ = this.update(cx, |view, cx| {
                view.flush_dirty_diff_refreshes(cx);
            });
        });
        if let Some(review) = self.live_review_mut() {
            review.dirty_refresh_task = Some(task);
        }
    }

    fn flush_dirty_diff_refreshes(&mut self, cx: &mut Context<Self>) {
        let synced = self.daemon.status().synced;
        let diff_visible = self.layout.diff().is_visible();
        let (workspaces, active_ws, active_scope) = {
            let Some(review) = self.live_review_mut() else {
                return;
            };
            review.dirty_refresh_task = None;
            let workspaces: Vec<WorkspaceId> = review.pending_dirty_workspaces.drain().collect();
            (
                workspaces,
                review.active_workspace.clone(),
                review.active_scope,
            )
        };
        if !synced {
            return;
        }
        for ws in workspaces {
            let is_active_visible = diff_visible && active_ws.as_ref() == Some(&ws);
            let exposure = if is_active_visible {
                PanelExposure::Visible
            } else {
                PanelExposure::Hidden
            };
            let plan = plan_background_refresh(exposure);
            let owner = ws.clone();
            match plan.diff {
                Some(DiffDetail::Full) => {
                    self.request_workspace_diff(DiffDetail::Full, cx);
                    if active_scope == DiffScope::AgainstBase && self.daemon.brief(&ws).is_some() {
                        self.daemon.refresh_brief_in_background(ws, cx);
                    }
                }
                Some(DiffDetail::Summary) => {
                    self.daemon.refresh_brief_in_background(ws, cx);
                }
                _ => {}
            }
            if let Some(mode) = plan.annotations {
                self.list_annotations(owner, mode, cx);
            }
        }
    }

    /// Opens or restores the inspector and routes all explicit entry points through the planner.
    pub(super) fn open_live_diff_with_intent(
        &mut self,
        intent: OpenIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live_review().is_none() {
            return;
        }
        self.quota_popover_open = false;
        self.cancel_restore();
        let opened = self.layout.open_diff();
        if opened
            && self
                .layout
                .diff_presentation(f32::from(window.viewport_size().width))
                .is_overlay()
        {
            self.enter_diff_overlay(window, cx);
        }
        self.layout.set_focused_pane(PaneId::Diff);
        window.focus(&self.review_state().diff_state().focus_handle(cx), cx);
        self.request_review(intent, cx);
        cx.notify();
    }

    fn request_review(&mut self, intent: OpenIntent, cx: &mut Context<Self>) {
        let Some(review) = self.live_review() else {
            return;
        };
        let plan = plan_open(
            intent,
            if review
                .active_workspace
                .as_ref()
                .and_then(|ws| review.store.annotation_cache(ws))
                .is_some_and(|c| c.live_reconciled)
            {
                LiveReconcileState::Reconciled
            } else {
                LiveReconcileState::Pending
            },
        );
        self.apply_review_plan(plan, cx);
    }

    fn apply_review_plan(&mut self, plan: RequestPlan, cx: &mut Context<Self>) {
        let owner = self.live_review().and_then(|r| r.active_workspace.clone());
        if let Some(detail) = plan.diff {
            self.request_workspace_diff(detail, cx);
        }
        if let (Some(ws), Some(mode)) = (owner, plan.annotations) {
            self.list_annotations(ws, mode, cx);
        }
    }

    /// Opens the live Diff panel in `WorkingTree` scope filtered to a single turn's touched files
    /// (`ReportedEdits` `Review ↗`), keeping global `+add -del` stats intact.
    pub(super) fn open_turn_review_diff(
        &mut self,
        workspace_id: WorkspaceId,
        paths: HashSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.daemon.status().navigation.active_workspace.as_ref() != Some(&workspace_id) {
            return;
        }
        self.begin_inspector_navigation(cx);
        let Some(review) = self.live_review_mut() else {
            return;
        };
        if review.active_scope != DiffScope::WorkingTree {
            review.select_scope(DiffScope::WorkingTree, cx);
        } else {
            review.begin_navigation();
        }
        review.turn_filter = Some(paths);
        review.apply_cached_full_to_view(cx);
        self.open_live_diff_with_intent(OpenIntent::ReadOnlyNavigate, window, cx);
    }

    /// Requests a fresh snapshot before locating historical code in the current scope.
    pub(super) fn navigate_live_diff_target(
        &mut self,
        target: DiffJumpTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.daemon.status().navigation.active_workspace.as_ref() != Some(target.workspace_id())
        {
            return;
        }
        let synced = self.daemon.status().synced;
        self.begin_inspector_navigation(cx);
        let base_ref = self.active_workspace_base_ref(target.workspace_id());
        let Some(review) = self.live_review_mut() else {
            return;
        };
        review.begin_navigation();
        review.view.clear_transient(cx);
        let resolution = if synced {
            TargetResolution::Awaiting
        } else {
            disconnected()
        };
        review.set_target(target, resolution, base_ref.as_deref());
        self.open_live_diff_with_intent(OpenIntent::ReadOnlyNavigate, window, cx);
    }

    fn editor_file_target(
        &self,
        revision: DiffRevision,
        key: &DiffFileKey,
        line: Option<u32>,
    ) -> Option<OpenTarget> {
        let status = self.daemon.status();
        let workspace = status.navigation.active_workspace.as_ref()?;
        let review = self.live_review()?;
        let document = review.view.document();
        if review.active_workspace.as_ref() != Some(workspace)
            || &document.meta.as_ref()?.workspace_id != workspace
            || document.revision != revision
        {
            return None;
        }
        let index = document.unique_index_by_key(key)?;
        let file = &document.files[index];
        if document.viewer_identity(index)?.ambiguous_key || file.status == DiffFileKind::Deleted {
            return None;
        }
        let rel_path = file.new_path.as_deref()?;
        let checkout = status.catalog.as_ref()?.workspace(workspace)?;
        Some(OpenTarget::File {
            workspace_root: checkout.path.as_str().into(),
            rel_path: rel_path.to_owned(),
            line,
        })
    }

    /// Dispatches actions from the live Diff inspector and its inline cards.
    pub(super) fn handle_live_review_action(
        &mut self,
        action: ReviewPanelAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(&self.content, WorkbenchContent::Live { .. }) {
            return;
        }
        match action {
            ReviewPanelAction::OpenInEditor {
                revision,
                file_key,
                line,
            } => {
                if !self.can_navigate(window, cx) {
                    return;
                }
                if let Some(target) = self.editor_file_target(revision, &file_key, line) {
                    self.open_in_editor(target, window, cx);
                } else {
                    window.push_notification("This diff file is no longer available to open.", cx);
                }
            }
            ReviewPanelAction::Close => self.toggle_diff(window, cx),
            ReviewPanelAction::Refresh => {
                if !self.daemon.status().synced {
                    return;
                }
                self.request_review(OpenIntent::Review, cx);
                cx.notify();
            }
            ReviewPanelAction::ToggleScopeMenu => {
                if let Some(review) = self.live_review_mut() {
                    review.scope_menu_open = !review.scope_menu_open;
                }
                cx.notify();
            }
            ReviewPanelAction::SelectScope(next_scope) => {
                let Some(review) = self.live_review_mut() else {
                    return;
                };
                review.scope_menu_open = false;
                if review.active_scope != next_scope {
                    review.select_scope(next_scope, cx);
                    self.request_review(OpenIntent::ReadOnlyNavigate, cx);
                }
                cx.notify();
            }
            ReviewPanelAction::ClearTurnFilter => {
                if let Some(review) = self.live_review_mut() {
                    review.turn_filter = None;
                    review.apply_cached_full_to_view(cx);
                }
                cx.notify();
            }
            ReviewPanelAction::DismissTargetBanner => {
                if let Some(review) = self.live_review_mut() {
                    review.clear_active_target();
                }
                cx.notify();
            }
            ReviewPanelAction::SwitchTargetScope(target_scope) => {
                let Some(review) = self.live_review_mut() else {
                    return;
                };
                if review
                    .active_target
                    .as_ref()
                    .is_some_and(|active| active.target.scope() == target_scope)
                    && let Some(active) = review.active_target.take()
                {
                    review.select_scope(target_scope, cx);
                    review.set_target(active.target, TargetResolution::Awaiting, None);
                    self.open_live_diff_with_intent(OpenIntent::ReadOnlyNavigate, window, cx);
                }
            }
            ReviewPanelAction::ViewTargetCurrentFile => {
                if let Some(review) = self.live_review_mut() {
                    let fallback =
                        review
                            .active_target
                            .as_ref()
                            .and_then(|active| match &active.resolution {
                                TargetResolution::Unresolved { reason, .. } => {
                                    reason.fallback_file_key().cloned()
                                }
                                _ => None,
                            });
                    if let Some(file_key) = fallback {
                        review.reveal_file(&file_key, cx);
                        review.view.set_target_highlight(None);
                        let _ = review.view.scroll_to_file_header(&file_key, cx);
                    }
                }
                cx.notify();
            }
            ReviewPanelAction::AddAnnotation(range) => self.add_note(&range, window, cx),
            ReviewPanelAction::InlineCard(action) => self.live_card(action, window, cx),
        }
    }

    fn request_workspace_diff(&mut self, detail: DiffDetail, cx: &mut Context<Self>) {
        if !self.daemon.status().synced {
            return;
        }
        let daemon_scope = self.daemon.scope();
        let Some(review) = self.live_review_mut() else {
            return;
        };
        let Some(workspace_id) = review.active_workspace.clone() else {
            return;
        };
        let scope = review.active_scope;
        let token = review.store.context_token();
        let intent = review.nav_intent_id;
        let seq = review.store.allocate_request_seq();
        if scope == DiffScope::WorkingTree {
            review.pending_dirty_workspaces.remove(&workspace_id);
        }
        review.in_flight = Some(seq);
        review.fetch_error = None;
        review.reset_target(TargetResolution::Awaiting);
        let params = WorkspaceDiffParams {
            workspace_id: workspace_id.clone(),
            scope,
            detail,
        };
        let Some((_, rx)) = self
            .daemon
            .request(Operation::Query, move |handle| async move {
                handle.workspace_diff(&params).await
            })
        else {
            if let Some(review) = self.live_review_mut() {
                review.in_flight = None;
                review.record_diff_fetch_error("Diff request unavailable.".into());
            }
            return;
        };

        cx.spawn(async move |this, cx| {
            let fetched = rx.await;
            let _ = this.update(cx, |view, cx| {
                if view.daemon.scope() != daemon_scope
                    || !view.daemon.status().synced
                    || view.daemon.status().navigation.active_workspace.as_ref()
                        != Some(&workspace_id)
                {
                    return;
                }
                let Some(review) = view.live_review_mut() else {
                    return;
                };
                // The inspector has one current request. Superseded errors and successes must
                // both be discarded before touching either the viewer or shared discovery.
                if review.store.context_token() != token
                    || review.nav_intent_id != intent
                    || review.in_flight != Some(seq)
                    || review.active_scope != scope
                {
                    return;
                }
                review.in_flight = None;
                match fetched {
                    Ok(Ok(result))
                        if result.workspace_id == workspace_id
                            && result.scope == scope
                            && result.detail == detail =>
                    {
                        if review
                            .store
                            .apply_diff_response(token, seq, detail, &result)
                        {
                            review.apply_cached_full_to_view(cx);
                            if let Some(active) = review.active_target.take() {
                                review.resolve_and_apply_target(
                                    active.target,
                                    Some(&result.base_ref),
                                    cx,
                                );
                            }
                            if scope == DiffScope::WorkingTree {
                                view.daemon.sync_brief_from_working_tree(result);
                            }
                        }
                    }
                    Ok(Ok(_)) => review
                        .record_diff_fetch_error("Unexpected diff response from daemon.".into()),
                    Ok(Err(err)) => review.record_diff_fetch_error(err.to_string()),
                    Err(_) => review.record_diff_fetch_error("Diff request interrupted.".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn active_workspace_base_ref(&self, workspace_id: &WorkspaceId) -> Option<String> {
        if let Some(review) = self.live_review() {
            for scope in [DiffScope::AgainstBase, DiffScope::WorkingTree] {
                if let Some(meta) = review
                    .store
                    .diff_cache(workspace_id, scope)
                    .and_then(|c| c.document.as_ref())
                    .and_then(|doc| doc.meta.as_ref())
                    && !meta.base_ref.is_empty()
                {
                    return Some(meta.base_ref.clone());
                }
            }
        }
        if let Some(Brief::Ready(summary)) = self.daemon.brief(workspace_id)
            && !summary.base_ref.is_empty()
        {
            return Some(summary.base_ref.clone());
        }
        let catalog = self.daemon.status().catalog.as_ref()?;
        let ws = catalog.workspace(workspace_id)?;
        if !ws.base_ref.is_empty() {
            return Some(ws.base_ref.clone());
        }
        let project = catalog.projects.iter().find(|p| p.id == ws.project_id)?;
        (!project.default_base_ref.is_empty()).then(|| project.default_base_ref.clone())
    }

    /// Renders the live Diff inspector panel (docked or overlay).
    pub(super) fn render_live_diff(
        &self,
        presentation: DiffPresentation,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(review) = self.live_review() else {
            return gpui_kit::div().into_any_element();
        };
        let status = self.daemon.status();
        let synced = status.synced;
        let active_ws = review.active_workspace.as_ref();
        let active_scope = review.active_scope;
        let base_ref = active_ws.and_then(|ws| self.active_workspace_base_ref(ws));
        let is_loading = review.in_flight.is_some();
        let load_error = review.fetch_error.as_deref();

        let full_doc = review.cached_full();
        let unavailable = !synced && full_doc.is_none();
        let is_truncated = full_doc.is_some_and(DiffDocument::is_truncated);
        let turn_filter = review
            .turn_filter
            .as_ref()
            .filter(|_| !unavailable)
            .map(|_| TurnFilterDisplay {
                label: "Turn files",
                matched_files: review.view.document().files.len(),
                total_files: full_doc.map_or(0, |d| d.files.len()),
            });
        let empty_copy = match active_scope {
            _ if unavailable => "Diff is unavailable offline.".to_owned(),
            DiffScope::WorkingTree => "No local changes in Working tree.".to_owned(),
            DiffScope::AgainstBase => match base_ref.as_deref() {
                Some(base) => format!("No changes against {base}."),
                None => "No changes against base.".to_owned(),
            },
            _ => "No changes.".to_owned(),
        };
        let chrome = DiffPanelChrome {
            can_open_in_editor: active_ws.is_some(),
            active_scope,
            base_ref: base_ref.as_deref(),
            scope_interactive: active_ws.is_some() && synced,
            scope_menu_open: review.scope_menu_open,
            is_truncated,
            is_loading,
            is_disconnected: !synced,
            no_workspace: active_ws.is_none(),
            load_error,
            empty_message: active_ws.is_some().then_some(empty_copy.as_str()),
            turn_filter,
            target_banner: review.active_target.as_ref().map(|t| &t.banner),
            can_add_annotations: review.enabled()
                && review.reanchor.is_none()
                && full_doc.is_some(),
            is_overlay: presentation.is_overlay(),
        };
        render_diff_panel(
            &review.view,
            &chrome,
            Some(self.annotation_panel(review, base_ref.as_deref(), palette, cx)),
            palette,
            self.fonts.mono.clone(),
            Self::handle_live_review_action,
            cx,
        )
        .into_any_element()
    }
}

impl LiveReview {
    fn record_diff_fetch_error(&mut self, message: String) {
        self.mounted.clear();
        self.fetch_error = Some(message.clone());
        self.reset_target(TargetResolution::Unresolved {
            reason: UnresolvedReason::FetchFailed {
                message: message.clone(),
            },
            message: format!("Unable to load diff for target: {message}"),
        });
    }

    fn resolve_and_apply_target(
        &mut self,
        target: DiffJumpTarget,
        base_ref: Option<&str>,
        cx: &mut App,
    ) {
        let Some(ws) = self.active_workspace.clone() else {
            return;
        };
        let Some(full_doc) = self
            .store
            .diff_cache(&ws, self.active_scope)
            .filter(|c| c.detail == Some(DiffDetail::Full))
            .and_then(|c| c.document.as_ref())
        else {
            return;
        };

        match &target {
            DiffJumpTarget::Line(line_target) => {
                let resolution = resolve_diff_target(full_doc, line_target);
                match &resolution {
                    TargetResolution::Resolved {
                        file_key,
                        viewer_path,
                        side,
                        start_line,
                        end_line,
                        ..
                    } => {
                        self.reveal_file(file_key, cx);
                        self.view.set_target_highlight(Some(ActiveTargetHighlight {
                            viewer_path: viewer_path.clone(),
                            side: *side,
                            start_line: *start_line,
                            end_line: *end_line,
                        }));
                        let _ =
                            self.view
                                .scroll_to_line_and_sync(viewer_path, *side, *start_line, cx);
                    }
                    TargetResolution::Unresolved { .. } | TargetResolution::Awaiting => {
                        self.view.set_target_highlight(None);
                    }
                }
                self.set_target(target, resolution, base_ref);
            }
            DiffJumpTarget::File {
                scope,
                file_path,
                alternate_file_path,
                ..
            } => {
                self.view.set_target_highlight(None);
                if self.active_scope != *scope {
                    let fallback = unique_file_key_for_paths(
                        full_doc,
                        file_path,
                        alternate_file_path.as_deref(),
                    );
                    let resolution = TargetResolution::Unresolved {
                        reason: UnresolvedReason::ScopeMismatch {
                            target_scope: *scope,
                            active_scope: self.active_scope,
                            fallback_file_key: fallback,
                        },
                        message: format!(
                            "File ({file_path}) was opened from {}, while Diff is showing {}.",
                            format_diff_scope_label(*scope, base_ref),
                            format_diff_scope_label(self.active_scope, base_ref),
                        ),
                    };
                    self.set_target(target, resolution, base_ref);
                    return;
                }
                let matches =
                    matching_file_keys(full_doc, file_path, alternate_file_path.as_deref());
                match matches.as_slice() {
                    [only] => {
                        self.reveal_file(only, cx);
                        let _ = self.view.scroll_to_file_header(only, cx);
                        self.active_target = None;
                    }
                    [] => {
                        let global_truncated = full_doc.is_truncated();
                        let reason = if global_truncated {
                            UnresolvedReason::NotInDiff {
                                global_truncated: true,
                                fallback_file_key: None,
                            }
                        } else {
                            UnresolvedReason::FileMissing {
                                fallback_file_key: None,
                            }
                        };
                        let message = if global_truncated {
                            format!("{file_path} is not present in the truncated diff snapshot.")
                        } else {
                            format!("{file_path} has no current changes in this diff.")
                        };
                        let resolution = TargetResolution::Unresolved { reason, message };
                        self.set_target(target, resolution, base_ref);
                    }
                    many => {
                        let resolution = TargetResolution::Unresolved {
                            reason: UnresolvedReason::Ambiguous {
                                candidate_count: many.len(),
                                fallback_file_key: None,
                            },
                            message: format!(
                                "Multiple diff entries ({}) match {file_path}; select the intended file manually.",
                                many.len()
                            ),
                        };
                        self.set_target(target, resolution, base_ref);
                    }
                }
            }
        }
    }
}

fn disconnected() -> TargetResolution {
    TargetResolution::Unresolved {
        reason: UnresolvedReason::Disconnected,
        message: "Offline · reconnect to locate and verify target lines.".into(),
    }
}

fn matching_file_keys(
    doc: &DiffDocument,
    file_path: &str,
    alternate: Option<&str>,
) -> Vec<DiffFileKey> {
    let mut exact = Vec::new();
    for (file, identity) in doc.files.iter().zip(doc.viewer_identities()) {
        if file.new_path.as_deref() == Some(file_path)
            || file.old_path.as_deref() == Some(file_path)
        {
            exact.push(identity.file_key.clone());
        }
    }
    if !exact.is_empty() {
        return exact;
    }
    if let Some(alt) = alternate {
        for (file, identity) in doc.files.iter().zip(doc.viewer_identities()) {
            if file.new_path.as_deref() == Some(alt) || file.old_path.as_deref() == Some(alt) {
                exact.push(identity.file_key.clone());
            }
        }
    }
    exact
}

fn unique_file_key_for_paths(
    doc: &DiffDocument,
    file_path: &str,
    alternate: Option<&str>,
) -> Option<DiffFileKey> {
    let mut keys = matching_file_keys(doc, file_path, alternate);
    if keys.len() == 1 { keys.pop() } else { None }
}

fn build_target_banner(
    target: &DiffJumpTarget,
    resolution: &TargetResolution,
    base_ref: Option<&str>,
) -> TargetBannerDisplay {
    let (snippet_side, target_lines, historical_note) = match target {
        DiffJumpTarget::Line(line) => (
            Some(line.side),
            line.evidence
                .as_ref()
                .map(|ev| ev.target_lines.clone())
                .unwrap_or_default(),
            line.historical_note.clone(),
        ),
        DiffJumpTarget::File { .. } => (None, Vec::new(), None),
    };
    let label = match target {
        DiffJumpTarget::Line(line) => format!(
            "{} {}",
            line.file_path,
            format_diff_line_range(line.side, line.start_line, line.end_line)
        ),
        DiffJumpTarget::File { file_path, .. } => file_path.clone(),
    };

    match resolution {
        TargetResolution::Awaiting => TargetBannerDisplay {
            kind: TargetBannerKind::Awaiting,
            title: "Locating target".to_owned(),
            message: format!("Checking {label} against the current diff…"),
            snippet_side,
            target_lines,
            historical_note,
            switch_scope: None,
            can_view_current_file: false,
        },
        TargetResolution::Resolved {
            anchor_path,
            side,
            start_line,
            end_line,
            relocated,
            ..
        } => {
            let resolved_range = format_diff_line_range(*side, *start_line, *end_line);
            let title = if *relocated {
                "Relocated".to_owned()
            } else {
                "Target located".to_owned()
            };
            let message = if *relocated {
                format!("{anchor_path} shifted to {resolved_range}.")
            } else {
                format!("{anchor_path} {resolved_range}")
            };
            TargetBannerDisplay {
                kind: TargetBannerKind::Resolved {
                    relocated: *relocated,
                },
                title,
                message,
                snippet_side: None,
                target_lines: Vec::new(),
                historical_note: None,
                switch_scope: None,
                can_view_current_file: false,
            }
        }
        TargetResolution::Unresolved { reason, message } => {
            let switch_scope = match reason {
                UnresolvedReason::ScopeMismatch { target_scope, .. } => Some((
                    *target_scope,
                    format!(
                        "Switch to {}",
                        format_diff_scope_label(*target_scope, base_ref)
                    ),
                )),
                _ => None,
            };
            let title = match reason {
                UnresolvedReason::Disconnected => "Offline".to_owned(),
                UnresolvedReason::FetchFailed { .. } => "Diff load failed".to_owned(),
                UnresolvedReason::ScopeMismatch { .. } => "Different diff scope".to_owned(),
                UnresolvedReason::FileMissing { .. } | UnresolvedReason::NotInDiff { .. } => {
                    "File not in current diff".to_owned()
                }
                UnresolvedReason::Binary { .. } => "Binary diff".to_owned(),
                UnresolvedReason::Truncated { .. } => "Truncated diff".to_owned(),
                UnresolvedReason::ContentChanged { .. } => "Target lines changed".to_owned(),
                UnresolvedReason::Ambiguous { .. } => "Ambiguous match".to_owned(),
                UnresolvedReason::NoContentEvidence { .. } => "File-level target only".to_owned(),
            };
            TargetBannerDisplay {
                kind: TargetBannerKind::Unresolved,
                title,
                message: message.clone(),
                snippet_side,
                target_lines,
                historical_note,
                switch_scope,
                can_view_current_file: reason.fallback_file_key().is_some(),
            }
        }
    }
}
