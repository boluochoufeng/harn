//! Structured workspace diff and VCS snapshot domain types shared across crates and clients.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::ParseKindError;

/// Comparison scope for computing workspace diffs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiffScope {
    /// Staged, unstaged, and untracked changes against `HEAD` (or the empty tree on unborn `HEAD`).
    #[default]
    WorkingTree,
    /// Committed, staged, unstaged, and untracked changes against the workspace baseline (`base_ref`).
    AgainstBase,
}

impl DiffScope {
    /// Returns the canonical `snake_case` identifier persisted in storage and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkingTree => "working_tree",
            Self::AgainstBase => "against_base",
        }
    }
}

impl fmt::Display for DiffScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DiffScope {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "working_tree" => Ok(Self::WorkingTree),
            "against_base" => Ok(Self::AgainstBase),
            other => Err(ParseKindError::new("DiffScope", other)),
        }
    }
}

/// Level of detail requested from and returned by `workspace.diff`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiffDetail {
    /// Complete structured diff including per-file unified hunks, lines, and content fingerprints.
    #[default]
    Full,
    /// Lightweight file list and aggregate line counts (`files[*].hunks` omitted/empty), avoiding
    /// unified patch generation, SHA-256 hunk fingerprinting, and full untracked file payloads.
    Summary,
}

impl DiffDetail {
    /// Returns the canonical `snake_case` identifier serialized in wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Summary => "summary",
        }
    }
}

impl fmt::Display for DiffDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DiffDetail {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "full" => Ok(Self::Full),
            "summary" => Ok(Self::Summary),
            other => Err(ParseKindError::new("DiffDetail", other)),
        }
    }
}

/// Side of a unified diff targeted by a review annotation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiffSide {
    /// Original (baseline / deleted) side of the diff.
    Old,
    /// Current working-tree (added or context) side of the diff.
    #[default]
    New,
}

impl DiffSide {
    /// Returns the canonical `snake_case` identifier persisted in storage and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }
}

impl fmt::Display for DiffSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DiffSide {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "old" => Ok(Self::Old),
            "new" => Ok(Self::New),
            other => Err(ParseKindError::new("DiffSide", other)),
        }
    }
}

/// Per-file change classification reported in [`FileDiff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiffFileStatus {
    /// Newly added tracked, staged, or untracked file.
    Added,
    /// Existing file modified in place (content or file mode).
    Modified,
    /// Tracked file deleted from the working tree.
    Deleted,
    /// File moved or renamed from `old_path` to `new_path`, optionally with content edits.
    Renamed,
}

impl DiffFileStatus {
    /// Returns the canonical `snake_case` identifier serialized in wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
        }
    }
}

impl fmt::Display for DiffFileStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DiffFileStatus {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "added" => Ok(Self::Added),
            "modified" => Ok(Self::Modified),
            "deleted" => Ok(Self::Deleted),
            "renamed" => Ok(Self::Renamed),
            other => Err(ParseKindError::new("DiffFileStatus", other)),
        }
    }
}

/// Classification of a single line inside a [`DiffHunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiffLineKind {
    /// Unchanged surrounding context line present on both sides.
    Context,
    /// Line added on the new (working-tree) side.
    Added,
    /// Line removed from the old (baseline) side.
    Deleted,
}

impl DiffLineKind {
    /// Returns the canonical `snake_case` identifier serialized in wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Added => "added",
            Self::Deleted => "deleted",
        }
    }
}

impl fmt::Display for DiffLineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DiffLineKind {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "context" => Ok(Self::Context),
            "added" => Ok(Self::Added),
            "deleted" => Ok(Self::Deleted),
            other => Err(ParseKindError::new("DiffLineKind", other)),
        }
    }
}

/// Single line inside a [`DiffHunk`], carrying 1-based side-specific line numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DiffLine {
    /// Line classification (`context`, `added`, or `deleted`).
    pub kind: DiffLineKind,
    /// 1-based line number on the old side (`None` for [`DiffLineKind::Added`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_line: Option<u32>,
    /// 1-based line number on the new side (`None` for [`DiffLineKind::Deleted`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_line: Option<u32>,
    /// Line text without the unified-diff marker (` `, `+`, `-`) or trailing `\n`/`\r\n`.
    pub content: String,
}

