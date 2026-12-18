//! Object-safe [`WorkspaceVcs`] trait and domain types for workspace lifecycle operations.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use harn_protocol::{
    DiffDetail, FileDiff, RemoveMode, VcsKind, VcsSnapshotFacts, WorkspaceCreatePreflightResult,
};

use crate::error::VcsError;

/// Heap-allocated `Send` future returned by object-safe [`WorkspaceVcs`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Branch selection strategy when creating a new linked Git worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorktreeBranch {
    /// Creates a new local branch at `base_ref` and checks it out in the new worktree.
    NewBranch {
        /// Name of the new local branch to create.
        branch_name: String,
        /// Starting commit, branch, or tag reference for the new branch.
        ///
        /// Named branch/tag references are preserved by name in [`CreatedWorkspace::base_ref`];
        /// contextual expressions (such as `HEAD` or `HEAD~1`) are resolved to a concrete commit
        /// OID so the recorded baseline remains unambiguous in the new worktree.
        base_ref: String,
    },
    /// Attaches an existing local branch into the new worktree without creating a new branch.
    ExistingBranch {
        /// Existing local branch name to check out.
        branch_name: String,
        /// Base reference recorded for future diffs.
        base_ref: String,
    },
}

/// Specification for provisioning an isolated linked Git worktree ([`VcsKind::GitWorktree`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorktreeSpec {
    /// Target directory path for the linked worktree (relative paths resolve against `repo_root`).
    pub target_dir: PathBuf,
    /// Branch creation or attachment mode for the worktree.
    pub branch: WorktreeBranch,
}

/// Target base specification for [`WorkspaceVcs::preflight_worktree_create`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorktreePreflightTarget {
    /// Top-level worktree resolved against `base_ref` in `repo_root`.
    TopLevel {
        /// Effective base reference (explicit override or project `default_base_ref`).
        base_ref: String,
    },
    /// Child worktree resolved in `parent_workspace_path`.
    Child {
        /// Directory path of the parent workspace.
        parent_workspace_path: PathBuf,
        /// Optional explicit override; `None` resolves the parent's active branch or `HEAD`.
        base_ref_override: Option<String>,
    },
}

/// Specification for deriving a child worktree from an existing parent workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildWorktreeSpec {
    /// Directory path of the parent workspace whose active branch or `HEAD` serves as the base.
    pub parent_workspace_path: PathBuf,
    /// New branch name to create for the derived child worktree.
    pub branch_name: String,
    /// Target directory path for the derived child worktree (relative paths resolve against `repo_root`).
    pub target_dir: PathBuf,
    /// Optional explicit base reference overriding the parent workspace's current branch/`HEAD`,
    /// resolved in the parent workspace's context.
    pub base_ref_override: Option<String>,
}

/// Result metadata describing a newly provisioned or attached workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorkspace {
    /// Backing VCS mode of the created workspace.
    pub vcs_kind: VcsKind,
    /// Canonical filesystem path of the workspace directory.
    pub path: PathBuf,
    /// Active branch name or change identifier checked out in the workspace.
    pub branch_or_change: String,
    /// Base revision reference recorded for diff comparisons.
    pub base_ref: String,
    /// Full commit OID currently checked out at `HEAD`.
    pub head_commit: String,
}

/// Checked-out `HEAD` state reported for a Git worktree entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorktreeHead {
    /// Bare repository root with no working tree or checked-out `HEAD`.
    Bare,
    /// Checked out on a local branch (short name without `refs/heads/`).
    Branch {
        /// Checked-out local branch name.
        branch: String,
        /// Current commit OID, or `None` when the branch is unborn (no commits yet).
        head_commit: Option<String>,
    },
    /// Checked out at a detached commit OID.
    Detached {
        /// Detached commit OID, if reported by Git.
        head_commit: Option<String>,
    },
}

/// Lock state reported for a linked worktree (`git worktree lock`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorktreeLock {
    /// Worktree is not locked.
    #[default]
    Unlocked,
    /// Worktree is locked, optionally carrying a user-supplied reason.
    Locked {
        /// Optional lock reason recorded by Git.
        reason: Option<String>,
    },
}

