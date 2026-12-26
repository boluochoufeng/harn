//! Left spatial sidebar mirroring Harn Web's `SpatialSidebar` and `QuotaHud`.

use gpui_kit::AnyElement;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, WindowControlArea,
    div, px,
};

use super::{WorkbenchContent, WorkbenchView};
use crate::daemon::DaemonConnectionState;
#[cfg(any(debug_assertions, test))]
use crate::fixtures::{SampleWorkspace, SampleWorkspaceKind};
use crate::ui::{
    HarnAppearance, HarnPalette, PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, ThreadBadgeState,
    icon_action_button, render_status_glyph,
};

/// Visual cap on nested child worktree indentation inside the 260px sidebar.
pub(super) const MAX_VISUAL_TREE_DEPTH: usize = 4;
/// Base left padding (px) for top-level workspaces so they visually sit beneath project titles.
const WORKSPACE_BASE_INDENT_PX: f32 = 20.;
/// Additional left indent (px) per nested child worktree depth level.
const WORKSPACE_DEPTH_STEP_PX: f32 = 14.;
/// Horizontal offset (px) from a parent workspace's left padding to the center of its 12px icon.
const WORKSPACE_CONNECTOR_ICON_CENTER_PX: f32 = 5.;
/// Vertical top outset (px) of a child L-connector so it joins the row above without a gap.
const WORKSPACE_CONNECTOR_TOP_PX: f32 = -4.;
/// Connector height (px) for single-line rows so its arm lands on the 12px icon center (`y = 15px`).
const WORKSPACE_CONNECTOR_SINGLE_HEIGHT_PX: f32 = 19.;
/// Connector height (px) for two-line rows (`6px` padding + `3px` icon offset + `6px` half-icon = `15px`).
const WORKSPACE_CONNECTOR_MULTILINE_HEIGHT_PX: f32 = 19.;

/// Classifies how a sidebar workspace row displays its icon and optional `root` badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceRowKind {
    /// Protected Git repository root checked out directly in the project directory.
    RootGit,
    /// Protected non-Git directory registered directly as a project.
    RootFolder,
    /// Isolated linked worktree checkout.
    Worktree,
}

impl WorkspaceRowKind {
    /// Classifies a live workspace row from its persisted VCS backing kind.
    pub(super) fn from_vcs_kind(vcs_kind: harn_protocol::VcsKind) -> Self {
        if vcs_kind.is_plain_directory() {
            Self::RootFolder
        } else if vcs_kind.is_project_folder() {
            Self::RootGit
        } else {
            Self::Worktree
        }
    }

    /// Returns whether this row represents the protected project root.
    pub(super) const fn is_root(self) -> bool {
        matches!(self, Self::RootGit | Self::RootFolder)
    }
}

/// Supplies a 2-level spatial sidebar workspace row independently of its data source.
pub(super) struct WorkspaceRow<'a> {
    /// Identifies the workspace across redraws.
    pub(super) id: &'a str,
    /// Primary label shown on the workspace row (branch for root; display name or branch for worktrees).
    pub(super) title: &'a str,
    /// Optional branch line shown beneath a custom worktree display name.
    pub(super) subtitle: Option<&'a str>,
    /// Controls the leading icon and trailing `root` badge.
    pub(super) kind: WorkspaceRowKind,
    /// Limits indentation without changing logical ancestry.
    pub(super) visual_depth: usize,
    /// Number of threads in this workspace; counts above 1 render a quiet trailing badge.
    pub(super) thread_count: usize,
    /// Highlights the active workspace in the sidebar.
    pub(super) selected: bool,
    /// Summarizes the highest-priority attention required across the workspace's threads.
    pub(super) state: ThreadBadgeState,
}

