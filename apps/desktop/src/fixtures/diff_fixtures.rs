//! Deterministic baseline, small control, 50,000-line stress, and background-refresh Diff
//! fixture generators.

use crate::review::{
    DiffDocument, DiffFileData, DiffFileKind, DiffHunkData, DiffLineData, DiffLineKind,
    DiffRevision,
};

/// Number of `Modified` files cycled across `.rs`, `.ts`, `.toml`, and `.sql` in stress fixtures.
const STRESS_MODIFIED_FILE_COUNT: usize = 28;

/// Target line count for each generated hunk inside a stress `Modified` file.
const STRESS_HUNK_LINES: usize = 24;

/// Line-number gap inserted between consecutive hunks so line numbers diverge and stay realistic.
const STRESS_HUNK_GAP_OLD: u32 = 55;

/// Line-number gap on the new side to keep `old_line != new_line` across hunks.
const STRESS_HUNK_GAP_NEW: u32 = 63;

/// Builds the lightweight baseline Diff covering `Added`, `Modified`, and `Deleted` statuses.
#[must_use]
pub(crate) fn build_baseline_diff() -> DiffDocument {
    let layout_added = DiffFileData::new_from_hunks(
        DiffFileKind::Added,
        None,
        Some("apps/desktop/src/layout.rs".to_owned()),
        vec![DiffHunkData::from_entries(
            0,
            1,
            "pub fn toggle_diff(&mut self)",
            vec![
                (
                    DiffLineKind::Added,
                    "pub fn toggle_diff(&mut self) -> Option<PaneId> {".to_owned(),
                ),
                (
                    DiffLineKind::Added,
                    "    self.diff = self.diff.toggled();".to_owned(),
                ),
                (
                    DiffLineKind::Added,
                    "    if !self.diff.is_visible() && self.focused_pane == PaneId::Diff {"
                        .to_owned(),
                ),
                (
                    DiffLineKind::Added,
                    "        self.focused_pane = PaneId::Composer;".to_owned(),
                ),
                (
                    DiffLineKind::Added,
                    "        return Some(PaneId::Composer);".to_owned(),
                ),
                (DiffLineKind::Added, "    }".to_owned()),
                (DiffLineKind::Added, "    None".to_owned()),
                (DiffLineKind::Added, "}".to_owned()),
            ],
        )],
    );

    let cargo_modified = DiffFileData::new_from_hunks(
        DiffFileKind::Modified,
        Some("Cargo.toml".to_owned()),
        Some("Cargo.toml".to_owned()),
        vec![DiffHunkData::from_entries(
            7,
            7,
            "members = [",
            vec![
                (
                    DiffLineKind::Context,
                    "    \"crates/harn-daemon\",".to_owned(),
                ),
                (DiffLineKind::Deleted, "    \"crates/harn-cli\",".to_owned()),
                (DiffLineKind::Added, "    \"crates/harn-cli\",".to_owned()),
                (DiffLineKind::Added, "    \"apps/desktop\",".to_owned()),
                (DiffLineKind::Context, "]".to_owned()),
            ],
        )],
    );

    let legacy_deleted = DiffFileData::new_from_hunks(
        DiffFileKind::Deleted,
        Some("apps/desktop/src/legacy_split.rs".to_owned()),
        None,
        vec![DiffHunkData::from_entries(
            1,
            0,
            "",
            vec![
                (
                    DiffLineKind::Deleted,
                    "pub fn legacy_panel_width() -> f32 {".to_owned(),
                ),
                (DiffLineKind::Deleted, "    420.0".to_owned()),
                (DiffLineKind::Deleted, "}".to_owned()),
            ],
        )],
    );

    DiffDocument::new(
        DiffRevision::initial(),
        vec![layout_added, cargo_modified, legacy_deleted],
    )
}

