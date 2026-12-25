//! Reduces ordered daemon projections and derives workspace navigation and removal rules.

mod navigation;
mod removal;
mod state;
mod tree;

pub(crate) use navigation::{Attention, NavigationState};
pub(crate) use removal::{Blocker, DaemonOpId, RemovalLocks, RemovalScope};
pub(crate) use state::{CatalogState, Projection, Update};

/// Captures the target and child policy independently of the resulting member set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemovalTarget {
    /// Removes all registered workspaces of a project.
    Project(harn_protocol::ProjectId),
    /// Removes only a managed workspace.
    Workspace(harn_protocol::WorkspaceId),
    /// Includes all managed descendants.
    Subtree(harn_protocol::WorkspaceId),
    /// Deletes one conversation without deleting its children.
    Thread(harn_protocol::ThreadId),
}

#[cfg(test)]
mod tests;