impl WorkbenchView {
    pub(super) fn render_sidebar(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .id("harn-sidebar")
            .track_focus(&self.sidebar_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        this.layout.set_focused_pane(super::PaneId::Sidebar);
                        window.focus(&this.sidebar_focus, cx);
                    }
                }),
            )
            .size_full()
            .bg(palette.sidebar)
            .child(self.render_sidebar_header(palette, cx))
            .child(
                v_flex()
                    .id("sidebar-tree-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .px_2()
                    .py_2p5()
                    .when_some(self.render_daemon_banner(palette, cx), |el, banner| {
                        el.child(banner)
                    })
                    .child(self.render_projects_header(palette, cx))
                    .child(match &self.content {
                        #[cfg(any(debug_assertions, test))]
                        WorkbenchContent::Fixture(_) => self.fixture_rows(palette, cx),
                        WorkbenchContent::Live { .. } => {
                            let empty_projects = self
                                .daemon
                                .status()
                                .catalog
                                .as_ref()
                                .is_some_and(|c| c.projects.is_empty());
                            v_flex()
                                .w_full()
                                .child(self.live_rows(palette, cx))
                                .when(empty_projects && self.daemon.status().synced, |el| {
                                    el.child(self.add_button("sidebar-empty-add-project", cx))
                                })
                                .into_any_element()
                        }
                    }),
            )
            .child(self.render_quota_hud(palette, cx))
    }

    /// Surfaces local daemon status above the project list only while connecting, offline, or reporting an error.
    fn render_daemon_banner(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(self.content, WorkbenchContent::Live { .. }) {
            return None;
        }
        let status = self.daemon.status();
        let connection = status.connection();
        let retry_label = status.retry_label();
        let status_error = status.status_error.as_ref();
        let is_reconnecting = retry_label.is_some();
        let is_offline = matches!(
            connection,
            DaemonConnectionState::Error(_) | DaemonConnectionState::Disconnected
        );
        let can_reconnect = self.daemon.can_quick_refresh();
        let stopped = self.daemon.stopped_by_user(cx);
        let (dot_color, bg, border, fg, label, aria) = if let Some(retry) = retry_label {
            (
                palette.decision,
                palette.decision_bg,
                palette.decision_bd,
                palette.decision_fg,
                "Reconnecting…",
                format!("Daemon · {retry}"),
            )
        } else {
            match connection {
                DaemonConnectionState::Error(report) => (
                    palette.error,
                    palette.error_bg,
                    palette.error_bd,
                    palette.error_fg,
                    "Daemon offline",
                    format!("Daemon · {}: {}", report.failure_kind(), report.headline),
                ),
                DaemonConnectionState::Disconnected if stopped => (
                    palette.idle,
                    palette.elevated,
                    palette.border,
                    palette.fg_2,
                    "Daemon stopped",
                    "Daemon · Stopped by user".to_owned(),
                ),
                DaemonConnectionState::Disconnected => (
                    palette.idle,
                    palette.elevated,
                    palette.border,
                    palette.fg_2,
                    "Daemon offline",
                    "Daemon · Disconnected".to_owned(),
                ),
                DaemonConnectionState::Connecting => (
                    palette.running,
                    palette.elevated,
                    palette.border,
                    palette.fg_2,
                    "Connecting…",
                    "Daemon · Connecting to harnd…".to_owned(),
                ),
                DaemonConnectionState::Connected { .. } => {
                    let report = status_error?;
                    (
                        palette.error,
                        palette.error_bg,
                        palette.error_bd,
                        palette.error_fg,
                        "Daemon error",
                        format!("Daemon · {}: {}", report.failure_kind(), report.headline),
                    )
                }
            }
        };

        Some(
            h_flex()
                .mb(px(8.))
                .px(px(6.))
                .py(px(4.))
                .gap(px(6.))
                .justify_between()
                .items_center()
                .rounded(px(6.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .child(
                    h_flex()
                        .id("sidebar-daemon-status")
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .aria_label(aria)
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.))
                        .px(px(2.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|style| style.bg(palette.hover))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings(super::settings::Tab::Daemon, window, cx);
                        }))
                        .child(
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .font_medium()
                                .text_color(fg)
                                .child(label),
                        ),
                )
                .when(is_offline || is_reconnecting, |el| {
                    el.child(
                        h_flex()
                            .id("sidebar-daemon-reconnect")
                            .aria_label(if stopped {
                                "Start Local Daemon"
                            } else {
                                "Reconnect"
                            })
                            .test_support()
                            .flex_shrink_0()
                            .h(px(20.))
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(palette.canvas)
                            .border_1()
                            .border_color(palette.border_strong)
                            .text_size(px(11.))
                            .font_medium()
                            .text_color(palette.fg)
                            .when(can_reconnect, |btn| {
                                btn.cursor_pointer().hover(|s| s.bg(palette.hover))
                            })
                            .when(!can_reconnect, |btn| btn.opacity(0.45))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if !can_reconnect {
                                    return;
                                }
                                if stopped {
                                    this.daemon.start_local_daemon(cx);
                                } else {
                                    this.refresh_daemon_status(cx);
                                }
                            }))
                            .child(if stopped { "Start" } else { "Reconnect" }),
                    )
                })
                .into_any_element(),
        )
    }

    /// Renders the flat `Projects` section header and its `+` Add Project trigger.
    fn render_projects_header(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fixture = !matches!(self.content, WorkbenchContent::Live { .. });
        let status = self.daemon.status();
        let is_offline = !fixture
            && (status.retry_label().is_some()
                || matches!(
                    status.connection(),
                    DaemonConnectionState::Error(_) | DaemonConnectionState::Disconnected
                ));

        let header = h_flex()
            .id("sidebar-projects-header")
            .mb(px(4.))
            .px(px(6.))
            .gap(px(4.))
            .justify_between()
            .items_center()
            .child(
                div()
                    .text_size(px(11.5))
                    .font_medium()
                    .text_color(palette.fg_muted)
                    .child("Projects"),
            );
        #[cfg(any(debug_assertions, test))]
        let header = header.when(fixture, |el| {
            el.child(micro_icon_button(
                "env-add-project",
                IconName::Plus,
                palette,
            ))
        });
        header.when(!fixture && !is_offline, |el| {
            let synced = status.synced;
            el.child(
                micro_icon_button("env-add-project", IconName::Plus, palette)
                    .aria_label("Add project")
                    .test_support()
                    .when(!synced, |btn| btn.opacity(0.4))
                    .when(synced, |btn| {
                        btn.on_click(cx.listener(|this, _, window, cx| {
                            this.open_add_project(window, cx);
                        }))
                    }),
            )
        })
    }

    #[cfg(any(debug_assertions, test))]
    fn fixture_rows(&self, palette: HarnPalette, cx: &mut Context<Self>) -> AnyElement {
        let workspaces = self.fixture().catalog.workspaces.clone();
        let project_collapsed = self.fixture().project_collapsed;

        let workspace_rows: Vec<AnyElement> = workspaces
            .into_iter()
            .map(|ws| self.render_workspace_row(ws, palette, cx))
            .collect();

        v_flex()
            .w_full()
            .gap(px(2.))
            .child(
                h_flex()
                    .id("project-row-harn")
                    .px(px(6.))
                    .py(px(4.))
                    .justify_between()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.hover))
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.sidebar_focus, cx);
                        let f = this.fixture_mut();
                        f.project_collapsed = !f.project_collapsed;
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(
                                Icon::new(if project_collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(12.))
                                .text_color(palette.fg_muted),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_semibold()
                                    .text_color(palette.fg)
                                    .child(self.fixture().catalog.project_name.clone()),
                            ),
                    )
                    .child(micro_icon_button("project-new-ws", IconName::Plus, palette)),
            )
            .when(!project_collapsed, |el| el.children(workspace_rows))
            .into_any_element()
    }

    fn render_sidebar_header(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let bar = h_flex()
            .h(px(PANE_HEADER_HEIGHT_PX))
            .w_full()
            .pl(px(TRAFFIC_LIGHT_INSET_PX))
            .pr_2()
            .border_b_1()
            .border_color(palette.border)
            .window_control_area(WindowControlArea::Drag);

        #[cfg(target_os = "macos")]
        let bar = bar.justify_end();

        #[cfg(not(target_os = "macos"))]
        let bar = bar.justify_between().child(
            h_flex().gap(px(7.)).child(render_harn_mark(palette)).child(
                div()
                    .text_size(px(14.))
                    .font_semibold()
                    .text_color(palette.fg)
                    .child("Harn"),
            ),
        );

        let controls = h_flex()
            .gap(px(1.))
            .child(
                icon_action_button("sidebar-search", IconName::Search, palette).when(
                    matches!(self.content, WorkbenchContent::Live { .. }),
                    |btn| {
                        btn.on_click(cx.listener(|this, _, window, cx| {
                            this.open_palette(window, cx);
                        }))
                    },
                ),
            )
            .child(
                icon_action_button(
                    "sidebar-theme-toggle",
                    match self.appearance {
                        HarnAppearance::Dark => IconName::Sun,
                        HarnAppearance::Light => IconName::Moon,
                    },
                    palette,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_theme(cx);
                })),
            );
        #[cfg(any(debug_assertions, test))]
        let controls = controls.when(matches!(self.content, WorkbenchContent::Fixture(_)), |el| {
            el.child(icon_action_button(
                "sidebar-new-thread",
                LucideIcon::SquarePen,
                palette,
            ))
        });
        bar.child(controls.child(
            icon_action_button("sidebar-collapse-btn", IconName::PanelLeftClose, palette).on_click(
                cx.listener(|this, _, window, cx| {
                    this.toggle_sidebar(window, cx);
                }),
            ),
        ))
    }

    #[cfg(any(debug_assertions, test))]
    fn render_workspace_row(
        &self,
        ws: SampleWorkspace,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fixture = self.fixture();
        let thread_count = fixture.catalog.threads_for_workspace(&ws.id).len();
        let visual_depth = fixture
            .catalog
            .workspace_depth(&ws.id)
            .min(MAX_VISUAL_TREE_DEPTH);
        let is_active_ws = ws.id == fixture.active_workspace_id;
        let ws_id_for_click = ws.id.clone();
        let kind = match ws.kind {
            SampleWorkspaceKind::ProjectFolder => WorkspaceRowKind::RootGit,
            SampleWorkspaceKind::GitWorktree => WorkspaceRowKind::Worktree,
        };
        let (title, subtitle) = if kind.is_root() {
            (ws.branch.as_str(), None)
        } else {
            (
                ws.title.as_str(),
                (ws.title != ws.branch).then_some(ws.branch.as_str()),
            )
        };
        let row = WorkspaceRow {
            id: &ws.id,
            title,
            subtitle,
            kind,
            visual_depth,
            thread_count,
            selected: is_active_ws,
            state: ws.state,
        };
        self.workspace_row(row, palette)
            .test_support()
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.sidebar_focus, cx);
                this.select_workspace(&ws_id_for_click, window, cx);
            }))
            .into_any_element()
    }

    /// Renders the shared 2-level workspace row geometry before binding source-specific actions.
    pub(super) fn workspace_row(
        &self,
        row: WorkspaceRow<'_>,
        palette: HarnPalette,
    ) -> Stateful<gpui_kit::Div> {
        let WorkspaceRow {
            id,
            title,
            subtitle,
            kind,
            visual_depth,
            thread_count,
            selected,
            state,
        } = row;
        let mut aria_parts: Vec<String> = vec![title.to_owned()];
        if let Some(sub) = subtitle {
            aria_parts.push(sub.to_owned());
        }
        if kind.is_root() {
            aria_parts.push("root".to_owned());
        }
        if thread_count > 1 {
            aria_parts.push(format!("{thread_count} threads"));
        }
        aria_parts.push(format!("{state:?}"));
        let aria = aria_parts.join(" · ");

        let single_line = subtitle.is_none();
        let indent = px(WORKSPACE_BASE_INDENT_PX + (visual_depth as f32) * WORKSPACE_DEPTH_STEP_PX);
        let icon_color = if selected {
            palette.fg_2
        } else {
            palette.fg_muted
        };

        h_flex()
            .id(SharedString::from(format!("ws-row-{id}")))
            .group(SharedString::from(format!("ws-row-group-{id}")))
            .aria_label(aria)
            .relative()
            .w_full()
            .pl(indent)
            .pr_2()
            .py(px(if single_line { 5. } else { 6. }))
            .gap(px(6.))
            .when(single_line, |el| el.items_center())
            .when(!single_line, |el| el.items_start())
            .rounded(px(7.))
            .cursor_pointer()
            .when(selected, |el| el.bg(palette.active))
            .when(!selected, |el| el.hover(|style| style.bg(palette.hover)))
            .when(visual_depth > 0, |el| {
                // Drops from the parent workspace's icon center onto this row's first-line icon center.
                let connector_left = px(WORKSPACE_BASE_INDENT_PX
                    + ((visual_depth - 1) as f32) * WORKSPACE_DEPTH_STEP_PX
                    + WORKSPACE_CONNECTOR_ICON_CENTER_PX);
                let connector_height = px(if single_line {
                    WORKSPACE_CONNECTOR_SINGLE_HEIGHT_PX
                } else {
                    WORKSPACE_CONNECTOR_MULTILINE_HEIGHT_PX
                });
                el.child(
                    div()
                        .id(SharedString::from(format!("ws-connector-{id}")))
                        .test_support()
                        .absolute()
                        .left(connector_left)
                        .top(px(WORKSPACE_CONNECTOR_TOP_PX))
                        .h(connector_height)
                        .w(px(9.))
                        .border_l_1()
                        .border_b_1()
                        .border_color(palette.border_strong)
                        .rounded_bl(px(4.)),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!("ws-icon-{id}")))
                    .aria_label(match kind {
                        WorkspaceRowKind::RootFolder => "folder",
                        WorkspaceRowKind::RootGit | WorkspaceRowKind::Worktree => "branch",
                    })
                    .test_support()
                    .flex_shrink_0()
                    .when(!single_line, |el| el.mt(px(3.)))
                    .child(match kind {
                        WorkspaceRowKind::RootFolder => Icon::new(IconName::Folder)
                            .size(px(12.))
                            .text_color(icon_color),
                        WorkspaceRowKind::RootGit | WorkspaceRowKind::Worktree => {
                            Icon::new(LucideIcon::GitBranch)
                                .size(px(12.))
                                .text_color(icon_color)
                        }
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .when(single_line, |d| d.font_family(self.fonts.mono.clone()))
                            .text_size(px(12.5))
                            .font_medium()
                            .text_color(if selected { palette.fg } else { palette.fg_2 })
                            .child(title.to_owned()),
                    )
                    .when_some(subtitle, |el, sub| {
                        el.child(
                            div()
                                .truncate()
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(11.))
                                .text_color(palette.fg_muted)
                                .child(sub.to_owned()),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(5.))
                    .when(!single_line, |el| el.mt(px(2.)))
                    .when(kind.is_root(), |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(palette.elevated)
                                .border_1()
                                .border_color(palette.border)
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(10.))
                                .text_color(palette.fg_muted)
                                .child("root"),
                        )
                    })
                    .when(thread_count > 1, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(10.5))
                                .text_color(palette.fg_muted)
                                .child(thread_count.to_string()),
                        )
                    })
                    .child(render_status_glyph(state, palette)),
            )
    }
}

/// Compact 20x20 hover icon button matching Web sidebar section `+` controls.
fn micro_icon_button(
    id: &'static str,
    icon: impl IconNamed,
    palette: HarnPalette,
) -> Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .size(px(20.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
        .child(Icon::new(icon).size(px(12.5)).text_color(palette.fg_muted))
}

/// Compact 20x20 monochrome brand badge displayed in the non-macOS sidebar header.
#[cfg(not(target_os = "macos"))]
fn render_harn_mark(palette: HarnPalette) -> impl IntoElement {
    h_flex()
        .size(px(20.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(5.))
        .bg(palette.ink_bg)
        .text_size(px(11.))
        .font_bold()
        .text_color(palette.ink_fg)
        .child("H")
}
