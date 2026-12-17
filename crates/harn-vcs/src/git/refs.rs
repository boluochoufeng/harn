//! Git repository root, worktree listing, branch validation, and base-ref resolution helpers.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::porcelain::parse_worktree_list_porcelain_z;
use crate::error::VcsError;
use crate::vcs::WorktreeInfo;

use super::{
    FALLBACK_DEFAULT_BRANCHES, GIT_EXIT_FATAL, GitVcs, LOCAL_BRANCH_REF_PREFIX,
    ORIGIN_REMOTE_REF_PREFIX, REMOTE_REF_PREFIX, ResolvedBaseRef, canonicalize_existing_dir,
    is_contextual_revision, normalize_path, trim_stdout_path, trim_stdout_utf8,
    validate_ref_syntax,
};

impl GitVcs {
    /// Validates that `dir` exists and belongs to a Git repository, returning both the canonical
    /// absolute directory path and its canonical common `.git` directory path.
    pub(super) async fn resolve_repo_and_common_dir(
        &self,
        dir: &Path,
    ) -> Result<(PathBuf, PathBuf), VcsError> {
        let abs_dir = canonicalize_existing_dir(dir).await?;
        let args = [
            OsString::from("rev-parse"),
            OsString::from("--git-common-dir"),
        ];
        let output = self.run_git(&abs_dir, &args).await?;
        if !output.status.success() {
            if output.status.code() == Some(GIT_EXIT_FATAL) {
                return Err(VcsError::NotARepository {
                    path: dir.to_path_buf(),
                });
            }
            return Err(self.command_failed(&args, &output));
        }
        let common = trim_stdout_path(&output.stdout);
        let resolved = if common.is_absolute() {
            common
        } else {
            abs_dir.join(common)
        };
        Ok((abs_dir, normalize_path(&resolved).await))
    }

    pub(super) async fn resolve_toplevel_for_abs_dir(
        &self,
        original_dir: &Path,
        abs_dir: &Path,
    ) -> Result<PathBuf, VcsError> {
        let toplevel_args = [
            OsString::from("rev-parse"),
            OsString::from("--show-toplevel"),
        ];
        let output = self.run_git(abs_dir, &toplevel_args).await?;
        if output.status.success() {
            let raw = trim_stdout_path(&output.stdout);
            return Ok(normalize_path(&raw).await);
        }

        if output.status.code() == Some(GIT_EXIT_FATAL) {
            // Only probe `--is-bare-repository` on failure so the happy path stays at 1 subprocess.
            let bare_args = [
                OsString::from("rev-parse"),
                OsString::from("--is-bare-repository"),
            ];
            let bare_output = self.run_git(abs_dir, &bare_args).await?;
            if bare_output.status.success() {
                if trim_stdout_utf8(&bare_output.stdout, "rev-parse --is-bare-repository")?
                    == "true"
                {
                    return Err(VcsError::BareRepository {
                        path: abs_dir.to_path_buf(),
                    });
                }
                return Err(self.command_failed(&toplevel_args, &output));
            }
            if bare_output.status.code() == Some(GIT_EXIT_FATAL) {
                return Err(VcsError::NotARepository {
                    path: original_dir.to_path_buf(),
                });
            }
            return Err(self.command_failed(&bare_args, &bare_output));
        }

        Err(self.command_failed(&toplevel_args, &output))
    }

    pub(super) async fn resolve_toplevel(&self, dir: &Path) -> Result<PathBuf, VcsError> {
        let abs_dir = canonicalize_existing_dir(dir).await?;
        self.resolve_toplevel_for_abs_dir(dir, &abs_dir).await
    }

    pub(super) async fn validate_branch_name(
        &self,
        repo_root: &Path,
        branch: &str,
    ) -> Result<(), VcsError> {
        validate_ref_syntax("branch_name", branch)?;
        if branch == "HEAD" {
            return Err(VcsError::InvalidInput {
                field: "branch_name",
                reason: "`HEAD` is reserved and cannot be used as a branch name".to_owned(),
            });
        }
        let full_ref = format!("{LOCAL_BRANCH_REF_PREFIX}{branch}");
        let args = [
            OsString::from("check-ref-format"),
            OsString::from(&full_ref),
        ];
        let output = self.run_git(repo_root, &args).await?;
        if output.status.success() {
            return Ok(());
        }
        if output.status.code() == Some(1) {
            return Err(VcsError::InvalidInput {
                field: "branch_name",
                reason: format!("`{branch}` is not a valid git branch name"),
            });
        }
        Err(self.command_failed(&args, &output))
    }

