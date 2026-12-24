//! Per-entry captured unified-diff parser and lexical workspace-relative path normalizer.

use std::path::{Component, Path};

use harn_protocol::ExpectedAnchor;

use super::model::{ANCHOR_CONTEXT_LINES, DiffAnchorSide};

/// Target specification extracted from a reliable historical turn patch hunk or changed line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedLineJumpSpec {
    /// Canonical repository-relative path for `side`.
    pub(crate) file_path: String,
    /// Optional alternate path on renames (`new_path` for `Old`, `old_path` for `New`).
    pub(crate) alternate_file_path: Option<String>,
    /// Diff side represented by this target.
    pub(crate) side: DiffAnchorSide,
    /// Inclusive 1-based starting line number.
    pub(crate) start_line: u32,
    /// Inclusive 1-based ending line number.
    pub(crate) end_line: u32,
    /// Captured target lines and visible context from the historical patch.
    pub(crate) evidence: ExpectedAnchor,
}

/// One parsed row of a captured historical turn diff hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CapturedPatchLine {
    /// Unified diff trailing `\ No newline at end of file` marker.
    NoNewline {
        /// Original raw line text.
        raw: String,
    },
    /// Unchanged context line present on both sides.
    Context {
        /// Original raw line text.
        raw: String,
        /// Line content without leading space marker.
        content: String,
        /// 1-based old-side line number.
        old_line: u32,
        /// 1-based new-side line number.
        new_line: u32,
    },
    /// Added line with verified new-side coordinates and navigation evidence.
    Added {
        /// Original raw line text.
        raw: String,
        /// Line content without leading `+`.
        content: String,
        /// 1-based new-side line number.
        new_line: u32,
        /// Navigation target for jumping into the live Diff inspector.
        target: CapturedLineJumpSpec,
    },
    /// Deleted line with verified old-side coordinates and navigation evidence.
    Deleted {
        /// Original raw line text.
        raw: String,
        /// Line content without leading `-`.
        content: String,
        /// 1-based old-side line number.
        old_line: u32,
        /// Navigation target for jumping into the live Diff inspector.
        target: CapturedLineJumpSpec,
    },
}

/// One validated `@@` hunk inside a captured historical patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedCapturedHunk {
    /// Raw `@@ ... @@` hunk header line.
    pub(crate) header: String,
    /// 1-based old-side starting line.
    pub(crate) old_start: u32,
    /// Count of old-side lines declared by the header.
    pub(crate) old_count: u32,
    /// 1-based new-side starting line.
    pub(crate) new_start: u32,
    /// Count of new-side lines declared by the header.
    pub(crate) new_count: u32,
    /// Parsed lines belonging to this hunk.
    pub(crate) lines: Vec<CapturedPatchLine>,
    /// Primary changed block target for hunk-level navigation, when changed lines exist.
    pub(crate) primary_target: Option<CapturedLineJumpSpec>,
}

/// Result of parsing a single `FileChangeEntry.diff` snapshot independently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedCapturedPatch {
    /// True only when every hunk parsed in ascending non-overlapping order with exact counts.
    pub(crate) has_reliable_coords: bool,
    /// Preamble header lines preceding the first `@@` header.
    pub(crate) preamble: Vec<String>,
    /// Validated hunks when `has_reliable_coords` is true.
    pub(crate) hunks: Vec<ParsedCapturedHunk>,
    /// Verbatim raw patch preserved for read-only fallback display.
    pub(crate) raw_text: String,
}

