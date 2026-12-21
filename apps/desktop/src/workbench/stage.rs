//! Center conversation stage header and scrollable reading shell.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{ElementExt as _, StyledExt as _};
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, StyleRefinement, Styled as _,
    TestSupportExt as _, WindowControlArea, div, px,
};

use super::WorkbenchView;
use super::chrome::{
    PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, icon_action_button, render_status_glyph,
};
use crate::layout::MIN_STAGE_WIDTH_PX;
use crate::sample::SampleThread;
use crate::theme::HarnPalette;

impl WorkbenchView {
    pub(super) fn render_stage(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let threads: Vec<_> = self
            .catalog
            .threads_for_workspace(&self.active_workspace_id)
            .into_iter()
            .cloned()
            .collect();
        let active_thread = self.catalog.thread(&self.active_thread_id).cloned();
        let weak_workbench = cx.entity().downgrade();
        let list_style = StyleRefinement::default()
            .pt(px(24.))
            .pb(px(24.))
            .pl(px(28.))
            .pr(px(28.));

        let scroller = MessageScroller::new(
            "stage-reading-scroll",
            self.stage_scroller.clone(),
            move |index, _window, cx| {
                let Some(workbench) = weak_workbench.upgrade() else {
                    return div().into_any_element();
                };
                workbench.update(cx, |this, cx| {
                    this.render_stage_turn_row(index, palette, cx)
                })
            },
        )
        .with_list_style(list_style)
        .with_bottom_fade(palette.canvas)
        .with_jump_button_label("Jump to latest")
        .with_jump_button_renderer(move |button| {
            button
                .label("Jump to latest")
                .px_3()
                .h(px(30.))
                .bg(palette.elevated)
                .border_color(palette.border_strong)
                .text_color(palette.fg)
        })
        .size_full();

        v_flex()
            .id("harn-stage")
            .size_full()
            .min_w(px(MIN_STAGE_WIDTH_PX))
            .bg(palette.canvas)
            .child(self.render_stage_header(threads, palette, cx))
            .child(
                div()
                    .id("stage-reading-container")
                    .track_focus(&self.stage_focus)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            // Preserve focus on descendant `TextView`s so Mod+A and selection stay
                            // anchored to the clicked turn while empty-space clicks focus the stage.
                            if !this.stage_focus.contains_focused(window, cx) {
                                window.focus(&this.stage_focus, cx);
                            }
                        }),
                    )
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .size_full()
                            .child(scroller)
                            .contain_text_selection("stage-reading-selection"),
                    ),
            )
            .child(self.render_composer_dock(active_thread.as_ref(), palette, cx))
    }

    fn render_stage_turn_row(
        &mut self,
        index: usize,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(turn) = self
            .catalog
            .thread(&self.active_thread_id)
            .and_then(|thread| thread.turns.get(index))
            .cloned()
        else {
            return div().into_any_element();
        };
        let text_view = self.ensure_turn_view(&turn.id, &turn.response_markdown, cx);
        v_flex()
            .w_full()
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .child(self.render_turn(turn, text_view, palette, cx)),
            )
            .into_any_element()
    }

    fn render_stage_header(
        &self,
        threads: Vec<SampleThread>,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let thread_count = threads.len();
        let tab_elements: Vec<AnyElement> = threads
            .into_iter()
            .enumerate()
            .map(|(idx, thread)| self.render_thread_tab(idx, thread, thread_count, palette, cx))
            .collect();

        let (total_add, total_del) = self.catalog.total_diff_stats();
        let sidebar_collapsed = !self.layout.sidebar().is_visible();
        let diff_visible = self.layout.diff().is_visible();
        let stage_header_pl = if sidebar_collapsed {
            px(TRAFFIC_LIGHT_INSET_PX)
        } else {
            px(14.)
        };
        let active_branch = self
            .catalog
            .workspace(&self.active_workspace_id)
            .map_or("main", |ws| ws.branch.as_str())
            .to_owned();

        h_flex()
            .h(px(PANE_HEADER_HEIGHT_PX))
            .w_full()
            .pl(stage_header_pl)
            .pr(px(14.))
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .window_control_area(WindowControlArea::Drag)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(6.))
                    .when(sidebar_collapsed, |el| {
                        el.child(
                            icon_action_button(
                                "stage-open-sidebar",
                                IconName::PanelLeftOpen,
                                palette,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.toggle_sidebar(window, cx);
                                },
                            )),
                        )
                        .child(
                            h_flex()
                                .min_w_0()
                                .overflow_hidden()
                                .mr_1()
                                .gap(px(4.))
                                .font_family(self.fonts.mono.clone())
                                .text_size(px(12.))
                                .text_color(palette.fg_muted)
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .child(self.catalog.project_name.clone()),
                                )
                                .child(div().flex_shrink_0().child("/"))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(palette.fg_2)
                                        .child(active_branch),
                                ),
                        )
                    })
                    .children(tab_elements)
                    .child(icon_action_button("stage-new-tab", IconName::Plus, palette))
                    .child(icon_action_button(
                        "stage-thread-actions",
                        IconName::Ellipsis,
                        palette,
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .id("stage-open-editor")
                            .h(px(28.))
                            .px_2()
                            .gap(px(5.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.hover))
                            .child(
                                Icon::new(IconName::ExternalLink)
                                    .size(px(13.))
                                    .text_color(palette.fg_2),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(palette.fg_2)
                                    .child("Open"),
                            ),
                    )
                    .child(
                        h_flex()
                            .id("stage-toggle-diff")
                            .test_support()
                            .h(px(28.))
                            .px(px(10.))
                            .gap(px(6.))
                            .rounded(px(7.))
                            .border_1()
                            .border_color(palette.border_strong)
                            .when(diff_visible, |el| el.bg(palette.active))
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.hover))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_diff(window, cx);
                            }))
                            .child(
                                Icon::new(LucideIcon::FileDiff)
                                    .size(px(13.))
                                    .text_color(palette.fg),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(palette.fg)
                                    .child("Diff"),
                            )
                            .child(
                                h_flex()
                                    .gap(px(4.))
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(11.5))
                                    .child(
                                        div()
                                            .text_color(palette.diff_add_fg)
                                            .child(format!("+{total_add}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(palette.diff_del_fg)
                                            .child(format!("-{total_del}")),
                                    ),
                            ),
                    )
                    .child(
                        bordered_icon_button("stage-add-side-pane", IconName::Plus, palette)
                            .test_support()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_diff_panel(window, cx);
                            })),
                    ),
            )
    }

    fn render_thread_tab(
        &self,
        index: usize,
        thread: SampleThread,
        thread_count: usize,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_active = thread.id == self.active_thread_id;
        let thread_id = thread.id.clone();

        h_flex()
            .id(SharedString::from(format!("tab-{}", thread.id)))
            .h(px(28.))
            .min_w(px(64.))
            .overflow_hidden()
            .px(px(10.))
            .gap(px(6.))
            .rounded(px(7.))
            .cursor_pointer()
            .when(is_active, |el| el.bg(palette.active))
            .hover(|style| style.bg(palette.hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.stage_focus, cx);
                this.select_thread(&thread_id, window, cx);
            }))
            .child(render_status_glyph(thread.state, palette))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .font_medium()
                    .text_color(if is_active {
                        palette.fg
                    } else {
                        palette.fg_muted
                    })
                    .child(thread.title),
            )
            .when(thread_count > 1, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(palette.fg_muted)
                        .child(thread.driver_label),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(self.fonts.mono.clone())
                        .text_size(px(11.))
                        .text_color(palette.fg_muted)
                        .child((index + 1).to_string()),
                )
            })
            .into_any_element()
    }
}

/// Bordered 28x28 icon button matching Web `StageHeader` right-hand side-panel actions.
fn bordered_icon_button(
    id: &'static str,
    icon: impl IconNamed,
    palette: HarnPalette,
) -> Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .size(px(28.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(7.))
        .border_1()
        .border_color(palette.border_strong)
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
        .child(Icon::new(icon).size(px(14.)).text_color(palette.fg_2))
}
