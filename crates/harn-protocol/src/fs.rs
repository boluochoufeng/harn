//! Read-only host filesystem directory browsing (`fs.*`) RPC method constants and DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// JSON-RPC method name for listing subdirectories of a directory on the `harnd` host.
pub const METHOD_FS_LIST_DIR: &str = "fs.list_dir";

/// Parameters for `fs.list_dir`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FsListDirParams {
    /// Optional directory path to list (`None` or blank defaults to the host `$HOME` directory;
    /// leading `~` / `~/` expands against `$HOME`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Whether to include dot-prefixed hidden directories (defaults to `false`).
    #[serde(default)]
    pub show_hidden: bool,
}

/// Single subdirectory entry returned by `fs.list_dir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FsDirEntry {
    /// UTF-8 directory basename.
    pub name: String,
    /// Absolute UTF-8 filesystem path of the subdirectory.
    pub path: String,
    /// `true` when this directory contains a `.git` directory or gitdir file.
    pub is_git_repo: bool,
}

/// Result returned by `fs.list_dir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FsListDirResult {
    /// Canonical UTF-8 path of the listed directory.
    pub current_path: String,
    /// Canonical UTF-8 path of the parent directory (`None` at filesystem root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    /// `true` when `current_path` itself contains a `.git` directory or gitdir file.
    pub is_git_repo: bool,
    /// Deterministically sorted immediate subdirectories inside `current_path`.
    pub entries: Vec<FsDirEntry>,
    /// `true` when the directory contains more subdirectories than the per-response cap.
    pub truncated: bool,
}
