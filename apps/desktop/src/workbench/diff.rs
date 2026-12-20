//! Right Diff inspector panel mirroring Harn Web's `DiffPaneHeader` and `DiffFileCard`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WindowControlArea, div, px,
};

use super::WorkbenchView;
use super::chrome::{PANE_HEADER_HEIGHT_PX, icon_action_button};
use crate::sample::{SampleDiffFile, SampleDiffRow, SampleDiffRowKind, SampleFileStatus};
use crate::theme::HarnPalette;

impl WorkbenchView {
    pub(super) fn render_diff_panel(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let files = self.catalog.diff_files.clone();
        let file_cards: Vec<AnyElement> = files
            .into_iter()
            .map(|file| self.render_diff_file_card(file, palette, cx))
            .collect();

        v_flex()
            .id("harn-diff-panel")
            .track_focus(&self.diff_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.diff_focus, cx);
                }),
            )
            .size_full()
            .bg(palette.drawer)
            .child(self.render_diff_header(palette, cx))
            .child(
                v_flex()
                    .id("diff-files-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_3()
                    .gap_3()
                    .children(file_cards),
            )
    }

    fn render_diff_header(&self, palette: HarnPalette, cx: &mut Context<Self>) -> impl IntoElement {
        let (total_add, total_del) = self.catalog.total_diff_stats();

        h_flex()
            .h(px(PANE_HEADER_HEIGHT_PX))
            .px_3()
            .justify_between()
            .border_b_1()
            .border_color(palette.border)
            .window_control_area(WindowControlArea::Drag)
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_semibold()
                            .text_color(palette.fg)
                            .child("Changes"),
                    )
                    .child(
                        h_flex()
                            .h(px(24.))
                            .px(px(6.))
                            .gap(px(3.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.hover))
                            .text_size(px(11.5))
                            .font_medium()
                            .text_color(palette.fg_2)
                            .child("Working tree")
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .size(px(11.))
                                    .text_color(palette.fg_muted),
                            ),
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
                h_flex()
                    .gap(px(2.))
                    .child(icon_action_button(
                        "diff-refresh-btn",
                        LucideIcon::RefreshCw,
                        palette,
                    ))
                    .child(
                        icon_action_button("diff-collapse-btn", IconName::PanelRightClose, palette)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_diff(window, cx);
                            })),
                    ),
            )
    }

    fn render_diff_file_card(
        &self,
        file: SampleDiffFile,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let collapsed = self.collapsed_diff_files.contains(&file.path);
        let toggle_path = file.path.clone();
        let body_id = SharedString::from(format!("diff-body-{}", file.path));
        let (status_bg, status_fg) = match file.status {
            SampleFileStatus::Added => (palette.ready_bg, palette.ready_fg),
            SampleFileStatus::Modified => (palette.running_bg, palette.running_fg),
            SampleFileStatus::Deleted => (palette.error_bg, palette.error_fg),
        };
        let row_elements: Vec<AnyElement> = if collapsed {
            Vec::new()
        } else {
            file.rows
                .into_iter()
                .enumerate()
                .map(|(row_idx, row)| self.render_diff_row(&file.path, row_idx, row, palette, cx))
                .collect()
        };

        v_flex()
            .rounded(px(8.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.code_bg)
            .overflow_hidden()
            .child(
                h_flex()
                    .id(SharedString::from(format!("diff-head-{}", file.path)))
                    .h(px(34.))
                    .px(px(10.))
                    .justify_between()
                    .gap_2()
                    .bg(palette.elevated)
                    .when(!collapsed, |el| {
                        el.border_b_1().border_color(palette.border)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.diff_focus, cx);
                        if !this.collapsed_diff_files.remove(&toggle_path) {
                            this.collapsed_diff_files.insert(toggle_path.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.))
                            .child(
                                Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(12.))
                                .text_color(palette.fg_muted),
                            )
                            .child(
                                div()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(status_bg)
                                    .text_size(px(10.))
                                    .font_medium()
                                    .text_color(status_fg)
                                    .child(file.status.label()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(12.))
                                    .text_color(palette.fg)
                                    .child(file.path),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .gap(px(4.))
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(11.5))
                                    .child(
                                        div()
                                            .text_color(palette.diff_add_fg)
                                            .child(format!("+{}", file.additions)),
                                    )
                                    .child(
                                        div()
                                            .text_color(palette.diff_del_fg)
                                            .child(format!("-{}", file.deletions)),
                                    ),
                            )
                            .child(
                                Icon::new(IconName::ExternalLink)
                                    .size(px(12.))
                                    .text_color(palette.fg_muted),
                            ),
                    ),
            )
            .when(!collapsed, |card| {
                card.child(
                    v_flex()
                        .id(body_id)
                        .w_full()
                        .overflow_x_scroll()
                        .py_1()
                        .children(row_elements),
                )
            })
            .into_any_element()
    }

    fn render_diff_row(
        &self,
        file_path: &str,
        row_idx: usize,
        row: SampleDiffRow,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if row.kind == SampleDiffRowKind::HunkHeader {
            return div()
                .w_full()
                .px_3()
                .py(px(4.))
                .bg(palette.elevated)
                .border_y_1()
                .border_color(palette.border_subtle)
                .font_family(self.fonts.mono.clone())
                .text_size(px(11.))
                .text_color(palette.fg_muted)
                .whitespace_nowrap()
                .child(row.text)
                .into_any_element();
        }

        let is_selected = self
            .selected_diff_row
            .as_ref()
            .is_some_and(|(sel_path, sel_idx)| sel_path == file_path && *sel_idx == row_idx);
        let click_path = file_path.to_owned();

        let (base_bg, fg, sign) = match row.kind {
            SampleDiffRowKind::HunkHeader => unreachable!(),
            SampleDiffRowKind::Context => (palette.code_bg, palette.fg_2, " "),
            SampleDiffRowKind::Added => (palette.diff_add_bg, palette.diff_add_fg, "+"),
            SampleDiffRowKind::Deleted => (palette.diff_del_bg, palette.diff_del_fg, "-"),
        };
        let bg = if is_selected {
            palette.running_bg
        } else {
            base_bg
        };
        let old_label = row
            .old_line
            .map_or_else(String::new, |line| line.to_string());
        let new_label = row
            .new_line
            .map_or_else(String::new, |line| line.to_string());

        h_flex()
            .id(SharedString::from(format!(
                "diff-row-{file_path}-{row_idx}"
            )))
            .w_full()
            .h(px(21.))
            .px_2()
            .gap(px(6.))
            .bg(bg)
            .cursor_pointer()
            .hover(|style| style.bg(palette.hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.diff_focus, cx);
                this.selected_diff_row = Some((click_path.clone(), row_idx));
                cx.notify();
            }))
            .font_family(self.fonts.mono.clone())
            .text_size(px(12.))
            .child(
                div()
                    .w(px(28.))
                    .flex_shrink_0()
                    .text_right()
                    .text_color(palette.fg_muted)
                    .child(old_label),
            )
            .child(
                div()
                    .w(px(28.))
                    .flex_shrink_0()
                    .text_right()
                    .text_color(palette.fg_muted)
                    .child(new_label),
            )
            .child(div().w(px(12.)).flex_shrink_0().text_color(fg).child(sign))
            .child(div().whitespace_nowrap().text_color(fg).child(row.text))
            .into_any_element()
    }
}