/// Lexically normalizes a provider-reported path against `workspace_root` using path components.
///
/// This normalization is strictly lexical (physical symlink containment remains enforced by
/// `harnd`). Returns `None` for empty inputs, unrecognized Windows drive paths on POSIX roots,
/// paths escaping or outside `workspace_root`, or paths resolving to `workspace_root` itself.
#[must_use]
pub(crate) fn normalize_workspace_relative_path(
    workspace_root: &str,
    raw_path: &str,
) -> Option<String> {
    if raw_path.is_empty() || raw_path.trim().is_empty() {
        return None;
    }

    let root_is_windows = is_windows_drive_path(workspace_root);
    let raw_is_windows = is_windows_drive_path(raw_path);

    // Reject Windows absolute drive paths (e.g. `C:\outside\file.rs`) against POSIX roots instead
    // of misclassifying them as relative POSIX filenames.
    if raw_is_windows && !root_is_windows {
        return None;
    }
    // Reject UNC paths (`\\server\share`) that cannot map to a local relative repo path.
    if raw_path.starts_with("\\\\") {
        return None;
    }

    let relative_components: Vec<String> = if raw_is_windows && root_is_windows {
        let root_comps = split_windows_absolute(workspace_root)?;
        let raw_comps = split_windows_absolute(raw_path)?;
        if raw_comps.len() <= root_comps.len()
            || !root_comps[0].eq_ignore_ascii_case(&raw_comps[0])
            || raw_comps[1..root_comps.len()] != root_comps[1..]
        {
            return None;
        }
        raw_comps[root_comps.len()..].to_vec()
    } else if raw_path.starts_with('/') {
        if root_is_windows {
            return None;
        }
        let root_comps = lexically_normalize_posix_absolute(Path::new(workspace_root))?;
        let raw_comps = lexically_normalize_posix_absolute(Path::new(raw_path))?;
        if raw_comps.len() <= root_comps.len() || raw_comps[..root_comps.len()] != root_comps[..] {
            return None;
        }
        raw_comps[root_comps.len()..].to_vec()
    } else {
        let candidate = if root_is_windows {
            raw_path.replace('\\', "/")
        } else {
            raw_path.to_owned()
        };
        let mut stack: Vec<String> = Vec::new();
        for comp in Path::new(&candidate).components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    stack.pop()?;
                }
                Component::Normal(part) => {
                    let s = part.to_str()?;
                    if !s.is_empty() {
                        stack.push(s.to_owned());
                    }
                }
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        stack
    };

    if relative_components.is_empty() {
        return None;
    }
    Some(relative_components.join("/"))
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn split_windows_absolute(path: &str) -> Option<Vec<String>> {
    if !is_windows_drive_path(path) {
        return None;
    }
    let drive = path[..2].to_ascii_lowercase();
    let rest = path[3..].replace('\\', "/");
    let mut stack = vec![drive];
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.len() <= 1 {
                    return None;
                }
                stack.pop();
            }
            other => stack.push(other.to_owned()),
        }
    }
    Some(stack)
}

fn lexically_normalize_posix_absolute(path: &Path) -> Option<Vec<String>> {
    if !path.is_absolute() {
        return None;
    }
    let mut stack = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::Prefix(_) => return None,
            Component::ParentDir => {
                stack.pop()?;
            }
            Component::Normal(part) => {
                let s = part.to_str()?;
                if !s.is_empty() {
                    stack.push(s.to_owned());
                }
            }
        }
    }
    Some(stack)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawLineKind {
    Context,
    Added,
    Deleted,
    NoNewline,
}

struct RawHunkLine {
    kind: RawLineKind,
    raw: String,
    content: String,
    old_line: Option<u32>,
    new_line: Option<u32>,
}

struct RawHunk {
    header: String,
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    lines: Vec<RawHunkLine>,
}

