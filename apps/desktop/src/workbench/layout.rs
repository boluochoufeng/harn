//! Workbench three-pane layout, sizing constraints, and deterministic keyboard focus return.

/// Default spatial sidebar width in logical pixels (matching Web `260px`).
pub(super) const DEFAULT_SIDEBAR_WIDTH_PX: f32 = 260.0;

/// Minimum allowed spatial sidebar width in logical pixels.
pub(super) const MIN_SIDEBAR_WIDTH_PX: f32 = 180.0;

/// Maximum allowed spatial sidebar width in logical pixels.
pub(super) const MAX_SIDEBAR_WIDTH_PX: f32 = 360.0;

/// Default right Diff inspector width in logical pixels.
pub(super) const DEFAULT_DIFF_WIDTH_PX: f32 = 448.0;

/// Minimum allowed right Diff inspector width in logical pixels.
pub(super) const MIN_DIFF_WIDTH_PX: f32 = 280.0;

/// Maximum allowed right Diff inspector width in logical pixels.
pub(super) const MAX_DIFF_WIDTH_PX: f32 = 760.0;

/// Minimum width preserved for the central conversation stage in logical pixels.
pub(super) const MIN_STAGE_WIDTH_PX: f32 = 440.0;

/// Horizontal allowance per visible resizable split divider handle in logical pixels.
const SPLIT_DIVIDER_CHROME_PX: f32 = 2.0;

/// Horizontal margin preserved beside an overlay Diff drawer on narrow windows so the scrim remains
/// clickable to dismiss the drawer.
const OVERLAY_SCRIM_MARGIN_PX: f32 = 40.0;

/// Adaptive presentation state of the right Diff inspector panel for the current viewport width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum DiffPresentation {
    /// Diff panel is closed.
    Hidden,
    /// Diff panel is docked in the horizontal split group with `effective_width_px` while keeping
    /// the central Stage at least [`MIN_STAGE_WIDTH_PX`].
    Docked {
        /// Clamped panel width rendered in the current frame without mutating user preference.
        effective_width_px: f32,
        /// Upper bound allowed by the current viewport budget (`<= MAX_DIFF_WIDTH_PX`).
        max_budget_px: f32,
    },
    /// Viewport cannot fit Stage + Diff side-by-side; Diff renders as a right-aligned overlay drawer
    /// without subtracting from the Stage reader width or overwriting docked width preference.
    Overlay {
        /// Drawer width clamped safely inside the current viewport.
        width_px: f32,
    },
}

impl DiffPresentation {
    /// Returns `true` when the Diff inspector is displayed as a floating overlay drawer.
    #[must_use]
    pub(super) const fn is_overlay(self) -> bool {
        matches!(self, Self::Overlay { .. })
    }

    /// Returns the docked width subtracted from the central Stage, or `0.0` when hidden/overlay.
    #[must_use]
    pub(super) const fn docked_width_px(self) -> f32 {
        match self {
            Self::Docked {
                effective_width_px, ..
            } => effective_width_px,
            Self::Hidden | Self::Overlay { .. } => 0.0,
        }
    }
}

/// Focusable regions of the desktop workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum PaneId {
    /// Left spatial sidebar containing projects and workspaces.
    Sidebar,
    /// Center conversation reading timeline.
    Stage,
    /// Center bottom message composer.
    Composer,
    /// Right resizable Diff inspector panel.
    Diff,
}

/// Visibility state of a collapsible workbench panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum PanelVisibility {
    /// Panel is expanded and rendered in the split group.
    Visible,
    /// Panel is collapsed out of the split group while retaining its last width.
    Collapsed,
}

impl PanelVisibility {
    /// Returns `true` when the panel is currently shown.
    #[must_use]
    pub(super) const fn is_visible(self) -> bool {
        matches!(self, Self::Visible)
    }

