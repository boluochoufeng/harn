//! `workspace.*` RPC method constants and DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::diff::{DiffDetail, DiffScope, FileDiff};
use crate::domain::{RemoveMode, VcsKind};
use crate::ids::{ProjectId, WorkspaceId};

/// JSON-RPC method name for listing persisted workspaces.
pub const METHOD_WORKSPACE_LIST: &str = "workspace.list";

/// JSON-RPC method name for provisioning a Git worktree or binding an existing local branch.
pub const METHOD_WORKSPACE_CREATE: &str = "workspace.create";

/// JSON-RPC method name for removing a workspace and optionally its descendant workspaces.
pub const METHOD_WORKSPACE_REMOVE: &str = "workspace.remove";

/// JSON-RPC method name for registering an existing local directory as a workspace.
pub const METHOD_WORKSPACE_REGISTER_LOCAL: &str = "workspace.register_local";

/// JSON-RPC method name for computing structured file diffs for a workspace.
pub const METHOD_WORKSPACE_DIFF: &str = "workspace.diff";

/// Persisted workspace metadata returned over RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Workspace {
    /// Unique workspace identifier.
    pub id: WorkspaceId,
    /// Owning project identifier.
    pub project_id: ProjectId,
    /// Optional parent workspace identifier for derived child worktrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_workspace_id: Option<WorkspaceId>,
    /// Display name shown in the workspace sidebar.
    pub name: String,
    /// Underlying VCS backing mode.
    pub vcs_kind: VcsKind,
    /// Canonical UTF-8 filesystem directory path.
    pub path: String,
    /// Checked-out branch name, change identifier, or local directory label.
    pub branch_or_change: String,
    /// Base revision reference used for diff comparisons.
    pub base_ref: String,
    /// Optional preview server port registered for this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_port: Option<u16>,
    /// Optional Linux `cgroups v2` memory limit in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_mb: Option<u32>,
    /// Explicit sidebar sort order within the owning project.
    pub sort_order: i64,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Parameters for `workspace.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceListParams {
    /// Optional owning project filter (`None` returns workspaces across all projects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

/// Result returned by `workspace.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceListResult {
    /// Registered workspaces ordered by project and sort order.
    pub workspaces: Vec<Workspace>,
}

/// Parameters for `workspace.register_local` (lightweight existing-directory registration).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceRegisterLocalParams {
    /// Owning project identifier.
    pub project_id: ProjectId,
    /// Existing local directory path to register as a workspace.
    pub path: String,
    /// Optional workspace display name (defaults to the directory basename).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Overrides the detected branch name, `"detached HEAD"` for a detached checkout,
    /// or `"local"` outside a Git working tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_or_change: Option<String>,
    /// Optional base ref (defaults to the owning project's `default_base_ref`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
}

/// Result returned by `workspace.register_local`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceRegisterLocalResult {
    /// Newly registered workspace record.
    pub workspace: Workspace,
}

/// Mode selecting how `workspace.create` provisions a linked worktree or binds a local branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkspaceCreateMode {
    /// Provisions an isolated linked Git worktree ([`VcsKind::GitWorktree`]) on a new local branch.
    NewWorktree {
        /// New local branch name to create in the linked worktree.
        branch_name: String,
        /// Optional starting reference (defaults to the parent workspace's active branch/`HEAD`
        /// when `parent_workspace_id` is set, otherwise the project's `default_base_ref`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_ref: Option<String>,
        /// Optional parent workspace identifier for deriving a child worktree.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_workspace_id: Option<WorkspaceId>,
    },
    /// Binds an existing local branch in place inside the repository's primary working tree
    /// ([`VcsKind::GitBranch`]) without creating a dedicated worktree directory.
    ExistingBranch {
        /// Existing local branch name to check out or bind in place.
        branch_name: String,
        /// Optional base reference recorded for future diffs (defaults to the project's
        /// `default_base_ref`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_ref: Option<String>,
    },
}

/// Parameters for `workspace.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceCreateParams {
    /// Owning project identifier.
    pub project_id: ProjectId,
    /// Optional sidebar display name (defaults to the created or bound branch name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Provisioning mode and Git branch/lineage specification.
    pub mode: WorkspaceCreateMode,
}

/// Result returned by `workspace.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceCreateResult {
    /// Newly provisioned or bound workspace record.
    pub workspace: Workspace,
}

/// Policy governing descendant workspaces when removing a parent workspace via `workspace.remove`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkspaceChildPolicy {
    /// Keep descendant workspaces intact and detach direct children (`parent_workspace_id = None`).
    #[default]
    KeepChildren,
    /// Remove the target workspace together with its entire descendant subtree.
    RemoveChildren,
}

/// Parameters for `workspace.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceRemoveParams {
    /// Identifier of the workspace to remove.
    pub workspace_id: WorkspaceId,
    /// Safety policy governing uncommitted changes and child workspaces (defaults to [`RemoveMode::Safe`]).
    #[serde(default)]
    pub remove_mode: RemoveMode,
    /// Policy governing descendant workspaces (defaults to [`WorkspaceChildPolicy::KeepChildren`]).
    #[serde(default)]
    pub child_policy: WorkspaceChildPolicy,
}

/// Result returned by `workspace.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceRemoveResult {
    /// Identifiers of all removed workspaces (the target workspace followed by any removed descendants).
    pub removed_workspace_ids: Vec<WorkspaceId>,
    /// Identifiers of direct child workspaces detached (`parent_workspace_id = None`) under
    /// [`WorkspaceChildPolicy::KeepChildren`].
    pub detached_child_ids: Vec<WorkspaceId>,
}

/// Parameters for `workspace.diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceDiffParams {
    /// Target workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Comparison scope (defaults to [`DiffScope::WorkingTree`]).
    #[serde(default)]
    pub scope: DiffScope,
    /// Requested diff payload detail (defaults to [`DiffDetail::Full`]).
    #[serde(default)]
    pub detail: DiffDetail,
}

/// Result returned by `workspace.diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkspaceDiffResult {
    /// Target workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Comparison scope used to compute this diff.
    pub scope: DiffScope,
    /// Detail level carried by this diff payload (`full` includes hunks; `summary` omits hunks).
    pub detail: DiffDetail,
    /// Baseline reference recorded on the workspace (used when `scope` is [`DiffScope::AgainstBase`]).
    pub base_ref: String,
    /// Structured per-file diffs ordered deterministically by display path.
    pub files: Vec<FileDiff>,
    /// Total counted added lines (lower bound when `is_truncated` is `true`).
    pub total_additions: u32,
    /// Total counted deleted lines (lower bound when `is_truncated` is `true`).
    pub total_deletions: u32,
    /// `true` when one or more files or hunks were omitted to stay within diff size budgets.
    pub is_truncated: bool,
}
