//! Right Diff inspector panel backed by GPUI Kit's virtualized `Diff` component with Harn header
//! chrome and focus-safe refresh controls.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{ElementExt as _, StyledExt as _};
use gpui_kit::component::diff::{
    Diff, DiffChangeIndicator, DiffFile, DiffFileStatus, DiffHoverHighlight, DiffHunkSeparator,
};
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Focusable as _, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, WindowControlArea, div, px,
};

use super::WorkbenchView;
use super::chrome::{PANE_HEADER_HEIGHT_PX, icon_action_button};
use crate::diff_model::DiffDocument;
use crate::theme::HarnPalette;

/// Per-file stats and truncation metadata preserved from [`DiffDocument`] across patch parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DiffFileMeta {
    pub(super) additions: usize,
    pub(super) deletions: usize,
    pub(super) is_truncated: bool,
}

/// Builds a lookup table keyed by each file's primary display path (first entry wins on
/// duplicate paths, matching [`DiffDocument::file_by_display_path`] and `DiffState`).
pub(super) fn build_diff_file_meta(doc: &DiffDocument) -> Rc<HashMap<String, DiffFileMeta>> {
    let mut map = HashMap::with_capacity(doc.files.len());
    for file in &doc.files {
        map.entry(file.display_path().to_owned())
            .or_insert(DiffFileMeta {
                additions: file.additions,
                deletions: file.deletions,
                is_truncated: file.is_truncated,
            });
    }
    Rc::new(map)
}

impl WorkbenchView {
    pub(super) fn render_diff_panel(
        &self,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono_font = self.fonts.mono.clone();
        let header_mono = mono_font.clone();
        let header_meta = Rc::clone(&self.diff_file_meta);
        let notice_meta = Rc::clone(&self.diff_file_meta);

        v_flex()
            .id("harn-diff-panel")
            .track_focus(&self.diff_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    // Respect child controls (e.g. `collapse-file` and hunk fold buttons) that call
                    // `window.prevent_default()` to avoid stealing focus; otherwise focus `diff_state`
                    // and suppress GPUI's default `track_focus` handler on outer `diff_focus`.
                    if !window.default_prevented() {
                        let focus_handle = this.diff_state.focus_handle(cx);
                        if !focus_handle.is_focused(window) {
                            window.focus(&focus_handle, cx);
                        }
                        window.prevent_default();
                    }
                }),
            )
            .size_full()
            .bg(palette.drawer)
            .child(self.render_diff_header(palette, cx))
            .child(
                div()
                    .id("diff-inspector-viewport")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        Diff::new(&self.diff_state)
                            .size_full()
                            .border_0()
                            .bg(palette.code_bg)
                            .line_number(true)
                            .sticky_header(true)
                            .soft_wrap(false)
                            .hover_highlight(DiffHoverHighlight::Both)
                            .hunk_separator(DiffHunkSeparator::Metadata)
                            .change_indicator(DiffChangeIndicator::Signs)
                            .render_header(move |file, _window, _cx| {
                                render_diff_file_header(
                                    file,
                                    header_meta.get(file.path().as_str()).copied(),
                                    palette,
                                    header_mono.clone(),
                                )
                            })
                            .notice(move |file, _window, _cx| {
                                render_diff_file_notice(
                                    file,
                                    notice_meta.get(file.path().as_str()).copied(),
                                    palette,
                                )
                            }),
                    )
                    .contain_text_selection("diff-panel-selection"),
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
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(13.))
                            .font_semibold()
                            .text_color(palette.fg)
                            .child("Changes"),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .overflow_hidden()
                            .h(px(24.))
                            .px(px(6.))
                            .gap(px(3.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.hover))
                            .text_size(px(11.5))
                            .font_medium()
                            .text_color(palette.fg_2)
                            .child(div().min_w_0().truncate().child("Working tree"))
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .size(px(11.))
                                    .flex_shrink_0()
                                    .text_color(palette.fg_muted),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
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
                    .flex_shrink_0()
                    .gap(px(2.))
                    .child(
                        icon_action_button("diff-refresh-btn", LucideIcon::RefreshCw, palette)
                            .test_support()
                            // Prevent bubbling into `harn-diff-panel` so refreshing keeps focus in
                            // whichever pane the user was typing in.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_diff_snapshot(cx);
                            })),
                    )
                    .child(
                        icon_action_button("diff-collapse-btn", IconName::PanelRightClose, palette)
                            .test_support()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_diff(window, cx);
                            })),
                    ),
            )
    }
}

