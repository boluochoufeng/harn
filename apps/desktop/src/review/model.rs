//! Structured Diff domain model, three-identity viewer paths, and selection identity resolution.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use gpui_kit::SharedString;
use gpui_kit::component::diff::{
    DiffFile, DiffInlineUnit, DiffLineRange, DiffParseError, DiffSide as KitDiffSide,
};
use harn_protocol::{
    DiffFileStatus as ProtocolFileStatus, DiffHunk as ProtocolDiffHunk,
    DiffLineKind as ProtocolLineKind, DiffScope, DiffSide as ProtocolDiffSide, ExpectedAnchor,
    FileDiff as ProtocolFileDiff, WorkspaceDiffResult, WorkspaceId,
};

/// Maximum total hunk line count for which word-level inline diff stays enabled.
///
/// Above this threshold, inline comparison degrades to `None` to cap per-snapshot presentation
/// allocations and memory footprint while keeping line-level diffs and syntax highlighting active.
pub(crate) const INLINE_DIFF_MAX_LINES: usize = 20_000;

/// Maximum inclusive line span permitted for a single review annotation, matching `harn-daemon`.
pub(crate) const MAX_ANNOTATION_LINE_SPAN: u32 = 200;

/// Maximum number of surrounding context lines captured on each side of an anchor snapshot,
/// matching `ANCHOR_CONTEXT_LINES` in `harn-daemon`.
pub(crate) const ANCHOR_CONTEXT_LINES: usize = 2;

/// Returns the [`DiffInlineUnit`] policy for a snapshot containing `total_lines` hunk lines.
#[must_use]
pub(crate) const fn inline_diff_unit_for_lines(total_lines: usize) -> Option<DiffInlineUnit> {
    if total_lines <= INLINE_DIFF_MAX_LINES {
        Some(DiffInlineUnit::Word)
    } else {
        None
    }
}

/// Monotonically increasing revision assigned to each loaded Diff snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct DiffRevision(u64);

impl Default for DiffRevision {
    fn default() -> Self {
        Self::initial()
    }
}

impl DiffRevision {
    /// Returns the initial revision assigned to the first loaded snapshot.
    #[must_use]
    pub(crate) const fn initial() -> Self {
        Self(1)
    }

    /// Returns the next monotonic revision after this one.
    #[must_use]
    pub(crate) const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Returns the raw numeric revision value for structured logging.
    #[must_use]
    pub(crate) const fn value(self) -> u64 {
        self.0
    }
}

/// Collision-free primary file path assigned for a single [`DiffDocument`] inside `DiffState`.
///
/// Equals the real display path when unique within the snapshot, and adds a collision-free virtual
/// prefix when two diff entries share the same display path (for example, a tracked deletion paired
/// with an untracked recreation of the same path) while preserving the basename and file extension.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ViewerPath(String);

impl ViewerPath {
    /// Wraps an already disambiguated viewer path string.
    #[must_use]
    pub(crate) fn new(path: impl Into<String>) -> Self {
        Self(path.into())
    }

    /// Borrows the viewer path string used to index `DiffState`.
    #[must_use]
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Converts the viewer path into a GPUI [`SharedString`].
    #[must_use]
    pub(crate) fn to_shared(&self) -> SharedString {
        SharedString::from(self.0.clone())
    }
}

/// Stable business identity for a single file entry across refreshes and scope views.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct DiffFileKey {
    /// Semantic Git status for this diff entry.
    pub(crate) status: DiffFileKind,
    /// Repository-relative path on the old side, if present.
    pub(crate) old_path: Option<String>,
    /// Repository-relative path on the new side, if present.
    pub(crate) new_path: Option<String>,
}

/// Per-file viewer identity mapping computed across a complete [`DiffDocument`] before filtering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewerFileIdentity {
    /// Business key identifying the entry across refreshes.
    pub(crate) file_key: DiffFileKey,
    /// Primary viewer path indexed by `DiffState` for both `Original` and `Modified` rows.
    pub(crate) primary_path: ViewerPath,
    /// Disambiguated old-side header path emitted into unified patches (`None` for pure additions).
    pub(crate) old_viewer_path: Option<String>,
    /// Disambiguated new-side header path emitted into unified patches (`None` for pure deletions).
    pub(crate) new_viewer_path: Option<String>,
    /// True when multiple entries in the snapshot share the same [`DiffFileKey`] (for example via
    /// lossy UTF-8 path decoding), making writes targeting this entry unsafe to disambiguate.
    pub(crate) ambiguous_key: bool,
}

/// Source side targeted by a structured Diff line selection or review anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DiffAnchorSide {
    /// Baseline (original / deleted) side of the Diff.
    Old,
    /// Modified (current / added or context) side of the Diff.
    New,
}

impl DiffAnchorSide {
    /// Converts this anchor side into the corresponding `gpui-component` [`KitDiffSide`].
    #[must_use]
    pub(crate) const fn to_kit(self) -> KitDiffSide {
        match self {
            Self::Old => KitDiffSide::Original,
            Self::New => KitDiffSide::Modified,
        }
    }

    /// Converts this anchor side into the protocol [`ProtocolDiffSide`].
    #[must_use]
    pub(crate) const fn to_protocol(self) -> ProtocolDiffSide {
        match self {
            Self::Old => ProtocolDiffSide::Old,
            Self::New => ProtocolDiffSide::New,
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

impl From<ProtocolDiffSide> for DiffAnchorSide {
    fn from(side: ProtocolDiffSide) -> Self {
        match side {
            ProtocolDiffSide::Old => Self::Old,
            ProtocolDiffSide::New => Self::New,
            _ => Self::New,
        }
    }
}

/// Git file status classification for a structured Diff entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DiffFileKind {
    /// Newly added file.
    Added,
    /// Existing file modified in place.
    Modified,
    /// Deleted file removed from the working tree.
    Deleted,
    /// Renamed file moving from `old_path` to `new_path`.
    Renamed,
}

impl From<ProtocolFileStatus> for DiffFileKind {
    fn from(status: ProtocolFileStatus) -> Self {
        match status {
            ProtocolFileStatus::Added => Self::Added,
            ProtocolFileStatus::Deleted => Self::Deleted,
            ProtocolFileStatus::Renamed => Self::Renamed,
            ProtocolFileStatus::Modified => Self::Modified,
            _ => Self::Modified,
        }
    }
}

/// Classification of a single row inside a unified Diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DiffLineKind {
    /// Unchanged context line present on both sides.
    Context,
    /// Newly added line present only on the new side.
    Added,
    /// Removed line present only on the old side.
    Deleted,
}

impl From<ProtocolLineKind> for DiffLineKind {
    fn from(kind: ProtocolLineKind) -> Self {
        match kind {
            ProtocolLineKind::Added => Self::Added,
            ProtocolLineKind::Deleted => Self::Deleted,
            ProtocolLineKind::Context => Self::Context,
            _ => Self::Context,
        }
    }
}

/// One structured line within a [`DiffHunkData`] carrying exact 1-based side line numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffLineData {
    /// Line change classification.
    pub(crate) kind: DiffLineKind,
    /// 1-based line number on the old side (`None` for [`DiffLineKind::Added`]).
    pub(crate) old_line: Option<u32>,
    /// 1-based line number on the new side (`None` for [`DiffLineKind::Deleted`]).
    pub(crate) new_line: Option<u32>,
    /// Line text without the unified diff prefix marker or trailing newline.
    pub(crate) content: String,
}

