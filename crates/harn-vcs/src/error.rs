//! Structured error types returned by [`crate::WorkspaceVcs`] implementations.

use std::path::PathBuf;

/// Errors produced during VCS repository inspection, worktree creation, or removal.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VcsError {
    /// Repository exists but contains no commits yet (unborn `HEAD` and no resolvable refs).
    #[error("repository `{}` has no commits yet", path.display())]
    UnbornRepository {
        /// Path to the unborn repository root.
        path: PathBuf,
    },
    /// Target branch is already checked out in another worktree (Exception #9 / `-32011`).
    #[error("branch `{branch}` is already checked out at `{}`", conflict_path.display())]
    BranchInUse {
        /// Branch name that collided with an active worktree checkout.
        branch: String,
        /// Filesystem path of the conflicting worktree.
        conflict_path: PathBuf,
    },
    /// Safe removal was rejected due to modified, staged, or untracked files (Exception #8 / `-32010`).
    #[error("workspace `{}` has {dirty_files} uncommitted or untracked file(s)", path.display())]
    DirtyWorkspace {
        /// Filesystem path of the dirty workspace.
        path: PathBuf,
        /// Number of distinct dirty or untracked file paths blocking safe removal.
        dirty_files: u32,
    },
    /// Requested new branch name already exists locally in the repository.
    #[error("branch `{branch}` already exists")]
    BranchAlreadyExists {
        /// Conflicting local branch name.
        branch: String,
    },
    /// Requested existing local branch was not found in the repository.
    #[error("branch `{branch}` does not exist")]
    BranchNotFound {
        /// Missing local branch name.
        branch: String,
    },
    /// Specified base revision or parent HEAD could not be resolved to a commit.
    #[error("git reference `{reference}` could not be resolved to a commit")]
    RefNotFound {
        /// Unresolvable revision or ref name.
        reference: String,
    },
    /// Supplied directory does not exist or is not inside a Git repository.
    #[error("path `{}` is not a git repository", path.display())]
    NotARepository {
        /// Invalid or non-repository path.
        path: PathBuf,
    },
    /// Requested operation requires a working tree, but the repository is bare.
    #[error("repository `{}` is bare and has no working tree", path.display())]
    BareRepository {
        /// Path to the bare repository.
        path: PathBuf,
    },
    /// Target directory for a new worktree already exists with contents or is already registered.
    #[error("target worktree directory `{}` already exists", path.display())]
    TargetDirExists {
        /// Conflicting target worktree path.
        path: PathBuf,
    },
    /// Attempted to remove the repository's primary working tree as if it were a linked worktree.
    #[error("cannot remove main repository working tree at `{}`", path.display())]
    CannotRemoveMainWorktree {
        /// Path to the repository's main working tree.
        path: PathBuf,
    },
    /// Existing filesystem path is not a linked worktree registered under the target repository.
    #[error("path `{}` is not a registered linked worktree", path.display())]
    NotAWorktree {
        /// Unregistered filesystem path.
        path: PathBuf,
    },
    /// Caller supplied a malformed branch name, reference, or path argument.
    #[error("invalid {field}: {reason}")]
    InvalidInput {
        /// Logical field or parameter name that failed validation.
        field: &'static str,
        /// Explanation of the violated validation rule.
        reason: String,
    },
    /// Spawning or reading from the VCS subprocess or inspecting the filesystem failed at the OS I/O layer.
    #[error("failed to execute `{program}`: {source}")]
    ProcessIo {
        /// VCS executable name or filesystem operation label.
        program: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// VCS subprocess exceeded its configured execution timeout.
    #[error("`{program} {args}` timed out after {timeout_secs}s")]
    CommandTimedOut {
        /// VCS executable name or path.
        program: String,
        /// Diagnostic summary of invoked subcommand arguments.
        args: String,
        /// Configured timeout duration in seconds.
        timeout_secs: u64,
    },
    /// VCS subprocess exited with a non-zero status code or signal.
    #[error("`{program} {args}` failed (exit {exit_code:?}): {stderr}")]
    CommandFailed {
        /// VCS executable name or path.
        program: String,
        /// Diagnostic summary of invoked subcommand arguments.
        args: String,
        /// Process exit code, or `None` when terminated by a signal.
        exit_code: Option<i32>,
        /// Trimmed UTF-8-lossy stderr excerpt from the subprocess.
        stderr: String,
    },
    /// VCS subprocess produced output violating the expected porcelain contract.
    #[error("failed to parse `{command}` output: {reason}")]
    ParseOutput {
        /// Subcommand whose stdout could not be parsed.
        command: &'static str,
        /// Description of the unexpected output structure.
        reason: String,
    },
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<VcsError>();
};