fn render_diff_file_header(
    file: &DiffFile,
    meta: Option<DiffFileMeta>,
    palette: HarnPalette,
    mono_font: SharedString,
) -> AnyElement {
    let (label, status_bg, status_fg) = match file.status() {
        DiffFileStatus::Added => ("added", palette.ready_bg, palette.ready_fg),
        DiffFileStatus::Deleted => ("deleted", palette.error_bg, palette.error_fg),
        DiffFileStatus::Renamed => ("renamed", palette.running_bg, palette.running_fg),
        DiffFileStatus::Copied => ("copied", palette.running_bg, palette.running_fg),
        DiffFileStatus::Conflicted => ("conflict", palette.decision_bg, palette.decision_fg),
        _ => ("modified", palette.running_bg, palette.running_fg),
    };
    let display_path: SharedString = match (file.original_path(), file.modified_path()) {
        (Some(old), Some(new)) if old != new => format!("{old} → {new}").into(),
        _ => file.path().clone(),
    };
    let (additions, deletions) = meta.map_or((file.additions(), file.deletions()), |m| {
        (m.additions, m.deletions)
    });
    let show_stats = !file.is_binary() && (additions > 0 || deletions > 0);

    h_flex()
        .w_full()
        .min_w_0()
        .h(px(26.))
        .justify_between()
        .gap_2()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(status_bg)
                        .text_size(px(10.))
                        .font_medium()
                        .text_color(status_fg)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono_font.clone())
                        .text_size(px(12.))
                        .text_color(palette.fg)
                        .child(display_path),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap(px(8.))
                .when(show_stats, |el| {
                    el.child(
                        h_flex()
                            .id("diff-file-stats")
                            .aria_label(format!("+{additions} -{deletions}"))
                            .test_support()
                            .gap(px(4.))
                            .font_family(mono_font)
                            .text_size(px(11.5))
                            .child(
                                div()
                                    .text_color(palette.diff_add_fg)
                                    .child(format!("+{additions}")),
                            )
                            .child(
                                div()
                                    .text_color(palette.diff_del_fg)
                                    .child(format!("-{deletions}")),
                            ),
                    )
                })
                .child(
                    Icon::new(IconName::ExternalLink)
                        .size(px(12.))
                        .text_color(palette.fg_muted),
                ),
        )
        .into_any_element()
}

fn render_diff_file_notice(
    file: &DiffFile,
    meta: Option<DiffFileMeta>,
    palette: HarnPalette,
) -> Option<AnyElement> {
    let is_truncated = meta.is_some_and(|m| m.is_truncated) || file.is_truncated();
    let message = if file.is_binary() {
        "Binary file diff is not displayed."
    } else if is_truncated {
        "File diff truncated due to size limits."
    } else if file.status() == DiffFileStatus::Renamed {
        "Renamed without textual changes."
    } else if file.status() == DiffFileStatus::Added {
        "Empty file added."
    } else if file.status() == DiffFileStatus::Deleted {
        "Empty file deleted."
    } else if file.status() == DiffFileStatus::Modified {
        "No textual changes."
    } else {
        return None;
    };

    Some(
        div()
            .id("diff-file-notice")
            .aria_label(message)
            .test_support()
            .w_full()
            .px_3()
            .py(px(10.))
            .text_size(px(12.))
            .text_color(palette.fg_muted)
            .child(message)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::build_diff_file_meta;
    use crate::diff_model::{DiffDocument, DiffFileData, DiffFileKind, DiffRevision};

    #[test]
    fn build_diff_file_meta_keeps_first_entry_for_duplicate_paths() {
        let first = DiffFileData {
            status: DiffFileKind::Modified,
            old_path: Some("src/dup.rs".to_owned()),
            new_path: Some("src/dup.rs".to_owned()),
            additions: 10,
            deletions: 2,
            is_binary: false,
            is_truncated: true,
            hunks: Vec::new(),
        };
        let second = DiffFileData {
            status: DiffFileKind::Modified,
            old_path: Some("src/dup.rs".to_owned()),
            new_path: Some("src/dup.rs".to_owned()),
            additions: 99,
            deletions: 88,
            is_binary: false,
            is_truncated: false,
            hunks: Vec::new(),
        };
        let doc = DiffDocument::new(DiffRevision::initial(), vec![first, second]);
        let meta = build_diff_file_meta(&doc);
        let entry = meta
            .get("src/dup.rs")
            .copied()
            .expect("duplicate path metadata should be recorded");
        assert_eq!(entry.additions, 10);
        assert_eq!(entry.deletions, 2);
        assert!(entry.is_truncated);
    }
}
