//! Pure-Rust structured Diff domain types, Git unified-patch serialization, and dual-side line
//! selection identity resolution decoupled from screen row indices.

use std::fmt::Write as _;

use gpui_kit::component::diff::{
    DiffFile, DiffInlineUnit, DiffLineRange, DiffParseError, DiffSide as KitDiffSide,
};

/// Maximum total hunk line count for which word-level inline diff stays enabled.
///
/// Above this threshold, inline comparison degrades to `None` to cap per-snapshot presentation
/// allocations and memory footprint while keeping line-level diffs and syntax highlighting active.
pub const INLINE_DIFF_MAX_LINES: usize = 20_000;

/// Returns the [`DiffInlineUnit`] policy for a snapshot containing `total_lines` hunk lines.
#[must_use]
pub const fn inline_diff_unit_for_lines(total_lines: usize) -> Option<DiffInlineUnit> {
    if total_lines <= INLINE_DIFF_MAX_LINES {
        Some(DiffInlineUnit::Word)
    } else {
        None
    }
}

/// Maximum inclusive line span permitted for a single review annotation, matching `harn-daemon`.
pub const MAX_ANNOTATION_LINE_SPAN: u32 = 200;

/// Monotonically increasing revision assigned to each loaded Diff snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DiffRevision(u64);

impl Default for DiffRevision {
    fn default() -> Self {
        Self::initial()
    }
}

impl DiffRevision {
    /// Returns the initial revision assigned to the first loaded snapshot.
    #[must_use]
    pub const fn initial() -> Self {
        Self(1)
    }

    /// Returns the next monotonic revision after this one.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Returns the raw numeric revision value for structured logging.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Source side targeted by a structured Diff line selection or review anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiffAnchorSide {
    /// Baseline (original / deleted) side of the Diff.
    Old,
    /// Modified (current / added or context) side of the Diff.
    New,
}

impl DiffAnchorSide {
    /// Returns the canonical lowercase identifier used in logs and wire records.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }
}

impl From<KitDiffSide> for DiffAnchorSide {
    fn from(side: KitDiffSide) -> Self {
        match side {
            KitDiffSide::Original => Self::Old,
            KitDiffSide::Modified => Self::New,
        }
    }
}

/// Git file status classification for a structured Diff entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiffFileKind {
    /// Newly added file.
    Added,
    /// Existing file modified in place.
    Modified,
    /// Deleted file removed from the working tree.
    Deleted,
    /// Renamed file moving from `old_path` to `new_path`.
    Renamed,
}

impl DiffFileKind {
    /// Returns the lowercase Git status badge label displayed in file headers.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
        }
    }

    /// Returns the single-letter status badge rendered in compact edit summaries.
    #[must_use]
    pub const fn short_badge(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed => "R",
        }
    }
}

/// Classification of a single row inside a unified Diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiffLineKind {
    /// Unchanged context line present on both sides.
    Context,
    /// Newly added line present only on the new side.
    Added,
    /// Removed line present only on the old side.
    Deleted,
}

/// One structured line within a [`DiffHunkData`] carrying exact 1-based side line numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLineData {
    /// Line change classification.
    pub kind: DiffLineKind,
    /// 1-based line number on the old side (`None` for [`DiffLineKind::Added`]).
    pub old_line: Option<u32>,
    /// 1-based line number on the new side (`None` for [`DiffLineKind::Deleted`]).
    pub new_line: Option<u32>,
    /// Line text without the unified diff prefix marker or trailing newline.
    pub content: String,
}

/// One contiguous unified Diff hunk whose line counts and header stay derived from its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunkData {
    /// Optional scope/function suffix rendered after the closing `@@`.
    pub header_context: String,
    /// 1-based starting line on the old side (`0` when `old_count == 0`).
    pub old_start: u32,
    /// 1-based starting line on the new side (`0` when `new_count == 0`).
    pub new_start: u32,
    /// Ordered lines belonging to this hunk.
    pub lines: Vec<DiffLineData>,
}