/// Builds a deterministic small control Diff (~120 lines) covering all four file statuses,
/// multi-hunk gaps, CJK/tab/emoji lines, and long lines crossing chunk and highlight thresholds.
#[must_use]
pub(crate) fn build_small_control_diff() -> DiffDocument {
    let medium_long_line = format!(
        "pub const DIFF_PREVIEW_SUMMARY: &str = \"{}\";",
        "segment-alpha_beta_gamma_".repeat(14)
    );
    let extreme_long_line = format!(
        "const LONG_DIAGNOSTIC_PAYLOAD: &str = \"{}\";",
        "field=value&key=structured_diff_virtualization_".repeat(30)
    );

    let mut added_entries = vec![
        (
            DiffLineKind::Added,
            "//! Structured diff domain record used for virtualized review.".to_owned(),
        ),
        (
            DiffLineKind::Added,
            "pub struct DiffSummary {\t// 中文注释 🦀".to_owned(),
        ),
        (DiffLineKind::Added, "    pub additions: usize,".to_owned()),
        (DiffLineKind::Added, "    pub deletions: usize,".to_owned()),
        (DiffLineKind::Added, "}".to_owned()),
        (DiffLineKind::Added, medium_long_line),
    ];
    for idx in 7..=24 {
        added_entries.push((
            DiffLineKind::Added,
            format!("pub fn small_added_line_{idx:02}() -> usize {{ {idx} }}"),
        ));
    }
    let added = DiffFileData::new_from_hunks(
        DiffFileKind::Added,
        None,
        Some("apps/desktop/src/diff_model.rs".to_owned()),
        vec![DiffHunkData::from_entries(0, 1, "", added_entries)],
    );

    let deleted_entries = (1..=12)
        .map(|idx| {
            (
                DiffLineKind::Deleted,
                format!("pub fn legacy_card_row_{idx:02}() -> &'static str {{ \"old-{idx:02}\" }}"),
            )
        })
        .collect();
    let deleted = DiffFileData::new_from_hunks(
        DiffFileKind::Deleted,
        Some("apps/desktop/src/legacy_diff_card.rs".to_owned()),
        None,
        vec![DiffHunkData::from_entries(1, 0, "", deleted_entries)],
    );

    let renamed = DiffFileData::new_from_hunks(
        DiffFileKind::Renamed,
        Some("apps/desktop/src/old_anchor.rs".to_owned()),
        Some("apps/desktop/src/diff_anchor.rs".to_owned()),
        vec![
            DiffHunkData::from_entries(
                10,
                12,
                "pub fn resolve_anchor()",
                vec![
                    (
                        DiffLineKind::Context,
                        "pub fn resolve_anchor(side: DiffSide, line: u32) -> bool {".to_owned(),
                    ),
                    (
                        DiffLineKind::Deleted,
                        "\tlet legacy_key = format!(\"old:{line}\"); // 旧锚点逻辑".to_owned(),
                    ),
                    (
                        DiffLineKind::Deleted,
                        "\tlegacy_key.len() > 4 // 待移除分支 🦀".to_owned(),
                    ),
                    (
                        DiffLineKind::Added,
                        "\tlet canonical = format!(\"{}:{line}\", side.as_str()); // 新锚点逻辑"
                            .to_owned(),
                    ),
                    (DiffLineKind::Added, "\t!canonical.is_empty()".to_owned()),
                    (DiffLineKind::Context, "}".to_owned()),
                ],
            ),
            DiffHunkData::from_entries(
                42,
                46,
                "pub fn anchor_note()",
                vec![
                    (
                        DiffLineKind::Context,
                        "pub fn anchor_note() -> &'static str {".to_owned(),
                    ),
                    (
                        DiffLineKind::Deleted,
                        "    \"legacy single-side fallback\"".to_owned(),
                    ),
                    (
                        DiffLineKind::Added,
                        "    \"dual-side path normalized\"".to_owned(),
                    ),
                    (DiffLineKind::Context, "}".to_owned()),
                ],
            ),
        ],
    );

    let mut mod_hunk_1 = vec![
        (
            DiffLineKind::Context,
            "pub fn render_diff_panel() {".to_owned(),
        ),
        (
            DiffLineKind::Deleted,
            "    let virtualized = false;".to_owned(),
        ),
        (
            DiffLineKind::Added,
            "    let virtualized = true;".to_owned(),
        ),
        (DiffLineKind::Added, extreme_long_line),
    ];
    for idx in 1..=32 {
        mod_hunk_1.push((
            DiffLineKind::Context,
            format!("    let row_{idx:02} = compute_height({idx}); // 行 {idx:02}\t🦀"),
        ));
    }
    let mut mod_hunk_2 = Vec::with_capacity(38);
    for idx in 1..=38 {
        let kind = if idx % 5 == 0 {
            DiffLineKind::Added
        } else if idx % 7 == 0 {
            DiffLineKind::Deleted
        } else {
            DiffLineKind::Context
        };
        mod_hunk_2.push((
            kind,
            format!("    let second_hunk_{idx:02} = check_bounds({idx}, 280, 760);"),
        ));
    }
    let modified = DiffFileData::new_from_hunks(
        DiffFileKind::Modified,
        Some("apps/desktop/src/workbench/diff.rs".to_owned()),
        Some("apps/desktop/src/workbench/diff.rs".to_owned()),
        vec![
            DiffHunkData::from_entries(18, 18, "pub fn render_diff_panel()", mod_hunk_1),
            DiffHunkData::from_entries(120, 128, "pub fn resize_bounds()", mod_hunk_2),
        ],
    );

    DiffDocument::new(
        DiffRevision::initial(),
        vec![added, deleted, renamed, modified],
    )
}

