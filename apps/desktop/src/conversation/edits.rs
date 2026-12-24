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
    review::{
        CapturedLineJumpSpec, CapturedPatchLine, DiffAnchorSide, DiffJumpTarget, DiffLineTarget,
        normalize_workspace_relative_path, parse_captured_patch,
    },
    timeline::ProjectedTurn,
    ui::{HarnFonts, HarnPalette},
};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use harn_protocol::{DiffScope, FileChangeEntry, FileChangeKind, WorkspaceId};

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

fn edit_target(workspace_id: &WorkspaceId, target: CapturedLineJumpSpec) -> DiffJumpTarget {
    DiffJumpTarget::Line(DiffLineTarget {
        workspace_id: workspace_id.clone(),
        scope: DiffScope::WorkingTree,
        file_path: target.file_path,
        alternate_file_path: target.alternate_file_path,
        side: target.side,
        start_line: target.start_line,
        end_line: target.end_line,
        hunk_fingerprint: None,
        evidence: Some(target.evidence),
        annotation_id: None,
        source_label: Some("Reported edit".into()),
        historical_note: None,
    })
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

        let workspace_id = self.workspace_id.clone();
        let workspace_root = self.workspace_root.as_deref();
        let mut turn_review_paths = std::collections::HashSet::new();
        let normalized_paths: Vec<Vec<_>> = files
            .iter()
            .map(|file| {
                file.changes
                    .iter()
                    .map(|entry| {
                        let root = workspace_root?;
                        let old = normalize_workspace_relative_path(root, &entry.path)?;
                        let new = normalize_workspace_relative_path(root, file.path)?;
                        turn_review_paths.extend([old.clone(), new.clone()]);
                        Some((old, new))
                    })
                    .collect()
            })
            .collect();

        let header_right = workspace_id
            .clone()
            .filter(|_| !turn_review_paths.is_empty())
            .map(|ws_id| {
                self.reading_button(
                    "edits-review-btn",
                    ReadingAction::OpenTurnReview {
                        workspace_id: ws_id,
                        paths: turn_review_paths,
                    },
                )
                .test_support()
                .aria_label("Review edited files in Diff")
                .h(px(22.))
                .px(px(7.))
                .gap(px(4.))
                .rounded(px(5.))
                .border_1()
                .border_color(p.border_strong)
                .bg(p.canvas)
                .text_size(px(11.))
                .font_medium()
                .text_color(p.fg_2)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover).text_color(p.fg))
                .child("Review")
                .child(
                    Icon::new(LucideIcon::ArrowUpRight)
                        .size(px(11.))
                        .text_color(p.fg_muted),
                )
                .into_any_element()
            });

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

        let has_workspace = workspace_root.is_some();
        let body = open.then(|| {
            let mut rows = v_flex().w_full();
            let visible_limit = if all { count } else { FILE_LIMIT };
            for (i, file) in files.iter().take(visible_limit).enumerate() {
                let file_key = Key::File(file.path.to_owned());
                let expanded = self.open(&t.key, &file_key, false);
                let display = format_edit_row_path(file.old_path, file.path);
                let paths = &normalized_paths[i];
                let primary_norm = paths.iter().flatten().next().map(|(_, new)| new.clone());
                let alt_norm = paths
                    .iter()
                    .flatten()
                    .find_map(|(old, new)| (old != new).then(|| old.clone()));
                let row_action = ReadingAction::Toggle(t.key.clone(), file_key.clone(), !expanded);
                let row_aria = format!(
                    "{} {}",
                    if expanded { "▾" } else { "›" },
                    display.full_label
                );

                let file_jump_btn =
                    workspace_id
                        .clone()
                        .zip(primary_norm.clone())
                        .map(|(ws_id, norm_path)| {
                            let aria = format!("Open {norm_path} in Diff");
                            self.reading_button(
                                SharedString::from(format!("edit-file-open-{i}")),
                                ReadingAction::OpenDiffTarget(DiffJumpTarget::File {
                                    workspace_id: ws_id,
                                    scope: DiffScope::WorkingTree,
                                    file_path: norm_path,
                                    alternate_file_path: alt_norm,
                                    source_label: Some("Reported edit".to_owned()),
                                }),
                            )
                            .test_support()
                            .aria_label(aria)
                            .size(px(20.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.active))
                            .child(
                                Icon::new(LucideIcon::ArrowUpRight)
                                    .size(px(11.5))
                                    .text_color(p.fg_muted),
                            )
                        });

                let row_header = self
                    .reading_button(SharedString::from(format!("edit-file-{i}")), row_action)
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
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .when(primary_norm.is_none() && has_workspace, |el| {
                                el.child(
                                    div()
                                        .id(SharedString::from(format!("edit-file-outside-{i}")))
                                        .test_support()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(p.elevated_2)
                                        .text_size(px(10.))
                                        .text_color(p.fg_muted)
                                        .child("Outside workspace"),
                                )
                            })
                            .children(render_diff_stat_pair(
                                file.additions,
                                file.deletions,
                                p,
                                mono_font.clone(),
                            ))
                            .children(file_jump_btn),
                    );

                let mut file_block = v_flex().w_full().child(row_header);
                if expanded {
                    let has_find_hit = self.find.as_ref().is_some_and(|f| {
                        f.temporary_open
                            .contains(&(t.key.clone(), file_key.clone()))
                    });
                    let diff_pane = if !has_find_hit
                        && let Some(ws_id) = workspace_id.as_ref()
                        && primary_norm.is_some()
                    {
                        // A later edit at a rename destination has its own Old path.
                        let parsed_entries: Vec<_> = file
                            .changes
                            .iter()
                            .zip(paths)
                            .filter_map(|(entry, paths)| {
                                let raw = entry
                                    .diff
                                    .as_deref()
                                    .filter(|diff| !diff.trim().is_empty())?;
                                let parsed = paths
                                    .as_ref()
                                    .map(|(old, new)| parse_captured_patch(raw, old, new));
                                Some((raw, parsed))
                            })
                            .collect();
                        let any_reliable = parsed_entries
                            .iter()
                            .any(|(_, e)| e.as_ref().is_some_and(|p| p.has_reliable_coords));
                        if parsed_entries.is_empty() {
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
                        } else if any_reliable {
                            let mut entries_col = v_flex()
                                .id(SharedString::from(format!("edit-file-patch-{i}")))
                                .w_full()
                                .border_t_1()
                                .border_color(p.border_subtle)
                                .bg(p.code_bg)
                                .max_h(px(320.))
                                .overflow_y_scroll();
                            for (e_idx, (raw, parsed)) in parsed_entries.into_iter().enumerate() {
                                let Some(parsed) = parsed.filter(|p| p.has_reliable_coords) else {
                                    entries_col = entries_col.child(
                                        div()
                                            .px_3()
                                            .py_2()
                                            .font_family(mono_font.clone())
                                            .text_size(px(11.5))
                                            .text_color(p.fg_muted)
                                            .child(raw.to_owned()),
                                    );
                                    continue;
                                };
                                for (h_idx, hunk) in parsed.hunks.into_iter().enumerate() {
                                    let hunk_jump = hunk.primary_target.map(|target| {
                                        let line_target = edit_target(ws_id, target);
                                        self.reading_button(
                                            SharedString::from(format!(
                                                "edit-hunk-open-{i}-{e_idx}-{h_idx}"
                                            )),
                                            ReadingAction::OpenDiffTarget(line_target),
                                        )
                                        .test_support()
                                        .aria_label("Open hunk in Diff")
                                        .h(px(20.))
                                        .px(px(6.))
                                        .gap(px(3.))
                                        .rounded(px(4.))
                                        .text_size(px(10.5))
                                        .text_color(p.fg_2)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(p.hover).text_color(p.fg))
                                        .child("Open hunk")
                                        .child(
                                            Icon::new(LucideIcon::ArrowUpRight)
                                                .size(px(10.))
                                                .text_color(p.fg_muted),
                                        )
                                    });
                                    entries_col = entries_col.child(
                                        h_flex()
                                            .w_full()
                                            .px_3()
                                            .py(px(3.))
                                            .justify_between()
                                            .gap_2()
                                            .bg(p.elevated)
                                            .border_y_1()
                                            .border_color(p.border_subtle)
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .truncate()
                                                    .font_family(mono_font.clone())
                                                    .text_size(px(11.))
                                                    .text_color(p.fg_muted)
                                                    .child(hunk.header),
                                            )
                                            .children(hunk_jump),
                                    );
                                    for (l_idx, line) in hunk.lines.into_iter().enumerate() {
                                        match line {
                                            CapturedPatchLine::Added {
                                                content, target, ..
                                            }
                                            | CapturedPatchLine::Deleted {
                                                content, target, ..
                                            } => {
                                                let (side, prefix, bg, fg) = match target.side {
                                                    DiffAnchorSide::New => {
                                                        ("New", "+", p.ready_bg, p.diff_add_fg)
                                                    }
                                                    DiffAnchorSide::Old => {
                                                        ("Old", "-", p.error_bg, p.diff_del_fg)
                                                    }
                                                };
                                                let number = target.start_line;
                                                let id = SharedString::from(format!(
                                                    "edit-line-{i}-{e_idx}-{h_idx}-{l_idx}"
                                                ));
                                                let feedback = self
                                                    .edit_feedback
                                                    .as_ref()
                                                    .is_some_and(|(turn, row, _)| {
                                                        turn == &t.key && row == &id
                                                    });
                                                let action = ReadingAction::OpenEditLine(
                                                    t.key.clone(),
                                                    id.clone(),
                                                    edit_target(ws_id, target),
                                                );
                                                entries_col = entries_col.child(
                                                    self.reading_button(id, action)
                                                        .test_support()
                                                        .aria_label(format!(
                                                            "Open {side} L{number} in Diff"
                                                        ))
                                                        .w_full()
                                                        .px_3()
                                                        .border_1()
                                                        .border_color(if feedback {
                                                            p.running
                                                        } else {
                                                            gpui_kit::transparent_black()
                                                        })
                                                        .focus(move |s| s.border_color(p.running))
                                                        .gap_2()
                                                        .bg(bg.opacity(0.45))
                                                        .font_family(mono_font.clone())
                                                        .text_size(px(11.5))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(p.hover))
                                                        .child(
                                                            div()
                                                                .w(px(36.))
                                                                .flex_shrink_0()
                                                                .text_color(p.fg_muted)
                                                                .child(number.to_string()),
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .flex_1()
                                                                .text_color(fg)
                                                                .child(format!(
                                                                    "{prefix}{content}"
                                                                )),
                                                        ),
                                                );
                                            }
                                            CapturedPatchLine::Context {
                                                new_line,
                                                content,
                                                ..
                                            } => {
                                                entries_col = entries_col.child(
                                                    h_flex()
                                                        .w_full()
                                                        .px_3()
                                                        .py(px(1.))
                                                        .gap_2()
                                                        .font_family(mono_font.clone())
                                                        .text_size(px(11.5))
                                                        .child(
                                                            div()
                                                                .w(px(36.))
                                                                .flex_shrink_0()
                                                                .text_color(p.fg_muted)
                                                                .child(new_line.to_string()),
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .flex_1()
                                                                .text_color(p.fg_2)
                                                                .child(format!(" {content}")),
                                                        ),
                                                );
                                            }
                                            CapturedPatchLine::NoNewline { raw } => {
                                                entries_col = entries_col.child(
                                                    div()
                                                        .px_3()
                                                        .py(px(1.))
                                                        .font_family(mono_font.clone())
                                                        .text_size(px(11.))
                                                        .text_color(p.fg_muted)
                                                        .child(raw),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            entries_col.into_any_element()
                        } else {
                            let patch = captured_diff(file.changes);
                            div()
                                .w_full()
                                .border_t_1()
                                .border_color(p.border_subtle)
                                .bg(p.code_bg)
                                .child(self.drawer(
                                    &t.key,
                                    file_key,
                                    &patch,
                                    DrawerKind::Diff,
                                    p,
                                    cx,
                                ))
                                .into_any_element()
                        }
                    } else {
                        let patch = captured_diff(file.changes);
                        if patch.trim().is_empty() {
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
                                .child(self.drawer(
                                    &t.key,
                                    file_key,
                                    &patch,
                                    DrawerKind::Diff,
                                    p,
                                    cx,
                                ))
                                .into_any_element()
                        }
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

        Some(reported_edits_card_shell(
            open,
            header_left,
            header_right,
            body,
            p,
        ))
    }
}
