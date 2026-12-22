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

    /// Returns a stable key identifying the active split configuration so resizable state resets
    /// cleanly whenever panel count changes.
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

    /// Records new panel widths from a resize event, clamped to safe bounds.
    pub(super) fn record_split_sizes(&mut self, sizes_px: &[f32]) {
        match (self.sidebar, self.diff) {
            (PanelVisibility::Visible, PanelVisibility::Visible) => {
                if let Some(&left) = sizes_px.first() {
                    self.sidebar_width_px = left.clamp(MIN_SIDEBAR_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX);
                }
                if let Some(&right) = sizes_px.get(2) {
                    self.diff_width_px = right.clamp(MIN_DIFF_WIDTH_PX, MAX_DIFF_WIDTH_PX);
                }
            }
            (PanelVisibility::Visible, PanelVisibility::Collapsed) => {
                if let Some(&left) = sizes_px.first() {
                    self.sidebar_width_px = left.clamp(MIN_SIDEBAR_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX);
                }
            }
            (PanelVisibility::Collapsed, PanelVisibility::Visible) => {
                if let Some(&right) = sizes_px.get(1) {
                    self.diff_width_px = right.clamp(MIN_DIFF_WIDTH_PX, MAX_DIFF_WIDTH_PX);
                }
            }
            (PanelVisibility::Collapsed, PanelVisibility::Collapsed) => {}
        }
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
        DEFAULT_DIFF_WIDTH_PX, DEFAULT_SIDEBAR_WIDTH_PX, MAX_DIFF_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX,
        MIN_DIFF_WIDTH_PX, MIN_SIDEBAR_WIDTH_PX, PaneId, PanelVisibility, WorkbenchLayout,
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
}
