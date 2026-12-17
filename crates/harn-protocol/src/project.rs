//! `project.*` RPC method constants and DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::domain::RemoveMode;
use crate::ids::{EnvironmentId, ProjectId, WorkspaceId};
use crate::workspace::Workspace;

/// JSON-RPC method name for listing registered projects.
pub const METHOD_PROJECT_LIST: &str = "project.list";

/// JSON-RPC method name for atomically adding an existing folder and its root workspace.
/// Directories inside the daemon worktree area are excluded.
pub const METHOD_PROJECT_ADD: &str = "project.add";

/// JSON-RPC method name for removing a registered project and its managed linked worktrees.
pub const METHOD_PROJECT_REMOVE: &str = "project.remove";

/// Registered repository or folder project metadata returned over RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Project {
    /// Unique project identifier.
    pub id: ProjectId,
    /// Owning execution environment identifier.
    pub environment_id: EnvironmentId,
    /// Human-readable project display name.
    pub name: String,
    /// Canonical UTF-8 root directory path.
    pub root_path: String,
    /// Identifies the unique project folder workspace.
    pub root_workspace_id: WorkspaceId,
    /// Default base branch or revision reference (for example, `"main"`).
    pub default_base_ref: String,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Parameters for `project.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectListParams {
    /// Optional environment filter (`None` lists projects across all environments).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<EnvironmentId>,
}

/// Result returned by `project.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectListResult {
    /// Registered projects in deterministic order.
    pub projects: Vec<Project>,
}

/// Parameters for `project.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectAddParams {
    /// Existing local filesystem directory path for the project root.
    pub root_path: String,
    /// Optional display name (defaults to the root directory basename).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional default base reference (auto-detected via Git when omitted, falling back to `"main"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_base_ref: Option<String>,
}

/// Result returned by `project.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectAddResult {
    /// Newly registered project record.
    pub project: Project,
    /// Root workspace created atomically with the project.
    pub workspace: Workspace,
}

/// Parameters for `project.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectRemoveParams {
    /// Identifier of the project to remove.
    pub project_id: ProjectId,
    /// Safety policy governing dirty, locked or submodule-bearing linked worktrees owned by the project (defaults to [`RemoveMode::Safe`]).
    #[serde(default)]
    pub remove_mode: RemoveMode,
    /// Snapshot of all project workspaces including the root, checked even in force mode.
    pub expected_workspace_ids: Vec<WorkspaceId>,
}

/// Result returned by `project.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectRemoveResult {
    /// Identifier of the removed project.
    pub project_id: ProjectId,
    /// Identifiers of workspaces removed along with the project.
    pub removed_workspace_ids: Vec<WorkspaceId>,
}
