//! Left spatial sidebar mirroring Harn Web's `SpatialSidebar` and `QuotaHud`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    WindowControlArea, div, px,
};

use super::{StageView, WorkbenchContent, WorkbenchView};
use crate::daemon::{ConnectedSyncState, DaemonConnectionState};
use crate::fixtures::{SampleWorkspace, SampleWorkspaceKind};
use crate::ui::{
    HarnAppearance, HarnPalette, PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, ThreadBadgeState,
    icon_action_button, render_status_glyph,
};

/// Visual cap on nested child worktree indentation inside the 260px sidebar.
const MAX_FIXTURE_DEPTH: usize = 3;

/// Supplies the spatial tree row independently of the navigation source.
pub(super) struct WorkspaceRow<'a> {
    /// Identifies the workspace across redraws.
    pub(super) id: &'a str,
    /// Shows the workspace or first conversation name.
    pub(super) title: &'a str,
    /// Identifies the checkout in the subtitle.
    pub(super) branch: &'a str,
    /// Distinguishes the project folder from a linked worktree.
    pub(super) is_root: bool,
    /// Limits indentation without changing logical ancestry.
    pub(super) visual_depth: usize,
    /// Includes workers in the workspace total.
    pub(super) tab_count: usize,
    /// Highlights the active workspace.
    pub(super) selected: bool,
    /// Summarizes the attention required across tabs.
    pub(super) state: ThreadBadgeState,
}