impl DiffHunkData {
    /// Builds a hunk from ordered `(kind, content)` entries and derives 1-based `old_line` /
    /// `new_line` numbers automatically.
    #[must_use]
    pub fn from_entries(
        old_start: u32,
        new_start: u32,
        header_context: impl Into<String>,
        entries: Vec<(DiffLineKind, String)>,
    ) -> Self {
        let mut next_old = old_start;
        let mut next_new = new_start;
        let mut lines = Vec::with_capacity(entries.len());

        for (kind, content) in entries {
            let (old_line, new_line) = match kind {
                DiffLineKind::Context => {
                    let pair = (Some(next_old), Some(next_new));
                    next_old = next_old.saturating_add(1);
                    next_new = next_new.saturating_add(1);
                    pair
                }
                DiffLineKind::Deleted => {
                    let old = Some(next_old);
                    next_old = next_old.saturating_add(1);
                    (old, None)
                }
                DiffLineKind::Added => {
                    let new = Some(next_new);
                    next_new = next_new.saturating_add(1);
                    (None, new)
                }
            };
            lines.push(DiffLineData {
                kind,
                old_line,
                new_line,
                content,
            });
        }

        Self {
            header_context: header_context.into(),
            old_start,
            new_start,
            lines,
        }
    }

    /// Returns the number of old-side lines (`Context` + `Deleted`) in this hunk.
    #[must_use]
    pub fn old_count(&self) -> u32 {
        let count = self
            .lines
            .iter()
            .filter(|line| line.kind != DiffLineKind::Added)
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Returns the number of new-side lines (`Context` + `Added`) in this hunk.
    #[must_use]
    pub fn new_count(&self) -> u32 {
        let count = self
            .lines
            .iter()
            .filter(|line| line.kind != DiffLineKind::Deleted)
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Formats the canonical unified hunk header (`@@ -old_start,old_count +new_start,new_count @@`).
    #[must_use]
    pub fn header_line(&self) -> String {
        let old_count = self.old_count();
        let new_count = self.new_count();
        if self.header_context.is_empty() {
            format!(
                "@@ -{},{} +{},{} @@",
                self.old_start, old_count, self.new_start, new_count
            )
        } else {
            format!(
                "@@ -{},{} +{},{} @@ {}",
                self.old_start, old_count, self.new_start, new_count, self.header_context
            )
        }
    }
}

/// Structured Diff representation for a single file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFileData {
    /// Semantic Git status for the file.
    pub status: DiffFileKind,
    /// Repository-relative path on the old side (`None` for [`DiffFileKind::Added`]).
    pub old_path: Option<String>,
    /// Repository-relative path on the new side (`None` for [`DiffFileKind::Deleted`]).
    pub new_path: Option<String>,
    /// Count of added lines across all hunks.
    pub additions: usize,
    /// Count of deleted lines across all hunks.
    pub deletions: usize,
    /// Whether the file is binary and carries no textual hunks.
    pub is_binary: bool,
    /// Whether textual hunks were truncated by a size budget.
    pub is_truncated: bool,
    /// Ordered unified hunks belonging to this file.
    pub hunks: Vec<DiffHunkData>,
}

impl DiffFileData {
    /// Constructs a textual file entry and computes `additions`/`deletions` directly from `hunks`.
    #[must_use]
    pub fn new_from_hunks(
        status: DiffFileKind,
        old_path: Option<String>,
        new_path: Option<String>,
        hunks: Vec<DiffHunkData>,
    ) -> Self {
        let (mut additions, mut deletions) = (0usize, 0usize);
        for hunk in &hunks {
            for line in &hunk.lines {
                match line.kind {
                    DiffLineKind::Added => additions += 1,
                    DiffLineKind::Deleted => deletions += 1,
                    DiffLineKind::Context => {}
                }
            }
        }
        Self {
            status,
            old_path,
            new_path,
            additions,
            deletions,
            is_binary: false,
            is_truncated: false,
            hunks,
        }
    }

    /// Returns the primary display path (`new_path`, falling back to `old_path`).
    #[must_use]
    pub fn display_path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    /// Returns the canonical anchor path for `side` (`old_path` for `Old`, `new_path` for `New`).
    #[must_use]
    pub fn anchor_path(&self, side: DiffAnchorSide) -> &str {
        match side {
            DiffAnchorSide::Old => self
                .old_path
                .as_deref()
                .or(self.new_path.as_deref())
                .unwrap_or(""),
            DiffAnchorSide::New => self
                .new_path
                .as_deref()
                .or(self.old_path.as_deref())
                .unwrap_or(""),
        }
    }

    /// Returns the total number of hunk content lines carried by this file.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.hunks.iter().map(|hunk| hunk.lines.len()).sum()
    }
}

/// Complete revisioned snapshot of structured Diff files backing the inspector panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffDocument {
    /// Monotonic revision used to invalidate stale selections across refreshes.
    pub revision: DiffRevision,
    /// Ordered files included in this snapshot.
    pub files: Vec<DiffFileData>,
}

