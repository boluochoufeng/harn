//! Version-control workspace abstractions and [`GitVcs`] worktree lifecycle and diff operations for Harn.

mod diff;
mod error;
mod git;
mod porcelain;
mod vcs;

pub use diff::{
    BINARY_SNIFF_BYTES, MAX_DIFF_FILES, MAX_FILE_DIFF_BYTES, MAX_TOTAL_DIFF_BYTES,
    compute_hunk_fingerprint,
};
pub use error::VcsError;
pub use git::{DEFAULT_GIT_COMMAND_TIMEOUT, GitVcs};
pub use harn_protocol::{
    DiffDetail, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffSide, FileDiff,
    RemoveMode, VcsHeadRef, VcsKind, VcsSnapshotFacts,
};
pub use vcs::{
    BoxFuture, ChildWorktreeSpec, CreatedWorkspace, VcsDiffScope, WorkspaceCreateSpec,
    WorkspaceDiff, WorkspaceDirtyStatus, WorkspaceVcs, WorktreeBranch, WorktreeHead, WorktreeInfo,
    WorktreeLock,
};