impl WorkbenchView {
    pub(super) fn render_sidebar(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fixture = matches!(self.content, WorkbenchContent::Fixture(_));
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
                    .child(
                        h_flex()
                            .mb(px(4.))
                            .px(px(6.))
                            .justify_between()
                            .child(
                                h_flex()
                                    .id("sidebar-env-local")
                                    .aria_label("Local daemon")
                                    .test_support()
                                    .gap(px(6.))
                                    .px(px(4.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(palette.hover))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_daemon_status(window, cx);
                                    }))
                                    .child(div().size(px(6.)).rounded_full().bg(
                                        daemon_status_dot_color(
                                            self.daemon.status().connection(),
                                            palette,
                                        ),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_medium()
                                            .text_color(palette.fg_muted)
                                            .child(if fixture {
                                                self.fixture().catalog.environment_name.clone()
                                            } else {
                                                "Local".to_owned()
                                            }),
                                    ),
                            )
                            .when(fixture, |el| {
                                el.child(micro_icon_button(
                                    "env-add-project",
                                    IconName::Plus,
                                    palette,
                                ))
                            }),
                    )
                    .child(if fixture {
                        self.fixture_rows(palette, cx)
                    } else {
                        v_flex()
                            .w_full()
                            .child(self.live_rows(palette, cx))
                            .child(self.add_button("env-add-project", cx))
                            .into_any_element()
                    }),
            )
            .child(self.render_sidebar_daemon_card(palette, cx))
            .when(fixture, |el| el.child(self.render_quota_hud(palette, cx)))
    }

    fn fixture_rows(&self, palette: HarnPalette, cx: &mut Context<Self>) -> AnyElement {
        let workspaces = self.fixture().catalog.workspaces.clone();
        let project_collapsed = self.fixture().project_collapsed;

        let workspace_rows: Vec<AnyElement> = workspaces
            .into_iter()
            .map(|ws| self.render_workspace_row(ws, palette, cx))
            .collect();

        v_flex()
            .w_full()
            .child(
                h_flex()
                    .id("project-row-harn")
                    .mb(px(4.))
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
                            .gap(px(4.))
                            .child(
                                Icon::new(if project_collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(13.))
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
            .child(
                h_flex()
                    .id("sidebar-connect-ssh")
                    .mt_2()
                    .w_full()
                    .px_2()
                    .py(px(6.))
                    .gap_2()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.hover))
                    .child(
                        Icon::new(LucideIcon::Server)
                            .size(px(13.))
                            .text_color(palette.fg_muted),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(palette.fg_muted)
                            .child("Connect SSH host..."),
                    ),
            )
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

        bar.child(
            h_flex()
                .gap(px(1.))
                .when(matches!(self.content, WorkbenchContent::Fixture(_)), |el| {
                    el.child(icon_action_button(
                        "sidebar-search",
                        IconName::Search,
                        palette,
                    ))
                })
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
                )
                .when(matches!(self.content, WorkbenchContent::Fixture(_)), |el| {
                    el.child(icon_action_button(
                        "sidebar-new-thread",
                        LucideIcon::SquarePen,
                        palette,
                    ))
                })
                .child(
                    icon_action_button("sidebar-collapse-btn", IconName::PanelLeftClose, palette)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_sidebar(window, cx);
                        })),
                ),
        )
    }

    fn render_workspace_row(
        &self,
        ws: SampleWorkspace,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fixture = self.fixture();
        let row = WorkspaceRow {
            id: &ws.id,
            title: &ws.title,
            branch: &ws.branch,
            selected: ws.id == fixture.active_workspace_id,
            tab_count: fixture.catalog.threads_for_workspace(&ws.id).len(),
            is_root: ws.kind == SampleWorkspaceKind::ProjectFolder,
            visual_depth: fixture
                .catalog
                .workspace_depth(&ws.id)
                .min(MAX_FIXTURE_DEPTH),
            state: ws.state,
        };
        self.workspace_row(row, palette)
            .test_support()
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.sidebar_focus, cx);
                this.select_workspace(&ws.id, window, cx);
            }))
            .into_any_element()
    }

    /// Renders the shared sidebar geometry before binding source-specific navigation.
    pub(super) fn workspace_row(
        &self,
        row: WorkspaceRow<'_>,
        palette: HarnPalette,
    ) -> Stateful<gpui_kit::Div> {
        let WorkspaceRow {
            id,
            title,
            branch,
            is_root,
            tab_count,
            visual_depth,
            selected,
            state,
        } = row;
        let subtitle = match (is_root, tab_count > 1) {
            (true, true) => format!("{branch} · Project folder · {tab_count} tabs"),
            (true, false) => format!("{branch} · Project folder"),
            (false, true) => format!("{branch} · {tab_count} tabs"),
            (false, false) => branch.to_owned(),
        };
        let indent = px(10. + (visual_depth as f32) * 14.);

        h_flex()
            .id(SharedString::from(format!("ws-row-{id}")))
            .aria_label(format!("{title} · {subtitle} · {state:?}"))
            .relative()
            .w_full()
            .mb(px(2.))
            .pl(indent)
            .pr_2()
            .py(px(6.))
            .gap_2()
            .rounded(px(7.))
            .cursor_pointer()
            .when(selected, |el| el.bg(palette.active))
            .hover(|style| style.bg(palette.hover))
            .when(visual_depth > 0, |el| {
                // L-shaped child worktree connector matching `.harn-child-branch::before`.
                let connector_left = px(10. + ((visual_depth - 1) as f32) * 14.);
                el.child(
                    div()
                        .id(SharedString::from(format!("ws-connector-{id}")))
                        .test_support()
                        .absolute()
                        .left(connector_left)
                        .top(px(-2.))
                        .bottom(px(18.))
                        .w(px(8.))
                        .border_l_1()
                        .border_b_1()
                        .border_color(palette.border_strong)
                        .rounded_bl(px(4.)),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap(px(5.))
                            .min_w_0()
                            .child(if is_root {
                                Icon::new(IconName::Folder)
                                    .size(px(12.))
                                    .text_color(palette.fg_muted)
                            } else {
                                Icon::new(LucideIcon::GitBranch)
                                    .size(px(12.))
                                    .text_color(palette.fg_muted)
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(if selected { palette.fg } else { palette.fg_2 })
                                    .child(title.to_owned()),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(self.fonts.mono.clone())
                            .text_size(px(11.5))
                            .text_color(palette.fg_muted)
                            .child(subtitle),
                    ),
            )
            .child(render_status_glyph(state, palette))
    }

    fn render_sidebar_daemon_card(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let connection = self.daemon.status().connection();
        let is_selected = self.stage_view == StageView::DaemonStatus;
        let dot_color = daemon_status_dot_color(connection, palette);
        let (title, summary, summary_color) = match connection {
            DaemonConnectionState::Connected { snapshot, sync } => {
                let summary = match sync {
                    ConnectedSyncState::Idle => format!(
                        "{}/{} · {} active",
                        snapshot.hello.host_os,
                        snapshot.hello.host_arch,
                        snapshot
                            .status
                            .as_ref()
                            .map_or_else(|| "—".to_owned(), |s| s.active_turns.to_string())
                    ),
                    ConnectedSyncState::Refreshing => "Refreshing status…".to_owned(),
                };
                (
                    format!("harnd v{}", snapshot.hello.harnd_version),
                    summary,
                    palette.fg_muted,
                )
            }
            DaemonConnectionState::Connecting => (
                "Local daemon".to_owned(),
                "Connecting to harnd…".to_owned(),
                palette.running_fg,
            ),
            DaemonConnectionState::Error(report) => (
                "Local daemon".to_owned(),
                report.headline.clone(),
                palette.error_fg,
            ),
            DaemonConnectionState::Disconnected => (
                "Local daemon".to_owned(),
                "Disconnected".to_owned(),
                palette.fg_muted,
            ),
        };
        let card_aria = format!("{title}: {summary}");
        let can_refresh = self.daemon.can_quick_refresh();

        div()
            .w_full()
            .px(px(10.))
            .pt(px(8.))
            .border_t_1()
            .border_color(palette.border)
            .child(
                v_flex()
                    .id("sidebar-daemon-card")
                    .aria_label(card_aria)
                    .test_support()
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .gap(px(3.))
                    .rounded(px(8.))
                    .bg(if is_selected {
                        palette.active
                    } else {
                        palette.elevated
                    })
                    .border_1()
                    .border_color(if is_selected {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .cursor_pointer()
                    .hover(|style| style.border_color(palette.border_strong))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_daemon_status(window, cx);
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(self.fonts.mono.clone())
                                            .text_size(px(11.5))
                                            .font_medium()
                                            .text_color(palette.fg)
                                            .child(title),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("sidebar-daemon-refresh")
                                    .aria_label("Refresh daemon status")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if can_refresh {
                                            this.refresh_daemon_status(cx);
                                        }
                                    }))
                                    .test_support()
                                    .size(px(20.))
                                    .flex_shrink_0()
                                    .justify_center()
                                    .rounded(px(5.))
                                    .when(can_refresh, |el| {
                                        el.cursor_pointer().hover(|style| style.bg(palette.hover))
                                    })
                                    .when(!can_refresh, |el| el.opacity(0.4))
                                    .child(
                                        Icon::new(LucideIcon::RefreshCw)
                                            .size(px(11.5))
                                            .text_color(palette.fg_2),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("sidebar-daemon-summary")
                            .aria_label(summary.clone())
                            .test_support()
                            .w_full()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(summary_color)
                            .child(summary),
                    ),
            )
    }

    fn render_quota_hud(&self, palette: HarnPalette, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .gap(px(6.))
            .items_center()
            .child(
                v_flex()
                    .id("quota-hud-card")
                    .flex_1()
                    .min_w_0()
                    .h(px(42.))
                    .px(px(10.))
                    .justify_center()
                    .gap(px(5.))
                    .rounded(px(8.))
                    .bg(palette.elevated)
                    .border_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .hover(|style| style.border_color(palette.border_strong))
                    .child(
                        h_flex()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(palette.fg)
                                    .child("Codex (Local)"),
                            )
                            .child(
                                h_flex()
                                    .gap(px(4.))
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(11.))
                                    .text_color(palette.fg_2)
                                    .child("42%")
                                    .child(
                                        Icon::new(IconName::ChevronUp)
                                            .size(px(12.))
                                            .text_color(palette.fg_muted),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(palette.border_strong)
                            .overflow_hidden()
                            .child(div().h_full().w_2_5().rounded_full().bg(palette.fg)),
                    ),
            )
            .child(
                h_flex()
                    .id("quota-settings-btn")
                    .aria_label("Open daemon status")
                    .test_support()
                    .h(px(42.))
                    .w(px(36.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(palette.elevated)
                    .border_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.hover).border_color(palette.border_strong))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_daemon_status(window, cx);
                    }))
                    .child(
                        Icon::new(IconName::Settings)
                            .size(px(15.))
                            .text_color(palette.fg_2),
                    ),
            )
    }
}

/// Maps the current daemon connection state to the semantic status dot color.
fn daemon_status_dot_color(
    connection: &DaemonConnectionState,
    palette: HarnPalette,
) -> gpui_kit::Hsla {
    match connection {
        DaemonConnectionState::Connected { .. } => palette.ready,
        DaemonConnectionState::Connecting => palette.running,
        DaemonConnectionState::Error(_) => palette.error,
        DaemonConnectionState::Disconnected => palette.idle,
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