/// Metadata for a single worktree entry returned by `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    /// Filesystem path of the worktree root.
    pub path: PathBuf,
    /// Checked-out `HEAD` state (bare, local branch, or detached commit).
    pub head: WorktreeHead,
    /// Lock state of the worktree.
    pub lock: WorktreeLock,
    /// Whether Git reports this worktree's checkout directory as missing/prunable.
    pub is_prunable: bool,
}

impl WorktreeInfo {
    /// Returns the checked-out local branch name when this worktree is on a branch.
    #[must_use]
    pub fn branch(&self) -> Option<&str> {
        match &self.head {
            WorktreeHead::Branch { branch, .. } => Some(branch.as_str()),
            WorktreeHead::Bare | WorktreeHead::Detached { .. } => None,
        }
    }

    /// Returns the checked-out commit OID when present.
    #[must_use]
    pub fn head_commit(&self) -> Option<&str> {
        match &self.head {
            WorktreeHead::Branch { head_commit, .. } | WorktreeHead::Detached { head_commit } => {
                head_commit.as_deref()
            }
            WorktreeHead::Bare => None,
        }
    }

    /// Returns `true` when this entry represents a bare repository root.
    #[must_use]
    pub const fn is_bare(&self) -> bool {
        matches!(self.head, WorktreeHead::Bare)
    }

    /// Returns `true` when `HEAD` is detached in this worktree.
    #[must_use]
    pub const fn is_detached(&self) -> bool {
        matches!(self.head, WorktreeHead::Detached { .. })
    }

    /// Returns `true` when Git has marked this worktree as locked.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        matches!(self.lock, WorktreeLock::Locked { .. })
    }
}

/// Summary of uncommitted and untracked changes in a workspace directory.
///
/// Ordinary `.gitignore`-matched files are intentionally excluded (matching Git's safe worktree
/// removal rules), whereas dirty initialized submodules are always included via
/// `--ignore-submodules=none`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDirtyStatus {
    /// Number of distinct modified, staged, conflicted, submodule, or untracked paths.
    pub dirty_files: u32,
    /// Repository-relative display paths (lossy UTF-8 for non-UTF-8 filenames; deduplication uses
    /// raw path bytes before display conversion).
    pub paths: Vec<String>,
}

impl WorkspaceDirtyStatus {
    /// Returns `true` when the workspace has at least one uncommitted or untracked file.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty_files > 0
    }
}

/// VCS-level diff comparison scope passed to [`WorkspaceVcs::diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VcsDiffScope {
    /// Staged, unstaged, and untracked changes against `HEAD` (or the empty tree on unborn `HEAD`).
    WorkingTree,
    /// Committed, staged, unstaged, and untracked changes against `base_ref`, using the Git
    /// merge-base when a common ancestor exists and falling back to direct tree comparison.
    AgainstBase {
        /// Baseline branch, tag, or commit reference recorded for the workspace.
        base_ref: String,
    },
}

/// Structured diff output returned by [`WorkspaceVcs::diff`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDiff {
    /// Structured per-file diffs ordered deterministically by path.
    pub files: Vec<FileDiff>,
    /// Total counted added lines (lower bound when `is_truncated` is `true` and oversized or
    /// overflow untracked files skipped full-file scanning).
    pub total_additions: u32,
    /// Total counted deleted lines (lower bound when `is_truncated` is `true`).
    pub total_deletions: u32,
    /// `true` when one or more files or hunks were omitted to stay within diff size budgets.
    pub is_truncated: bool,
}