/// One contiguous unified Diff hunk whose line counts and header stay derived from its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffHunkData {
    /// Optional scope/function suffix rendered after the closing `@@`.
    pub(crate) header_context: String,
    /// 1-based starting line on the old side (`0` when `old_count == 0`).
    pub(crate) old_start: u32,
    /// 1-based starting line on the new side (`0` when `new_count == 0`).
    pub(crate) new_start: u32,
    /// Server-provided hunk fingerprint used for strict Old-side anchoring and relocation.
    pub(crate) hunk_fingerprint: String,
    /// Ordered lines belonging to this hunk.
    pub(crate) lines: Vec<DiffLineData>,
}

impl DiffHunkData {
    /// Builds a hunk from ordered `(kind, content)` entries and derives 1-based `old_line` /
    /// `new_line` numbers automatically.
    #[must_use]
    pub(crate) fn from_entries(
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
            hunk_fingerprint: String::new(),
            lines,
        }
    }

    /// Attaches an explicit hunk fingerprint to this hunk.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "used in diff target fixtures and structured diff builders"
        )
    )]
    #[must_use]
    pub(crate) fn with_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.hunk_fingerprint = fingerprint.into();
        self
    }

    /// Returns the number of old-side lines (`Context` + `Deleted`) in this hunk.
    #[must_use]
    pub(crate) fn old_count(&self) -> u32 {
        let count = self
            .lines
            .iter()
            .filter(|line| line.kind != DiffLineKind::Added)
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Returns the number of new-side lines (`Context` + `Added`) in this hunk.
    #[must_use]
    pub(crate) fn new_count(&self) -> u32 {
        let count = self
            .lines
            .iter()
            .filter(|line| line.kind != DiffLineKind::Deleted)
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Formats the canonical unified hunk header (`@@ -old_start,old_count +new_start,new_count @@`).
    #[must_use]
    pub(crate) fn header_line(&self) -> String {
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

impl From<&ProtocolDiffHunk> for DiffHunkData {
    fn from(hunk: &ProtocolDiffHunk) -> Self {
        let header_context = hunk
            .header
            .split_once("@@")
            .and_then(|(_, rest)| rest.split_once("@@"))
            .map_or("", |(_, suffix)| suffix.trim())
            .to_owned();
        let lines = hunk
            .lines
            .iter()
            .map(|line| DiffLineData {
                kind: DiffLineKind::from(line.kind),
                old_line: line.old_line,
                new_line: line.new_line,
                content: line.content.clone(),
            })
            .collect();
        Self {
            header_context,
            old_start: hunk.old_start,
            new_start: hunk.new_start,
            hunk_fingerprint: hunk.hunk_fingerprint.clone(),
            lines,
        }
    }
}

/// Structured Diff representation for a single file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffFileData {
    /// Semantic Git status for the file.
    pub(crate) status: DiffFileKind,
    /// Repository-relative path on the old side (`None` for [`DiffFileKind::Added`]).
    pub(crate) old_path: Option<String>,
    /// Repository-relative path on the new side (`None` for [`DiffFileKind::Deleted`]).
    pub(crate) new_path: Option<String>,
    /// Count of added lines across all hunks.
    pub(crate) additions: usize,
    /// Count of deleted lines across all hunks.
    pub(crate) deletions: usize,
    /// Whether the file is binary and carries no textual hunks.
    pub(crate) is_binary: bool,
    /// Whether textual hunks were truncated by a size budget.
    pub(crate) is_truncated: bool,
    /// Ordered unified hunks belonging to this file.
    pub(crate) hunks: Vec<DiffHunkData>,
}

impl DiffFileData {
    /// Constructs a textual file entry and computes `additions`/`deletions` directly from `hunks`.
    #[must_use]
    pub(crate) fn new_from_hunks(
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

    /// Returns the stable business key for this diff entry.
    #[must_use]
    pub(crate) fn file_key(&self) -> DiffFileKey {
        DiffFileKey {
            status: self.status,
            old_path: self.old_path.clone(),
            new_path: self.new_path.clone(),
        }
    }

    /// Returns the primary display path (`new_path`, falling back to `old_path`).
    #[must_use]
    pub(crate) fn display_path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    /// Returns the user-facing header path label (`old → new` for renames, otherwise display path).
    #[must_use]
    pub(crate) fn header_label(&self) -> String {
        match (&self.old_path, &self.new_path) {
            (Some(old), Some(new)) if old != new => format!("{old} → {new}"),
            _ => self.display_path().to_owned(),
        }
    }

    /// Returns the canonical anchor path for `side` (`old_path` for `Old`, `new_path` for `New`).
    #[must_use]
    pub(crate) fn anchor_path(&self, side: DiffAnchorSide) -> &str {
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
    pub(crate) fn line_count(&self) -> usize {
        self.hunks.iter().map(|hunk| hunk.lines.len()).sum()
    }
}

impl From<&ProtocolFileDiff> for DiffFileData {
    fn from(file: &ProtocolFileDiff) -> Self {
        Self {
            status: DiffFileKind::from(file.status),
            old_path: file.old_path.clone(),
            new_path: file.new_path.clone(),
            additions: usize::try_from(file.additions).unwrap_or(usize::MAX),
            deletions: usize::try_from(file.deletions).unwrap_or(usize::MAX),
            is_binary: file.is_binary,
            is_truncated: file.is_truncated,
            hunks: file.hunks.iter().map(DiffHunkData::from).collect(),
        }
    }
}

/// Optional live workspace metadata carried alongside a structured [`DiffDocument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffDocumentMeta {
    /// Workspace owning this diff snapshot.
    pub(crate) workspace_id: WorkspaceId,
    /// Diff scope (`WorkingTree` or `AgainstBase`).
    pub(crate) scope: DiffScope,
    /// Resolved base reference used for `AgainstBase` diffs.
    pub(crate) base_ref: String,
    /// Server-reported aggregate additions (lower bound when `is_truncated` is true).
    pub(crate) total_additions: u32,
    /// Server-reported aggregate deletions (lower bound when `is_truncated` is true).
    pub(crate) total_deletions: u32,
    /// Whether the aggregate workspace diff hit file or byte truncation budgets.
    pub(crate) is_truncated: bool,
}

/// Complete revisioned snapshot of structured Diff files backing the inspector panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffDocument {
    /// Monotonic revision used to invalidate stale selections across refreshes.
    pub(crate) revision: DiffRevision,
    /// Optional live workspace metadata (`None` for offline fixture snapshots).
    pub(crate) meta: Option<DiffDocumentMeta>,
    /// Ordered files included in this snapshot.
    pub(crate) files: Vec<DiffFileData>,
    /// Retains the aggregate even when a fixture without server metadata is filtered.
    total_stats: (usize, usize),
    /// Collision-free viewer identities assigned once across all `files` before any filtering.
    viewer_identities: Vec<ViewerFileIdentity>,
    /// Lookup from primary viewer path to index in `files` / `viewer_identities`.
    index_by_viewer_path: HashMap<String, usize>,
}

impl DiffDocument {
    /// Creates a new snapshot with the supplied `revision` and ordered `files`, assigning
    /// collision-free viewer identities across the full file list.
    #[must_use]
    pub(crate) fn new(revision: DiffRevision, files: Vec<DiffFileData>) -> Self {
        Self::with_meta(revision, None, files)
    }

    /// Creates a snapshot carrying live workspace metadata alongside its ordered `files`.
    #[must_use]
    pub(crate) fn with_meta(
        revision: DiffRevision,
        meta: Option<DiffDocumentMeta>,
        files: Vec<DiffFileData>,
    ) -> Self {
        let total_stats = match &meta {
            Some(meta) => (
                usize::try_from(meta.total_additions).unwrap_or(usize::MAX),
                usize::try_from(meta.total_deletions).unwrap_or(usize::MAX),
            ),
            None => files.iter().fold((0, 0), |(add, del), file| {
                (add + file.additions, del + file.deletions)
            }),
        };
        let viewer_identities = assign_viewer_identities(&files);
        let mut index_by_viewer_path = HashMap::with_capacity(viewer_identities.len());
        for (idx, identity) in viewer_identities.iter().enumerate() {
            index_by_viewer_path.insert(identity.primary_path.as_str().to_owned(), idx);
        }
        Self {
            revision,
            meta,
            total_stats,
            files,
            viewer_identities,
            index_by_viewer_path,
        }
    }

    /// Creates an empty diff snapshot at `revision`.
    #[must_use]
    pub(crate) fn empty(revision: DiffRevision) -> Self {
        Self::with_meta(revision, None, Vec::new())
    }

    /// Converts a live [`WorkspaceDiffResult`] into a revisioned [`DiffDocument`].
    #[must_use]
    pub(crate) fn from_workspace_diff(
        revision: DiffRevision,
        result: &WorkspaceDiffResult,
    ) -> Self {
        let meta = DiffDocumentMeta {
            workspace_id: result.workspace_id.clone(),
            scope: result.scope,
            base_ref: result.base_ref.clone(),
            total_additions: result.total_additions,
            total_deletions: result.total_deletions,
            is_truncated: result.is_truncated,
        };
        let files = result.files.iter().map(DiffFileData::from).collect();
        Self::with_meta(revision, Some(meta), files)
    }

    /// Returns a filtered view retaining only files matching `paths` (by `new_path` or `old_path`),
    /// preserving the exact pre-filter [`ViewerFileIdentity`] and aggregate [`DiffDocumentMeta`].
    #[must_use]
    pub(crate) fn filter_preserving_identities(&self, paths: &HashSet<String>) -> Self {
        let mut files = Vec::new();
        let mut viewer_identities = Vec::new();
        let mut index_by_viewer_path = HashMap::new();
        for (file, identity) in self.files.iter().zip(&self.viewer_identities) {
            let matches = file.new_path.as_deref().is_some_and(|p| paths.contains(p))
                || file.old_path.as_deref().is_some_and(|p| paths.contains(p));
            if matches {
                let next_idx = files.len();
                index_by_viewer_path.insert(identity.primary_path.as_str().to_owned(), next_idx);
                files.push(file.clone());
                viewer_identities.push(identity.clone());
            }
        }
        Self {
            revision: self.revision,
            meta: self.meta.clone(),
            total_stats: self.total_stats,
            files,
            viewer_identities,
            index_by_viewer_path,
        }
    }

    /// Returns aggregate `(additions, deletions)` across all files in this snapshot.
    #[must_use]
    pub(crate) const fn total_stats(&self) -> (usize, usize) {
        self.total_stats
    }

    /// Returns whether the aggregate workspace diff was truncated by size or file caps.
    #[must_use]
    pub(crate) fn is_truncated(&self) -> bool {
        self.meta.as_ref().is_some_and(|meta| meta.is_truncated)
    }

    /// Returns the total number of hunk content lines across all files.
    #[must_use]
    pub(crate) fn total_line_count(&self) -> usize {
        self.files.iter().map(DiffFileData::line_count).sum()
    }

    /// Returns the inline word-diff policy for this snapshot based on [`INLINE_DIFF_MAX_LINES`].
    #[must_use]
    pub(crate) fn inline_diff_unit(&self) -> Option<DiffInlineUnit> {
        inline_diff_unit_for_lines(self.total_line_count())
    }

    /// Returns the computed viewer identities aligned 1:1 with `self.files`.
    #[must_use]
    pub(crate) fn viewer_identities(&self) -> &[ViewerFileIdentity] {
        &self.viewer_identities
    }

    /// Returns the viewer identity for the file at `index`, if in bounds.
    #[must_use]
    pub(crate) fn viewer_identity(&self, index: usize) -> Option<&ViewerFileIdentity> {
        self.viewer_identities.get(index)
    }

    /// Finds a file and its viewer identity by its unique [`ViewerPath`].
    #[must_use]
    pub(crate) fn file_by_viewer_path(
        &self,
        viewer_path: &str,
    ) -> Option<(usize, &DiffFileData, &ViewerFileIdentity)> {
        let &idx = self.index_by_viewer_path.get(viewer_path)?;
        Some((idx, &self.files[idx], &self.viewer_identities[idx]))
    }

    /// Finds the unique index matching `file_key`, returning `None` if absent or ambiguous.
    #[must_use]
    pub(crate) fn unique_index_by_key(&self, file_key: &DiffFileKey) -> Option<usize> {
        let mut found = None;
        for (idx, identity) in self.viewer_identities.iter().enumerate() {
            if &identity.file_key == file_key {
                if identity.ambiguous_key || found.is_some() {
                    return None;
                }
                found = Some(idx);
            }
        }
        found
    }

    /// Returns `(file_index, unified_patch_line_index)` for a viewer coordinate so callers can
    /// distinguish an actually visible line from an upward fallback into an earlier file or run.
    #[must_use]
    pub(crate) fn patch_order_position(
        &self,
        viewer_path: &str,
        side: DiffAnchorSide,
        line_num: u32,
    ) -> Option<(usize, usize)> {
        let (file_idx, file, _) = self.file_by_viewer_path(viewer_path)?;
        let ordered = unified_patch_order_lines(file);
        let row_idx = ordered.iter().position(|line| match side {
            DiffAnchorSide::Old => line.old_line == Some(line_num),
            DiffAnchorSide::New => line.new_line == Some(line_num),
        })?;
        Some((file_idx, row_idx))
    }

    /// Returns all indices matching the supplied repository-relative path filter while preserving
    /// original snapshot order and pre-assigned [`ViewerPath`] identities.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "used by per-turn file filtering in live diff review"
        )
    )]
    #[must_use]
    pub(crate) fn filtered_indices(&self, allowed_paths: Option<&HashSet<String>>) -> Vec<usize> {
        match allowed_paths {
            None => (0..self.files.len()).collect(),
            Some(paths) => self
                .files
                .iter()
                .enumerate()
                .filter_map(|(idx, file)| {
                    let matched = file.new_path.as_ref().is_some_and(|p| paths.contains(p))
                        || file.old_path.as_ref().is_some_and(|p| paths.contains(p));
                    matched.then_some(idx)
                })
                .collect(),
        }
    }

    /// Serializes all files into a strict Git unified patch accepted by [`DiffFile::parse`].
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "used for full-document patch serialization and diagnostics"
        )
    )]
    #[must_use]
    pub(crate) fn to_unified_patch(&self) -> String {
        let all: Vec<usize> = (0..self.files.len()).collect();
        self.to_unified_patch_for_indices(&all)
    }

    /// Serializes only `indices` into a Git unified patch while preserving each file's full-doc
    /// [`ViewerPath`] identities across all patch headers.
    #[must_use]
    pub(crate) fn to_unified_patch_for_indices(&self, indices: &[usize]) -> String {
        let approx_lines: usize = indices
            .iter()
            .filter_map(|&idx| self.files.get(idx))
            .map(DiffFileData::line_count)
            .sum();
        let approx_bytes = approx_lines.saturating_mul(96) + indices.len() * 160;
        let mut out = String::with_capacity(approx_bytes);

        for &idx in indices {
            let Some(file) = self.files.get(idx) else {
                continue;
            };
            let Some(identity) = self.viewer_identities.get(idx) else {
                continue;
            };
            let old_header = identity
                .old_viewer_path
                .as_deref()
                .or(identity.new_viewer_path.as_deref())
                .unwrap_or("unknown");
            let new_header = identity
                .new_viewer_path
                .as_deref()
                .or(identity.old_viewer_path.as_deref())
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
    pub(crate) fn parse_for_viewer(&self) -> Result<Vec<DiffFile>, DiffParseError> {
        let all: Vec<usize> = (0..self.files.len()).collect();
        self.parse_for_viewer_indices(&all)
    }

    /// Serializes and parses the selected `indices` into `gpui-component` [`DiffFile`] instances
    /// while preserving each file's full-document [`ViewerPath`].
    ///
    /// # Errors
    ///
    /// Returns [`DiffParseError`] if patch parsing fails.
    pub(crate) fn parse_for_viewer_indices(
        &self,
        indices: &[usize],
    ) -> Result<Vec<DiffFile>, DiffParseError> {
        if indices.is_empty() {
            return Ok(Vec::new());
        }
        let patch = self.to_unified_patch_for_indices(indices);
        DiffFile::parse(&patch)
    }
}

/// Assigns collision-free [`ViewerFileIdentity`] entries across the full file list.
fn assign_viewer_identities(files: &[DiffFileData]) -> Vec<ViewerFileIdentity> {
    let mut key_counts: HashMap<DiffFileKey, usize> = HashMap::with_capacity(files.len());
    let mut display_counts: HashMap<&str, usize> = HashMap::with_capacity(files.len());
    let mut reserved_paths: HashSet<String> = HashSet::with_capacity(files.len() * 2);

    for file in files {
        *key_counts.entry(file.file_key()).or_insert(0) += 1;
        *display_counts.entry(file.display_path()).or_insert(0) += 1;
        if let Some(old) = &file.old_path {
            reserved_paths.insert(old.clone());
        }
        if let Some(new) = &file.new_path {
            reserved_paths.insert(new.clone());
        }
    }

    let mut used_primary: HashSet<String> = HashSet::with_capacity(files.len());
    let mut next_virtual_id = 0usize;
    let mut identities = Vec::with_capacity(files.len());

    for file in files {
        let file_key = file.file_key();
        let ambiguous_key = key_counts.get(&file_key).copied().unwrap_or(0) > 1;
        let raw_primary = file.display_path();
        let needs_disambiguation = display_counts.get(raw_primary).copied().unwrap_or(0) > 1
            || used_primary.contains(raw_primary);

        let (old_viewer_path, new_viewer_path, primary_str) = if !needs_disambiguation {
            (
                file.old_path.clone(),
                file.new_path.clone(),
                raw_primary.to_owned(),
            )
        } else {
            loop {
                let prefix = format!(".__harn_dup_{next_virtual_id}/");
                next_virtual_id = next_virtual_id.saturating_add(1);
                let cand_old = file.old_path.as_ref().map(|p| format!("{prefix}{p}"));
                let cand_new = file.new_path.as_ref().map(|p| format!("{prefix}{p}"));
                let cand_primary = match file.status {
                    DiffFileKind::Deleted => cand_old
                        .clone()
                        .or_else(|| cand_new.clone())
                        .unwrap_or_else(|| format!("{prefix}unknown")),
                    _ => cand_new
                        .clone()
                        .or_else(|| cand_old.clone())
                        .unwrap_or_else(|| format!("{prefix}unknown")),
                };
                let collides = used_primary.contains(&cand_primary)
                    || reserved_paths.contains(&cand_primary)
                    || cand_old
                        .as_ref()
                        .is_some_and(|p| reserved_paths.contains(p))
                    || cand_new
                        .as_ref()
                        .is_some_and(|p| reserved_paths.contains(p));
                if !collides {
                    break (cand_old, cand_new, cand_primary);
                }
            }
        };

        used_primary.insert(primary_str.clone());
        if let Some(old) = &old_viewer_path {
            reserved_paths.insert(old.clone());
        }
        if let Some(new) = &new_viewer_path {
            reserved_paths.insert(new.clone());
        }

        identities.push(ViewerFileIdentity {
            file_key,
            primary_path: ViewerPath::new(primary_str),
            old_viewer_path,
            new_viewer_path,
            ambiguous_key,
        });
    }

    identities
}

/// Stable source identity for a single line inside a resolved selection snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffLineIdentity {
    /// Canonical repository-relative path for `side` (uses `old_path` on renamed old-side lines).
    pub(crate) file_path: String,
    /// Diff side owning this line identity.
    pub(crate) side: DiffAnchorSide,
    /// 1-based old-side line number when present on the old side.
    pub(crate) old_line: Option<u32>,
    /// 1-based new-side line number when present on the new side.
    pub(crate) new_line: Option<u32>,
    /// Change classification of the line.
    pub(crate) kind: DiffLineKind,
    /// Line text without diff prefix or trailing newline.
    pub(crate) content: String,
}