/// Builds a deterministic structured Diff containing exactly `target_lines` hunk lines across
/// `Added`, `Deleted`, `Renamed`, and multi-hunk `Modified` files with embedded identity tags.
#[must_use]
pub(crate) fn build_stress_diff(target_lines: usize) -> DiffDocument {
    if target_lines == 0 {
        return DiffDocument::new(DiffRevision::initial(), Vec::new());
    }
    if target_lines < 40 {
        let entries = (1..=target_lines)
            .map(|line| {
                (
                    DiffLineKind::Added,
                    format!(
                        "pub fn tiny_line_{line}() -> u32 {{ {line} }} // file=0 hunk=0 new={line}"
                    ),
                )
            })
            .collect();
        let file = DiffFileData::new_from_hunks(
            DiffFileKind::Added,
            None,
            Some("crates/harn-bench/src/added_module.rs".to_owned()),
            vec![DiffHunkData::from_entries(0, 1, "", entries)],
        );
        return DiffDocument::new(DiffRevision::initial(), vec![file]);
    }

    let mut files = Vec::with_capacity(3 + STRESS_MODIFIED_FILE_COUNT);

    // Reserve fixed small leading files so Added, Deleted (Old-only), and Renamed are always
    // present regardless of target size.
    let added_len = (target_lines / 200).clamp(12, 240);
    let deleted_len = (target_lines / 200).clamp(12, 240);
    let renamed_len = (target_lines / 200).clamp(12, 240);

    files.push(build_stress_added_file(0, added_len));
    files.push(build_stress_deleted_file(1, deleted_len));
    files.push(build_stress_renamed_file(2, renamed_len));

    let remaining = target_lines - added_len - deleted_len - renamed_len;
    let file_count = STRESS_MODIFIED_FILE_COUNT.min(remaining.max(1));
    let base_per_file = remaining / file_count;
    let extra_lines = remaining % file_count;

    for slot in 0..file_count {
        let file_idx = 3 + slot;
        let lines_for_file = base_per_file + usize::from(slot < extra_lines);
        if lines_for_file == 0 {
            continue;
        }
        files.push(build_stress_modified_file(file_idx, lines_for_file));
    }

    DiffDocument::new(DiffRevision::initial(), files)
}