    pub(super) async fn local_branch_exists(
        &self,
        repo_root: &Path,
        branch: &str,
    ) -> Result<bool, VcsError> {
        let full_ref = format!("{LOCAL_BRANCH_REF_PREFIX}{branch}");
        let args = [
            OsString::from("show-ref"),
            OsString::from("--verify"),
            OsString::from("--quiet"),
            OsString::from(&full_ref),
        ];
        let output = self.run_git(repo_root, &args).await?;
        if output.status.success() {
            return Ok(true);
        }
        if output.status.code() == Some(1) {
            return Ok(false);
        }
        Err(self.command_failed(&args, &output))
    }

    pub(super) async fn resolve_commit_oid(
        &self,
        dir: &Path,
        reference: &str,
    ) -> Result<Option<String>, VcsError> {
        let peel = format!("{reference}^{{commit}}");
        let args = [
            OsString::from("rev-parse"),
            OsString::from("--verify"),
            OsString::from("--quiet"),
            OsString::from(&peel),
        ];
        let output = self.run_git(dir, &args).await?;
        if output.status.success() {
            return Ok(Some(trim_stdout_utf8(
                &output.stdout,
                "rev-parse --verify",
            )?));
        }
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        Err(self.command_failed(&args, &output))
    }

    async fn repo_has_any_commit(&self, repo: &Path) -> Result<bool, VcsError> {
        // A detached HEAD can be the only remaining reference to a commit.
        if self.resolve_commit_oid(repo, "HEAD").await?.is_some() {
            return Ok(true);
        }
        Ok(!self
            .run_git_checked(repo, ["rev-list", "--all", "--max-count=1"])
            .await?
            .stdout
            .is_empty())
    }

    pub(super) async fn resolve_base_ref_or_unborn(
        &self,
        dir: &Path,
        field: &'static str,
        reference: &str,
    ) -> Result<ResolvedBaseRef, VcsError> {
        match self.resolve_base_ref(dir, field, reference).await {
            Err(VcsError::RefNotFound { .. }) if !self.repo_has_any_commit(dir).await? => {
                Err(VcsError::UnbornRepository {
                    path: dir.to_owned(),
                })
            }
            other => other,
        }
    }

    pub(super) async fn resolve_child_base_ref(
        &self,
        dir: &Path,
        base: Option<&str>,
    ) -> Result<ResolvedBaseRef, VcsError> {
        if let Some(base) = base {
            return self
                .resolve_base_ref_or_unborn(dir, "base_ref_override", base)
                .await;
        }
        let Some(branch) = self.current_branch_name(dir).await? else {
            return self
                .resolve_base_ref_or_unborn(dir, "base_ref_override", "HEAD")
                .await;
        };
        let qualified = format!("{LOCAL_BRANCH_REF_PREFIX}{branch}");
        match self
            .resolve_base_ref_or_unborn(dir, "base_ref_override", &qualified)
            .await
        {
            Ok(resolved) => Ok(ResolvedBaseRef {
                recorded: branch,
                ..resolved
            }),
            Err(VcsError::RefNotFound { .. }) => Err(VcsError::RefNotFound { reference: branch }),
            Err(err) => Err(err),
        }
    }

    /// Resolves a user-supplied base reference in `source_dir` into a Git start point and a
    /// recorded baseline identifier for [`CreatedWorkspace::base_ref`].
    ///
    /// Local branches are qualified as `refs/heads/<branch>` for Git while keeping the readable
    /// branch name in `recorded`. Contextual revision expressions (`HEAD`, `@`, `~`/`^` offsets)
    /// are resolved to their concrete commit OID in `source_dir` so they do not drift inside the
    /// new worktree.
    pub(super) async fn resolve_base_ref(
        &self,
        source_dir: &Path,
        field: &'static str,
        reference: &str,
    ) -> Result<ResolvedBaseRef, VcsError> {
        validate_ref_syntax(field, reference)?;

        if is_contextual_revision(reference) {
            let commit_oid = self
                .resolve_commit_oid(source_dir, reference)
                .await?
                .ok_or_else(|| VcsError::RefNotFound {
                    reference: reference.to_owned(),
                })?;
            return Ok(ResolvedBaseRef {
                start_point: commit_oid.clone(),
                recorded: commit_oid,
            });
        }

        if !reference.starts_with("refs/")
            && self.local_branch_exists(source_dir, reference).await?
        {
            return Ok(ResolvedBaseRef {
                start_point: format!("{LOCAL_BRANCH_REF_PREFIX}{reference}"),
                recorded: reference.to_owned(),
            });
        }

        let commit_oid = self
            .resolve_commit_oid(source_dir, reference)
            .await?
            .ok_or_else(|| VcsError::RefNotFound {
                reference: reference.to_owned(),
            })?;

        let sym_output = self
            .run_git(
                source_dir,
                [
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--symbolic-full-name",
                    reference,
                ],
            )
            .await?;
        let is_named_ref = sym_output.status.success()
            && !trim_stdout_utf8(&sym_output.stdout, "rev-parse --symbolic-full-name")?.is_empty();

        if is_named_ref {
            Ok(ResolvedBaseRef {
                start_point: reference.to_owned(),
                recorded: reference.to_owned(),
            })
        } else {
            Ok(ResolvedBaseRef {
                start_point: commit_oid.clone(),
                recorded: commit_oid,
            })
        }
    }