    /// Returns the toggled visibility state.
    #[must_use]
    pub(super) const fn toggled(self) -> Self {
        match self {
            Self::Visible => Self::Collapsed,
            Self::Collapsed => Self::Visible,
        }
    }
}

/// Pure, headless-testable state for the three-pane workbench layout and focus ownership.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct WorkbenchLayout {
    sidebar: PanelVisibility,
    diff: PanelVisibility,
    sidebar_width_px: f32,
    diff_width_px: f32,
    focused_pane: PaneId,
}

impl Default for WorkbenchLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkbenchLayout {
    /// Creates the default three-pane workbench layout with focus on [`PaneId::Composer`].
    #[must_use]
    pub(super) const fn new() -> Self {
        Self {
            sidebar: PanelVisibility::Visible,
            diff: PanelVisibility::Visible,
            sidebar_width_px: DEFAULT_SIDEBAR_WIDTH_PX,
            diff_width_px: DEFAULT_DIFF_WIDTH_PX,
            focused_pane: PaneId::Composer,
        }
    }

    /// Returns the current sidebar visibility.
    #[must_use]
    pub(super) const fn sidebar(&self) -> PanelVisibility {
        self.sidebar
    }

    /// Returns the current Diff panel visibility.
    #[must_use]
    pub(super) const fn diff(&self) -> PanelVisibility {
        self.diff
    }

    /// Returns the persisted sidebar width in logical pixels.
    #[must_use]
    pub(super) const fn sidebar_width_px(&self) -> f32 {
        self.sidebar_width_px
    }

    /// Returns the persisted Diff panel width in logical pixels.
    #[must_use]
    pub(super) const fn diff_width_px(&self) -> f32 {
        self.diff_width_px
    }

    /// Returns the pane that currently owns keyboard focus.
    #[must_use]
    pub(super) const fn focused_pane(&self) -> PaneId {
        self.focused_pane
    }

    /// Computes the adaptive Diff presentation (`Hidden`, `Docked`, or `Overlay`) for
    /// `viewport_width_px`, strictly protecting [`MIN_STAGE_WIDTH_PX`] without overwriting the
    /// user's preferred `diff_width_px`.
    #[must_use]
    pub(super) fn diff_presentation(&self, viewport_width_px: f32) -> DiffPresentation {
        if !self.diff.is_visible() {
            return DiffPresentation::Hidden;
        }
        let sidebar_px = if self.sidebar.is_visible() {
            self.sidebar_width_px
        } else {
            0.0
        };
        let dividers = if self.sidebar.is_visible() { 2.0 } else { 1.0 };
        let split_chrome = dividers * SPLIT_DIVIDER_CHROME_PX;
        let available = (viewport_width_px - sidebar_px - split_chrome).max(0.0);
        let dock_budget = available - MIN_STAGE_WIDTH_PX;
        if dock_budget < MIN_DIFF_WIDTH_PX {
            let max_overlay = (viewport_width_px - OVERLAY_SCRIM_MARGIN_PX)
                .clamp(MIN_DIFF_WIDTH_PX, MAX_DIFF_WIDTH_PX);
            let width_px = self.diff_width_px().clamp(MIN_DIFF_WIDTH_PX, max_overlay);
            DiffPresentation::Overlay { width_px }
        } else {
            let max_budget_px = MAX_DIFF_WIDTH_PX.min(dock_budget);
            let effective_width_px = self.diff_width_px().clamp(MIN_DIFF_WIDTH_PX, max_budget_px);
            DiffPresentation::Docked {
                effective_width_px,
                max_budget_px,
            }
        }
    }

