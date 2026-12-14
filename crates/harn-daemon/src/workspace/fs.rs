//! Reads bounded workspace files and resolves diffs at validated checkout roots.

use std::io::ErrorKind;
use std::path::{Component, Path};

use harn_protocol::{DiffDetail, DiffScope, RpcErrorObject};
use harn_store::WorkspaceRecord;
use harn_vcs::{BINARY_SNIFF_BYTES, VcsDiffScope, WorkspaceDiff, WorkspaceVcs};
use tokio::fs;
use tokio::io::AsyncReadExt as _;

use super::map_vcs_error;

/// Maximum working-tree file byte size read into memory when anchoring or reconciling `new`-side
/// annotations (avoids loading multi-hundred-megabyte artifacts during `annotation.list`).
pub(crate) const MAX_WORKSPACE_TEXT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Result of reading a workspace-contained file for `new`-side anchoring or reconciliation.
pub(crate) enum WorkspaceFileContent {
    /// Contains decoded lines with their line endings removed.
    Text(Vec<String>),
    /// Indicates that no regular text file is available for anchoring.
    MissingOrBinary,
    /// Indicates that the file exceeds the bounded read limit.
    TooLarge,
}

/// Provides shared access to workspace checkout contents.
pub(crate) struct WorkspaceFs;

impl WorkspaceFs {
    /// Computes a diff rooted at the registered checkout.
    ///
    /// # Errors
    ///
    /// Returns the mapped VCS error if root validation or diff generation fails.
    pub(crate) async fn diff(
        vcs: &dyn WorkspaceVcs,
        workspace: &WorkspaceRecord,
        scope: DiffScope,
        detail: DiffDetail,
    ) -> Result<WorkspaceDiff, RpcErrorObject> {
        let path = Path::new(&workspace.path);
        vcs.ensure_workspace_root(path)
            .await
            .map_err(|err| map_vcs_error(&err))?;
        vcs.diff(path, vcs_diff_scope(workspace, scope), detail)
            .await
            .map_err(|err| map_vcs_error(&err))
    }

    /// Reads a regular text file beneath the canonical workspace root.
    ///
    /// # Errors
    ///
    /// Rejects escapes and Git internals as invalid parameters and reports other I/O
    /// failures as internal errors.
    pub(crate) async fn read_text_lines_contained(
        canonical_root: &Path,
        rel_path: &str,
    ) -> Result<WorkspaceFileContent, RpcErrorObject> {
        let candidate = canonical_root.join(rel_path);
        let canonical_file = match fs::canonicalize(&candidate).await {
            Ok(path) => path,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(WorkspaceFileContent::MissingOrBinary);
            }
            Err(err) => {
                return Err(RpcErrorObject::internal_error(format!(
                    "failed to resolve `{rel_path}`: {err}"
                )));
            }
        };

        if !canonical_file.starts_with(canonical_root) || canonical_file == canonical_root {
            return Err(RpcErrorObject::invalid_params(format!(
                "file_path `{rel_path}` escapes the workspace root"
            )));
        }
        let rel_canonical = canonical_file
            .strip_prefix(canonical_root)
            .expect("canonical_file confirmed to start with canonical_root");
        if rel_canonical
            .components()
            .any(|c| matches!(c, Component::Normal(seg) if seg == ".git"))
        {
            return Err(RpcErrorObject::invalid_params(format!(
                "file_path `{rel_path}` resolves into `.git` internals"
            )));
        }

        // Reject non-regular files (such as FIFOs or directories) BEFORE calling `File::open`, because
        // opening a FIFO without `O_NONBLOCK` can block indefinitely while holding the workspace lock.
        let pre_meta = match fs::metadata(&canonical_file).await {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(WorkspaceFileContent::MissingOrBinary);
            }
            Err(err) => {
                return Err(RpcErrorObject::internal_error(format!(
                    "failed to stat `{rel_path}`: {err}"
                )));
            }
        };
        if !pre_meta.is_file() {
            return Ok(WorkspaceFileContent::MissingOrBinary);
        }
        if pre_meta.len() > MAX_WORKSPACE_TEXT_FILE_BYTES {
            return Ok(WorkspaceFileContent::TooLarge);
        }

        let file = match fs::File::open(&canonical_file).await {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(WorkspaceFileContent::MissingOrBinary);
            }
            Err(err) => {
                return Err(RpcErrorObject::internal_error(format!(
                    "failed to open `{rel_path}`: {err}"
                )));
            }
        };
        let meta = file.metadata().await.map_err(|err| {
            RpcErrorObject::internal_error(format!("failed to stat `{rel_path}`: {err}"))
        })?;
        if !meta.is_file() {
            return Ok(WorkspaceFileContent::MissingOrBinary);
        }
        if meta.len() > MAX_WORKSPACE_TEXT_FILE_BYTES {
            return Ok(WorkspaceFileContent::TooLarge);
        }

        // Read strictly bounded via `take(limit + 1)` so concurrent file growth after `metadata()`
        // cannot trigger an unbounded allocation.
        let mut bytes = Vec::new();
        file.take(MAX_WORKSPACE_TEXT_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|err| {
                RpcErrorObject::internal_error(format!("failed to read `{rel_path}`: {err}"))
            })?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_WORKSPACE_TEXT_FILE_BYTES {
            return Ok(WorkspaceFileContent::TooLarge);
        }

        let sniff_len = bytes.len().min(BINARY_SNIFF_BYTES);
        if bytes[..sniff_len].contains(&0) {
            return Ok(WorkspaceFileContent::MissingOrBinary);
        }

        Ok(WorkspaceFileContent::Text(split_text_lines(&bytes)))
    }
}

fn vcs_diff_scope(workspace: &WorkspaceRecord, scope: DiffScope) -> VcsDiffScope {
    match scope {
        DiffScope::WorkingTree => VcsDiffScope::WorkingTree,
        _ => VcsDiffScope::AgainstBase {
            base_ref: workspace.base_ref.clone(),
        },
    }
}

/// Splits raw file bytes into UTF-8-lossy lines using the exact same newline convention as
/// `harn-vcs` (stripping trailing `\n` and optional `\r`).
fn split_text_lines(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    trimmed
        .split(|&byte| byte == b'\n')
        .map(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            String::from_utf8_lossy(line).into_owned()
        })
        .collect()
}