/// Object-safe asynchronous VCS boundary isolating Git (MVP) and future Jujutsu (V1) backends.
///
/// Mutating methods ([`Self::create_workspace`], [`Self::create_child_workspace`],
/// [`Self::delete_local_branch_at_oid`], and [`Self::remove_workspace`]) are **not cancel-safe**: dropping their future mid-flight may leave
/// a Git subprocess's filesystem mutation partially applied.
pub trait WorkspaceVcs: Send + Sync {
    /// Verifies that `workspace_path` is a repository or linked worktree root.
    ///
    /// # Cancel safety
    ///
    /// Cancel-safe: performs strictly read-only repository metadata queries.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::NotARepository`] if `workspace_path` is not a working tree root,
    /// [`VcsError::BareRepository`] for a bare repository, or a subprocess or I/O error.
    fn ensure_workspace_root<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> BoxFuture<'a, Result<(), VcsError>>;

    /// Lists all registered worktrees (main worktree first, followed by linked worktrees).
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::NotARepository`] if `repo_root` is not a Git repository, or a
    /// subprocess/parse error if listing worktrees fails.
    fn list_worktrees<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> BoxFuture<'a, Result<Vec<WorktreeInfo>, VcsError>>;

    /// Returns the working tree's current branch, including an unborn branch, or `None` for detached HEAD.
    ///
    /// # Cancel safety
    ///
    /// Cancel-safe: reads repository metadata without mutating the working tree.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::NotARepository`] outside a repository, [`VcsError::BareRepository`]
    /// for a bare repository, or a subprocess or I/O error if the probe fails.
    fn current_branch<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> BoxFuture<'a, Result<Option<String>, VcsError>>;

    /// Detects the repository's default base branch or ref (e.g., `"main"` or `"master"`).
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::NotARepository`] if `repo_root` is not a valid repository, or
    /// [`VcsError::RefNotFound`] if no default branch or commit can be determined.
    fn detect_default_base_ref<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> BoxFuture<'a, Result<String, VcsError>>;

    /// Checks repository and base availability without changing refs or creating a checkout.
    ///
    /// # Errors
    ///
    /// Reports unexpected Git process failures.
    ///
    /// # Cancel safety
    ///
    /// Safe to cancel. Dropping the future kills the read-only Git subprocess.
    fn preflight_worktree_create<'a>(
        &'a self,
        repo_root: &'a Path,
        target: WorktreePreflightTarget,
    ) -> BoxFuture<'a, Result<WorkspaceCreatePreflightResult, VcsError>>;

    /// Creates a linked worktree for the branch selected by `spec`.
    ///
    /// # Cancel safety
    ///
    /// Not cancel-safe: dropping the returned future while Git is mutating refs or directories may
    /// leave the checkout partially created.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::BranchInUse`] when the requested branch is already checked out in
    /// another worktree, [`VcsError::BranchAlreadyExists`] when creating a branch that already
    /// exists locally, [`VcsError::BranchNotFound`] when attaching a missing branch,
    /// [`VcsError::RefNotFound`] when `base_ref` cannot be resolved, or [`VcsError::TargetDirExists`]
    /// when the destination directory is occupied.
    fn create_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: NewWorktreeSpec,
    ) -> BoxFuture<'a, Result<CreatedWorkspace, VcsError>>;

    /// Derives a child worktree branched from an existing parent workspace's active branch or `HEAD`.
    ///
    /// # Cancel safety
    ///
    /// Not cancel-safe: dropping the returned future while Git is mutating refs or directories may
    /// leave the checkout partially created.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::BranchInUse`] if the target branch is checked out elsewhere,
    /// [`VcsError::BranchAlreadyExists`] if the child branch already exists locally,
    /// [`VcsError::InvalidInput`] if `parent_workspace_path` does not belong to `repo_root`, or
    /// [`VcsError::RefNotFound`] if the parent `HEAD` or explicit override cannot be resolved.
    fn create_child_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: ChildWorktreeSpec,
    ) -> BoxFuture<'a, Result<CreatedWorkspace, VcsError>>;

    /// Inspects a workspace for staged, unstaged, conflicted, dirty submodule, and untracked files.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::NotARepository`] if `workspace_path` is not a Git working tree,
    /// [`VcsError::BareRepository`] if `workspace_path` is a bare repository, or a subprocess/parse
    /// error if status inspection fails.
    fn inspect_dirty<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> BoxFuture<'a, Result<WorkspaceDirtyStatus, VcsError>>;

    /// Computes structured file diffs for a workspace without mutating Git objects or index state.
    ///
    /// Pass [`DiffDetail::Summary`] to omit hunk payloads and avoid unified-patch generation when
    /// only file lists and line totals are needed, or [`DiffDetail::Full`] for complete hunk lines
    /// and fingerprints.
    ///
    /// # Cancel safety
    ///
    /// Cancel-safe: performs strictly read-only repository and working-tree queries; dropping the
    /// future terminates the active subprocess without leaving partial mutations on disk.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::NotARepository`] if `workspace_path` is not a Git working tree,
    /// [`VcsError::BareRepository`] if `workspace_path` is bare, [`VcsError::InvalidInput`] if an
    /// explicit `base_ref` is malformed, or [`VcsError::RefNotFound`] if `base_ref` cannot be
    /// resolved.
    fn diff<'a>(
        &'a self,
        workspace_path: &'a Path,
        scope: VcsDiffScope,
        detail: DiffDetail,
    ) -> BoxFuture<'a, Result<WorkspaceDiff, VcsError>>;

    /// Captures objective VCS state facts for a workspace against `base_ref` (including live
    /// uncommitted and untracked changes) for Tab Hand Off and diagnostics.
    ///
    /// # Cancel safety
    ///
    /// Cancel-safe: performs strictly read-only queries.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::NotARepository`] if `workspace_path` is not a Git working tree,
    /// [`VcsError::BareRepository`] if `workspace_path` is bare, [`VcsError::InvalidInput`] if
    /// `base_ref` is malformed, or [`VcsError::RefNotFound`] if `base_ref` cannot be resolved.
    fn snapshot_facts<'a>(
        &'a self,
        workspace_path: &'a Path,
        base_ref: &'a str,
    ) -> BoxFuture<'a, Result<VcsSnapshotFacts, VcsError>>;

    /// Rolls back a local branch only if its tip still matches the start commit.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid names or failed compare-and-delete operations.
    fn delete_local_branch_at_oid<'a>(
        &'a self,
        repo_root: &'a Path,
        branch_name: &'a str,
        expected_oid: &'a str,
    ) -> BoxFuture<'a, Result<(), VcsError>>;

    /// Removes a linked worktree according to `mode` and prunes stale worktree metadata.
    ///
    /// Under [`RemoveMode::Safe`], removal fails with [`VcsError::DirtyWorkspace`] when uncommitted
    /// or untracked files exist, and delegates lock or initialized-submodule refusal directly to
    /// `git worktree remove`. Under [`RemoveMode::Force`], uncommitted changes, initialized
    /// submodules, and locks are overridden (`git worktree remove --force --force`). Removing the
    /// primary repository working tree is always rejected with [`VcsError::CannotRemoveMainWorktree`].
    ///
    /// Relative `workspace_path` values are resolved relative to the canonicalized `repo_root`.
    ///
    /// # Cancel safety
    ///
    /// Not cancel-safe: dropping the returned future mid-removal may leave the worktree partially
    /// removed on disk.
    ///
    /// # Errors
    ///
    /// Returns [`VcsError::DirtyWorkspace`] under [`RemoveMode::Safe`] when dirty files exist,
    /// [`VcsError::CannotRemoveMainWorktree`] if `workspace_path` is the main worktree,
    /// [`VcsError::NotAWorktree`] if an existing directory is not registered as a linked worktree,
    /// or [`VcsError::CommandFailed`] if Git refuses removal (for example, a locked worktree or
    /// initialized submodules under [`RemoveMode::Safe`]).
    fn remove_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        workspace_path: &'a Path,
        mode: RemoveMode,
    ) -> BoxFuture<'a, Result<(), VcsError>>;
}

const _: () = {
    const fn assert_object_safe<T: ?Sized + Send + Sync>() {}
    assert_object_safe::<dyn WorkspaceVcs>();
    assert_object_safe::<Arc<dyn WorkspaceVcs>>();
};
