//! Git CLI-backed [`WorkspaceVcs`] implementation ([`GitVcs`]).

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use harn_protocol::{
    DiffDetail, DiffFileStatus, RemoveMode, VcsHeadRef, VcsKind, VcsSnapshotFacts,
};
use tokio::fs;
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time;

use crate::diff::{
    DiffBudget, RawNumstatOutcome, UntrackedFilePayload, count_untracked_file_lines,
    format_diff_stat, load_untracked_file, parse_numstat_z, parse_raw_numstat_z,
    parse_unified_diff, summarize_untracked_payload, synthesize_untracked_payload,
};
use crate::error::VcsError;
use crate::porcelain::{
    bytes_to_pathbuf, parse_status_porcelain_v1_z, parse_worktree_list_porcelain_z,
};
use crate::vcs::{
    BoxFuture, ChildWorktreeSpec, CreatedWorkspace, VcsDiffScope, WorkspaceCreateSpec,
    WorkspaceDiff, WorkspaceDirtyStatus, WorkspaceVcs, WorktreeBranch, WorktreeInfo,
};

/// Default execution timeout applied to each `git` subprocess invocation.
pub const DEFAULT_GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum UTF-8 byte length (including trailing `"..."` when truncated) preserved from a failing
/// `git` subprocess stderr payload.
const MAX_STDERR_BYTES: usize = 4_096;

/// Suffix appended when truncating oversized stderr diagnostics.
const STDERR_TRUNCATION_SUFFIX: &str = "...";

/// Complete repository-local environment variable set from `git rev-parse --local-env-vars`,
/// stripped before running `git -C <dir>` so inherited hook or shell overrides cannot redirect
/// repository operations while preserving ordinary user/global Git configuration.
const ISOLATED_GIT_ENV_VARS: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

/// Prefix used for local branch references under `refs/heads/`.
const LOCAL_BRANCH_REF_PREFIX: &str = "refs/heads/";

/// Prefix used for remote-tracking branch references under `refs/remotes/`.
const REMOTE_REF_PREFIX: &str = "refs/remotes/";

/// Prefix used for `origin` remote-tracking branches under `refs/remotes/origin/`.
const ORIGIN_REMOTE_REF_PREFIX: &str = "refs/remotes/origin/";

/// Standard fallback default branch candidates probed in priority order when `origin/HEAD` is absent.
const FALLBACK_DEFAULT_BRANCHES: &[&str] = &["main", "master"];

/// Git exit status emitted when a repository probe fails because the directory is not a Git repo.
const GIT_EXIT_FATAL: i32 = 128;

/// Maximum number of untracked files inspected concurrently during [`GitVcs::diff_impl`]
/// (bounds open file descriptors and peak buffered bytes while hiding filesystem latency).
const MAX_CONCURRENT_UNTRACKED_SCANS: usize = 16;

/// Resolved starting commit reference and recorded baseline name for a new or attached workspace.
struct ResolvedBaseRef {
    /// Unambiguous ref or commit OID passed to Git when creating the branch.
    start_point: String,
    /// Baseline name or commit OID recorded in [`CreatedWorkspace::base_ref`].
    recorded: String,
}

/// Git CLI-backed implementation of [`WorkspaceVcs`].
///
/// Requires **Git >= 2.36** on the host for NUL-delimited `git worktree list --porcelain -z`
/// (lossless path separation and full `locked`/`prunable` annotations). Subprocess timeouts drop
/// and terminate the direct `git` child via `kill_on_drop`; detached hook subprocesses spawned by
/// Git may require process-group sandboxing (`harn-sandbox`).
#[derive(Debug, Clone)]
pub struct GitVcs {
    git_binary: PathBuf,
    command_timeout: Duration,
}

impl Default for GitVcs {
    fn default() -> Self {
        Self::new()
    }
}