/// Parses one captured unified diff independently per `@@` header.
///
/// Rejects overlapping or out-of-order hunks, overflowing coordinates, misplaced no-newline
/// markers, and truncated or malformed hunks by returning `has_reliable_coords == false` while
/// preserving `raw_text` verbatim for read-only display.
#[must_use]
pub(crate) fn parse_captured_patch(
    raw_diff: &str,
    old_path: &str,
    new_path: &str,
) -> ParsedCapturedPatch {
    let raw_text = raw_diff.to_owned();
    if raw_text.is_empty() {
        return unreliable(raw_text);
    }

    let raw_lines = split_patch_lines(&raw_text);
    let mut preamble = Vec::new();
    let mut raw_hunks: Vec<RawHunk> = Vec::new();

    let mut cur_old = 0u32;
    let mut cur_new = 0u32;
    let mut old_remaining = 0u32;
    let mut new_remaining = 0u32;
    let mut prev_old_end: Option<u32> = None;
    let mut prev_new_end: Option<u32> = None;
    let mut old_eof = false;
    let mut new_eof = false;

    for line in raw_lines {
        let in_hunk = !raw_hunks.is_empty() && (old_remaining > 0 || new_remaining > 0);
        if in_hunk {
            let active = raw_hunks
                .last_mut()
                .expect("in_hunk implies raw_hunks is non-empty");
            if is_no_newline_marker(line) {
                if !attach_no_newline(active, &mut old_eof, &mut new_eof, line) {
                    return unreliable(raw_text);
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix('-')
                && old_remaining > 0
            {
                if old_eof {
                    return unreliable(raw_text);
                }
                let Some(next_old) = cur_old.checked_add(1) else {
                    return unreliable(raw_text);
                };
                active.lines.push(RawHunkLine {
                    kind: RawLineKind::Deleted,
                    raw: line.to_owned(),
                    content: rest.to_owned(),
                    old_line: Some(cur_old),
                    new_line: None,
                });
                cur_old = next_old;
                old_remaining -= 1;
                continue;
            }
            if let Some(rest) = line.strip_prefix('+')
                && new_remaining > 0
            {
                if new_eof {
                    return unreliable(raw_text);
                }
                let Some(next_new) = cur_new.checked_add(1) else {
                    return unreliable(raw_text);
                };
                active.lines.push(RawHunkLine {
                    kind: RawLineKind::Added,
                    raw: line.to_owned(),
                    content: rest.to_owned(),
                    old_line: None,
                    new_line: Some(cur_new),
                });
                cur_new = next_new;
                new_remaining -= 1;
                continue;
            }
            if (line.starts_with(' ') || line.is_empty()) && old_remaining > 0 && new_remaining > 0
            {
                if old_eof || new_eof {
                    return unreliable(raw_text);
                }
                let (Some(next_old), Some(next_new)) =
                    (cur_old.checked_add(1), cur_new.checked_add(1))
                else {
                    return unreliable(raw_text);
                };
                let content = line.strip_prefix(' ').unwrap_or("").to_owned();
                active.lines.push(RawHunkLine {
                    kind: RawLineKind::Context,
                    raw: line.to_owned(),
                    content,
                    old_line: Some(cur_old),
                    new_line: Some(cur_new),
                });
                cur_old = next_old;
                cur_new = next_new;
                old_remaining -= 1;
                new_remaining -= 1;
                continue;
            }
            return unreliable(raw_text);
        }

        if is_no_newline_marker(line) {
            let Some(active) = raw_hunks.last_mut() else {
                return unreliable(raw_text);
            };
            if !attach_no_newline(active, &mut old_eof, &mut new_eof, line) {
                return unreliable(raw_text);
            }
            continue;
        }

        if line.starts_with("@@ ") {
            let Some((old_start, old_count, new_start, new_count)) = parse_hunk_header(line) else {
                return unreliable(raw_text);
            };
            if (old_count == 0 && new_count == 0)
                || (old_count > 0 && old_start < 1)
                || (new_count > 0 && new_start < 1)
                || (old_count > 0 && old_eof)
                || (new_count > 0 && new_eof)
            {
                return unreliable(raw_text);
            }
            let (Some(old_end), Some(new_end)) = (
                old_start.checked_add(old_count),
                new_start.checked_add(new_count),
            ) else {
                return unreliable(raw_text);
            };
            // Enforce ascending non-overlapping ranges independently on both sides.
            if old_count > 0 && prev_old_end.is_some_and(|prev| old_start < prev) {
                return unreliable(raw_text);
            }
            if new_count > 0 && prev_new_end.is_some_and(|prev| new_start < prev) {
                return unreliable(raw_text);
            }
            if old_count > 0 {
                prev_old_end = Some(old_end);
            }
            if new_count > 0 {
                prev_new_end = Some(new_end);
            }

            raw_hunks.push(RawHunk {
                header: line.to_owned(),
                old_start,
                old_count,
                new_start,
                new_count,
                lines: Vec::new(),
            });
            cur_old = old_start;
            cur_new = new_start;
            old_remaining = old_count;
            new_remaining = new_count;
            continue;
        }

        if raw_hunks.is_empty() {
            preamble.push(line.to_owned());
        } else if !line.trim().is_empty() {
            return unreliable(raw_text);
        }
    }

    if raw_hunks.is_empty() || old_remaining > 0 || new_remaining > 0 {
        return unreliable(raw_text);
    }

    let hunks: Vec<ParsedCapturedHunk> = raw_hunks
        .into_iter()
        .map(|hunk| build_captured_hunk(hunk, old_path, new_path))
        .collect();
    let has_reliable_coords = hunks.iter().any(|hunk| hunk.primary_target.is_some());

    ParsedCapturedPatch {
        has_reliable_coords,
        preamble,
        hunks,
        raw_text,
    }
}

fn is_no_newline_marker(line: &str) -> bool {
    line.starts_with("\\ ")
}

fn attach_no_newline(
    active: &mut RawHunk,
    old_eof: &mut bool,
    new_eof: &mut bool,
    line: &str,
) -> bool {
    let Some(last) = active.lines.last() else {
        return false;
    };
    match last.kind {
        RawLineKind::Deleted => {
            if *old_eof {
                return false;
            }
            *old_eof = true;
        }
        RawLineKind::Added => {
            if *new_eof {
                return false;
            }
            *new_eof = true;
        }
        RawLineKind::Context => {
            if *old_eof || *new_eof {
                return false;
            }
            *old_eof = true;
            *new_eof = true;
        }
        RawLineKind::NoNewline => return false,
    }
    active.lines.push(RawHunkLine {
        kind: RawLineKind::NoNewline,
        raw: line.to_owned(),
        content: line.to_owned(),
        old_line: None,
        new_line: None,
    });
    true
}

fn unreliable(raw_text: String) -> ParsedCapturedPatch {
    ParsedCapturedPatch {
        has_reliable_coords: false,
        preamble: Vec::new(),
        hunks: Vec::new(),
        raw_text,
    }
}

fn split_patch_lines(raw: &str) -> Vec<&str> {
    let without_trailing_nl = raw.strip_suffix('\n').unwrap_or(raw);
    if without_trailing_nl.is_empty() {
        return Vec::new();
    }
    without_trailing_nl
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges_part, _suffix) = rest.split_once(" @@")?;
    let (old_part, new_part) = ranges_part.split_once(" +")?;
    let (old_start, old_count) = parse_range_spec(old_part)?;
    let (new_start, new_count) = parse_range_spec(new_part)?;
    Some((old_start, old_count, new_start, new_count))
}

fn parse_range_spec(spec: &str) -> Option<(u32, u32)> {
    match spec.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((spec.parse().ok()?, 1)),
    }
}