impl DiffDocument {
    /// Creates a new snapshot with the supplied `revision` and ordered `files`.
    #[must_use]
    pub fn new(revision: DiffRevision, files: Vec<DiffFileData>) -> Self {
        Self { revision, files }
    }

    /// Returns aggregate `(additions, deletions)` across all files in this snapshot.
    #[must_use]
    pub fn total_stats(&self) -> (usize, usize) {
        self.files.iter().fold((0, 0), |(add, del), file| {
            (add + file.additions, del + file.deletions)
        })
    }

    /// Returns the total number of hunk content lines across all files.
    #[must_use]
    pub fn total_line_count(&self) -> usize {
        self.files.iter().map(DiffFileData::line_count).sum()
    }

    /// Returns the inline word-diff policy for this snapshot based on [`INLINE_DIFF_MAX_LINES`].
    #[must_use]
    pub fn inline_diff_unit(&self) -> Option<DiffInlineUnit> {
        inline_diff_unit_for_lines(self.total_line_count())
    }

    /// Finds a file by its primary [`DiffFileData::display_path`].
    #[must_use]
    pub fn file_by_display_path(&self, path: &str) -> Option<&DiffFileData> {
        self.files.iter().find(|file| file.display_path() == path)
    }

    /// Serializes all files into a strict Git unified patch accepted by [`DiffFile::parse`].
    #[must_use]
    pub fn to_unified_patch(&self) -> String {
        let approx_bytes = self.total_line_count().saturating_mul(96) + self.files.len() * 160;
        let mut out = String::with_capacity(approx_bytes);

        for file in &self.files {
            let old_header = file
                .old_path
                .as_deref()
                .or(file.new_path.as_deref())
                .unwrap_or("unknown");
            let new_header = file
                .new_path
                .as_deref()
                .or(file.old_path.as_deref())
                .unwrap_or("unknown");

            let old_git = format_prefixed_path("a/", old_header);
            let new_git = format_prefixed_path("b/", new_header);
            let _ = writeln!(out, "diff --git {old_git} {new_git}");

            match file.status {
                DiffFileKind::Added => out.push_str("new file mode 100644\n"),
                DiffFileKind::Deleted => out.push_str("deleted file mode 100644\n"),
                DiffFileKind::Renamed => {
                    let from_path = format_plain_path(old_header);
                    let to_path = format_plain_path(new_header);
                    let _ = writeln!(out, "rename from {from_path}");
                    let _ = writeln!(out, "rename to {to_path}");
                }
                DiffFileKind::Modified => {}
            }

            if file.is_binary {
                let _ = writeln!(out, "Binary files {old_git} and {new_git} differ");
                continue;
            }
            // Omit hunks on truncated files so the viewer routes them through its notice row.
            if file.is_truncated || file.hunks.is_empty() {
                continue;
            }

            if file.status == DiffFileKind::Added {
                out.push_str("--- /dev/null\n");
            } else {
                let _ = writeln!(out, "--- {old_git}");
            }
            if file.status == DiffFileKind::Deleted {
                out.push_str("+++ /dev/null\n");
            } else {
                let _ = writeln!(out, "+++ {new_git}");
            }

            for hunk in &file.hunks {
                let _ = writeln!(out, "{}", hunk.header_line());
                for line in &hunk.lines {
                    let marker = match line.kind {
                        DiffLineKind::Context => ' ',
                        DiffLineKind::Added => '+',
                        DiffLineKind::Deleted => '-',
                    };
                    out.push(marker);
                    out.push_str(&line.content);
                    out.push('\n');
                }
            }
        }

        out
    }

    /// Serializes and parses this snapshot into `gpui-component` [`DiffFile`] instances.
    ///
    /// # Errors
    ///
    /// Returns [`DiffParseError`] if any file header, hunk count, or line ordering is invalid.
    pub fn parse_for_viewer(&self) -> Result<Vec<DiffFile>, DiffParseError> {
        if self.files.is_empty() {
            return Ok(Vec::new());
        }
        let patch = self.to_unified_patch();
        DiffFile::parse(&patch)
    }
}

/// Stable source identity for a single line inside a resolved selection snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLineIdentity {
    /// Canonical repository-relative path for `side` (uses `old_path` on renamed old-side lines).
    pub file_path: String,
    /// Diff side owning this line identity.
    pub side: DiffAnchorSide,
    /// 1-based old-side line number when present on the old side.
    pub old_line: Option<u32>,
    /// 1-based new-side line number when present on the new side.
    pub new_line: Option<u32>,
    /// Change classification of the line.
    pub kind: DiffLineKind,
    /// Line text without diff prefix or trailing newline.
    pub content: String,
}