/// Explains why a Diff line selection cannot be anchored as a review annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SelectionIneligibleReason {
    /// Selected line span exceeds [`MAX_ANNOTATION_LINE_SPAN`].
    SpanExceedsLimit,
    /// Old-side notes require consecutive deleted lines within a single hunk.
    OldMustBeContiguousDeletedSingleHunk,
    /// New-side selection spans hidden lines between non-adjacent hunks.
    NewSpansHiddenGap,
    /// Multiple diff entries collapsed to the same business key and cannot be disambiguated.
    AmbiguousFileIdentity,
    /// Cross-side selections can be copied but cannot be anchored to one review side.
    CrossSide,
}

impl SelectionIneligibleReason {
    /// Returns a concise user-facing explanation in English.
    #[must_use]
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::SpanExceedsLimit => "Notes can span at most 200 lines.",
            Self::OldMustBeContiguousDeletedSingleHunk => {
                "Old-side notes must select contiguous deleted lines within one hunk."
            }
            Self::NewSpansHiddenGap => "Selection spans hidden lines outside visible diff hunks.",
            Self::AmbiguousFileIdentity => {
                "File path is ambiguous in this diff and cannot be annotated safely."
            }
            Self::CrossSide => "Select lines on a single side (Old or New) to add a review note.",
        }
    }
}

