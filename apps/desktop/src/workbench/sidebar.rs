//! Left spatial sidebar mirroring Harn Web's `SpatialSidebar` and `QuotaHud`.

#[cfg(any(debug_assertions, test))]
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
use crate::daemon::{ConnectedSyncState, DaemonConnectionState};
#[cfg(any(debug_assertions, test))]
use crate::fixtures::{SampleWorkspace, SampleWorkspaceKind};
use crate::ui::{
    HarnAppearance, HarnPalette, PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, ThreadBadgeState,
    icon_action_button, render_status_glyph,
};

/// Visual cap on nested child worktree indentation inside the 260px sidebar.
#[cfg(any(debug_assertions, test))]
const MAX_FIXTURE_DEPTH: usize = 3;
/// Caps sidebar thread row indentation so titles remain legible inside the 260px sidebar.
const MAX_THREAD_VISUAL_DEPTH: usize = 4;

/// Expresses whether a workspace's child thread rows are empty, expanded, or collapsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceThreads {
    /// Workspace currently has no threads.
    Empty,
    /// Child threads are visible beneath the workspace row; `toggle` is `Some` for live rows.
    Expanded {
        toggle: Option<harn_protocol::WorkspaceId>,
    },
    /// Child threads are hidden and summarized on the workspace row behind an expand toggle.
    Collapsed {
        count: usize,
        toggle: harn_protocol::WorkspaceId,
    },
}

/// Supplies the spatial tree row independently of the navigation source.
pub(super) struct WorkspaceRow<'a> {
    /// Identifies the workspace across redraws.
    pub(super) id: &'a str,
    /// Shows the workspace name or branch.
    pub(super) title: &'a str,
    /// Identifies the checkout in the subtitle.
    pub(super) branch: &'a str,
    /// Distinguishes the project folder from a linked worktree.
    pub(super) is_root: bool,
    /// Limits indentation without changing logical ancestry.
    pub(super) visual_depth: usize,
    /// Controls collapse chevron, count badge, and aggregate status glyph visibility.
    pub(super) threads: WorkspaceThreads,
    /// Highlights the active workspace when no visible child thread owns the highlight.
    pub(super) selected: bool,
    /// Summarizes the attention required across tabs.
    pub(super) state: ThreadBadgeState,
}