/// Contiguous unified-diff hunk with range metadata and a deterministic content fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DiffHunk {
    /// Raw unified-diff header line (for example, `@@ -10,6 +10,8 @@ fn parse()`).
    pub header: String,
    /// 1-based starting line number on the old side, or the anchor position (`0` for an empty
    /// file, or the preceding line number for mid-file insertions) when `old_count == 0`.
    pub old_start: u32,
    /// Number of old-side lines covered by this hunk.
    pub old_count: u32,
    /// 1-based starting line number on the new side, or the anchor position (`0` for an empty
    /// file, or the preceding line number for mid-file deletions) when `new_count == 0`.
    pub new_start: u32,
    /// Number of new-side lines covered by this hunk.
    pub new_count: u32,
    /// Deterministic content fingerprint (`v1:<hex>`) invariant under pure line shifts.
    pub hunk_fingerprint: String,
    /// Ordered diff lines within this hunk.
    pub lines: Vec<DiffLine>,
}

/// Structured diff for a single changed file within a workspace.
///
/// Paths are repository-relative display strings decoded via lossy UTF-8 for wire compatibility;
/// distinct non-UTF-8 filenames may map to the same lossy display string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FileDiff {
    /// Change classification (`added`, `modified`, `deleted`, or `renamed`).
    pub status: DiffFileStatus,
    /// Repository-relative display path on the old side (`None` for [`DiffFileStatus::Added`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// Repository-relative display path on the new side (`None` for [`DiffFileStatus::Deleted`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_path: Option<String>,
    /// Count of added lines across all hunks (may be `0` when an oversized untracked file is
    /// truncated without scanning its full contents).
    pub additions: u32,
    /// Count of deleted lines across all hunks.
    pub deletions: u32,
    /// `true` when the file is binary (`hunks` is empty).
    pub is_binary: bool,
    /// `true` when `hunks` were omitted because per-file or total diff budgets were exceeded.
    pub is_truncated: bool,
    /// Unified diff hunks for this file (empty for binary, pure-rename, mode-only, or truncated files).
    pub hunks: Vec<DiffHunk>,
}

impl FileDiff {
    /// Returns the primary display path (`new_path`, falling back to `old_path` for deletions).
    #[must_use]
    pub fn display_path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }
}

/// Checked-out `HEAD` state of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum VcsHeadRef {
    /// Checked out on a local branch (short name without `refs/heads/`).
    Branch {
        /// Local branch name.
        name: String,
        /// Current commit OID, or `None` for an unborn branch with no commits yet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// Checked out directly at a detached commit OID.
    Detached {
        /// Full detached `HEAD` commit OID.
        commit: String,
    },
}

impl VcsHeadRef {
    /// Returns the checked-out local branch name when `HEAD` is on a branch.
    #[must_use]
    pub fn branch(&self) -> Option<&str> {
        match self {
            Self::Branch { name, .. } => Some(name.as_str()),
            Self::Detached { .. } => None,
        }
    }

    /// Returns the resolved `HEAD` commit OID when present (`None` on an unborn branch).
    #[must_use]
    pub fn commit(&self) -> Option<&str> {
        match self {
            Self::Branch { commit, .. } => commit.as_deref(),
            Self::Detached { commit } => Some(commit.as_str()),
        }
    }

    /// Returns `true` when `HEAD` is detached.
    #[must_use]
    pub const fn is_detached(&self) -> bool {
        matches!(self, Self::Detached { .. })
    }
}

/// Objective VCS state facts captured for a workspace (used by Tab Hand Off and diagnostics).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VcsSnapshotFacts {
    /// Current checked-out branch or detached `HEAD` state.
    pub head: VcsHeadRef,
    /// Baseline revision reference used for diff comparisons.
    pub base_ref: String,
    /// Number of uncommitted or untracked dirty paths currently in the working tree.
    pub dirty_files: u32,
    /// Concise diff stat summary of changes against `base_ref` (including uncommitted and
    /// untracked files; oversized untracked files skip full-file line scans).
    pub diff_stat: String,
    /// Repository-relative paths changed against `base_ref` (including uncommitted and untracked files).
    pub modified_files: Vec<String>,
}
