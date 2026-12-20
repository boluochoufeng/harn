//! Left spatial sidebar mirroring Harn Web's `SpatialSidebar` and `QuotaHud`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, WindowControlArea, div,
    px,
};

use super::WorkbenchView;
use super::chrome::{
    PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, icon_action_button, render_status_glyph,
};
use crate::sample::{SampleWorkspace, SampleWorkspaceKind};
use crate::theme::{HarnAppearance, HarnPalette};

/// Visual cap on nested child worktree indentation inside the 260px sidebar.
const MAX_VISUAL_TREE_DEPTH: usize = 3;

impl WorkbenchView {
    pub(super) fn render_sidebar(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let workspaces = self.catalog.workspaces.clone();
        let project_collapsed = self.project_collapsed;

        let workspace_rows: Vec<AnyElement> = workspaces
            .into_iter()
            .map(|ws| self.render_workspace_row(ws, palette, cx))
            .collect();

        v_flex()
            .id("harn-sidebar")
            .track_focus(&self.sidebar_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.sidebar_focus, cx);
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
                                    .gap(px(6.))
                                    .child(div().size(px(6.)).rounded_full().bg(palette.ready))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_medium()
                                            .text_color(palette.fg_muted)
                                            .child(self.catalog.environment_name.clone()),
                                    ),
                            )
                            .child(micro_icon_button(
                                "env-add-project",
                                IconName::Plus,
                                palette,
                            )),
                    )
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
                                this.project_collapsed = !this.project_collapsed;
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
                                            .child(self.catalog.project_name.clone()),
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
                    ),
            )
            .child(self.render_quota_hud(palette))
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
                .child(icon_action_button(
                    "sidebar-search",
                    IconName::Search,
                    palette,
                ))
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
                .child(icon_action_button(
                    "sidebar-new-thread",
                    LucideIcon::SquarePen,
                    palette,
                ))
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
        let is_selected = ws.id == self.active_workspace_id;
        let ws_id = ws.id.clone();
        let tab_count = self.catalog.threads_for_workspace(&ws.id).len();
        let is_root = ws.kind == SampleWorkspaceKind::ProjectFolder;
        let subtitle = match (is_root, tab_count > 1) {
            (true, true) => format!("{} · Project folder · {tab_count} tabs", ws.branch),
            (true, false) => format!("{} · Project folder", ws.branch),
            (false, true) => format!("{} · {tab_count} tabs", ws.branch),
            (false, false) => ws.branch.clone(),
        };
        let visual_depth = self
            .catalog
            .workspace_depth(&ws.id)
            .min(MAX_VISUAL_TREE_DEPTH);
        let indent = px(10. + (visual_depth as f32) * 14.);

        h_flex()
            .id(SharedString::from(format!("ws-row-{}", ws.id)))
            .relative()
            .w_full()
            .mb(px(2.))
            .pl(indent)
            .pr_2()
            .py(px(6.))
            .gap_2()
            .rounded(px(7.))
            .cursor_pointer()
            .when(is_selected, |el| el.bg(palette.active))
            .hover(|style| style.bg(palette.hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.sidebar_focus, cx);
                this.select_workspace(&ws_id, window, cx);
            }))
            .when(visual_depth > 0, |el| {
                // L-shaped child worktree connector matching `.harn-child-branch::before`.
                let connector_left = px(10. + ((visual_depth - 1) as f32) * 14.);
                el.child(
                    div()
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
                                    .text_color(if is_selected {
                                        palette.fg
                                    } else {
                                        palette.fg_2
                                    })
                                    .child(ws.title),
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
            .child(render_status_glyph(ws.state, palette))
            .into_any_element()
    }

    fn render_quota_hud(&self, palette: HarnPalette) -> impl IntoElement {
        h_flex()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .gap(px(6.))
            .items_center()
            .border_t_1()
            .border_color(palette.border)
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
                    .child(
                        Icon::new(IconName::Settings)
                            .size(px(15.))
                            .text_color(palette.fg_2),
                    ),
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