/// Whether a single-side selection satisfies annotation anchoring rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SelectionEligibility {
    /// Selection can be anchored as a review note.
    Eligible,
    /// Selection cannot be anchored for the enclosed reason.
    Ineligible(SelectionIneligibleReason),
}

impl SelectionEligibility {
    /// Returns `true` when the selection is eligible for annotation anchoring.
    #[must_use]
    pub(crate) const fn is_eligible(self) -> bool {
        matches!(self, Self::Eligible)
    }
}

/// Shape of a resolved selection range across one or both sides of a unified file view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DiffSelectionKind {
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
        eligibility: SelectionEligibility,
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
pub(crate) struct DiffSelectionSnapshot {
    /// Document revision against which these line identities were resolved.
    pub(crate) revision: DiffRevision,
    /// Stable business key of the selected file entry.
    pub(crate) file_key: DiffFileKey,
    /// Unique viewer path indexing the selected file in `DiffState`.
    pub(crate) viewer_path: ViewerPath,
    /// Primary real display path (`new_path`, or `old_path` for deletions).
    pub(crate) display_path: String,
    /// Range classification and annotation eligibility.
    pub(crate) kind: DiffSelectionKind,
    /// Primary hunk fingerprint covering this selection, when single-hunk or available.
    pub(crate) hunk_fingerprint: Option<String>,
    /// Captured target lines and visible context when the selection is annotation-eligible.
    pub(crate) expected_anchor: Option<ExpectedAnchor>,
    /// Resolved line identities in patch order.
    pub(crate) lines: Vec<DiffLineIdentity>,
}