/// Supplies a sidebar thread row nested beneath its owning workspace.
pub(super) struct ThreadRow<'a> {
    /// Identifies the thread across redraws.
    pub(super) id: &'a str,
    /// Displays the thread title (or untitled fallback).
    pub(super) title: &'a str,
    /// Visual depth of the owning workspace, used to indent threads one level deeper.
    pub(super) workspace_depth: usize,
    /// Marks child worker threads nested beneath their parent user thread.
    pub(super) nested: bool,
    /// Highlights the active thread in the stage.
    pub(super) selected: bool,
    /// Summarizes the thread's attention state.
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
                    .child(self.render_env_header(palette, cx))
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

    fn render_env_header(&self, palette: HarnPalette, cx: &mut Context<Self>) -> impl IntoElement {
        let fixture = !matches!(self.content, WorkbenchContent::Live { .. });
        let environment_name = match &self.content {
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(f) => f.catalog.environment_name.clone(),
            WorkbenchContent::Live { .. } => "Local".to_owned(),
        };
        let status = self.daemon.status();
        let connection = status.connection();
        let is_reconnecting = !fixture && status.retry_label().is_some();
        let is_offline = !fixture
            && matches!(
                connection,
                DaemonConnectionState::Error(_) | DaemonConnectionState::Disconnected
            );
        let can_reconnect = self.daemon.can_quick_refresh();
        let stopped = self.daemon.stopped_by_user(cx);
        let env_status_tag = if fixture {
            None
        } else if status.retry_label().is_some() {
            Some(("reconnecting", palette.decision_fg))
        } else {
            match connection {
                DaemonConnectionState::Error(_) => Some(("offline", palette.error_fg)),
                DaemonConnectionState::Disconnected => Some(("offline", palette.fg_muted)),
                DaemonConnectionState::Connecting => Some(("connecting", palette.running_fg)),
                DaemonConnectionState::Connected { .. } => None,
            }
        };
        let env_aria = if fixture {
            format!("Local daemon · {environment_name}")
        } else {
            match connection {
                DaemonConnectionState::Connected { snapshot, sync } => match sync {
                    ConnectedSyncState::Idle => format!(
                        "Local · harnd v{} · {}/{} · {} active",
                        snapshot.hello.daemon.version,
                        snapshot.hello.daemon.host_os,
                        snapshot.hello.daemon.host_arch,
                        snapshot
                            .status
                            .as_ref()
                            .map_or_else(|| "—".to_owned(), |s| s.active_turns.to_string())
                    ),
                    ConnectedSyncState::Refreshing => {
                        format!(
                            "Local · harnd v{} · Refreshing status…",
                            snapshot.hello.daemon.version
                        )
                    }
                },
                DaemonConnectionState::Connecting => format!(
                    "Local · {}",
                    status
                        .retry_label()
                        .unwrap_or_else(|| "Connecting to harnd…".to_owned())
                ),
                DaemonConnectionState::Error(report) => format!(
                    "Local · {}: {}",
                    report.failure_kind(),
                    status
                        .retry_label()
                        .unwrap_or_else(|| report.headline.clone())
                ),
                DaemonConnectionState::Disconnected if stopped => {
                    "Local · Stopped by user".to_owned()
                }
                DaemonConnectionState::Disconnected => "Local · Disconnected".to_owned(),
            }
        };

        let header = h_flex()
            .mb(px(4.))
            .px(px(6.))
            .gap(px(4.))
            .justify_between()
            .child(
                h_flex()
                    .id("sidebar-env-local")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .aria_label(env_aria)
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .px(px(4.))
                    .py(px(2.))
                    .rounded(px(5.))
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
                            .bg(daemon_status_dot_color(connection, palette)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(palette.fg_muted)
                            .child(environment_name),
                    )
                    .when_some(env_status_tag, |el, (tag, color)| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(color)
                                .child(tag),
                        )
                    }),
            );
        #[cfg(any(debug_assertions, test))]
        let header = header.when(fixture, |el| {
            el.child(micro_icon_button(
                "env-add-project",
                IconName::Plus,
                palette,
            ))
        });
        header
            .when(is_offline || is_reconnecting, |el| {
                el.child(
                    h_flex()
                        .id("sidebar-env-reconnect")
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
                        .bg(palette.decision_bg)
                        .border_1()
                        .border_color(palette.decision_bd)
                        .text_size(px(11.))
                        .font_medium()
                        .text_color(palette.decision_fg)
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
            .when(!fixture && !is_offline && !is_reconnecting, |el| {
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
        // Borrow sample threads without cloning conversation turns; copy only callback IDs below.
        let threads = fixture.catalog.threads_for_workspace(&ws.id);
        let visual_depth = fixture
            .catalog
            .workspace_depth(&ws.id)
            .min(MAX_FIXTURE_DEPTH);
        let thread_visibility = if threads.is_empty() {
            WorkspaceThreads::Empty
        } else {
            WorkspaceThreads::Expanded { toggle: None }
        };
        let is_active_ws = ws.id == fixture.active_workspace_id;
        let active_thread_id = fixture.active_thread_id.as_str();
        let ws_id_for_click = ws.id.clone();
        let row = WorkspaceRow {
            id: &ws.id,
            title: &ws.title,
            branch: &ws.branch,
            selected: is_active_ws && threads.is_empty(),
            threads: thread_visibility,
            is_root: ws.kind == SampleWorkspaceKind::ProjectFolder,
            visual_depth,
            state: ws.state,
        };
        let mut group = v_flex().w_full().child(
            self.workspace_row(row, palette, cx)
                .test_support()
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.sidebar_focus, cx);
                    this.select_workspace(&ws_id_for_click, window, cx);
                })),
        );
        for thread in threads {
            let ws_id = ws.id.clone();
            let tid = thread.id.clone();
            let thread_row = ThreadRow {
                id: &thread.id,
                title: &thread.title,
                workspace_depth: visual_depth,
                nested: false,
                selected: is_active_ws && active_thread_id == thread.id,
                state: thread.state,
            };
            group = group.child(
                self.sidebar_thread_row(thread_row, palette)
                    .test_support()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.sidebar_focus, cx);
                        this.select_workspace(&ws_id, window, cx);
                        this.select_thread(&tid, window, cx);
                    })),
            );
        }
        group.into_any_element()
    }

    /// Renders the shared sidebar geometry before binding source-specific navigation.
    pub(super) fn workspace_row(
        &self,
        row: WorkspaceRow<'_>,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui_kit::Div> {
        let WorkspaceRow {
            id,
            title,
            branch,
            is_root,
            visual_depth,
            threads,
            selected,
            state,
        } = row;
        let collapsed_count = match &threads {
            WorkspaceThreads::Collapsed { count, .. } => Some(*count),
            WorkspaceThreads::Empty | WorkspaceThreads::Expanded { .. } => None,
        };
        let subtitle = if is_root {
            Some(format!("{branch} · Project folder"))
        } else if title != branch {
            Some(branch.to_owned())
        } else {
            None
        };
        let count_aria = match collapsed_count {
            Some(1) => " · 1 thread".to_owned(),
            Some(n) => format!(" · {n} threads"),
            None => String::new(),
        };
        let aria = match &subtitle {
            Some(sub) => format!("{title} · {sub}{count_aria} · {state:?}"),
            None => format!("{title}{count_aria} · {state:?}"),
        };
        let show_status = matches!(
            threads,
            WorkspaceThreads::Empty | WorkspaceThreads::Collapsed { .. }
        );
        let chevron = match threads {
            WorkspaceThreads::Expanded {
                toggle: Some(ws_id),
            } => Some((IconName::ChevronDown, "Collapse threads", ws_id)),
            WorkspaceThreads::Collapsed { toggle: ws_id, .. } => {
                Some((IconName::ChevronRight, "Expand threads", ws_id))
            }
            WorkspaceThreads::Empty | WorkspaceThreads::Expanded { toggle: None } => None,
        };
        let single_line = subtitle.is_none();
        let indent = px(10. + (visual_depth as f32) * 14.);

        h_flex()
            .id(SharedString::from(format!("ws-row-{id}")))
            .group(SharedString::from(format!("ws-row-group-{id}")))
            .aria_label(aria)
            .relative()
            .w_full()
            .mb(px(2.))
            .pl(indent)
            .pr_2()
            .py(px(if single_line { 5. } else { 6. }))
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
                        .bottom(px(if single_line { 13. } else { 18. }))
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
                            .gap(px(4.))
                            .min_w_0()
                            .when_some(chevron, |el, (icon, label, ws_id)| {
                                let toggle_id = SharedString::from(format!("ws-toggle-{id}"));
                                el.child(
                                    h_flex()
                                        .id(toggle_id)
                                        .aria_label(format!("{label} for {title}"))
                                        .test_support()
                                        .size(px(16.))
                                        .flex_shrink_0()
                                        .justify_center()
                                        .rounded(px(4.))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(palette.hover))
                                        .on_mouse_down(MouseButton::Left, |_, w, cx| {
                                            w.prevent_default();
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let set = &mut this
                                                .daemon
                                                .navigation_mut()
                                                .collapsed_workspaces;
                                            if !set.remove(&ws_id) {
                                                set.insert(ws_id.clone());
                                            }
                                            cx.notify();
                                        }))
                                        .child(
                                            Icon::new(icon)
                                                .size(px(12.))
                                                .text_color(palette.fg_muted),
                                        ),
                                )
                            })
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
                                    .when(single_line, |d| d.font_family(self.fonts.mono.clone()))
                                    .text_size(px(if single_line { 12.5 } else { 13. }))
                                    .font_medium()
                                    .text_color(if selected { palette.fg } else { palette.fg_2 })
                                    .child(title.to_owned()),
                            ),
                    )
                    .when_some(subtitle, |el, sub| {
                        el.child(
                            div()
                                .truncate()
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(11.5))
                                .text_color(palette.fg_muted)
                                .child(sub),
                        )
                    }),
            )
            .when_some(collapsed_count, |el, count| {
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
                        .text_size(px(10.5))
                        .text_color(palette.fg_muted)
                        .child(count.to_string()),
                )
            })
            .when(show_status, |el| {
                el.child(render_status_glyph(state, palette))
            })
    }

    /// Renders a sidebar thread row indented beneath its owning workspace.
    pub(super) fn sidebar_thread_row(
        &self,
        row: ThreadRow<'_>,
        palette: HarnPalette,
    ) -> Stateful<gpui_kit::Div> {
        let ThreadRow {
            id,
            title,
            workspace_depth,
            nested,
            selected,
            state,
        } = row;
        let thread_depth = (workspace_depth + 1).min(MAX_THREAD_VISUAL_DEPTH);
        let indent = px(10. + (thread_depth as f32) * 14. + if nested { 10. } else { 0. });
        let aria = if nested {
            format!("{title} · {state:?} · Worker")
        } else {
            format!("{title} · {state:?}")
        };

        h_flex()
            .id(SharedString::from(format!("sidebar-thread-{id}")))
            .group(SharedString::from(format!("sidebar-thread-group-{id}")))
            .aria_label(aria)
            .w_full()
            .mb(px(1.))
            .pl(indent)
            .pr_2()
            .py(px(4.))
            .gap(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |el| el.bg(palette.active))
            .hover(|style| style.bg(palette.hover))
            .when(nested, |el| {
                el.child(
                    Icon::new(LucideIcon::CornerDownRight)
                        .size(px(12.))
                        .text_color(palette.fg_muted),
                )
            })
            .child(render_status_glyph(state, palette))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .when(selected, |el| el.font_medium())
                    .text_color(if selected { palette.fg } else { palette.fg_2 })
                    .child(title.to_owned()),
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