impl GitVcs {
    /// Creates a [`GitVcs`] using `"git"` from `PATH` and [`DEFAULT_GIT_COMMAND_TIMEOUT`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            git_binary: PathBuf::from("git"),
            command_timeout: DEFAULT_GIT_COMMAND_TIMEOUT,
        }
    }

    /// Creates a [`GitVcs`] using an explicit `git` executable path.
    #[must_use]
    pub fn with_git_binary(git_binary: impl Into<PathBuf>) -> Self {
        Self {
            git_binary: git_binary.into(),
            command_timeout: DEFAULT_GIT_COMMAND_TIMEOUT,
        }
    }

    /// Overrides the per-command subprocess timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// Returns the configured `git` executable path.
    #[must_use]
    pub fn git_binary(&self) -> &Path {
        &self.git_binary
    }

    /// Returns the configured per-command subprocess timeout.
    #[must_use]
    pub const fn command_timeout(&self) -> Duration {
        self.command_timeout
    }

    async fn run_git<I, S>(&self, dir: &Path, args: I) -> Result<Output, VcsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let owned_args: Vec<OsString> = args
            .into_iter()
            .map(|s| s.as_ref().to_os_string())
            .collect();

        let mut cmd = Command::new(&self.git_binary);
        cmd.arg("-C").arg(dir);
        cmd.args(&owned_args);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        // Disable interactive prompts so daemon operations never hang waiting on a TTY.
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        for var in ISOLATED_GIT_ENV_VARS {
            cmd.env_remove(var);
        }
        // Terminate the direct `git` process if the timeout expires or the caller drops the future.
        cmd.kill_on_drop(true);

        let child = cmd.spawn().map_err(|source| VcsError::ProcessIo {
            program: self.git_binary.display().to_string(),
            source,
        })?;

        match time::timeout(self.command_timeout, child.wait_with_output()).await {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(source)) => Err(VcsError::ProcessIo {
                program: self.git_binary.display().to_string(),
                source,
            }),
            Err(_) => Err(VcsError::CommandTimedOut {
                program: self.git_binary.display().to_string(),
                args: format_args(&owned_args),
                timeout_secs: self.command_timeout.as_secs(),
            }),
        }
    }

    async fn run_git_checked<I, S>(&self, dir: &Path, args: I) -> Result<Output, VcsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let owned_args: Vec<OsString> = args
            .into_iter()
            .map(|s| s.as_ref().to_os_string())
            .collect();
        let output = self.run_git(dir, &owned_args).await?;
        if output.status.success() {
            return Ok(output);
        }

        Err(self.command_failed(&owned_args, &output))
    }

    fn command_failed(&self, args: &[OsString], output: &Output) -> VcsError {
        VcsError::CommandFailed {
            program: self.git_binary.display().to_string(),
            args: format_args(args),
            exit_code: output.status.code(),
            stderr: format_stderr(&output.stderr),
        }
    }

    /// Validates that `dir` exists and belongs to a Git repository, returning both the canonical
    /// absolute directory path and its canonical common `.git` directory path.
    async fn resolve_repo_and_common_dir(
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

    async fn resolve_toplevel_for_abs_dir(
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

    async fn resolve_toplevel(&self, dir: &Path) -> Result<PathBuf, VcsError> {
        let abs_dir = canonicalize_existing_dir(dir).await?;
        self.resolve_toplevel_for_abs_dir(dir, &abs_dir).await
    }

    async fn validate_branch_name(&self, repo_root: &Path, branch: &str) -> Result<(), VcsError> {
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

    async fn local_branch_exists(&self, repo_root: &Path, branch: &str) -> Result<bool, VcsError> {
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

    async fn resolve_commit_oid(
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

    /// Resolves a user-supplied base reference in `source_dir` into a Git start point and a
    /// recorded baseline identifier for [`CreatedWorkspace::base_ref`].
    ///
    /// Local branches are qualified as `refs/heads/<branch>` for Git while keeping the readable
    /// branch name in `recorded`. Contextual revision expressions (`HEAD`, `@`, `~`/`^` offsets)
    /// are resolved to their concrete commit OID in `source_dir` so they do not drift inside the
    /// new worktree.
    async fn resolve_base_ref(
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

    async fn symbolic_ref_full(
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

    async fn current_branch_name(&self, dir: &Path) -> Result<Option<String>, VcsError> {
        let Some(full_ref) = self.symbolic_ref_full(dir, "HEAD").await? else {
            return Ok(None);
        };
        Ok(full_ref
            .strip_prefix(LOCAL_BRANCH_REF_PREFIX)
            .map(str::to_owned))
    }

    async fn list_worktrees_for_abs_repo(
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

    async fn list_worktrees_impl(&self, repo_root: &Path) -> Result<Vec<WorktreeInfo>, VcsError> {
        let (abs_repo_root, _) = self.resolve_repo_and_common_dir(repo_root).await?;
        self.list_worktrees_for_abs_repo(&abs_repo_root).await
    }

    async fn detect_default_base_ref_for_abs_repo(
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

    async fn detect_default_base_ref_impl(&self, repo_root: &Path) -> Result<String, VcsError> {
        let (abs_repo_root, _) = self.resolve_repo_and_common_dir(repo_root).await?;
        self.detect_default_base_ref_for_abs_repo(&abs_repo_root)
            .await
    }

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

    async fn create_workspace_impl(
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

    async fn create_child_workspace_impl(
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

    async fn inspect_dirty_for_toplevel(
        &self,
        abs_ws: &Path,
    ) -> Result<WorkspaceDirtyStatus, VcsError> {
        let output = self
            .run_git_checked(
                abs_ws,
                [
                    "--no-optional-locks",
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                    "-z",
                ],
            )
            .await?;
        parse_status_porcelain_v1_z(&output.stdout)
    }

    async fn inspect_dirty_impl(
        &self,
        workspace_path: &Path,
    ) -> Result<WorkspaceDirtyStatus, VcsError> {
        let abs_ws = self.resolve_toplevel(workspace_path).await?;
        self.inspect_dirty_for_toplevel(&abs_ws).await
    }

    async fn empty_tree_oid(&self, abs_ws: &Path) -> Result<String, VcsError> {
        // `hash-object -t tree --stdin` with null stdin is 100% read-only (no `-w`) and works for
        // both SHA-1 and SHA-256 repositories across Unix and Windows.
        let output = self
            .run_git_checked(abs_ws, ["hash-object", "-t", "tree", "--stdin"])
            .await?;
        trim_stdout_utf8(&output.stdout, "hash-object -t tree --stdin")
    }

    async fn run_full_unified_diff(
        &self,
        abs_ws: &Path,
        diff_base: &str,
    ) -> Result<std::process::Output, VcsError> {
        self.run_git_checked(
            abs_ws,
            [
                OsStr::new("--no-optional-locks"),
                OsStr::new("-c"),
                OsStr::new("core.quotePath=false"),
                OsStr::new("-c"),
                OsStr::new("diff.renames=true"),
                OsStr::new("-c"),
                OsStr::new("diff.autoRefreshIndex=false"),
                OsStr::new("diff"),
                OsStr::new("--no-ext-diff"),
                OsStr::new("--no-textconv"),
                OsStr::new("--no-color"),
                OsStr::new("--src-prefix=a/"),
                OsStr::new("--dst-prefix=b/"),
                OsStr::new("--ignore-submodules=none"),
                OsStr::new("--submodule=short"),
                OsStr::new("-M"),
                OsStr::new("-U3"),
                OsStr::new(diff_base),
                OsStr::new("--"),
            ],
        )
        .await
    }

    async fn resolve_diff_base_oid(
        &self,
        abs_ws: &Path,
        scope: &VcsDiffScope,
    ) -> Result<String, VcsError> {
        match scope {
            VcsDiffScope::WorkingTree => {
                if let Some(head_oid) = self.resolve_commit_oid(abs_ws, "HEAD").await? {
                    Ok(head_oid)
                } else {
                    self.empty_tree_oid(abs_ws).await
                }
            }
            VcsDiffScope::AgainstBase { base_ref } => {
                validate_ref_syntax("base_ref", base_ref)?;
                let base_oid = if !base_ref.starts_with("refs/")
                    && self.local_branch_exists(abs_ws, base_ref).await?
                {
                    let qualified = format!("{LOCAL_BRANCH_REF_PREFIX}{base_ref}");
                    self.resolve_commit_oid(abs_ws, &qualified).await?
                } else {
                    self.resolve_commit_oid(abs_ws, base_ref).await?
                };

                let Some(base_oid) = base_oid else {
                    // On an unborn repository whose symbolic branch matches `base_ref` (whether
                    // short `"main"` or qualified `"refs/heads/main"`), diff against the empty tree.
                    let normalized_base = base_ref
                        .strip_prefix(LOCAL_BRANCH_REF_PREFIX)
                        .unwrap_or(base_ref);
                    if self.resolve_commit_oid(abs_ws, "HEAD").await?.is_none()
                        && self.current_branch_name(abs_ws).await?.as_deref()
                            == Some(normalized_base)
                    {
                        return self.empty_tree_oid(abs_ws).await;
                    }
                    return Err(VcsError::RefNotFound {
                        reference: base_ref.clone(),
                    });
                };

                let Some(head_oid) = self.resolve_commit_oid(abs_ws, "HEAD").await? else {
                    return Ok(base_oid);
                };

                let args = [
                    OsString::from("merge-base"),
                    OsString::from(&base_oid),
                    OsString::from(&head_oid),
                ];
                let output = self.run_git(abs_ws, &args).await?;
                if output.status.success() {
                    return trim_stdout_utf8(&output.stdout, "merge-base");
                }
                // Exit code 1 means `base_ref` and `HEAD` share no common ancestor (orphan branch /
                // unrelated histories); fall back to direct tree comparison against `base_oid`.
                if output.status.code() == Some(1) {
                    return Ok(base_oid);
                }
                Err(self.command_failed(&args, &output))
            }
        }
    }

    async fn list_untracked_raw_paths(&self, abs_ws: &Path) -> Result<Vec<Vec<u8>>, VcsError> {
        let output = self
            .run_git_checked(
                abs_ws,
                [
                    "--no-optional-locks",
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                ],
            )
            .await?;
        Ok(output
            .stdout
            .split(|&byte| byte == 0)
            .filter(|slice| !slice.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }

    async fn diff_impl(
        &self,
        workspace_path: &Path,
        scope: VcsDiffScope,
        detail: DiffDetail,
    ) -> Result<WorkspaceDiff, VcsError> {
        let (abs_ws, diff_base) = match &scope {
            VcsDiffScope::WorkingTree => {
                let abs_dir = canonicalize_existing_dir(workspace_path).await?;
                // Run toplevel and `HEAD` resolution together; check `toplevel_res` first so
                // non-repo / bare-repo errors stay deterministic instead of racing with `HEAD`.
                let (toplevel_res, head_res) = tokio::join!(
                    self.resolve_toplevel_for_abs_dir(workspace_path, &abs_dir),
                    self.resolve_commit_oid(&abs_dir, "HEAD"),
                );
                let abs_ws = toplevel_res?;
                let diff_base = match head_res? {
                    Some(head_oid) => head_oid,
                    None => self.empty_tree_oid(&abs_ws).await?,
                };
                (abs_ws, diff_base)
            }
            VcsDiffScope::AgainstBase { .. } => {
                let abs_ws = self.resolve_toplevel(workspace_path).await?;
                let diff_base = self.resolve_diff_base_oid(&abs_ws, &scope).await?;
                (abs_ws, diff_base)
            }
        };

        let budget = DiffBudget::default();
        let is_summary = matches!(detail, DiffDetail::Summary);

        let diff_fut = async {
            if is_summary {
                self.run_git_checked(
                    &abs_ws,
                    [
                        OsStr::new("--no-optional-locks"),
                        OsStr::new("-c"),
                        OsStr::new("core.quotePath=false"),
                        OsStr::new("-c"),
                        OsStr::new("diff.renames=true"),
                        OsStr::new("-c"),
                        OsStr::new("diff.autoRefreshIndex=false"),
                        OsStr::new("diff"),
                        OsStr::new("--no-ext-diff"),
                        OsStr::new("--no-textconv"),
                        OsStr::new("--ignore-submodules=none"),
                        OsStr::new("--submodule=short"),
                        OsStr::new("--raw"),
                        OsStr::new("--numstat"),
                        OsStr::new("-z"),
                        OsStr::new("-M"),
                        OsStr::new(&diff_base),
                        OsStr::new("--"),
                    ],
                )
                .await
            } else {
                self.run_full_unified_diff(&abs_ws, &diff_base).await
            }
        };

        let (diff_output, untracked) =
            tokio::try_join!(diff_fut, self.list_untracked_raw_paths(&abs_ws))?;

        let mut parsed = if is_summary {
            match parse_raw_numstat_z(&diff_output.stdout, budget)? {
                RawNumstatOutcome::Summary(parsed) => parsed,
                RawNumstatOutcome::NeedsFullFallback => {
                    let full_output = self.run_full_unified_diff(&abs_ws, &diff_base).await?;
                    let mut parsed = parse_unified_diff(&full_output.stdout, budget)?;
                    for file in &mut parsed.files {
                        file.hunks.clear();
                        file.is_truncated = false;
                    }
                    parsed.total_hunk_bytes = 0;
                    parsed
                }
            }
        } else {
            parse_unified_diff(&diff_output.stdout, budget)?
        };

        let candidates: Vec<Vec<u8>> = untracked
            .into_iter()
            .filter(|raw_path| !parsed.seen_new_raw_paths.contains(raw_path))
            .collect();

        let mut cursor = 0usize;
        while cursor < candidates.len() {
            let remaining_slots = budget.files.saturating_sub(parsed.files.len());
            if remaining_slots == 0 {
                parsed.is_truncated = true;
                break;
            }

            let batch_len = remaining_slots.min(MAX_CONCURRENT_UNTRACKED_SCANS);
            let end = (cursor + batch_len).min(candidates.len());
            let batch = &candidates[cursor..end];
            cursor = end;

            let mut tasks = JoinSet::new();
            for (idx, raw_path) in batch.iter().enumerate() {
                let ws = abs_ws.clone();
                let path = raw_path.clone();
                tasks.spawn(async move {
                    let res = load_untracked_file(&ws, &path, budget.file_bytes).await;
                    (idx, res)
                });
            }

            let mut ordered: Vec<Option<UntrackedFilePayload>> =
                std::iter::repeat_with(|| None).take(batch.len()).collect();
            while let Some(joined) = tasks.join_next().await {
                let (idx, res) = joined.map_err(|err| VcsError::ProcessIo {
                    program: "untracked_scan_task".to_owned(),
                    source: std::io::Error::other(err),
                })?;
                ordered[idx] = res?;
            }

            for payload in ordered.into_iter().flatten() {
                if is_summary {
                    let file = summarize_untracked_payload(payload);
                    parsed.total_additions = parsed.total_additions.saturating_add(file.additions);
                    if file.is_truncated {
                        parsed.is_truncated = true;
                    }
                    parsed.files.push(file);
                } else {
                    let remaining_bytes =
                        budget.total_bytes.saturating_sub(parsed.total_hunk_bytes);
                    let synth = synthesize_untracked_payload(payload, remaining_bytes, budget);
                    parsed.total_additions =
                        parsed.total_additions.saturating_add(synth.file.additions);
                    parsed.total_hunk_bytes =
                        parsed.total_hunk_bytes.saturating_add(synth.hunk_bytes);
                    if synth.file.is_truncated {
                        parsed.is_truncated = true;
                    }
                    parsed.files.push(synth.file);
                }
            }
        }

        parsed.files.sort_by(|a, b| {
            a.display_path()
                .cmp(b.display_path())
                .then_with(|| status_sort_rank(a.status).cmp(&status_sort_rank(b.status)))
        });

        Ok(WorkspaceDiff {
            files: parsed.files,
            total_additions: parsed.total_additions,
            total_deletions: parsed.total_deletions,
            is_truncated: parsed.is_truncated,
        })
    }

    async fn snapshot_facts_impl(
        &self,
        workspace_path: &Path,
        base_ref: &str,
    ) -> Result<VcsSnapshotFacts, VcsError> {
        let abs_ws = self.resolve_toplevel(workspace_path).await?;
        let diff_base = self
            .resolve_diff_base_oid(
                &abs_ws,
                &VcsDiffScope::AgainstBase {
                    base_ref: base_ref.to_owned(),
                },
            )
            .await?;

        let head_oid = self.resolve_commit_oid(&abs_ws, "HEAD").await?;
        let head = if let Some(name) = self.current_branch_name(&abs_ws).await? {
            VcsHeadRef::Branch {
                name,
                commit: head_oid,
            }
        } else {
            let commit = head_oid.ok_or_else(|| VcsError::RefNotFound {
                reference: "HEAD".to_owned(),
            })?;
            VcsHeadRef::Detached { commit }
        };

        let dirty_files = self.inspect_dirty_for_toplevel(&abs_ws).await?.dirty_files;

        let numstat_output = self
            .run_git_checked(
                &abs_ws,
                [
                    OsStr::new("--no-optional-locks"),
                    OsStr::new("-c"),
                    OsStr::new("core.quotePath=false"),
                    OsStr::new("-c"),
                    OsStr::new("diff.renames=true"),
                    OsStr::new("-c"),
                    OsStr::new("diff.autoRefreshIndex=false"),
                    OsStr::new("diff"),
                    OsStr::new("--no-ext-diff"),
                    OsStr::new("--no-textconv"),
                    OsStr::new("--ignore-submodules=none"),
                    OsStr::new("--submodule=short"),
                    OsStr::new("--numstat"),
                    OsStr::new("-z"),
                    OsStr::new("-M"),
                    OsStr::new(&diff_base),
                    OsStr::new("--"),
                ],
            )
            .await?;
        let numstat_entries = parse_numstat_z(&numstat_output.stdout)?;

        let mut seen_raw_paths: HashSet<Vec<u8>> = HashSet::new();
        let mut modified_files = Vec::with_capacity(numstat_entries.len());
        let mut total_additions: u32 = 0;
        let mut total_deletions: u32 = 0;

        for entry in numstat_entries {
            total_additions = total_additions.saturating_add(entry.additions);
            total_deletions = total_deletions.saturating_add(entry.deletions);
            if seen_raw_paths.insert(entry.raw_path) {
                modified_files.push(entry.display_path);
            }
        }

        let untracked = self.list_untracked_raw_paths(&abs_ws).await?;
        for raw_path in untracked {
            let Some(lines) = count_untracked_file_lines(&abs_ws, &raw_path).await? else {
                continue;
            };
            total_additions = total_additions.saturating_add(lines);
            if seen_raw_paths.insert(raw_path.clone()) {
                modified_files.push(String::from_utf8_lossy(&raw_path).into_owned());
            }
        }

        modified_files.sort();
        let diff_stat = format_diff_stat(modified_files.len(), total_additions, total_deletions);

        Ok(VcsSnapshotFacts {
            head,
            base_ref: base_ref.to_owned(),
            dirty_files,
            diff_stat,
            modified_files,
        })
    }

    async fn remove_workspace_impl(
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

impl WorkspaceVcs for GitVcs {
    fn ensure_workspace_root<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> BoxFuture<'a, Result<(), VcsError>> {
        Box::pin(async move {
            let abs_dir = canonicalize_existing_dir(workspace_path).await?;
            let toplevel = self
                .resolve_toplevel_for_abs_dir(workspace_path, &abs_dir)
                .await?;
            if toplevel != abs_dir {
                return Err(VcsError::NotARepository {
                    path: workspace_path.to_path_buf(),
                });
            }
            Ok(())
        })
    }

    fn list_worktrees<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> BoxFuture<'a, Result<Vec<WorktreeInfo>, VcsError>> {
        Box::pin(self.list_worktrees_impl(repo_root))
    }

    fn detect_default_base_ref<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> BoxFuture<'a, Result<String, VcsError>> {
        Box::pin(self.detect_default_base_ref_impl(repo_root))
    }

    fn create_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: WorkspaceCreateSpec,
    ) -> BoxFuture<'a, Result<CreatedWorkspace, VcsError>> {
        Box::pin(self.create_workspace_impl(repo_root, spec))
    }

    fn create_child_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: ChildWorktreeSpec,
    ) -> BoxFuture<'a, Result<CreatedWorkspace, VcsError>> {
        Box::pin(self.create_child_workspace_impl(repo_root, spec))
    }

    fn inspect_dirty<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> BoxFuture<'a, Result<WorkspaceDirtyStatus, VcsError>> {
        Box::pin(self.inspect_dirty_impl(workspace_path))
    }

    fn diff<'a>(
        &'a self,
        workspace_path: &'a Path,
        scope: VcsDiffScope,
        detail: DiffDetail,
    ) -> BoxFuture<'a, Result<WorkspaceDiff, VcsError>> {
        Box::pin(self.diff_impl(workspace_path, scope, detail))
    }

    fn snapshot_facts<'a>(
        &'a self,
        workspace_path: &'a Path,
        base_ref: &'a str,
    ) -> BoxFuture<'a, Result<VcsSnapshotFacts, VcsError>> {
        Box::pin(self.snapshot_facts_impl(workspace_path, base_ref))
    }

    fn remove_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        workspace_path: &'a Path,
        mode: RemoveMode,
    ) -> BoxFuture<'a, Result<(), VcsError>> {
        Box::pin(self.remove_workspace_impl(repo_root, workspace_path, mode))
    }
}