    pub(super) async fn symbolic_ref_full(
        &self,
        dir: &Path,
        ref_name: &str,
    ) -> Result<Option<String>, VcsError> {
        let args = [
            OsString::from("symbolic-ref"),
            OsString::from("--quiet"),
            OsString::from(ref_name),
        ];
        let output = self.run_git(dir, &args).await?;
        if output.status.success() {
            let full_ref = trim_stdout_utf8(&output.stdout, "symbolic-ref")?;
            if full_ref.is_empty() {
                return Ok(None);
            }
            return Ok(Some(full_ref));
        }
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        Err(self.command_failed(&args, &output))
    }

    pub(super) async fn current_branch_name(&self, dir: &Path) -> Result<Option<String>, VcsError> {
        let Some(full_ref) = self.symbolic_ref_full(dir, "HEAD").await? else {
            return Ok(None);
        };
        Ok(full_ref
            .strip_prefix(LOCAL_BRANCH_REF_PREFIX)
            .map(str::to_owned))
    }

    pub(super) async fn list_worktrees_for_abs_repo(
        &self,
        abs_repo_root: &Path,
    ) -> Result<Vec<WorktreeInfo>, VcsError> {
        let output = self
            .run_git_checked(abs_repo_root, ["worktree", "list", "--porcelain", "-z"])
            .await?;
        let mut entries = parse_worktree_list_porcelain_z(&output.stdout)?;
        for entry in &mut entries {
            entry.path = normalize_path(&entry.path).await;
        }
        Ok(entries)
    }

    pub(super) async fn list_worktrees_impl(
        &self,
        repo_root: &Path,
    ) -> Result<Vec<WorktreeInfo>, VcsError> {
        let (abs_repo_root, _) = self.resolve_repo_and_common_dir(repo_root).await?;
        self.list_worktrees_for_abs_repo(&abs_repo_root).await
    }

    pub(super) async fn detect_default_base_ref_for_abs_repo(
        &self,
        abs_repo_root: &Path,
    ) -> Result<String, VcsError> {
        // 1. Prefer `refs/remotes/origin/HEAD` when configured on a cloned repository.
        if let Some(remote_full) = self
            .symbolic_ref_full(abs_repo_root, "refs/remotes/origin/HEAD")
            .await?
        {
            if let Some(short) = remote_full.strip_prefix(ORIGIN_REMOTE_REF_PREFIX)
                && self.local_branch_exists(abs_repo_root, short).await?
            {
                return Ok(short.to_owned());
            }
            if self
                .resolve_commit_oid(abs_repo_root, &remote_full)
                .await?
                .is_some()
            {
                let display_ref = remote_full
                    .strip_prefix(REMOTE_REF_PREFIX)
                    .unwrap_or(&remote_full);
                return Ok(display_ref.to_owned());
            }
        }

        // 2. Check conventional local default branches (`main`, then `master`).
        for candidate in FALLBACK_DEFAULT_BRANCHES {
            if self.local_branch_exists(abs_repo_root, candidate).await? {
                return Ok((*candidate).to_owned());
            }
        }

        // 3. Fall back to the repository's current symbolic branch (works for unborn repos and
        // custom default branches like `develop` or `trunk`).
        if let Some(current) = self.current_branch_name(abs_repo_root).await? {
            return Ok(current);
        }

        // 4. Finally, fall back to a detached HEAD commit OID if present.
        if let Some(head_oid) = self.resolve_commit_oid(abs_repo_root, "HEAD").await? {
            return Ok(head_oid);
        }

        Err(VcsError::RefNotFound {
            reference: "HEAD".to_owned(),
        })
    }

    pub(super) async fn detect_default_base_ref_impl(
        &self,
        repo_root: &Path,
    ) -> Result<String, VcsError> {
        let (abs_repo_root, _) = self.resolve_repo_and_common_dir(repo_root).await?;
        self.detect_default_base_ref_for_abs_repo(&abs_repo_root)
            .await
    }
}
