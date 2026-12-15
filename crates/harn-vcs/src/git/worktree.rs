//! Git worktree creation, in-place branch attachment, and safe/force removal operations.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use harn_protocol::{RemoveMode, VcsKind};
use tokio::fs;

use crate::error::VcsError;
use crate::vcs::{
    ChildWorktreeSpec, CreatedWorkspace, WorkspaceCreateSpec, WorktreeBranch, WorktreeInfo,
};

use super::{
    GitVcs, LOCAL_BRANCH_REF_PREFIX, ResolvedBaseRef, normalize_path, resolve_against_abs_repo,
};

impl GitVcs {
    fn ensure_branch_not_in_use(
        worktrees: &[WorktreeInfo],
        branch_name: &str,
        allowed_path: Option<&Path>,
    ) -> Result<(), VcsError> {
        for wt in worktrees {
            if let Some(allowed) = allowed_path
                && wt.path == allowed
            {
                continue;
            }
            if wt.branch() == Some(branch_name) {
                return Err(VcsError::BranchInUse {
                    branch: branch_name.to_owned(),
                    conflict_path: wt.path.clone(),
                });
            }
        }
        Ok(())
    }

    async fn validate_target_dir(
        worktrees: &[WorktreeInfo],
        target_dir: &Path,
    ) -> Result<(), VcsError> {
        if target_dir.as_os_str().is_empty() {
            return Err(VcsError::InvalidInput {
                field: "target_dir",
                reason: "target_dir must not be empty".to_owned(),
            });
        }

        let normalized = normalize_path(target_dir).await;
        if worktrees.iter().any(|wt| wt.path == normalized) {
            return Err(VcsError::TargetDirExists {
                path: target_dir.to_path_buf(),
            });
        }

        match fs::symlink_metadata(target_dir).await {
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(VcsError::TargetDirExists {
                        path: target_dir.to_path_buf(),
                    });
                }
                let mut entries =
                    fs::read_dir(target_dir)
                        .await
                        .map_err(|source| VcsError::ProcessIo {
                            program: "fs::read_dir".to_owned(),
                            source,
                        })?;
                if entries
                    .next_entry()
                    .await
                    .map_err(|source| VcsError::ProcessIo {
                        program: "fs::read_dir".to_owned(),
                        source,
                    })?
                    .is_some()
                {
                    return Err(VcsError::TargetDirExists {
                        path: target_dir.to_path_buf(),
                    });
                }
                Ok(())
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(VcsError::ProcessIo {
                program: "fs::symlink_metadata".to_owned(),
                source,
            }),
        }
    }

    async fn create_new_worktree_new_branch(
        &self,
        abs_repo_root: &Path,
        worktrees: &[WorktreeInfo],
        target_dir: PathBuf,
        branch_name: String,
        resolved_base: ResolvedBaseRef,
    ) -> Result<CreatedWorkspace, VcsError> {
        self.validate_branch_name(abs_repo_root, &branch_name)
            .await?;
        Self::ensure_branch_not_in_use(worktrees, &branch_name, None)?;
        if self
            .local_branch_exists(abs_repo_root, &branch_name)
            .await?
        {
            return Err(VcsError::BranchAlreadyExists {
                branch: branch_name,
            });
        }

        let target_dir = resolve_against_abs_repo(abs_repo_root, target_dir);
        Self::validate_target_dir(worktrees, &target_dir).await?;

        self.run_git_checked(
            abs_repo_root,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("-b"),
                OsStr::new(&branch_name),
                OsStr::new("--"),
                target_dir.as_os_str(),
                OsStr::new(&resolved_base.start_point),
            ],
        )
        .await?;

        let canonical_dir = normalize_path(&target_dir).await;
        let head_commit = self
            .resolve_commit_oid(&canonical_dir, "HEAD")
            .await?
            .ok_or_else(|| VcsError::RefNotFound {
                reference: "HEAD".to_owned(),
            })?;

        tracing::debug!(
            branch = %branch_name,
            base_ref = %resolved_base.recorded,
            path = %canonical_dir.display(),
            "created linked git worktree on new branch"
        );

        Ok(CreatedWorkspace {
            vcs_kind: VcsKind::GitWorktree,
            path: canonical_dir,
            branch_or_change: branch_name,
            base_ref: resolved_base.recorded,
            head_commit,
        })
    }

    async fn create_new_worktree_existing_branch(
        &self,
        abs_repo_root: &Path,
        worktrees: &[WorktreeInfo],
        target_dir: PathBuf,
        branch_name: String,
        base_ref: Option<String>,
    ) -> Result<CreatedWorkspace, VcsError> {
        self.validate_branch_name(abs_repo_root, &branch_name)
            .await?;

        let resolved_base_ref = match base_ref {
            Some(explicit) => {
                self.resolve_base_ref(abs_repo_root, "base_ref", &explicit)
                    .await?
                    .recorded
            }
            None => match self
                .detect_default_base_ref_for_abs_repo(abs_repo_root)
                .await
            {
                Ok(default_ref) => default_ref,
                Err(VcsError::RefNotFound { .. }) => branch_name.clone(),
                Err(err) => return Err(err),
            },
        };

        Self::ensure_branch_not_in_use(worktrees, &branch_name, None)?;
        if !self
            .local_branch_exists(abs_repo_root, &branch_name)
            .await?
        {
            return Err(VcsError::BranchNotFound {
                branch: branch_name,
            });
        }

        let target_dir = resolve_against_abs_repo(abs_repo_root, target_dir);
        Self::validate_target_dir(worktrees, &target_dir).await?;

        self.run_git_checked(
            abs_repo_root,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--"),
                target_dir.as_os_str(),
                OsStr::new(&branch_name),
            ],
        )
        .await?;

        let canonical_dir = normalize_path(&target_dir).await;
        let head_commit = self
            .resolve_commit_oid(&canonical_dir, "HEAD")
            .await?
            .ok_or_else(|| VcsError::RefNotFound {
                reference: "HEAD".to_owned(),
            })?;

        tracing::debug!(
            branch = %branch_name,
            base_ref = %resolved_base_ref,
            path = %canonical_dir.display(),
            "attached existing local branch into linked git worktree"
        );

        Ok(CreatedWorkspace {
            vcs_kind: VcsKind::GitWorktree,
            path: canonical_dir,
            branch_or_change: branch_name,
            base_ref: resolved_base_ref,
            head_commit,
        })
    }

    async fn attach_existing_branch_in_place(
        &self,
        abs_repo_root: &Path,
        worktrees: &[WorktreeInfo],
        branch_name: String,
        base_ref: Option<String>,
    ) -> Result<CreatedWorkspace, VcsError> {
        self.validate_branch_name(abs_repo_root, &branch_name)
            .await?;

        let main_root = self.resolve_toplevel(abs_repo_root).await?;

        // Resolve the baseline BEFORE switching branches so a custom default branch (e.g., `trunk`)
        // is not overwritten by the newly checked-out branch name.
        let resolved_base_ref = match base_ref {
            Some(explicit) => {
                self.resolve_base_ref(&main_root, "base_ref", &explicit)
                    .await?
                    .recorded
            }
            None => match self.detect_default_base_ref_for_abs_repo(&main_root).await {
                Ok(default_ref) => default_ref,
                Err(VcsError::RefNotFound { .. }) => branch_name.clone(),
                Err(err) => return Err(err),
            },
        };

        Self::ensure_branch_not_in_use(worktrees, &branch_name, Some(&main_root))?;

        let already_checked_out_here =
            self.current_branch_name(&main_root).await?.as_deref() == Some(branch_name.as_str());

        if !already_checked_out_here {
            if !self.local_branch_exists(&main_root, &branch_name).await? {
                return Err(VcsError::BranchNotFound {
                    branch: branch_name,
                });
            }
            self.run_git_checked(&main_root, ["switch", branch_name.as_str()])
                .await?;
        }

        let head_commit = self
            .resolve_commit_oid(&main_root, "HEAD")
            .await?
            .ok_or_else(|| VcsError::RefNotFound {
                reference: branch_name.clone(),
            })?;

        tracing::debug!(
            branch = %branch_name,
            base_ref = %resolved_base_ref,
            path = %main_root.display(),
            "attached existing local branch in place"
        );

        Ok(CreatedWorkspace {
            vcs_kind: VcsKind::GitBranch,
            path: main_root,
            branch_or_change: branch_name,
            base_ref: resolved_base_ref,
            head_commit,
        })
    }

    pub(super) async fn create_workspace_impl(
        &self,
        repo_root: &Path,
        spec: WorkspaceCreateSpec,
    ) -> Result<CreatedWorkspace, VcsError> {
        let (abs_repo_root, _) = self.resolve_repo_and_common_dir(repo_root).await?;
        let worktrees = self.list_worktrees_for_abs_repo(&abs_repo_root).await?;
        match spec {
            WorkspaceCreateSpec::NewWorktree { target_dir, branch } => match branch {
                WorktreeBranch::NewBranch {
                    branch_name,
                    base_ref,
                } => {
                    let resolved_base = self
                        .resolve_base_ref(&abs_repo_root, "base_ref", &base_ref)
                        .await?;
                    self.create_new_worktree_new_branch(
                        &abs_repo_root,
                        &worktrees,
                        target_dir,
                        branch_name,
                        resolved_base,
                    )
                    .await
                }
                WorktreeBranch::ExistingBranch {
                    branch_name,
                    base_ref,
                } => {
                    self.create_new_worktree_existing_branch(
                        &abs_repo_root,
                        &worktrees,
                        target_dir,
                        branch_name,
                        base_ref,
                    )
                    .await
                }
            },
            WorkspaceCreateSpec::ExistingBranch {
                branch_name,
                base_ref,
            } => {
                self.attach_existing_branch_in_place(
                    &abs_repo_root,
                    &worktrees,
                    branch_name,
                    base_ref,
                )
                .await
            }
        }
    }

    pub(super) async fn create_child_workspace_impl(
        &self,
        repo_root: &Path,
        spec: ChildWorktreeSpec,
    ) -> Result<CreatedWorkspace, VcsError> {
        let (abs_repo_root, repo_common_dir) = self.resolve_repo_and_common_dir(repo_root).await?;
        let (abs_parent_path, parent_common_dir) = self
            .resolve_repo_and_common_dir(&spec.parent_workspace_path)
            .await?;
        if parent_common_dir != repo_common_dir {
            return Err(VcsError::InvalidInput {
                field: "parent_workspace_path",
                reason: format!(
                    "`{}` does not belong to the repository at `{}`",
                    spec.parent_workspace_path.display(),
                    repo_root.display()
                ),
            });
        }

        let resolved_base = match spec.base_ref_override {
            Some(explicit) => {
                self.resolve_base_ref(&abs_parent_path, "base_ref_override", &explicit)
                    .await?
            }
            None => {
                if let Some(parent_branch) = self.current_branch_name(&abs_parent_path).await? {
                    let qualified = format!("{LOCAL_BRANCH_REF_PREFIX}{parent_branch}");
                    if self
                        .resolve_commit_oid(&abs_parent_path, &qualified)
                        .await?
                        .is_none()
                    {
                        return Err(VcsError::RefNotFound {
                            reference: parent_branch,
                        });
                    }
                    ResolvedBaseRef {
                        start_point: qualified,
                        recorded: parent_branch,
                    }
                } else {
                    let head_oid = self
                        .resolve_commit_oid(&abs_parent_path, "HEAD")
                        .await?
                        .ok_or_else(|| VcsError::RefNotFound {
                            reference: "HEAD".to_owned(),
                        })?;
                    ResolvedBaseRef {
                        start_point: head_oid.clone(),
                        recorded: head_oid,
                    }
                }
            }
        };

        let worktrees = self.list_worktrees_for_abs_repo(&abs_repo_root).await?;
        self.create_new_worktree_new_branch(
            &abs_repo_root,
            &worktrees,
            spec.target_dir,
            spec.branch_name,
            resolved_base,
        )
        .await
    }

    pub(super) async fn remove_workspace_impl(
        &self,
        repo_root: &Path,
        workspace_path: &Path,
        mode: RemoveMode,
    ) -> Result<(), VcsError> {
        let (abs_repo_root, _) = self.resolve_repo_and_common_dir(repo_root).await?;
        let worktrees = self.list_worktrees_for_abs_repo(&abs_repo_root).await?;
        let resolved_ws_path =
            resolve_against_abs_repo(&abs_repo_root, workspace_path.to_path_buf());
        let target = normalize_path(&resolved_ws_path).await;

        // Git always emits the main repository worktree as the first porcelain entry.
        if let Some(main_wt) = worktrees.first()
            && main_wt.path == target
        {
            return Err(VcsError::CannotRemoveMainWorktree {
                path: main_wt.path.clone(),
            });
        }

        let matched = worktrees.iter().skip(1).find(|wt| wt.path == target);
        let Some(wt) = matched else {
            let exists =
                fs::try_exists(&resolved_ws_path)
                    .await
                    .map_err(|source| VcsError::ProcessIo {
                        program: "fs::try_exists".to_owned(),
                        source,
                    })?;
            if exists {
                return Err(VcsError::NotAWorktree {
                    path: resolved_ws_path,
                });
            }
            // Directory is already gone and not registered; prune defensively for idempotence.
            self.run_git_checked(&abs_repo_root, ["worktree", "prune"])
                .await?;
            return Ok(());
        };

        let dir_exists = fs::try_exists(&wt.path)
            .await
            .map_err(|source| VcsError::ProcessIo {
                program: "fs::try_exists".to_owned(),
                source,
            })?;

        match mode {
            RemoveMode::Safe => {
                if dir_exists {
                    let status = self.inspect_dirty_impl(&wt.path).await?;
                    if status.is_dirty() {
                        return Err(VcsError::DirtyWorkspace {
                            path: wt.path.clone(),
                            dirty_files: status.dirty_files,
                        });
                    }
                }
                // Route both existing and externally deleted registered worktrees through targeted
                // `git worktree remove` so locked worktrees and initialized submodules are safely
                // rejected by Git instead of silently skipped by `prune`.
                self.run_git_checked(
                    &abs_repo_root,
                    [
                        OsStr::new("worktree"),
                        OsStr::new("remove"),
                        OsStr::new("--"),
                        wt.path.as_os_str(),
                    ],
                )
                .await?;
            }
            RemoveMode::Force => {
                // Pass `--force --force` so Force overrides dirty files, initialized submodules,
                // and locked worktree registrations (including externally deleted locked dirs).
                self.run_git_checked(
                    &abs_repo_root,
                    [
                        OsStr::new("worktree"),
                        OsStr::new("remove"),
                        OsStr::new("--force"),
                        OsStr::new("--force"),
                        OsStr::new("--"),
                        wt.path.as_os_str(),
                    ],
                )
                .await?;
            }
        }

        self.run_git_checked(&abs_repo_root, ["worktree", "prune"])
            .await?;

        tracing::debug!(
            path = %wt.path.display(),
            mode = ?mode,
            "removed linked git worktree"
        );

        Ok(())
    }
}