async fn canonicalize_existing_dir(path: &Path) -> Result<PathBuf, VcsError> {
    match fs::metadata(path).await {
        Ok(meta) if meta.is_dir() => {
            fs::canonicalize(path)
                .await
                .map_err(|source| VcsError::ProcessIo {
                    program: "fs::canonicalize".to_owned(),
                    source,
                })
        }
        Ok(_) => Err(VcsError::NotARepository {
            path: path.to_path_buf(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => Err(VcsError::NotARepository {
            path: path.to_path_buf(),
        }),
        Err(source) => Err(VcsError::ProcessIo {
            program: "fs::metadata".to_owned(),
            source,
        }),
    }
}

/// Resolves a relative path against an already-canonicalized absolute `abs_repo_root` so host
/// filesystem checks and `git -C <abs_repo_root>` operate on the exact same directory.
fn resolve_against_abs_repo(abs_repo_root: &Path, path: PathBuf) -> PathBuf {
    if path.as_os_str().is_empty() || path.is_absolute() {
        path
    } else {
        abs_repo_root.join(path)
    }
}

/// Canonicalizes `path` when it exists, or canonicalizes the deepest existing ancestor and
/// re-attaches trailing segments so comparisons remain stable across symlinked temp roots.
async fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path).await {
        return canonical;
    }

    let mut suffix = Vec::new();
    let mut cursor = path;
    while let Some(name) = cursor.file_name() {
        suffix.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(canonical_parent) = fs::canonicalize(parent).await {
            let mut out = canonical_parent;
            for segment in suffix.into_iter().rev() {
                out.push(segment);
            }
            return out;
        }
        cursor = parent;
    }

    path.to_path_buf()
}

/// Returns `true` for worktree-relative or offset revision expressions (`HEAD`, `@`, `~`, `^`,
/// `@{`, `:`) that must be pinned to a concrete commit OID before creating a separate worktree.
fn is_contextual_revision(reference: &str) -> bool {
    reference == "HEAD"
        || reference == "@"
        || reference.contains(['~', '^', ':'])
        || reference.contains("@{")
}

fn validate_ref_syntax(field: &'static str, value: &str) -> Result<(), VcsError> {
    if value.is_empty() || value.trim().is_empty() {
        return Err(VcsError::InvalidInput {
            field,
            reason: "must not be empty".to_owned(),
        });
    }
    if value != value.trim() {
        return Err(VcsError::InvalidInput {
            field,
            reason: "must not have leading or trailing whitespace".to_owned(),
        });
    }
    if value.starts_with('-') {
        return Err(VcsError::InvalidInput {
            field,
            reason: "must not start with `-`".to_owned(),
        });
    }
    if value.chars().any(char::is_control) {
        return Err(VcsError::InvalidInput {
            field,
            reason: "must not contain control characters".to_owned(),
        });
    }
    Ok(())
}

/// Strips a single trailing line terminator from Git path stdout without disturbing embedded CR/LF
/// or arbitrary Unix path bytes.
fn trim_stdout_path(stdout: &[u8]) -> PathBuf {
    let trimmed = stdout.strip_suffix(b"\n").unwrap_or(stdout);
    #[cfg(windows)]
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    bytes_to_pathbuf(trimmed)
}

fn trim_stdout_utf8(stdout: &[u8], command: &'static str) -> Result<String, VcsError> {
    let text = std::str::from_utf8(stdout).map_err(|err| VcsError::ParseOutput {
        command,
        reason: format!("stdout is not valid utf-8: {err}"),
    })?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

fn format_args(args: &[OsString]) -> String {
    args.iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_stderr(stderr: &[u8]) -> String {
    let lossy = String::from_utf8_lossy(stderr);
    let trimmed = lossy.trim();
    if trimmed.len() <= MAX_STDERR_BYTES {
        return trimmed.to_owned();
    }
    // Reserve room for `STDERR_TRUNCATION_SUFFIX` and cut on a UTF-8 character boundary.
    let mut end = MAX_STDERR_BYTES.saturating_sub(STDERR_TRUNCATION_SUFFIX.len());
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{STDERR_TRUNCATION_SUFFIX}", &trimmed[..end])
}

fn status_sort_rank(status: DiffFileStatus) -> u8 {
    match status {
        DiffFileStatus::Deleted => 0,
        DiffFileStatus::Renamed => 1,
        DiffFileStatus::Modified => 2,
        DiffFileStatus::Added => 3,
        _ => 4,
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<GitVcs>();
};