struct SideEntry {
    content: String,
    line_no: u32,
    is_changed: bool,
}

fn build_captured_hunk(raw_hunk: RawHunk, old_path: &str, new_path: &str) -> ParsedCapturedHunk {
    let mut old_side: Vec<SideEntry> = Vec::new();
    let mut new_side: Vec<SideEntry> = Vec::new();
    let mut old_idx_by_raw: Vec<Option<usize>> = Vec::with_capacity(raw_hunk.lines.len());
    let mut new_idx_by_raw: Vec<Option<usize>> = Vec::with_capacity(raw_hunk.lines.len());

    for line in &raw_hunk.lines {
        if matches!(line.kind, RawLineKind::Context | RawLineKind::Deleted)
            && let Some(line_no) = line.old_line
        {
            old_idx_by_raw.push(Some(old_side.len()));
            old_side.push(SideEntry {
                content: line.content.clone(),
                line_no,
                is_changed: line.kind == RawLineKind::Deleted,
            });
        } else {
            old_idx_by_raw.push(None);
        }

        if matches!(line.kind, RawLineKind::Context | RawLineKind::Added)
            && let Some(line_no) = line.new_line
        {
            new_idx_by_raw.push(Some(new_side.len()));
            new_side.push(SideEntry {
                content: line.content.clone(),
                line_no,
                is_changed: line.kind == RawLineKind::Added,
            });
        } else {
            new_idx_by_raw.push(None);
        }
    }

    let alternate_for_old = (new_path != old_path).then(|| new_path.to_owned());
    let alternate_for_new = (old_path != new_path).then(|| old_path.to_owned());

    let mut lines = Vec::with_capacity(raw_hunk.lines.len());
    for (raw_idx, line) in raw_hunk.lines.into_iter().enumerate() {
        match line.kind {
            RawLineKind::NoNewline => lines.push(CapturedPatchLine::NoNewline { raw: line.raw }),
            RawLineKind::Context => {
                let old_line = line.old_line.expect("context line always carries old_line");
                let new_line = line.new_line.expect("context line always carries new_line");
                lines.push(CapturedPatchLine::Context {
                    raw: line.raw,
                    content: line.content,
                    old_line,
                    new_line,
                });
            }
            RawLineKind::Deleted => {
                let old_line = line.old_line.expect("deleted line always carries old_line");
                let pos = old_idx_by_raw[raw_idx].expect("deleted line always indexed in old_side");
                let evidence = slice_context_evidence(&old_side, pos, pos);
                lines.push(CapturedPatchLine::Deleted {
                    raw: line.raw,
                    content: line.content,
                    old_line,
                    target: CapturedLineJumpSpec {
                        file_path: old_path.to_owned(),
                        alternate_file_path: alternate_for_old.clone(),
                        side: DiffAnchorSide::Old,
                        start_line: old_line,
                        end_line: old_line,
                        evidence,
                    },
                });
            }
            RawLineKind::Added => {
                let new_line = line.new_line.expect("added line always carries new_line");
                let pos = new_idx_by_raw[raw_idx].expect("added line always indexed in new_side");
                let evidence = slice_context_evidence(&new_side, pos, pos);
                lines.push(CapturedPatchLine::Added {
                    raw: line.raw,
                    content: line.content,
                    new_line,
                    target: CapturedLineJumpSpec {
                        file_path: new_path.to_owned(),
                        alternate_file_path: alternate_for_new.clone(),
                        side: DiffAnchorSide::New,
                        start_line: new_line,
                        end_line: new_line,
                        evidence,
                    },
                });
            }
        }
    }

    let primary_target =
        first_changed_run(&new_side, new_path, &alternate_for_new, DiffAnchorSide::New).or_else(
            || first_changed_run(&old_side, old_path, &alternate_for_old, DiffAnchorSide::Old),
        );

    ParsedCapturedHunk {
        header: raw_hunk.header,
        old_start: raw_hunk.old_start,
        old_count: raw_hunk.old_count,
        new_start: raw_hunk.new_start,
        new_count: raw_hunk.new_count,
        lines,
        primary_target,
    }
}