/// Shape of a resolved selection range across one or both sides of a unified file view.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiffSelectionKind {
    /// Inclusive line range on a single side.
    SingleSide {
        /// Canonical anchor path (`old_path` for `Old`, `new_path` for `New`).
        anchor_path: String,
        /// Selected side.
        side: DiffAnchorSide,
        /// Inclusive lower 1-based line number.
        start_line: u32,
        /// Inclusive upper 1-based line number.
        end_line: u32,
        /// Whether the range satisfies dual-side review annotation anchoring rules.
        annotation_eligible: bool,
    },
    /// Patch-order selection spanning original and modified lines in unified mode.
    CrossSide {
        /// Starting endpoint side.
        start_side: DiffAnchorSide,
        /// Starting endpoint 1-based line number.
        start_line: u32,
        /// Ending endpoint side.
        end_side: DiffAnchorSide,
        /// Ending endpoint 1-based line number.
        end_line: u32,
    },
}

/// Snapshot of selected Diff lines resolved against a specific [`DiffRevision`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSelectionSnapshot {
    /// Document revision against which these line identities were resolved.
    pub revision: DiffRevision,
    /// Primary display path reported by the viewer (`new_path`, or `old_path` for deletions).
    pub display_path: String,
    /// Range classification and annotation eligibility.
    pub kind: DiffSelectionKind,
    /// Resolved line identities in patch order.
    pub lines: Vec<DiffLineIdentity>,
}

impl DiffSelectionSnapshot {
    /// Returns the canonical single-side anchor path, or `None` for cross-side selections.
    #[must_use]
    pub fn anchor_path(&self) -> Option<&str> {
        match &self.kind {
            DiffSelectionKind::SingleSide { anchor_path, .. } => Some(anchor_path.as_str()),
            DiffSelectionKind::CrossSide { .. } => None,
        }
    }
}

/// Resolves a viewer [`DiffLineRange`] back into exact `(file, side, old_line / new_line)`
/// identities inside `doc`, independent of virtualized row recycling.
#[must_use]
pub fn resolve_selection_snapshot(
    doc: &DiffDocument,
    range: &DiffLineRange,
) -> Option<DiffSelectionSnapshot> {
    let file = doc.file_by_display_path(range.path().as_str())?;
    if file.is_binary || file.is_truncated {
        return None;
    }
    let start_side = DiffAnchorSide::from(range.side());
    let end_side = DiffAnchorSide::from(range.end_side());
    let start_line = u32::try_from(range.start()).ok()?;
    let end_line = u32::try_from(range.end()).ok()?;

    if start_side == end_side {
        let (lo, hi) = (start_line.min(end_line), start_line.max(end_line));
        let anchor_path = file.anchor_path(start_side).to_owned();
        let mut lines = Vec::new();
        let mut hunk_indices = Vec::new();

        for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
            for line in &hunk.lines {
                let candidate = match start_side {
                    DiffAnchorSide::Old => line.old_line,
                    DiffAnchorSide::New => line.new_line,
                };
                if let Some(num) = candidate
                    && (lo..=hi).contains(&num)
                {
                    lines.push(DiffLineIdentity {
                        file_path: anchor_path.clone(),
                        side: start_side,
                        old_line: line.old_line,
                        new_line: line.new_line,
                        kind: line.kind,
                        content: line.content.clone(),
                    });
                    hunk_indices.push(hunk_idx);
                }
            }
        }

        if lines.is_empty() {
            return None;
        }

        let within_span = hi
            .checked_sub(lo)
            .and_then(|span| span.checked_add(1))
            .is_some_and(|len| len <= MAX_ANNOTATION_LINE_SPAN);
        let annotation_eligible = within_span
            && match start_side {
                DiffAnchorSide::Old => {
                    is_contiguous_deleted_single_hunk(lo, hi, &lines, &hunk_indices)
                }
                DiffAnchorSide::New => lines
                    .iter()
                    .all(|line| line.kind != DiffLineKind::Deleted && line.new_line.is_some()),
            };

        return Some(DiffSelectionSnapshot {
            revision: doc.revision,
            display_path: file.display_path().to_owned(),
            kind: DiffSelectionKind::SingleSide {
                anchor_path,
                side: start_side,
                start_line: lo,
                end_line: hi,
                annotation_eligible,
            },
            lines,
        });
    }

    // Mirror gpui-component's unified patch order: within each contiguous change run,
    // all deleted lines precede all added lines.
    let ordered = unified_patch_order_lines(file);
    let start_idx = ordered.iter().position(|line| match start_side {
        DiffAnchorSide::Old => line.old_line == Some(start_line),
        DiffAnchorSide::New => line.new_line == Some(start_line),
    })?;
    let end_idx = ordered.iter().position(|line| match end_side {
        DiffAnchorSide::Old => line.old_line == Some(end_line),
        DiffAnchorSide::New => line.new_line == Some(end_line),
    })?;
    let (lo, hi) = (start_idx.min(end_idx), start_idx.max(end_idx));
    let lines = ordered[lo..=hi]
        .iter()
        .map(|line| {
            let side = match line.kind {
                DiffLineKind::Deleted => DiffAnchorSide::Old,
                DiffLineKind::Added | DiffLineKind::Context => DiffAnchorSide::New,
            };
            DiffLineIdentity {
                file_path: file.anchor_path(side).to_owned(),
                side,
                old_line: line.old_line,
                new_line: line.new_line,
                kind: line.kind,
                content: line.content.clone(),
            }
        })
        .collect();

    Some(DiffSelectionSnapshot {
        revision: doc.revision,
        display_path: file.display_path().to_owned(),
        kind: DiffSelectionKind::CrossSide {
            start_side,
            start_line,
            end_side,
            end_line,
        },
        lines,
    })
}