/// Returns a deterministic refreshed snapshot advancing `revision` and mutating the first
/// non-deleted file's leading hunk while shifting subsequent line numbers in that hunk.
#[must_use]
pub(crate) fn build_refreshed_diff(
    current: &DiffDocument,
    next_revision: DiffRevision,
) -> DiffDocument {
    let mut files = current.files.clone();
    let rev = next_revision.value();

    if let Some(file) = files
        .iter_mut()
        .find(|file| file.status != DiffFileKind::Deleted && !file.hunks.is_empty())
    {
        let hunk = &mut file.hunks[0];
        let old_start = hunk.old_start;
        // Pure top-of-file deletions store `new_start = 0`; prepending added lines requires 1-based start.
        let new_start = hunk.new_start.max(1);
        let header_context = hunk.header_context.clone();

        let mut entries: Vec<(DiffLineKind, String)> = Vec::with_capacity(hunk.lines.len() + 2);
        entries.push((
            DiffLineKind::Added,
            format!("// refresh revision {rev}: leading insertion shifts downstream lines"),
        ));
        entries.push((
            DiffLineKind::Added,
            format!("pub const DIFF_SNAPSHOT_REV_{rev}: u64 = {rev};"),
        ));
        for line in &hunk.lines {
            entries.push((line.kind, line.content.clone()));
        }

        let updated_hunk =
            DiffHunkData::from_entries(old_start, new_start, header_context, entries);
        let mut hunks = std::mem::take(&mut file.hunks);
        hunks[0] = updated_hunk;
        // Shift downstream hunks by the 2 inserted lines so repeated refreshes cannot collide.
        for downstream in &mut hunks[1..] {
            downstream.new_start = downstream.new_start.saturating_add(2);
            for line in &mut downstream.lines {
                if let Some(new_line) = line.new_line.as_mut() {
                    *new_line = new_line.saturating_add(2);
                }
            }
        }
        *file = DiffFileData::new_from_hunks(
            file.status,
            file.old_path.clone(),
            file.new_path.clone(),
            hunks,
        );
    }

    DiffDocument::new(next_revision, files)
}

fn build_stress_added_file(file_idx: usize, line_count: usize) -> DiffFileData {
    let mut lines = Vec::with_capacity(line_count);
    for (next_new, seq) in (1u32..).zip(0..line_count) {
        let content = if seq % 45 == 10 {
            format!(
                "pub const LONG_ADDED_{seq}: &str = \"{}\"; // file={file_idx} hunk=0 new={next_new}",
                "alpha_beta_gamma_".repeat(22)
            )
        } else if seq % 19 == 3 {
            format!(
                "pub fn added_cjk_{seq}() {{ let _msg = \"新增校验\t🦀\"; }} // file={file_idx} hunk=0 new={next_new}"
            )
        } else {
            format!(
                "pub fn added_fn_{seq}() -> u32 {{ {next_new} }} // file={file_idx} hunk=0 new={next_new}"
            )
        };
        lines.push(DiffLineData {
            kind: DiffLineKind::Added,
            old_line: None,
            new_line: Some(next_new),
            content,
        });
    }
    DiffFileData::new_from_hunks(
        DiffFileKind::Added,
        None,
        Some("crates/harn-bench/src/added_module.rs".to_owned()),
        vec![DiffHunkData {
            header_context: "pub mod added_module".to_owned(),
            old_start: 0,
            new_start: 1,
            hunk_fingerprint: String::new(),
            lines,
        }],
    )
}

fn build_stress_deleted_file(file_idx: usize, line_count: usize) -> DiffFileData {
    let mut lines = Vec::with_capacity(line_count);
    for (next_old, seq) in (1u32..).zip(0..line_count) {
        let content = if seq % 17 == 2 {
            format!(
                "pub fn removed_legacy_{seq}() {{ /* 旧实现\t🦀 */ }} // file={file_idx} hunk=0 old={next_old}"
            )
        } else {
            format!(
                "pub fn removed_legacy_{seq}() -> u32 {{ {next_old} }} // file={file_idx} hunk=0 old={next_old}"
            )
        };
        lines.push(DiffLineData {
            kind: DiffLineKind::Deleted,
            old_line: Some(next_old),
            new_line: None,
            content,
        });
    }
    DiffFileData::new_from_hunks(
        DiffFileKind::Deleted,
        Some("crates/harn-bench/src/removed_legacy.rs".to_owned()),
        None,
        vec![DiffHunkData {
            header_context: "pub mod removed_legacy".to_owned(),
            old_start: 1,
            new_start: 0,
            hunk_fingerprint: String::new(),
            lines,
        }],
    )
}