impl DiffSelectionSnapshot {
    /// Returns the canonical single-side anchor path, or `None` for cross-side selections.
    #[must_use]
    pub(crate) fn anchor_path(&self) -> Option<&str> {
        match &self.kind {
            DiffSelectionKind::SingleSide { anchor_path, .. } => Some(anchor_path.as_str()),
            DiffSelectionKind::CrossSide { .. } => None,
        }
    }

    /// Returns whether the selection is eligible for creating or re-anchoring a review note.
    #[must_use]
    pub(crate) const fn is_annotation_eligible(&self) -> bool {
        matches!(
            self.kind,
            DiffSelectionKind::SingleSide {
                eligibility: SelectionEligibility::Eligible,
                ..
            }
        )
    }

    /// Returns the reason the selection cannot be annotated, or `None` when eligible.
    #[must_use]
    pub(crate) const fn ineligible_reason(&self) -> Option<SelectionIneligibleReason> {
        match self.kind {
            DiffSelectionKind::SingleSide {
                eligibility: SelectionEligibility::Eligible,
                ..
            } => None,
            DiffSelectionKind::SingleSide {
                eligibility: SelectionEligibility::Ineligible(reason),
                ..
            } => Some(reason),
            DiffSelectionKind::CrossSide { .. } => Some(SelectionIneligibleReason::CrossSide),
        }
    }
}

/// Verified annotation anchor produced from an eligible selection or `+` button click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedAnnotationAnchor {
    /// Document revision at which the anchor was captured.
    pub(crate) revision: DiffRevision,
    /// Stable business key of the file entry.
    pub(crate) file_key: DiffFileKey,
    /// Unique viewer path inside `DiffState`.
    pub(crate) viewer_path: ViewerPath,
    /// Canonical repository-relative anchor path (`old_path` for Old, `new_path` for New).
    pub(crate) anchor_path: String,
    /// Target diff side.
    pub(crate) side: DiffAnchorSide,
    /// Inclusive 1-based starting line.
    pub(crate) start_line: u32,
    /// Inclusive 1-based ending line.
    pub(crate) end_line: u32,
    /// Authoritative hunk fingerprint for the anchored hunk (`Some` when present on the diff).
    pub(crate) hunk_fingerprint: Option<String>,
    /// Captured lines and visible surrounding context for server-side verification.
    pub(crate) expected_anchor: ExpectedAnchor,
}

/// Outcome of validating a native Diff `+` button callback against the active selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AddAnnotationCheck {
    /// Callback resolved to a valid annotation anchor.
    Eligible(Box<ResolvedAnnotationAnchor>),
    /// Callback was rejected because either the clicked range or active selection is ineligible.
    Ineligible(SelectionIneligibleReason),
    /// Callback referred to a missing, binary, or truncated file or stale revision.
    Unavailable,
}

/// Resolves a pure domain range (`viewer_path`, `start_side..=end_side`, `start_line..=end_line`)
/// back into exact `(file, side, old_line / new_line)` identities inside `doc`, independent of
/// virtualized row recycling and without requiring GPUI widget types.
#[must_use]
pub(crate) fn resolve_selection_range(
    doc: &DiffDocument,
    viewer_path: &str,
    start_side: DiffAnchorSide,
    start_line: u32,
    end_side: DiffAnchorSide,
    end_line: u32,
) -> Option<DiffSelectionSnapshot> {
    let (_idx, file, identity) = doc.file_by_viewer_path(viewer_path)?;
    if file.is_binary || file.is_truncated {
        return None;
    }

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

        let eligibility = if identity.ambiguous_key {
            SelectionEligibility::Ineligible(SelectionIneligibleReason::AmbiguousFileIdentity)
        } else if !within_span {
            SelectionEligibility::Ineligible(SelectionIneligibleReason::SpanExceedsLimit)
        } else {
            match start_side {
                DiffAnchorSide::Old => {
                    if is_contiguous_deleted_single_hunk(lo, hi, &lines, &hunk_indices) {
                        SelectionEligibility::Eligible
                    } else {
                        SelectionEligibility::Ineligible(
                            SelectionIneligibleReason::OldMustBeContiguousDeletedSingleHunk,
                        )
                    }
                }
                DiffAnchorSide::New => {
                    if is_contiguous_new_range(lo, hi, &lines) {
                        SelectionEligibility::Eligible
                    } else {
                        SelectionEligibility::Ineligible(
                            SelectionIneligibleReason::NewSpansHiddenGap,
                        )
                    }
                }
            }
        };

        let hunk_fingerprint = hunk_indices
            .first()
            .and_then(|&idx| file.hunks.get(idx))
            .map(|hunk| hunk.hunk_fingerprint.clone())
            .filter(|fp| !fp.is_empty());

        let expected_anchor = eligibility
            .is_eligible()
            .then(|| {
                capture_expected_anchor(file, start_side, lo, hi, hunk_indices.first().copied())
            })
            .flatten();

        return Some(DiffSelectionSnapshot {
            revision: doc.revision,
            file_key: identity.file_key.clone(),
            viewer_path: identity.primary_path.clone(),
            display_path: file.display_path().to_owned(),
            kind: DiffSelectionKind::SingleSide {
                anchor_path,
                side: start_side,
                start_line: lo,
                end_line: hi,
                eligibility,
            },
            hunk_fingerprint,
            expected_anchor,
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
        file_key: identity.file_key.clone(),
        viewer_path: identity.primary_path.clone(),
        display_path: file.display_path().to_owned(),
        kind: DiffSelectionKind::CrossSide {
            start_side,
            start_line,
            end_side,
            end_line,
        },
        hunk_fingerprint: None,
        expected_anchor: None,
        lines,
    })
}

