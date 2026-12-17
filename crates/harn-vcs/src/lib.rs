//! Version-control workspace abstractions and [`GitVcs`] worktree lifecycle and diff operations for Harn.

use std::path::PathBuf;

mod diff;
mod error;
mod git;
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
    BoxFuture, ChildWorktreeSpec, CreatedWorkspace, NewWorktreeSpec, VcsDiffScope, WorkspaceDiff,
    WorkspaceDirtyStatus, WorkspaceVcs, WorktreeBranch, WorktreeHead, WorktreeInfo, WorktreeLock,
    WorktreePreflightTarget,
};

/// Converts raw Git path bytes into a [`PathBuf`] without losing arbitrary Unix bytes.
pub(crate) fn bytes_to_pathbuf(raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        PathBuf::from(OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).into_owned())
    }
}