fn build_stress_renamed_file(file_idx: usize, line_count: usize) -> DiffFileData {
    let mut next_old = 10u32;
    let mut next_new = 18u32;
    let mut lines = Vec::with_capacity(line_count);

    // Ensure at least 4 consecutive deleted lines exist right after opening context so dual-side
    // Old-side anchor tests always have a deterministic contiguous block.
    for seq in 0..line_count {
        let kind = match seq {
            0..=1 => DiffLineKind::Context,
            2..=5 => DiffLineKind::Deleted,
            6..=8 => DiffLineKind::Added,
            _ if seq % 6 == 0 => DiffLineKind::Deleted,
            _ if seq % 6 == 1 => DiffLineKind::Added,
            _ => DiffLineKind::Context,
        };
        let (old_line, new_line, content) = match kind {
            DiffLineKind::Context => {
                let (o, n) = (next_old, next_new);
                next_old += 1;
                next_new += 1;
                (
                    Some(o),
                    Some(n),
                    format!(
                        "    let anchor_ctx_{seq} = {n}; // file={file_idx} hunk=0 old={o} new={n}"
                    ),
                )
            }
            DiffLineKind::Deleted => {
                let o = next_old;
                next_old += 1;
                (
                    Some(o),
                    None,
                    format!(
                        "\tlet old_anchor_{seq} = \"旧路径\t🦀\"; // file={file_idx} hunk=0 old={o}"
                    ),
                )
            }
            DiffLineKind::Added => {
                let n = next_new;
                next_new += 1;
                (
                    None,
                    Some(n),
                    format!(
                        "\tlet new_anchor_{seq} = \"新路径\t🦀\"; // file={file_idx} hunk=0 new={n}"
                    ),
                )
            }
        };
        lines.push(DiffLineData {
            kind,
            old_line,
            new_line,
            content,
        });
    }

    DiffFileData::new_from_hunks(
        DiffFileKind::Renamed,
        Some("crates/harn-bench/src/old_anchor_map.rs".to_owned()),
        Some("crates/harn-bench/src/anchor_map.rs".to_owned()),
        vec![DiffHunkData {
            header_context: "pub fn map_anchor()".to_owned(),
            old_start: 10,
            new_start: 18,
            hunk_fingerprint: String::new(),
            lines,
        }],
    )
}

fn build_stress_modified_file(file_idx: usize, total_lines: usize) -> DiffFileData {
    let ext = match file_idx % 4 {
        0 => "rs",
        1 => "ts",
        2 => "toml",
        _ => "sql",
    };
    let path = format!("crates/harn-bench/src/module_{file_idx:02}.{ext}");
    let mut hunks = Vec::new();
    let mut remaining = total_lines;
    let mut hunk_idx = 0usize;
    let mut next_old = 1u32;
    let mut next_new = 1u32;

    while remaining > 0 {
        let count = remaining.min(STRESS_HUNK_LINES);
        let old_start = next_old;
        let new_start = next_new;
        let mut lines = Vec::with_capacity(count);

        for pos in 0..count {
            let kind = match (pos + hunk_idx) % 8 {
                2 => DiffLineKind::Deleted,
                3 | 4 => DiffLineKind::Added,
                _ => DiffLineKind::Context,
            };
            let global_seed = file_idx * 100_000 + hunk_idx * 100 + pos;
            let (old_line, new_line, tag) = match kind {
                DiffLineKind::Context => {
                    let (o, n) = (next_old, next_new);
                    next_old += 1;
                    next_new += 1;
                    (
                        Some(o),
                        Some(n),
                        format!("file={file_idx} hunk={hunk_idx} old={o} new={n}"),
                    )
                }
                DiffLineKind::Deleted => {
                    let o = next_old;
                    next_old += 1;
                    (
                        Some(o),
                        None,
                        format!("file={file_idx} hunk={hunk_idx} old={o}"),
                    )
                }
                DiffLineKind::Added => {
                    let n = next_new;
                    next_new += 1;
                    (
                        None,
                        Some(n),
                        format!("file={file_idx} hunk={hunk_idx} new={n}"),
                    )
                }
            };

            let content = format_stress_line(ext, global_seed, &tag);
            lines.push(DiffLineData {
                kind,
                old_line,
                new_line,
                content,
            });
        }

        hunks.push(DiffHunkData {
            header_context: format_hunk_context(ext, hunk_idx),
            old_start,
            new_start,
            hunk_fingerprint: String::new(),
            lines,
        });
        next_old = next_old.saturating_add(STRESS_HUNK_GAP_OLD);
        next_new = next_new.saturating_add(STRESS_HUNK_GAP_NEW);
        remaining -= count;
        hunk_idx += 1;
    }

    DiffFileData::new_from_hunks(
        DiffFileKind::Modified,
        Some(path.clone()),
        Some(path),
        hunks,
    )
}