fn is_contiguous_deleted_single_hunk(
    lo: u32,
    hi: u32,
    lines: &[DiffLineIdentity],
    hunk_indices: &[usize],
) -> bool {
    let Some(expected_len) = hi
        .checked_sub(lo)
        .and_then(|span| span.checked_add(1))
        .and_then(|count| usize::try_from(count).ok())
    else {
        return false;
    };
    if lines.len() != expected_len {
        return false;
    }
    let Some(&first_hunk) = hunk_indices.first() else {
        return false;
    };
    if hunk_indices.iter().any(|&idx| idx != first_hunk) {
        return false;
    }
    lines.iter().enumerate().all(|(offset, line)| {
        let Some(expected_line) = u32::try_from(offset)
            .ok()
            .and_then(|delta| lo.checked_add(delta))
        else {
            return false;
        };
        line.kind == DiffLineKind::Deleted && line.old_line == Some(expected_line)
    })
}

fn unified_patch_order_lines(file: &DiffFileData) -> Vec<&DiffLineData> {
    let mut ordered = Vec::with_capacity(file.line_count());
    for hunk in &file.hunks {
        let mut idx = 0;
        while idx < hunk.lines.len() {
            if hunk.lines[idx].kind == DiffLineKind::Context {
                ordered.push(&hunk.lines[idx]);
                idx += 1;
                continue;
            }
            let run_start = idx;
            while idx < hunk.lines.len() && hunk.lines[idx].kind != DiffLineKind::Context {
                idx += 1;
            }
            for line in &hunk.lines[run_start..idx] {
                if line.kind == DiffLineKind::Deleted {
                    ordered.push(line);
                }
            }
            for line in &hunk.lines[run_start..idx] {
                if line.kind == DiffLineKind::Added {
                    ordered.push(line);
                }
            }
        }
    }
    ordered
}

fn needs_git_quoting(path: &str) -> bool {
    path.chars()
        .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\\' || ch.is_control())
}

fn format_plain_path(path: &str) -> String {
    if needs_git_quoting(path) {
        let mut escaped = String::with_capacity(path.len() + 2);
        escaped.push('"');
        push_escaped_path(&mut escaped, path);
        escaped.push('"');
        escaped
    } else {
        path.to_owned()
    }
}

fn format_prefixed_path(prefix: &str, path: &str) -> String {
    if needs_git_quoting(path) {
        let mut escaped = String::with_capacity(prefix.len() + path.len() + 2);
        escaped.push('"');
        escaped.push_str(prefix);
        push_escaped_path(&mut escaped, path);
        escaped.push('"');
        escaped
    } else {
        format!("{prefix}{path}")
    }
}

