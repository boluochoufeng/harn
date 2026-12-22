//! Presents committed local workspaces, thread metadata and read-only connection states.

use super::sidebar::WorkspaceRow;
use super::{PaneId, StageView, WorkbenchView};
use crate::daemon::DaemonConnectionState;
use crate::ui::{HarnPalette, PANE_HEADER_HEIGHT_PX, icon_action_button};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    menu::{ContextMenuExt as _, DropdownMenu as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, div, px,
};

/// Keeps live titles readable without truncating logical tree depth.
const MAX_DEPTH: usize = 4;

impl WorkbenchView {
    pub(super) fn live_rows(&self, palette: HarnPalette, cx: &mut Context<Self>) -> AnyElement {
        let status = self.daemon.status();
        let Some(c) = &status.catalog else {
            return div().into_any_element();
        };
        let nav = &status.navigation;
        let mut list = v_flex().w_full().gap_1();
        for p in &c.projects {
            let collapsed = nav.collapsed_projects.contains(&p.id);
            let project = p.id.clone();
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("project-row-{project}")))
                    .aria_label(p.name.clone())
                    .test_support()
                    .w_full()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let set = &mut this.daemon.navigation_mut().collapsed_projects;
                        if !set.remove(&project) {
                            set.insert(project.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(13.))
                        .text_color(palette.fg_muted),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .font_semibold()
                            .flex_1()
                            .min_w_0()
                            .child(p.name.clone()),
                    )
                    .child(Self::project_menu(&p.id, cx)),
            );
            if collapsed {
                continue;
            }
            for (w, depth) in c.tree(&p.id) {
                let id = w.id.clone();
                let row = WorkspaceRow {
                    id: id.as_str(),
                    title: c.title(w),
                    branch: &w.branch_or_change,
                    is_root: c.is_root(w),
                    tab_count: c.threads.iter().filter(|t| t.workspace_id == id).count(),
                    visual_depth: depth.min(MAX_DEPTH),
                    selected: nav.active_workspace.as_ref() == Some(&id),
                    state: c.attention(&id).into(),
                };
                list = list.child(
                    self.workspace_row(row, palette)
                        .test_support()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.daemon.select_workspace(&id);
                            this.stage_view = StageView::Conversation;
                            this.layout.set_focused_pane(PaneId::Sidebar);
                            window.focus(&this.sidebar_focus, cx);
                            cx.notify();
                        }))
                        .child(
                            Button::new(format!("workspace-menu-{}", w.id))
                                .compact()
                                .ghost()
                                .icon(IconName::Ellipsis)
                                .accessibility_label("Workspace actions")
                                .dropdown_menu(Self::workspace_menu(&p.id, &w.id, cx)),
                        )
                        .context_menu(Self::workspace_menu(&p.id, &w.id, cx)),
                );
            }
        }
        list.into_any_element()
    }

    pub(super) fn render_live_stage(
        &self,
        focus: &FocusHandle,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = self.daemon.status();
        let nav = &status.navigation;
        let mut stage = v_flex()
            .id("live-stage")
            .test_support()
            .size_full()
            .bg(palette.canvas)
            .track_focus(focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        this.focus_active_center(window, cx)
                    }
                }),
            )
            .child(self.render_stage_header(palette, cx));
        if !status.synced {
            let (message, offline) = match status.connection() {
                DaemonConnectionState::Connecting => ("Connecting to harnd…".to_owned(), false),
                DaemonConnectionState::Connected { .. } => {
                    ("Synchronizing workspaces…".to_owned(), false)
                }
                DaemonConnectionState::Error(e) => (e.headline.clone(), true),
                DaemonConnectionState::Disconnected => ("Disconnected".to_owned(), true),
            };
            let message = if status.catalog.is_some() {
                format!(
                    "{message} · {}read-only",
                    if offline { "Offline · " } else { "" }
                )
            } else {
                message
            };
            let banner_button = |id: &'static str, label: &'static str| {
                h_flex()
                    .id(id)
                    .aria_label(label)
                    .test_support()
                    .flex_shrink_0()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border_strong)
                    .bg(palette.elevated)
                    .text_color(palette.fg)
                    .font_medium()
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.hover))
                    .child(label)
            };
            stage = stage.child(
                h_flex()
                    .id("live-connection")
                    .aria_label(message.clone())
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .bg(if offline {
                        palette.error_bg
                    } else {
                        palette.running_bg
                    })
                    .text_size(px(12.))
                    .child(div().flex_1().min_w_0().truncate().child(message))
                    .child(banner_button("live-diagnostics", "Daemon Status").on_click(
                        cx.listener(|this, _, window, cx| this.toggle_daemon_status(window, cx)),
                    ))
                    .when(offline && self.daemon.can_quick_refresh(), |el| {
                        el.child(
                            banner_button("live-reconnect", "Reconnect")
                                .on_click(cx.listener(|this, _, _, cx| this.connect_daemon(cx))),
                        )
                    }),
            );
        }
        let Some(c) = &status.catalog else {
            return stage.into_any_element();
        };
        let mut body = v_flex()
            .flex_1()
            .min_w_0()
            .justify_center()
            .px_6()
            .gap_2()
            .text_size(px(13.))
            .text_color(palette.fg_muted);
        if let Some(w) = nav.active_workspace.as_ref().and_then(|id| c.workspace(id)) {
            let location = format!("{} · {} · {}", w.name, w.branch_or_change, w.path);
            body = body.child(
                div()
                    .id("live-workspace")
                    .aria_label(location.clone())
                    .test_support()
                    .font_family(self.fonts.mono.clone())
                    .truncate()
                    .child(location),
            );
            if let Some(t) = nav.active_thread().and_then(|id| c.thread(id)) {
                let label = format!("{} · {}", t.title, t.status.as_str());
                let provider = c
                    .provider_instances
                    .iter()
                    .find(|p| p.id == t.provider_instance_id)
                    .map_or(t.provider_instance_id.as_str(), |p| p.label.as_str());
                body = body
                    .child(
                        div()
                            .id("live-thread")
                            .aria_label(label.clone())
                            .test_support()
                            .truncate()
                            .text_size(px(18.))
                            .font_semibold()
                            .text_color(palette.fg)
                            .child(label),
                    )
                    .child(format!(
                        "{provider} · {}",
                        t.model_id.as_deref().unwrap_or("Default model")
                    ))
                    .child("Conversation history and sending are unavailable.");
            } else {
                body = body.child(
                    div()
                        .id("live-empty-workspace")
                        .test_support()
                        .child("No threads in this workspace."),
                );
            }
        } else if c.projects.is_empty() {
            body = body
                .child(
                    div()
                        .id("live-empty-projects")
                        .test_support()
                        .text_color(palette.fg)
                        .font_semibold()
                        .child("No local projects"),
                )
                .child(self.add_button("empty-add-project", cx));
        } else {
            body = body.child("No workspaces available.");
        }
        stage.child(body).into_any_element()
    }

    pub(super) fn render_live_diff(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("live-diff")
            .test_support()
            .size_full()
            .bg(palette.sidebar)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.layout.set_focused_pane(PaneId::Diff);
                    cx.notify();
                }),
            )
            .child(
                h_flex()
                    .h(px(PANE_HEADER_HEIGHT_PX))
                    .px_3()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.border)
                    .child("Diff")
                    .child(
                        icon_action_button("live-close-diff", IconName::PanelRightClose, palette)
                            .test_support()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_diff(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .text_color(palette.fg_muted)
                    .child("Live workspace diffs are unavailable."),
            )
            .into_any_element()
    }
}