fn slice_context_evidence(
    side_entries: &[SideEntry],
    start_idx: usize,
    end_idx: usize,
) -> ExpectedAnchor {
    let before_start = start_idx.saturating_sub(ANCHOR_CONTEXT_LINES);
    let after_end = (end_idx + 1 + ANCHOR_CONTEXT_LINES).min(side_entries.len());
    ExpectedAnchor {
        target_lines: side_entries[start_idx..=end_idx]
            .iter()
            .map(|entry| entry.content.clone())
            .collect(),
        before_context: side_entries[before_start..start_idx]
            .iter()
            .map(|entry| entry.content.clone())
            .collect(),
        after_context: side_entries[end_idx + 1..after_end]
            .iter()
            .map(|entry| entry.content.clone())
            .collect(),
    }
}

fn first_changed_run(
    side_entries: &[SideEntry],
    file_path: &str,
    alternate_file_path: &Option<String>,
    side: DiffAnchorSide,
) -> Option<CapturedLineJumpSpec> {
    let start_idx = side_entries.iter().position(|entry| entry.is_changed)?;
    let mut end_idx = start_idx;
    while end_idx + 1 < side_entries.len()
        && side_entries[end_idx + 1].is_changed
        && side_entries[end_idx + 1].line_no == side_entries[end_idx].line_no.saturating_add(1)
    {
        end_idx += 1;
    }
    Some(CapturedLineJumpSpec {
        file_path: file_path.to_owned(),
        alternate_file_path: alternate_file_path.clone(),
        side,
        start_line: side_entries[start_idx].line_no,
        end_line: side_entries[end_idx].line_no,
        evidence: slice_context_evidence(side_entries, start_idx, end_idx),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CapturedPatchLine, DiffAnchorSide, normalize_workspace_relative_path, parse_captured_patch,
    };

    #[test]
    fn normalizes_paths_component_wise_and_rejects_escapes_drive_paths_and_prefix_traps() {
        let root = "/Users/dev/repo";
        assert_eq!(
            normalize_workspace_relative_path(root, "/Users/dev/repo/src/lib.rs").as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            normalize_workspace_relative_path(root, "./src/./sub/../lib.rs").as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            normalize_workspace_relative_path(root, "/Users/dev/repo-other/src/lib.rs"),
            None
        );
        assert_eq!(
            normalize_workspace_relative_path(root, "../outside.rs"),
            None
        );
        assert_eq!(
            normalize_workspace_relative_path(root, r"C:\outside\file.rs"),
            None
        );
        assert_eq!(
            normalize_workspace_relative_path(root, r"\\server\share\file.rs"),
            None
        );
        assert_eq!(normalize_workspace_relative_path(root, root), None);
        assert_eq!(normalize_workspace_relative_path(root, "   "), None);

        // Windows root matches case-insensitive drive letter and rejects outside drive.
        assert_eq!(
            normalize_workspace_relative_path(r"C:\dev\repo", r"c:\dev\repo\src\main.rs")
                .as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            normalize_workspace_relative_path(r"C:\dev\repo", r"D:\dev\repo\src\main.rs"),
            None
        );
    }

    #[test]
    fn parses_crlf_rename_and_single_line_hunks_with_exact_context() {
        let raw = concat!(
            "--- a/src/old.rs\r\n",
            "+++ b/src/new.rs\r\n",
            "@@ -10,4 +12,4 @@ fn demo()\r\n",
            " ctx_before\r\n",
            "-old_a\r\n",
            "-old_b\r\n",
            "+new_a\r\n",
            "+new_b\r\n",
            " ctx_after\r\n",
            "\\ No newline at end of file\r\n",
        );
        let parsed = parse_captured_patch(raw, "src/old.rs", "src/new.rs");
        assert!(parsed.has_reliable_coords);
        assert_eq!(parsed.preamble.len(), 2);
        assert_eq!(parsed.hunks.len(), 1);
        let hunk = &parsed.hunks[0];
        let primary = hunk
            .primary_target
            .as_ref()
            .expect("hunk has primary target");
        assert_eq!(primary.file_path, "src/new.rs");
        assert_eq!(primary.alternate_file_path.as_deref(), Some("src/old.rs"));
        assert_eq!(primary.side, DiffAnchorSide::New);
        assert_eq!(primary.start_line, 13);
        assert_eq!(primary.end_line, 14);
        assert_eq!(primary.evidence.target_lines, vec!["new_a", "new_b"]);
        assert_eq!(primary.evidence.before_context, vec!["ctx_before"]);
        assert_eq!(primary.evidence.after_context, vec!["ctx_after"]);

        let deleted = hunk
            .lines
            .iter()
            .find_map(|line| match line {
                CapturedPatchLine::Deleted {
                    old_line: 11,
                    target,
                    ..
                } => Some(target),
                _ => None,
            })
            .expect("deleted line 11 target present");
        assert_eq!(deleted.file_path, "src/old.rs");
        assert_eq!(deleted.alternate_file_path.as_deref(), Some("src/new.rs"));
        assert_eq!(deleted.evidence.target_lines, vec!["old_a"]);
        assert_eq!(deleted.evidence.before_context, vec!["ctx_before"]);
        assert_eq!(deleted.evidence.after_context, vec!["old_b", "ctx_after"]);
    }

    #[test]
    fn rejects_overlapping_unordered_overflowing_and_misplaced_no_newline_patches() {
        let overlapping = "@@ -1 +1 @@\n-old_a\n+new_a\n@@ -1 +1 @@\n-old_b\n+new_b\n";
        assert!(!parse_captured_patch(overlapping, "a.rs", "a.rs").has_reliable_coords);

        let unordered = "@@ -10 +10 @@\n-a\n+b\n@@ -2 +2 @@\n-c\n+d\n";
        assert!(!parse_captured_patch(unordered, "a.rs", "a.rs").has_reliable_coords);

        let leading_no_newline = "@@ -1 +1 @@\n\\ No newline at end of file\n-a\n+b\n";
        assert!(!parse_captured_patch(leading_no_newline, "a.rs", "a.rs").has_reliable_coords);

        let stray_backslash = "@@ -1 +1 @@\n-a\n\\weird_record\n+b\n";
        assert!(!parse_captured_patch(stray_backslash, "a.rs", "a.rs").has_reliable_coords);

        let overflow = format!("@@ -{},2 +{},2 @@\n-a\n-b\n+c\n+d\n", u32::MAX, u32::MAX);
        assert!(!parse_captured_patch(&overflow, "a.rs", "a.rs").has_reliable_coords);

        let fragment = "+added_without_header\n-deleted_without_header\n";
        let res = parse_captured_patch(fragment, "a.rs", "a.rs");
        assert!(!res.has_reliable_coords);
        assert_eq!(res.raw_text, fragment);

        let truncated = "@@ -1,3 +1,3 @@\n ctx\n-old\n";
        assert!(!parse_captured_patch(truncated, "a.rs", "a.rs").has_reliable_coords);

        let trailing_junk = "@@ -1 +1 @@\n-old\n+new\nunexpected trailing text\n";
        assert!(!parse_captured_patch(trailing_junk, "a.rs", "a.rs").has_reliable_coords);

        // Same-side content after `\ No newline at end of file` is invalid (same hunk or next hunk).
        let mid_new_eof = "@@ -0,0 +1,2 @@\n+one\n\\ No newline at end of file\n+two\n";
        assert!(!parse_captured_patch(mid_new_eof, "a.rs", "a.rs").has_reliable_coords);

        let mid_old_eof = "@@ -1,2 +0,0 @@\n-one\n\\ No newline at end of file\n-two\n";
        assert!(!parse_captured_patch(mid_old_eof, "a.rs", "a.rs").has_reliable_coords);

        let cross_hunk_new_eof =
            "@@ -1,1 +1,1 @@\n-a\n+b\n\\ No newline at end of file\n@@ -4,0 +4,1 @@\n+later\n";
        assert!(!parse_captured_patch(cross_hunk_new_eof, "a.rs", "a.rs").has_reliable_coords);

        let ctx_eof_then_add = "@@ -1,1 +1,2 @@\n same\n\\ No newline at end of file\n+extra\n";
        assert!(!parse_captured_patch(ctx_eof_then_add, "a.rs", "a.rs").has_reliable_coords);

        // Legitimate Old-side EOF followed by New-side additions remains valid.
        let valid_old_eof_then_adds =
            "@@ -1,1 +1,2 @@\n-old_eof\n\\ No newline at end of file\n+old_eof\n+new_line\n";
        let valid = parse_captured_patch(valid_old_eof_then_adds, "a.rs", "a.rs");
        assert!(valid.has_reliable_coords);
        assert_eq!(valid.hunks.len(), 1);
    }
}