fn push_escaped_path(out: &mut String, path: &str) {
    for ch in path.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let mut buf = [0u8; 4];
                for &byte in ch.encode_utf8(&mut buf).as_bytes() {
                    let _ = write!(out, "\\{byte:03o}");
                }
            }
            other => out.push(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::diff::{
        DiffFileStatus, DiffInlineUnit, DiffLineRange, DiffSide as KitDiffSide,
    };

    use super::{
        DiffAnchorSide, DiffDocument, DiffFileData, DiffFileKind, DiffHunkData, DiffLineKind,
        DiffRevision, DiffSelectionKind, INLINE_DIFF_MAX_LINES, inline_diff_unit_for_lines,
        resolve_selection_snapshot,
    };

    fn sample_renamed_file() -> DiffFileData {
        DiffFileData::new_from_hunks(
            DiffFileKind::Renamed,
            Some("src/old name.rs".to_owned()),
            Some("src/new name.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    10,
                    15,
                    "fn run()",
                    vec![
                        (DiffLineKind::Context, "fn run() {".to_owned()),
                        (DiffLineKind::Deleted, "\tlegacy_a(); // 旧实现".to_owned()),
                        (DiffLineKind::Deleted, "\tlegacy_b(); // 🦀".to_owned()),
                        (DiffLineKind::Added, "\tmodern_a(); // 新实现".to_owned()),
                        (DiffLineKind::Context, "}".to_owned()),
                    ],
                ),
                DiffHunkData::from_entries(
                    30,
                    34,
                    "fn helper()",
                    vec![
                        (DiffLineKind::Context, "fn helper() {".to_owned()),
                        (DiffLineKind::Deleted, "\tlegacy_tail();".to_owned()),
                        (DiffLineKind::Context, "}".to_owned()),
                    ],
                ),
            ],
        )
    }

    #[test]
    fn unified_patch_round_trips_all_statuses_binary_and_quoted_paths() {
        let added = DiffFileData::new_from_hunks(
            DiffFileKind::Added,
            None,
            Some("src/added.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                0,
                1,
                "",
                vec![
                    (DiffLineKind::Added, "pub fn one() {}".to_owned()),
                    (DiffLineKind::Added, "pub fn two() {} // 中文".to_owned()),
                ],
            )],
        );
        let modified = DiffFileData::new_from_hunks(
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
        let deleted = DiffFileData::new_from_hunks(
            DiffFileKind::Deleted,
            Some("src/legacy.rs".to_owned()),
            None,
            vec![DiffHunkData::from_entries(
                1,
                0,
                "",
                vec![(DiffLineKind::Deleted, "pub fn removed() {}".to_owned())],
            )],
        );
        let renamed = sample_renamed_file();
        let binary = DiffFileData {
            status: DiffFileKind::Modified,
            old_path: Some("assets/icon.png".to_owned()),
            new_path: Some("assets/icon.png".to_owned()),
            additions: 0,
            deletions: 0,
            is_binary: true,
            is_truncated: false,
            hunks: Vec::new(),
        };
        let pure_rename = DiffFileData::new_from_hunks(
            DiffFileKind::Renamed,
            Some("docs/a.md".to_owned()),
            Some("docs/b.md".to_owned()),
            Vec::new(),
        );

        let doc = DiffDocument::new(
            DiffRevision::initial(),
            vec![added, modified, deleted, renamed, binary, pure_rename],
        );
        assert_eq!(doc.total_stats(), (5, 5));

        let parsed = doc
            .parse_for_viewer()
            .expect("serialized patch must parse cleanly");
        assert_eq!(parsed.len(), 6);
        assert_eq!(parsed[0].status(), DiffFileStatus::Added);
        assert_eq!(parsed[1].status(), DiffFileStatus::Modified);
        assert_eq!(parsed[2].status(), DiffFileStatus::Deleted);
        assert_eq!(parsed[3].status(), DiffFileStatus::Renamed);
        assert_eq!(
            parsed[3].original_path().map(AsRef::as_ref),
            Some("src/old name.rs")
        );
        assert_eq!(
            parsed[3].modified_path().map(AsRef::as_ref),
            Some("src/new name.rs")
        );
        assert!(parsed[4].is_binary());
        assert_eq!(parsed[5].status(), DiffFileStatus::Renamed);
        assert_eq!(parsed[5].additions(), 0);
    }

    #[test]
    fn resolves_dual_side_single_and_cross_side_selections_accurately() {
        let doc = DiffDocument::new(DiffRevision::initial().next(), vec![sample_renamed_file()]);

        // Single-side Old on consecutive deleted lines in one hunk uses old_path and is eligible.
        let old_range = DiffLineRange::new("src/new name.rs", KitDiffSide::Original, 11, 12);
        let old_snap =
            resolve_selection_snapshot(&doc, &old_range).expect("old range should resolve");
        assert_eq!(old_snap.revision, DiffRevision::initial().next());
        assert_eq!(old_snap.display_path, "src/new name.rs");
        assert_eq!(old_snap.anchor_path(), Some("src/old name.rs"));
        assert_eq!(
            old_snap.kind,
            DiffSelectionKind::SingleSide {
                anchor_path: "src/old name.rs".to_owned(),
                side: DiffAnchorSide::Old,
                start_line: 11,
                end_line: 12,
                annotation_eligible: true,
            }
        );
        assert_eq!(old_snap.lines.len(), 2);
        assert_eq!(old_snap.lines[0].old_line, Some(11));
        assert_eq!(old_snap.lines[1].old_line, Some(12));

        // Single-side Old including a context line is resolved accurately but marked ineligible.
        let mixed_old = DiffLineRange::new("src/new name.rs", KitDiffSide::Original, 10, 12);
        let mixed_snap =
            resolve_selection_snapshot(&doc, &mixed_old).expect("mixed old range should resolve");
        assert!(matches!(
            mixed_snap.kind,
            DiffSelectionKind::SingleSide {
                side: DiffAnchorSide::Old,
                annotation_eligible: false,
                ..
            }
        ));
        assert_eq!(mixed_snap.lines.len(), 3);

        // Single-side Old across two hunks is ineligible.
        let cross_hunk_old = DiffLineRange::new("src/new name.rs", KitDiffSide::Original, 11, 31);
        let cross_hunk_snap = resolve_selection_snapshot(&doc, &cross_hunk_old)
            .expect("cross-hunk old range should resolve");
        assert!(matches!(
            cross_hunk_snap.kind,
            DiffSelectionKind::SingleSide {
                annotation_eligible: false,
                ..
            }
        ));

        // Single-side New uses new_path and is eligible.
        let new_range = DiffLineRange::new("src/new name.rs", KitDiffSide::Modified, 15, 17);
        let new_snap =
            resolve_selection_snapshot(&doc, &new_range).expect("new range should resolve");
        assert_eq!(new_snap.anchor_path(), Some("src/new name.rs"));
        assert_eq!(
            new_snap.kind,
            DiffSelectionKind::SingleSide {
                anchor_path: "src/new name.rs".to_owned(),
                side: DiffAnchorSide::New,
                start_line: 15,
                end_line: 17,
                annotation_eligible: true,
            }
        );
        assert_eq!(new_snap.lines.len(), 3);

        // Reversed single-side range (`start > end`) normalizes to ascending bounds.
        let rev_new_range = DiffLineRange::new("src/new name.rs", KitDiffSide::Modified, 17, 15);
        let rev_new_snap =
            resolve_selection_snapshot(&doc, &rev_new_range).expect("reverse new range resolves");
        assert_eq!(
            rev_new_snap.kind,
            DiffSelectionKind::SingleSide {
                anchor_path: "src/new name.rs".to_owned(),
                side: DiffAnchorSide::New,
                start_line: 15,
                end_line: 17,
                annotation_eligible: true,
            }
        );

        // Unified cross-side selection preserves patch order (deleted before added) and has no
        // single-side anchor path.
        let cross_range = DiffLineRange::new("src/new name.rs", KitDiffSide::Original, 11, 16)
            .with_end_side(KitDiffSide::Modified);
        let cross_snap =
            resolve_selection_snapshot(&doc, &cross_range).expect("cross range should resolve");
        assert_eq!(cross_snap.anchor_path(), None);
        assert_eq!(
            cross_snap.kind,
            DiffSelectionKind::CrossSide {
                start_side: DiffAnchorSide::Old,
                start_line: 11,
                end_side: DiffAnchorSide::New,
                end_line: 16,
            }
        );
        assert_eq!(cross_snap.lines.len(), 3);
        assert_eq!(cross_snap.lines[0].kind, DiffLineKind::Deleted);
        assert_eq!(cross_snap.lines[0].file_path, "src/old name.rs");
        assert_eq!(cross_snap.lines[1].kind, DiffLineKind::Deleted);
        assert_eq!(cross_snap.lines[2].kind, DiffLineKind::Added);
        assert_eq!(cross_snap.lines[2].file_path, "src/new name.rs");

        // Reversed cross-side selection (`Modified -> Original`) resolves identical patch order.
        let rev_cross = DiffLineRange::new("src/new name.rs", KitDiffSide::Modified, 16, 11)
            .with_end_side(KitDiffSide::Original);
        let rev_cross_snap =
            resolve_selection_snapshot(&doc, &rev_cross).expect("reverse cross range resolves");
        assert_eq!(rev_cross_snap.anchor_path(), None);
        assert_eq!(rev_cross_snap.lines, cross_snap.lines);
    }

    #[test]
    fn truncated_binary_control_paths_and_span_limits_behave_consistently() {
        assert_eq!(DiffRevision::default(), DiffRevision::initial());
        assert_eq!(DiffFileKind::Added.short_badge(), "A");
        assert_eq!(DiffFileKind::Modified.short_badge(), "M");
        assert_eq!(DiffFileKind::Deleted.short_badge(), "D");
        assert_eq!(DiffFileKind::Renamed.short_badge(), "R");

        let truncated = DiffFileData {
            status: DiffFileKind::Modified,
            old_path: Some("src/huge.rs".to_owned()),
            new_path: Some("src/huge.rs".to_owned()),
            additions: 420,
            deletions: 180,
            is_binary: false,
            is_truncated: true,
            hunks: vec![DiffHunkData::from_entries(
                1,
                1,
                "",
                vec![(DiffLineKind::Added, "should be omitted".to_owned())],
            )],
        };
        let binary = DiffFileData {
            status: DiffFileKind::Modified,
            old_path: Some("assets/pic.bin".to_owned()),
            new_path: Some("assets/pic.bin".to_owned()),
            additions: 0,
            deletions: 0,
            is_binary: true,
            is_truncated: false,
            hunks: Vec::new(),
        };
        let doc = DiffDocument::new(DiffRevision::default(), vec![truncated, binary]);
        let patch = doc.to_unified_patch();
        assert!(!patch.contains("should be omitted"));
        let parsed = doc
            .parse_for_viewer()
            .expect("truncated and binary headers must parse cleanly");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].additions(), 0);
        assert_eq!(parsed[0].deletions(), 0);
        assert!(parsed[1].is_binary());
        assert!(
            resolve_selection_snapshot(
                &doc,
                &DiffLineRange::new("src/huge.rs", KitDiffSide::Modified, 1, 1)
            )
            .is_none()
        );
        assert!(
            resolve_selection_snapshot(
                &doc,
                &DiffLineRange::new("assets/pic.bin", KitDiffSide::Modified, 1, 1)
            )
            .is_none()
        );

        // Control chars `\x07` and `\x1b` must be octal-escaped and round-trip cleanly.
        let ctrl_file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/a\x07b\x1bc.rs".to_owned()),
            Some("src/a\x07b\x1bc.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                1,
                1,
                "",
                vec![(DiffLineKind::Added, "let x = 1;".to_owned())],
            )],
        );
        let ctrl_doc = DiffDocument::new(DiffRevision::default(), vec![ctrl_file]);
        let ctrl_patch = ctrl_doc.to_unified_patch();
        assert!(ctrl_patch.contains("\\007"));
        assert!(ctrl_patch.contains("\\033"));
        assert!(ctrl_doc.parse_for_viewer().is_ok());

        // Single-side annotation eligibility enforces `MAX_ANNOTATION_LINE_SPAN` (200).
        let long_entries: Vec<(DiffLineKind, String)> = (1..=205)
            .map(|n| (DiffLineKind::Added, format!("let line_{n} = {n};")))
            .collect();
        let long_doc = DiffDocument::new(
            DiffRevision::default(),
            vec![DiffFileData::new_from_hunks(
                DiffFileKind::Added,
                None,
                Some("src/long.rs".to_owned()),
                vec![DiffHunkData::from_entries(0, 1, "", long_entries)],
            )],
        );
        let ok_snap = resolve_selection_snapshot(
            &long_doc,
            &DiffLineRange::new("src/long.rs", KitDiffSide::Modified, 1, 200),
        )
        .expect("200-line range should resolve");
        assert!(matches!(
            ok_snap.kind,
            DiffSelectionKind::SingleSide {
                annotation_eligible: true,
                ..
            }
        ));
        let over_snap = resolve_selection_snapshot(
            &long_doc,
            &DiffLineRange::new("src/long.rs", KitDiffSide::Modified, 1, 201),
        )
        .expect("201-line range should resolve");
        assert!(matches!(
            over_snap.kind,
            DiffSelectionKind::SingleSide {
                annotation_eligible: false,
                ..
            }
        ));
    }

    #[test]
    fn inline_diff_threshold_degrades_above_limit() {
        assert_eq!(inline_diff_unit_for_lines(0), Some(DiffInlineUnit::Word));
        assert_eq!(
            inline_diff_unit_for_lines(INLINE_DIFF_MAX_LINES),
            Some(DiffInlineUnit::Word)
        );
        assert_eq!(inline_diff_unit_for_lines(INLINE_DIFF_MAX_LINES + 1), None);
        assert_eq!(inline_diff_unit_for_lines(50_000), None);
    }
}
