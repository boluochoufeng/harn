//! Displays captured per-turn changes using the shared Web-aligned `ReportedEdits` card.

use super::{
    find::DrawerKind,
    live::LiveReader,
    navigation::{DisclosureKey as Key, ReadingAction},
    primitives::{
        EditBadgeKind, count_diff_stats, format_edit_row_path, render_chevron,
        render_diff_stat_pair, render_edit_badge, reported_edits_card_shell,
    },
};
use crate::{
    timeline::ProjectedTurn,
    ui::{HarnFonts, HarnPalette},
};
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use harn_protocol::{FileChangeEntry, FileChangeKind};

/// Keeps the collapsed file list compact on large turns.
pub(super) const FILE_LIMIT: usize = 5;

pub(super) fn captured_diff(changes: &[FileChangeEntry]) -> String {
    changes
        .iter()
        .filter_map(|c| c.diff.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

struct SummarizedEditFile<'a> {
    path: &'a str,
    old_path: &'a str,
    badge: EditBadgeKind,
    additions: usize,
    deletions: usize,
    changes: &'a [FileChangeEntry],
}

fn summarize_file<'a>(path: &'a str, changes: &'a [FileChangeEntry]) -> SummarizedEditFile<'a> {
    let mut badge = EditBadgeKind::Modified;
    let mut old_path = path;
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for (idx, entry) in changes.iter().enumerate() {
        let entry_badge = EditBadgeKind::from_protocol(&entry.change);
        if idx == 0 || entry_badge != EditBadgeKind::Modified {
            badge = entry_badge;
        }
        if matches!(entry.change, FileChangeKind::Update { move_path: Some(_) }) {
            old_path = entry.path.as_str();
        }
        if let Some(diff) = entry.diff.as_deref() {
            let (add, del) = count_diff_stats(diff);
            additions += add;
            deletions += del;
        }
    }
    SummarizedEditFile {
        path,
        old_path,
        badge,
        additions,
        deletions,
        changes,
    }
}

impl LiveReader {
    pub(super) fn edits(
        &mut self,
        t: &ProjectedTurn,
        p: HarnPalette,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let count = t.edits.files.len();
        if count == 0 {
            return None;
        }
        let mono_font = HarnFonts::global(cx).mono;
        let open = self.open(&t.key, &Key::Edits, true);
        let all = self.open(&t.key, &Key::MoreFiles, false);

        let files: Vec<SummarizedEditFile<'_>> = t
            .edits
            .files
            .iter()
            .map(|(path, changes)| summarize_file(path, changes))
            .collect();
        let total_add: usize = files.iter().map(|f| f.additions).sum();
        let total_del: usize = files.iter().map(|f| f.deletions).sum();
        let summary_label = format!("Edited {count} file{}", if count == 1 { "" } else { "s" });

        let toggle_dispatch = self.dispatch.clone();
        let toggle_action = ReadingAction::Toggle(t.key.clone(), Key::Edits, !open);
        let header_left = h_flex()
            .id("edits-toggle")
            .test_support()
            .aria_label(summary_label.clone())
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .cursor_pointer()
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                toggle_dispatch(toggle_action.clone(), w, cx);
            })
            .child(render_chevron(open, 13., p.fg_muted))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .font_medium()
                    .text_color(p.fg)
                    .child(summary_label),
            )
            .children(render_diff_stat_pair(
                total_add,
                total_del,
                p,
                mono_font.clone(),
            ))
            .into_any_element();

        let body = open.then(|| {
            let mut rows = v_flex().w_full();
            let visible_limit = if all { count } else { FILE_LIMIT };
            for (i, file) in files.iter().take(visible_limit).enumerate() {
                let file_key = Key::File(file.path.to_owned());
                let expanded = self.open(&t.key, &file_key, false);
                let display = format_edit_row_path(file.old_path, file.path);
                let row_dispatch = self.dispatch.clone();
                let row_action = ReadingAction::Toggle(t.key.clone(), file_key.clone(), !expanded);
                let row_aria = format!(
                    "{} {}",
                    if expanded { "▾" } else { "›" },
                    display.full_label
                );

                let row_header = h_flex()
                    .id(SharedString::from(format!("edit-file-{i}")))
                    .test_support()
                    .aria_label(row_aria)
                    .w_full()
                    .px_3()
                    .py(px(6.))
                    .gap_3()
                    .justify_between()
                    .when(i > 0, |row| row.border_t_1().border_color(p.border_subtle))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        row_dispatch(row_action.clone(), w, cx);
                    })
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_2()
                            .child(render_chevron(expanded, 12., p.fg_muted))
                            .child(render_edit_badge(file.badge, p, mono_font.clone()))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap_2()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_family(mono_font.clone())
                                            .text_size(px(12.))
                                            .font_medium()
                                            .text_color(p.fg)
                                            .child(display.primary),
                                    )
                                    .when(!display.secondary.is_empty(), |r| {
                                        r.child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .font_family(mono_font.clone())
                                                .text_size(px(11.5))
                                                .text_color(p.fg_muted)
                                                .child(display.secondary),
                                        )
                                    }),
                            ),
                    )
                    .children(render_diff_stat_pair(
                        file.additions,
                        file.deletions,
                        p,
                        mono_font.clone(),
                    ));

                let mut file_block = v_flex().w_full().child(row_header);
                if expanded {
                    let patch = captured_diff(file.changes);
                    let diff_pane = if patch.trim().is_empty() {
                        div()
                            .w_full()
                            .border_t_1()
                            .border_color(p.border_subtle)
                            .bg(p.code_bg)
                            .px_3()
                            .py_2()
                            .text_size(px(11.5))
                            .text_color(p.fg_muted)
                            .child("No textual diff reported.")
                            .into_any_element()
                    } else {
                        div()
                            .w_full()
                            .border_t_1()
                            .border_color(p.border_subtle)
                            .bg(p.code_bg)
                            .child(self.drawer(&t.key, file_key, &patch, DrawerKind::Diff, p, cx))
                            .into_any_element()
                    };
                    file_block = file_block.child(diff_pane);
                }
                rows = rows.child(file_block);
            }

            if count > FILE_LIMIT {
                let hidden = count - FILE_LIMIT;
                let more_label = if all {
                    "Show fewer files".to_owned()
                } else {
                    format!(
                        "Show {hidden} more file{}",
                        if hidden == 1 { "" } else { "s" }
                    )
                };
                let more_dispatch = self.dispatch.clone();
                let more_action = ReadingAction::Toggle(t.key.clone(), Key::MoreFiles, !all);
                rows = rows.child(
                    h_flex()
                        .id("more-files")
                        .test_support()
                        .aria_label(more_label.clone())
                        .w_full()
                        .px_3()
                        .py(px(6.))
                        .gap(px(6.))
                        .border_t_1()
                        .border_color(p.border_subtle)
                        .text_size(px(11.5))
                        .text_color(p.fg_muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            more_dispatch(more_action.clone(), w, cx);
                        })
                        .child(
                            Icon::new(if all {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(12.))
                            .text_color(p.fg_muted),
                        )
                        .child(more_label),
                );
            }

            rows.into_any_element()
        });

        // Reserve the right header slot for Workspace Diff review in the upcoming diff milestone.
        Some(reported_edits_card_shell(open, header_left, None, body, p))
    }
}