fn format_hunk_context(ext: &str, hunk_idx: usize) -> String {
    match ext {
        "rs" => format!("pub fn section_{hunk_idx}()"),
        "ts" => format!("export function section_{hunk_idx}()"),
        "toml" => format!("[section_{hunk_idx}]"),
        _ => format!("-- section_{hunk_idx}"),
    }
}

fn format_stress_line(ext: &str, seed: usize, tag: &str) -> String {
    // Periodically inject extreme (>1,400B) and medium (350-550B) lines plus CJK/tab/emoji lines.
    if seed % 250 == 13 {
        let payload = "segment_payload_0123456789_abcdef_".repeat(44);
        return match ext {
            "rs" => format!("let long_value = \"{payload}\"; // {tag}"),
            "ts" => format!("const longValue = \"{payload}\"; // {tag}"),
            "toml" => format!("long_key = \"{payload}\" # {tag}"),
            _ => format!("SELECT '{payload}'; -- {tag}"),
        };
    }
    if seed % 60 == 7 {
        let payload = "mid_chunk_text_alpha_beta_".repeat(15);
        return match ext {
            "rs" => format!("let mid_value = \"{payload}\"; // {tag}"),
            "ts" => format!("const midValue = \"{payload}\"; // {tag}"),
            "toml" => format!("mid_key = \"{payload}\" # {tag}"),
            _ => format!("SELECT '{payload}'; -- {tag}"),
        };
    }
    if seed % 17 == 5 {
        return match ext {
            "rs" => format!("\tlet message = \"中文校验行 🦀\"; // {tag}"),
            "ts" => format!("\tconst message = \"中文校验行 🦀\"; // {tag}"),
            "toml" => format!("note = \"中文校验行\t🦀\" # {tag}"),
            _ => format!("SELECT '中文校验行\t🦀'; -- {tag}"),
        };
    }

    match ext {
        "rs" => format!("    let item_{seed} = compute_delta({seed}); // {tag}"),
        "ts" => format!("  const item_{seed} = computeDelta({seed}); // {tag}"),
        "toml" => format!("item_{seed} = \"value-{seed}\" # {tag}"),
        _ => format!("SELECT count(*) FROM events WHERE seq = {seed}; -- {tag}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_baseline_diff, build_refreshed_diff, build_small_control_diff, build_stress_diff,
    };
    use crate::review::{DiffFileData, DiffFileKind, DiffHunkData, DiffLineKind, DiffRevision};

    #[test]
    fn baseline_small_and_stress_diffs_parse_cleanly() {
        for (name, doc) in [
            ("baseline", build_baseline_diff()),
            ("small", build_small_control_diff()),
            ("stress-1", build_stress_diff(1)),
            ("stress-50k", build_stress_diff(50_000)),
        ] {
            let parsed = doc
                .parse_for_viewer()
                .unwrap_or_else(|err| panic!("{name} diff failed to parse: {err}"));
            assert_eq!(
                parsed.len(),
                doc.files.len(),
                "file count mismatch in {name}"
            );
        }
    }

    #[test]
    fn stress_diff_50k_is_deterministic_exact_and_covers_all_variants() {
        let first = build_stress_diff(50_000);
        let second = build_stress_diff(50_000);
        assert_eq!(first, second);
        assert_eq!(first.total_line_count(), 50_000);

        let mut saw_added = false;
        let mut saw_modified = false;
        let mut saw_deleted = false;
        let mut saw_renamed = false;
        let mut saw_multi_hunk = false;
        let mut saw_over_512 = false;
        let mut saw_over_1000 = false;
        let mut saw_cjk_tab = false;

        for (file_idx, file) in first.files.iter().enumerate() {
            match file.status {
                DiffFileKind::Added => saw_added = true,
                DiffFileKind::Modified => saw_modified = true,
                DiffFileKind::Deleted => saw_deleted = true,
                DiffFileKind::Renamed => saw_renamed = true,
            }
            if file.hunks.len() > 1 {
                saw_multi_hunk = true;
            }
            for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                for line in &hunk.lines {
                    if line.content.len() > 512 {
                        saw_over_512 = true;
                    }
                    if line.content.len() > 1_000 {
                        saw_over_1000 = true;
                    }
                    if line.content.contains('\t') && line.content.contains("中文") {
                        saw_cjk_tab = true;
                    }
                    assert!(
                        line.content
                            .contains(&format!("file={file_idx} hunk={hunk_idx}")),
                        "missing identity tag in {:?}",
                        line.content
                    );
                    match line.kind {
                        DiffLineKind::Context => {
                            let old = line.old_line.expect("context old_line");
                            let new = line.new_line.expect("context new_line");
                            assert!(line.content.contains(&format!("old={old} new={new}")));
                        }
                        DiffLineKind::Deleted => {
                            let old = line.old_line.expect("deleted old_line");
                            assert!(line.new_line.is_none());
                            assert!(line.content.contains(&format!("old={old}")));
                        }
                        DiffLineKind::Added => {
                            let new = line.new_line.expect("added new_line");
                            assert!(line.old_line.is_none());
                            assert!(line.content.contains(&format!("new={new}")));
                        }
                    }
                }
            }
        }

        assert!(saw_added && saw_modified && saw_deleted && saw_renamed);
        assert!(saw_multi_hunk);
        assert!(saw_over_512 && saw_over_1000);
        assert!(saw_cjk_tab);
    }

    #[test]
    fn refreshed_diff_advances_revision_and_parses_cleanly() {
        let base = build_small_control_diff();
        let refreshed = build_refreshed_diff(&base, DiffRevision::initial().next());
        assert_eq!(refreshed.revision, DiffRevision::initial().next());
        assert_eq!(refreshed.total_line_count(), base.total_line_count() + 2);
        assert!(refreshed.parse_for_viewer().is_ok());

        // Repeated refreshes on a leading multi-hunk file must keep downstream hunks non-overlapping.
        let multi_hunk_file = base
            .files
            .iter()
            .find(|file| file.hunks.len() > 1)
            .cloned()
            .expect("small control fixture contains a multi-hunk file");
        let original_second_new_start = multi_hunk_file.hunks[1].new_start;
        let mut doc =
            crate::review::DiffDocument::new(DiffRevision::initial(), vec![multi_hunk_file]);
        for step in 1..=5u32 {
            let next_rev = doc.revision.next();
            doc = build_refreshed_diff(&doc, next_rev);
            assert_eq!(
                doc.files[0].hunks[1].new_start,
                original_second_new_start + step * 2
            );
            assert!(
                doc.parse_for_viewer().is_ok(),
                "multi-hunk refresh step {step} must remain parseable"
            );
        }

        // Pure top-of-file deletion (`new_start == 0`) must promote to `new_start == 1` when refreshed.
        let top_delete = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/top_delete.rs".to_owned()),
            Some("src/top_delete.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                1,
                0,
                "",
                vec![(DiffLineKind::Deleted, "fn removed() {}".to_owned())],
            )],
        );
        let top_doc = crate::review::DiffDocument::new(DiffRevision::initial(), vec![top_delete]);
        let top_refreshed = build_refreshed_diff(&top_doc, DiffRevision::initial().next());
        assert_eq!(top_refreshed.files[0].hunks[0].new_start, 1);
        assert!(top_refreshed.parse_for_viewer().is_ok());
    }
}