/// Checks whether a freshly captured anchor matches all target lines and every surrounding context
/// line originally observed by the user (suffix on `before_context`, prefix on `after_context`),
/// matching `harnd`'s strict write validation contract.
#[must_use]
pub(crate) fn is_expected_anchor_compatible(
    original: &ExpectedAnchor,
    fresh: &ExpectedAnchor,
) -> bool {
    if original.target_lines != fresh.target_lines {
        return false;
    }
    if fresh.before_context.len() < original.before_context.len()
        || fresh.after_context.len() < original.after_context.len()
    {
        return false;
    }
    let before_offset = fresh.before_context.len() - original.before_context.len();
    fresh.before_context[before_offset..] == original.before_context[..]
        && fresh.after_context[..original.after_context.len()] == original.after_context[..]
}

/// Verifies that a resolved `(file_key, viewer_path, side, start_line..=end_line)` candidate in
/// `doc` still satisfies full writable-anchor eligibility, unique business identity, Old-side
/// `hunk_fingerprint` equality, and `ExpectedAnchor` compatibility without GPUI dependencies.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "revalidates explicit pure domain fields without introducing a one-off wrapper"
)]
pub(crate) fn is_writable_anchor_valid(
    doc: &DiffDocument,
    file_key: &DiffFileKey,
    viewer_path: &ViewerPath,
    side: DiffAnchorSide,
    start_line: u32,
    end_line: u32,
    hunk_fingerprint: Option<&str>,
    original_expected: &ExpectedAnchor,
) -> bool {
    let Some((_, _, identity)) = doc.file_by_viewer_path(viewer_path.as_str()) else {
        return false;
    };
    if identity.ambiguous_key || doc.unique_index_by_key(file_key).is_none() {
        return false;
    }
    let Some(snap) =
        resolve_selection_range(doc, viewer_path.as_str(), side, start_line, side, end_line)
    else {
        return false;
    };
    let Some(fresh_ev) = snap.expected_anchor.as_ref() else {
        return false;
    };
    let fingerprint_compatible = match side {
        DiffAnchorSide::Old => {
            hunk_fingerprint.is_some() && snap.hunk_fingerprint.as_deref() == hunk_fingerprint
        }
        DiffAnchorSide::New => true,
    };
    snap.is_annotation_eligible()
        && fingerprint_compatible
        && is_expected_anchor_compatible(original_expected, fresh_ev)
}

/// Resolves a viewer [`DiffLineRange`] back into exact `(file, side, old_line / new_line)`
/// identities inside `doc`, independent of virtualized row recycling.
#[must_use]
pub(crate) fn resolve_selection_snapshot(
    doc: &DiffDocument,
    range: &DiffLineRange,
) -> Option<DiffSelectionSnapshot> {
    let start_side = DiffAnchorSide::from(range.side());
    let end_side = DiffAnchorSide::from(range.end_side());
    let start_line = u32::try_from(range.start()).ok()?;
    let end_line = u32::try_from(range.end()).ok()?;
    resolve_selection_range(
        doc,
        range.path().as_str(),
        start_side,
        start_line,
        end_side,
        end_line,
    )
}

/// Validates a native `Diff::on_add_annotation` callback against both the current snapshot and any
/// active selection so an ineligible Old-side selection ending on a Context line can never silently
/// fall back into a single-line New-side note.
#[must_use]
pub(crate) fn resolve_add_annotation_range(
    doc: &DiffDocument,
    active_selection: Option<&DiffSelectionSnapshot>,
    clicked_range: &DiffLineRange,
) -> AddAnnotationCheck {
    let Some(clicked) = resolve_selection_snapshot(doc, clicked_range) else {
        return AddAnnotationCheck::Unavailable;
    };

    // Guard against Unified-mode Context rows constructing a single-line Modified `+` action even
    // though the visually highlighted range belongs to an ineligible Old or CrossSide selection.
    if let Some(current) = active_selection
        && current.revision == doc.revision
        && current.viewer_path == clicked.viewer_path
        && let Some(reason) = current.ineligible_reason()
        && selection_covers_clicked_display_row(current, &clicked)
    {
        return AddAnnotationCheck::Ineligible(reason);
    }

    match &clicked.kind {
        DiffSelectionKind::SingleSide {
            anchor_path,
            side,
            start_line,
            end_line,
            eligibility: SelectionEligibility::Eligible,
        } => {
            if *side == DiffAnchorSide::Old
                && clicked
                    .hunk_fingerprint
                    .as_deref()
                    .is_none_or(|fp| fp.trim().is_empty())
            {
                return AddAnnotationCheck::Unavailable;
            }
            let Some(expected_anchor) = clicked.expected_anchor else {
                return AddAnnotationCheck::Unavailable;
            };
            AddAnnotationCheck::Eligible(Box::new(ResolvedAnnotationAnchor {
                revision: doc.revision,
                file_key: clicked.file_key,
                viewer_path: clicked.viewer_path,
                anchor_path: anchor_path.clone(),
                side: *side,
                start_line: *start_line,
                end_line: *end_line,
                hunk_fingerprint: clicked.hunk_fingerprint,
                expected_anchor,
            }))
        }
        DiffSelectionKind::SingleSide {
            eligibility: SelectionEligibility::Ineligible(reason),
            ..
        } => AddAnnotationCheck::Ineligible(*reason),
        DiffSelectionKind::CrossSide { .. } => {
            AddAnnotationCheck::Ineligible(SelectionIneligibleReason::CrossSide)
        }
    }
}

/// Returns `true` when any line in `clicked` shares the same source row (on either side for
/// Unified context lines) as a line inside `active_selection`.
fn selection_covers_clicked_display_row(
    active_selection: &DiffSelectionSnapshot,
    clicked: &DiffSelectionSnapshot,
) -> bool {
    clicked.lines.iter().any(|target_line| {
        active_selection.lines.iter().any(|sel_line| {
            (target_line.old_line.is_some() && target_line.old_line == sel_line.old_line)
                || (target_line.new_line.is_some() && target_line.new_line == sel_line.new_line)
        })
    })
}