    /// Returns a stable key identifying the active split configuration so resizable state resets
    /// cleanly whenever docked panel count changes (overlay drawers stay outside the split group).
    #[must_use]
    pub(super) const fn split_layout_key_for(
        &self,
        presentation: DiffPresentation,
    ) -> &'static str {
        let docked_diff = matches!(presentation, DiffPresentation::Docked { .. });
        match (self.sidebar, docked_diff) {
            (PanelVisibility::Visible, true) => "split-left-center-right",
            (PanelVisibility::Visible, false) => "split-left-center",
            (PanelVisibility::Collapsed, true) => "split-center-right",
            (PanelVisibility::Collapsed, false) => "split-center-only",
        }
    }

    /// Returns the split key assuming docked Diff whenever `self.diff` is visible.
    #[cfg(test)]
    #[must_use]
    pub(super) const fn split_layout_key(&self) -> &'static str {
        match (self.sidebar, self.diff) {
            (PanelVisibility::Visible, PanelVisibility::Visible) => "split-left-center-right",
            (PanelVisibility::Visible, PanelVisibility::Collapsed) => "split-left-center",
            (PanelVisibility::Collapsed, PanelVisibility::Visible) => "split-center-right",
            (PanelVisibility::Collapsed, PanelVisibility::Collapsed) => "split-center-only",
        }
    }

    /// Records the pane that received keyboard focus.
    pub(super) fn set_focused_pane(&mut self, pane: PaneId) {
        self.focused_pane = pane;
    }

    /// Opens the right Diff panel if collapsed, returning `true` when visibility changed.
    pub(super) fn open_diff(&mut self) -> bool {
        if self.diff.is_visible() {
            return false;
        }
        self.diff = PanelVisibility::Visible;
        true
    }

    /// Collapses the right Diff panel if visible, returning focus to [`PaneId::Composer`] when Diff
    /// held focus.
    #[must_use]
    pub(super) fn close_diff(&mut self) -> Option<PaneId> {
        if !self.diff.is_visible() {
            return None;
        }
        self.toggle_diff()
    }

    /// Toggles sidebar visibility.
    ///
    /// When collapsing the sidebar while it holds keyboard focus, focus returns deterministically
    /// to [`PaneId::Composer`] and that target pane is returned.
    #[must_use]
    pub(super) fn toggle_sidebar(&mut self) -> Option<PaneId> {
        self.sidebar = self.sidebar.toggled();
        if !self.sidebar.is_visible() && self.focused_pane == PaneId::Sidebar {
            self.focused_pane = PaneId::Composer;
            return Some(PaneId::Composer);
        }
        None
    }

    /// Toggles right Diff panel visibility.
    ///
    /// When collapsing the Diff panel while it holds keyboard focus, focus returns
    /// deterministically to [`PaneId::Composer`] and that target pane is returned.
    #[must_use]
    pub(super) fn toggle_diff(&mut self) -> Option<PaneId> {
        self.diff = self.diff.toggled();
        if !self.diff.is_visible() && self.focused_pane == PaneId::Diff {
            self.focused_pane = PaneId::Composer;
            return Some(PaneId::Composer);
        }
        None
    }

    /// Records new panel widths from a resize event for `presentation`, clamped to safe bounds.
    ///
    /// Preserves the user's preferred `diff_width_px` whenever Diff is rendered as an overlay OR
    /// temporarily clamped below preference by a narrow viewport budget.
    pub(super) fn record_split_sizes_for(
        &mut self,
        presentation: DiffPresentation,
        sizes_px: &[f32],
    ) {
        let docked_diff = match presentation {
            DiffPresentation::Docked {
                effective_width_px,
                max_budget_px,
            } => Some((effective_width_px, max_budget_px)),
            DiffPresentation::Hidden | DiffPresentation::Overlay { .. } => None,
        };
        match (self.sidebar, docked_diff) {
            (PanelVisibility::Visible, Some((effective_px, max_budget_px))) => {
                if let Some(&left) = sizes_px.first() {
                    self.sidebar_width_px = left.clamp(MIN_SIDEBAR_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX);
                }
                if let Some(&right) = sizes_px.get(2) {
                    let clamped_by_viewport =
                        self.diff_width_px > max_budget_px && (right - effective_px).abs() <= 1.0;
                    if !clamped_by_viewport {
                        self.diff_width_px = right.clamp(MIN_DIFF_WIDTH_PX, MAX_DIFF_WIDTH_PX);
                    }
                }
            }
            (PanelVisibility::Visible, None) => {
                if let Some(&left) = sizes_px.first() {
                    self.sidebar_width_px = left.clamp(MIN_SIDEBAR_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX);
                }
            }
            (PanelVisibility::Collapsed, Some((effective_px, max_budget_px))) => {
                if let Some(&right) = sizes_px.get(1) {
                    let clamped_by_viewport =
                        self.diff_width_px > max_budget_px && (right - effective_px).abs() <= 1.0;
                    if !clamped_by_viewport {
                        self.diff_width_px = right.clamp(MIN_DIFF_WIDTH_PX, MAX_DIFF_WIDTH_PX);
                    }
                }
            }
            (PanelVisibility::Collapsed, None) => {}
        }
    }

    /// Records new panel widths assuming docked Diff whenever `self.diff` is visible.
    #[cfg(test)]
    pub(super) fn record_split_sizes(&mut self, sizes_px: &[f32]) {
        let presentation = if self.diff.is_visible() {
            DiffPresentation::Docked {
                effective_width_px: self.diff_width_px,
                max_budget_px: MAX_DIFF_WIDTH_PX,
            }
        } else {
            DiffPresentation::Hidden
        };
        self.record_split_sizes_for(presentation, sizes_px);
    }

    /// Returns whether pressing Escape in the current pane should return focus to the composer.
    #[must_use]
    pub(super) const fn escape_returns_to_composer(&self) -> bool {
        matches!(self.focused_pane, PaneId::Sidebar | PaneId::Diff)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_DIFF_WIDTH_PX, DEFAULT_SIDEBAR_WIDTH_PX, DiffPresentation, MAX_DIFF_WIDTH_PX,
        MAX_SIDEBAR_WIDTH_PX, MIN_DIFF_WIDTH_PX, MIN_SIDEBAR_WIDTH_PX, MIN_STAGE_WIDTH_PX, PaneId,
        PanelVisibility, WorkbenchLayout,
    };

    #[test]
    fn collapsing_focused_sidebar_returns_focus_to_composer() {
        let mut layout = WorkbenchLayout::new();
        layout.set_focused_pane(PaneId::Sidebar);

        assert_eq!(layout.toggle_sidebar(), Some(PaneId::Composer));
        assert_eq!(layout.sidebar(), PanelVisibility::Collapsed);
        assert_eq!(layout.focused_pane(), PaneId::Composer);

        assert_eq!(layout.toggle_sidebar(), None);
        assert_eq!(layout.sidebar(), PanelVisibility::Visible);
    }

    #[test]
    fn collapsing_focused_diff_returns_focus_to_composer() {
        let mut layout = WorkbenchLayout::new();
        layout.set_focused_pane(PaneId::Diff);

        assert_eq!(layout.toggle_diff(), Some(PaneId::Composer));
        assert_eq!(layout.diff(), PanelVisibility::Collapsed);
        assert_eq!(layout.focused_pane(), PaneId::Composer);
    }

    #[test]
    fn collapsing_unfocused_panel_keeps_current_focus() {
        let mut layout = WorkbenchLayout::new();
        layout.set_focused_pane(PaneId::Stage);

        assert_eq!(layout.toggle_sidebar(), None);
        assert_eq!(layout.focused_pane(), PaneId::Stage);
        assert_eq!(layout.toggle_diff(), None);
        assert_eq!(layout.focused_pane(), PaneId::Stage);
    }

    #[test]
    fn split_sizes_are_clamped_and_preserved_across_collapse() {
        let mut layout = WorkbenchLayout::new();
        assert_eq!(layout.sidebar_width_px(), DEFAULT_SIDEBAR_WIDTH_PX);
        assert_eq!(layout.diff_width_px(), DEFAULT_DIFF_WIDTH_PX);

        layout.record_split_sizes(&[100.0, 600.0, 900.0]);
        assert_eq!(layout.sidebar_width_px(), MIN_SIDEBAR_WIDTH_PX);
        assert_eq!(layout.diff_width_px(), MAX_DIFF_WIDTH_PX);

        let _ = layout.toggle_sidebar();
        layout.record_split_sizes(&[700.0, 120.0]);
        assert_eq!(layout.sidebar_width_px(), MIN_SIDEBAR_WIDTH_PX);
        assert_eq!(layout.diff_width_px(), MIN_DIFF_WIDTH_PX);

        let _ = layout.toggle_sidebar();
        let _ = layout.toggle_diff();
        layout.record_split_sizes(&[500.0, 800.0]);
        assert_eq!(layout.sidebar_width_px(), MAX_SIDEBAR_WIDTH_PX);
        assert_eq!(layout.diff_width_px(), MIN_DIFF_WIDTH_PX);
    }

    #[test]
    fn split_layout_key_changes_with_every_visibility_combination() {
        let mut layout = WorkbenchLayout::new();
        let all_visible = layout.split_layout_key();
        let _ = layout.toggle_diff();
        let left_only = layout.split_layout_key();
        let _ = layout.toggle_sidebar();
        let center_only = layout.split_layout_key();
        let _ = layout.toggle_diff();
        let right_only = layout.split_layout_key();

        let keys = [all_visible, left_only, center_only, right_only];
        for (i, a) in keys.iter().enumerate() {
            for b in &keys[(i + 1)..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn narrow_820px_layout_switches_to_overlay_or_clamped_docked_without_losing_preference() {
        for preferred in [MIN_DIFF_WIDTH_PX, DEFAULT_DIFF_WIDTH_PX, MAX_DIFF_WIDTH_PX] {
            let mut layout = WorkbenchLayout::new();
            layout.record_split_sizes(&[DEFAULT_SIDEBAR_WIDTH_PX, 700.0, preferred]);
            assert_eq!(layout.diff_width_px(), preferred);

            // At 820px with sidebar visible (260px), dock budget is 820 - 260 - 4 - 440 = 116px < 280px -> Overlay.
            let narrow_with_sidebar = layout.diff_presentation(820.0);
            assert!(narrow_with_sidebar.is_overlay());
            assert_eq!(narrow_with_sidebar.docked_width_px(), 0.0);
            assert_eq!(
                layout.split_layout_key_for(narrow_with_sidebar),
                "split-left-center"
            );
            // Overlay resizes must not overwrite preferred diff width.
            layout.record_split_sizes_for(narrow_with_sidebar, &[250.0, 570.0]);
            assert_eq!(layout.diff_width_px(), preferred);

            // Collapsing sidebar at 820px yields budget 820 - 2 - 440 = 378px >= 280px -> Docked,
            // with Stage guaranteed >= MIN_STAGE_WIDTH_PX (440px).
            let _ = layout.toggle_sidebar();
            let narrow_no_sidebar = layout.diff_presentation(820.0);
            let DiffPresentation::Docked {
                effective_width_px,
                max_budget_px,
            } = narrow_no_sidebar
            else {
                panic!("expected Docked when sidebar is collapsed at 820px");
            };
            assert!(effective_width_px >= MIN_DIFF_WIDTH_PX);
            assert!(effective_width_px <= max_budget_px);
            assert!(820.0 - 2.0 - effective_width_px >= MIN_STAGE_WIDTH_PX - 0.01);

            // A viewport-clamped resize notification must preserve preferred width when widened.
            layout.record_split_sizes_for(
                narrow_no_sidebar,
                &[820.0 - effective_width_px, effective_width_px],
            );
            assert_eq!(layout.diff_width_px(), preferred);

            // Widening back to 1380px restores the user's original preferred width cleanly.
            let wide = layout.diff_presentation(1380.0);
            assert_eq!(wide.docked_width_px(), preferred);
        }
    }
}
