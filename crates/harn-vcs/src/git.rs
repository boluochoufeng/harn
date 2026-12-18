//! Git CLI-backed [`WorkspaceVcs`] implementation ([`GitVcs`]).

mod diff;
mod porcelain;
mod refs;
mod worktree;

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use harn_protocol::{
    DiffDetail, DiffFileStatus, RemoveMode, VcsSnapshotFacts, WorkspaceCreatePreflightResult,
};
use tokio::fs;
use tokio::process::Command;
use tokio::time;

use crate::bytes_to_pathbuf;
use crate::error::VcsError;
use crate::vcs::{
    BoxFuture, ChildWorktreeSpec, CreatedWorkspace, NewWorktreeSpec, VcsDiffScope, WorkspaceDiff,
    WorkspaceDirtyStatus, WorkspaceVcs, WorktreeInfo, WorktreePreflightTarget,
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

    fn current_branch<'a>(
        &'a self,
        workspace_path: &'a Path,
    ) -> BoxFuture<'a, Result<Option<String>, VcsError>> {
        Box::pin(async move {
            let root = self.resolve_toplevel(workspace_path).await?;
            self.current_branch_name(&root).await
        })
    }

    fn detect_default_base_ref<'a>(
        &'a self,
        repo_root: &'a Path,
    ) -> BoxFuture<'a, Result<String, VcsError>> {
        Box::pin(self.detect_default_base_ref_impl(repo_root))
    }

    fn preflight_worktree_create<'a>(
        &'a self,
        repo_root: &'a Path,
        target: WorktreePreflightTarget,
    ) -> BoxFuture<'a, Result<WorkspaceCreatePreflightResult, VcsError>> {
        Box::pin(self.preflight_worktree_create_impl(repo_root, target))
    }

    fn create_workspace<'a>(
        &'a self,
        repo_root: &'a Path,
        spec: NewWorktreeSpec,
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

    fn delete_local_branch_at_oid<'a>(
        &'a self,
        repo_root: &'a Path,
        branch_name: &'a str,
        expected_oid: &'a str,
    ) -> BoxFuture<'a, Result<(), VcsError>> {
        Box::pin(async move {
            self.validate_branch_name(repo_root, branch_name).await?;
            let reference = format!("{LOCAL_BRANCH_REF_PREFIX}{branch_name}");
            self.run_git_checked(repo_root, ["update-ref", "-d", &reference, expected_oid])
                .await?;
            Ok(())
        })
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