fn capture_expected_anchor(
    file: &DiffFileData,
    side: DiffAnchorSide,
    lo: u32,
    hi: u32,
    old_hunk_idx: Option<usize>,
) -> Option<ExpectedAnchor> {
    let expected_len = usize::try_from(hi.checked_sub(lo)?.checked_add(1)?).ok()?;
    match side {
        DiffAnchorSide::Old => {
            let hunk = file.hunks.get(old_hunk_idx?)?;
            let old_lines: Vec<&DiffLineData> = hunk
                .lines
                .iter()
                .filter(|line| line.old_line.is_some())
                .collect();
            let pos = old_lines
                .iter()
                .position(|line| line.old_line == Some(lo))?;
            let end = pos.checked_add(expected_len)?;
            let target_slice = old_lines.get(pos..end)?;
            let before_start = pos.saturating_sub(ANCHOR_CONTEXT_LINES);
            let after_end = (end + ANCHOR_CONTEXT_LINES).min(old_lines.len());
            Some(ExpectedAnchor {
                target_lines: target_slice.iter().map(|l| l.content.clone()).collect(),
                before_context: old_lines[before_start..pos]
                    .iter()
                    .map(|l| l.content.clone())
                    .collect(),
                after_context: old_lines[end..after_end]
                    .iter()
                    .map(|l| l.content.clone())
                    .collect(),
            })
        }
        DiffAnchorSide::New => {
            // Collect visible New-side lines in contiguous runs so context never crosses a hidden
            // gap between non-adjacent hunks.
            let mut runs: Vec<Vec<&DiffLineData>> = Vec::new();
            let mut current: Vec<&DiffLineData> = Vec::new();
            for hunk in &file.hunks {
                for line in &hunk.lines {
                    if line.kind == DiffLineKind::Deleted {
                        continue;
                    }
                    let Some(num) = line.new_line else {
                        continue;
                    };
                    if let Some(prev) = current.last().and_then(|l| l.new_line)
                        && prev.saturating_add(1) != num
                    {
                        runs.push(std::mem::take(&mut current));
                    }
                    current.push(line);
                }
            }
            if !current.is_empty() {
                runs.push(current);
            }
            for run in runs {
                let Some(pos) = run.iter().position(|line| line.new_line == Some(lo)) else {
                    continue;
                };
                let Some(end) = pos.checked_add(expected_len) else {
                    continue;
                };
                let Some(target_slice) = run.get(pos..end) else {
                    continue;
                };
                if target_slice.last().and_then(|l| l.new_line) != Some(hi) {
                    continue;
                }
                let before_start = pos.saturating_sub(ANCHOR_CONTEXT_LINES);
                let after_end = (end + ANCHOR_CONTEXT_LINES).min(run.len());
                return Some(ExpectedAnchor {
                    target_lines: target_slice.iter().map(|l| l.content.clone()).collect(),
                    before_context: run[before_start..pos]
                        .iter()
                        .map(|l| l.content.clone())
                        .collect(),
                    after_context: run[end..after_end]
                        .iter()
                        .map(|l| l.content.clone())
                        .collect(),
                });
            }
            None
        }
    }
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

fn is_contiguous_new_range(lo: u32, hi: u32, lines: &[DiffLineIdentity]) -> bool {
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
    lines.iter().enumerate().all(|(offset, line)| {
        let Some(expected_line) = u32::try_from(offset)
            .ok()
            .and_then(|delta| lo.checked_add(delta))
        else {
            return false;
        };
        line.kind != DiffLineKind::Deleted && line.new_line == Some(expected_line)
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
    use std::collections::HashSet;

    use gpui_kit::component::diff::{
        DiffFileStatus, DiffInlineUnit, DiffLineRange, DiffSide as KitDiffSide,
    };

    use super::{
        AddAnnotationCheck, DiffAnchorSide, DiffDocument, DiffFileData, DiffFileKind, DiffHunkData,
        DiffLineKind, DiffRevision, DiffSelectionKind, INLINE_DIFF_MAX_LINES, SelectionEligibility,
        SelectionIneligibleReason, inline_diff_unit_for_lines, resolve_add_annotation_range,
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
                )
                .with_fingerprint("fp_run"),
                DiffHunkData::from_entries(
                    30,
                    34,
                    "fn helper()",
                    vec![
                        (DiffLineKind::Context, "fn helper() {".to_owned()),
                        (DiffLineKind::Deleted, "\tlegacy_tail();".to_owned()),
                        (DiffLineKind::Context, "}".to_owned()),
                    ],
                )
                .with_fingerprint("fp_helper"),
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
    fn duplicate_deleted_and_added_paths_and_real_prefix_collisions_disambiguate_cleanly() {
        let deleted = DiffFileData::new_from_hunks(
            DiffFileKind::Deleted,
            Some("src/foo.rs".to_owned()),
            None,
            vec![
                DiffHunkData::from_entries(
                    1,
                    0,
                    "",
                    vec![(DiffLineKind::Deleted, "fn old_foo() {}".to_owned())],
                )
                .with_fingerprint("fp_del"),
            ],
        );
        let added = DiffFileData::new_from_hunks(
            DiffFileKind::Added,
            None,
            Some("src/foo.rs".to_owned()),
            vec![
                DiffHunkData::from_entries(
                    0,
                    1,
                    "",
                    vec![(DiffLineKind::Added, "fn new_foo() {}".to_owned())],
                )
                .with_fingerprint("fp_add"),
            ],
        );
        // Real repository path colliding with the first virtual prefix candidate.
        let real_prefix_file = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some(".__harn_dup_0/src/foo.rs".to_owned()),
            Some(".__harn_dup_0/src/foo.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                1,
                1,
                "",
                vec![(DiffLineKind::Added, "fn real_prefix() {}".to_owned())],
            )],
        );

        let doc = DiffDocument::with_meta(
            DiffRevision::initial(),
            Some(super::DiffDocumentMeta {
                workspace_id: harn_protocol::WorkspaceId::try_new("main").unwrap(),
                scope: harn_protocol::DiffScope::WorkingTree,
                base_ref: "main".into(),
                total_additions: 2,
                total_deletions: 1,
                is_truncated: true,
            }),
            vec![deleted, added, real_prefix_file],
        );
        let del_vp = doc.viewer_identity(0).expect("del id").primary_path.clone();
        let add_vp = doc.viewer_identity(1).expect("add id").primary_path.clone();
        let real_vp = doc
            .viewer_identity(2)
            .expect("real id")
            .primary_path
            .clone();

        assert_ne!(del_vp, add_vp);
        assert_ne!(del_vp, real_vp);
        assert_ne!(add_vp, real_vp);
        assert_eq!(real_vp.as_str(), ".__harn_dup_0/src/foo.rs");
        assert!(del_vp.as_str().ends_with("/src/foo.rs"));
        assert!(add_vp.as_str().ends_with("/src/foo.rs"));

        let parsed = doc
            .parse_for_viewer()
            .expect("disambiguated patch parses cleanly");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].path().as_ref(), del_vp.as_str());
        assert_eq!(parsed[1].path().as_ref(), add_vp.as_str());
        assert_eq!(parsed[2].path().as_ref(), real_vp.as_str());
        assert_eq!(parsed[0].language(), "rust");
        assert_eq!(parsed[1].language(), "rust");

        // Filtered subset retains exact pre-assigned viewer paths without renumbering.
        let filter: HashSet<String> = ["src/foo.rs".to_owned()].into_iter().collect();
        let fixture = DiffDocument::new(doc.revision, doc.files.clone());
        assert_eq!(
            fixture.filter_preserving_identities(&filter).total_stats(),
            fixture.total_stats()
        );
        let filtered = doc.filter_preserving_identities(&filter);
        assert_eq!(filtered.total_stats(), (2, 1));
        assert!(filtered.is_truncated());
        assert_eq!(filtered.viewer_identities(), &doc.viewer_identities()[..2]);
        assert_eq!(filtered.files.len(), 2);
        assert_eq!(
            filtered
                .file_by_viewer_path(del_vp.as_str())
                .map(|(_, file, _)| file),
            Some(&doc.files[0])
        );
        assert_eq!(
            filtered
                .file_by_viewer_path(add_vp.as_str())
                .map(|(_, file, _)| file),
            Some(&doc.files[1])
        );
        assert!(filtered.file_by_viewer_path(real_vp.as_str()).is_none());
        let filtered_indices = doc.filtered_indices(Some(&filter));
        assert_eq!(filtered_indices, vec![0, 1]);
        let filtered_parsed = doc
            .parse_for_viewer_indices(&filtered_indices)
            .expect("filtered patch parses cleanly");
        assert_eq!(filtered_parsed[0].path().as_ref(), del_vp.as_str());
        assert_eq!(filtered_parsed[1].path().as_ref(), add_vp.as_str());

        // Selection resolution disambiguates both entries and preserves real anchor_path.
        let del_snap = resolve_selection_snapshot(
            &doc,
            &DiffLineRange::new(del_vp.to_shared(), KitDiffSide::Original, 1, 1),
        )
        .expect("deleted entry resolves");
        assert_eq!(del_snap.display_path, "src/foo.rs");
        assert_eq!(del_snap.anchor_path(), Some("src/foo.rs"));
        assert_eq!(del_snap.lines[0].content, "fn old_foo() {}");

        let add_snap = resolve_selection_snapshot(
            &doc,
            &DiffLineRange::new(add_vp.to_shared(), KitDiffSide::Modified, 1, 1),
        )
        .expect("added entry resolves");
        assert_eq!(add_snap.display_path, "src/foo.rs");
        assert_eq!(add_snap.anchor_path(), Some("src/foo.rs"));
        assert_eq!(add_snap.lines[0].content, "fn new_foo() {}");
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
        assert_eq!(old_snap.hunk_fingerprint.as_deref(), Some("fp_run"));
        assert_eq!(
            old_snap.kind,
            DiffSelectionKind::SingleSide {
                anchor_path: "src/old name.rs".to_owned(),
                side: DiffAnchorSide::Old,
                start_line: 11,
                end_line: 12,
                eligibility: SelectionEligibility::Eligible,
            }
        );
        let expected = old_snap
            .expected_anchor
            .as_ref()
            .expect("eligible selection captures expected anchor");
        assert_eq!(expected.target_lines.len(), 2);
        assert_eq!(expected.before_context, vec!["fn run() {".to_owned()]);
        assert_eq!(expected.after_context, vec!["}".to_owned()]);

        // Single-side Old including a context line is ineligible and blocks native `+` fallback.
        let mixed_old = DiffLineRange::new("src/new name.rs", KitDiffSide::Original, 11, 13);
        let mixed_snap =
            resolve_selection_snapshot(&doc, &mixed_old).expect("mixed old range should resolve");
        assert_eq!(
            mixed_snap.ineligible_reason(),
            Some(SelectionIneligibleReason::OldMustBeContiguousDeletedSingleHunk)
        );
        // Simulate Unified-mode `+` on the ending Context row (new_line = 17, old_line = 13).
        let fallback_new_click =
            DiffLineRange::new("src/new name.rs", KitDiffSide::Modified, 17, 17);
        assert_eq!(
            resolve_add_annotation_range(&doc, Some(&mixed_snap), &fallback_new_click),
            AddAnnotationCheck::Ineligible(
                SelectionIneligibleReason::OldMustBeContiguousDeletedSingleHunk
            )
        );

        // Single-side New across non-adjacent hunks (L16..=L34) spans a hidden gap -> ineligible.
        let gapped_new = DiffLineRange::new("src/new name.rs", KitDiffSide::Modified, 16, 34);
        let gapped_snap =
            resolve_selection_snapshot(&doc, &gapped_new).expect("gapped new range resolves");
        assert_eq!(
            gapped_snap.ineligible_reason(),
            Some(SelectionIneligibleReason::NewSpansHiddenGap)
        );

        // Single-side New contiguous range is eligible.
        let new_range = DiffLineRange::new("src/new name.rs", KitDiffSide::Modified, 15, 17);
        let new_snap =
            resolve_selection_snapshot(&doc, &new_range).expect("new range should resolve");
        assert_eq!(new_snap.anchor_path(), Some("src/new name.rs"));
        assert!(new_snap.is_annotation_eligible());
        assert_eq!(new_snap.lines.len(), 3);

        // Unified cross-side selection preserves patch order (deleted before added).
        let cross_range = DiffLineRange::new("src/new name.rs", KitDiffSide::Original, 11, 16)
            .with_end_side(KitDiffSide::Modified);
        let cross_snap =
            resolve_selection_snapshot(&doc, &cross_range).expect("cross range should resolve");
        assert_eq!(cross_snap.anchor_path(), None);
        assert_eq!(
            cross_snap.ineligible_reason(),
            Some(SelectionIneligibleReason::CrossSide)
        );
        assert_eq!(cross_snap.lines.len(), 3);
        assert_eq!(cross_snap.lines[0].kind, DiffLineKind::Deleted);
        assert_eq!(cross_snap.lines[2].kind, DiffLineKind::Added);
    }

    #[test]
    fn ambiguous_duplicate_business_key_refuses_annotation_writes() {
        let first = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/lossy_\u{fffd}.rs".to_owned()),
            Some("src/lossy_\u{fffd}.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                1,
                1,
                "",
                vec![(DiffLineKind::Added, "let a = 1;".to_owned())],
            )],
        );
        let second = DiffFileData::new_from_hunks(
            DiffFileKind::Modified,
            Some("src/lossy_\u{fffd}.rs".to_owned()),
            Some("src/lossy_\u{fffd}.rs".to_owned()),
            vec![DiffHunkData::from_entries(
                1,
                1,
                "",
                vec![(DiffLineKind::Added, "let b = 2;".to_owned())],
            )],
        );
        let doc = DiffDocument::new(DiffRevision::initial(), vec![first, second]);
        let vp = doc.viewer_identity(0).expect("id").primary_path.to_shared();
        let snap =
            resolve_selection_snapshot(&doc, &DiffLineRange::new(vp, KitDiffSide::Modified, 1, 1))
                .expect("ambiguous file still resolves for read/copy");
        assert_eq!(
            snap.ineligible_reason(),
            Some(SelectionIneligibleReason::AmbiguousFileIdentity)
        );
        assert!(doc.unique_index_by_key(&snap.file_key).is_none());
    }

    #[test]
    fn truncated_binary_control_paths_and_span_limits_behave_consistently() {
        assert_eq!(DiffRevision::default(), DiffRevision::initial());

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
        assert!(parsed[1].is_binary());
        assert!(
            resolve_selection_snapshot(
                &doc,
                &DiffLineRange::new("src/huge.rs", KitDiffSide::Modified, 1, 1)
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
        assert!(ok_snap.is_annotation_eligible());
        let over_snap = resolve_selection_snapshot(
            &long_doc,
            &DiffLineRange::new("src/long.rs", KitDiffSide::Modified, 1, 201),
        )
        .expect("201-line range should resolve");
        assert_eq!(
            over_snap.ineligible_reason(),
            Some(SelectionIneligibleReason::SpanExceedsLimit)
        );
    }

    #[test]
    fn inline_diff_threshold_degrades_above_limit() {
        assert_eq!(
            DiffAnchorSide::Old.to_protocol(),
            harn_protocol::DiffSide::Old
        );
        assert_eq!(
            DiffAnchorSide::New.to_protocol(),
            harn_protocol::DiffSide::New
        );
        assert_eq!(inline_diff_unit_for_lines(0), Some(DiffInlineUnit::Word));
        assert_eq!(
            inline_diff_unit_for_lines(INLINE_DIFF_MAX_LINES),
            Some(DiffInlineUnit::Word)
        );
        assert_eq!(inline_diff_unit_for_lines(INLINE_DIFF_MAX_LINES + 1), None);
        assert_eq!(inline_diff_unit_for_lines(50_000), None);
    }
}
