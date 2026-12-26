//! Orders workspaces and thread tabs without mutating server order.

use super::CatalogState;
use harn_protocol::{ProjectId, Thread, ThreadRole, Workspace, WorkspaceId};
use std::collections::{HashMap, HashSet, VecDeque};

impl CatalogState {
    /// Traverses sorted roots first (with the project root pinned first), then any parent cycles.
    pub(crate) fn tree(&self, project: &ProjectId) -> Vec<(&Workspace, usize)> {
        let mut sorted: Vec<_> = self
            .workspaces
            .iter()
            .filter(|w| w.project_id == *project)
            .collect();
        sorted.sort_by_key(|w| (!self.is_root(w), w.sort_order, w.created_at_ms, &w.id));
        let ids: HashSet<_> = sorted.iter().map(|w| &w.id).collect();
        let mut children = HashMap::new();
        let mut roots = Vec::new();
        for &w in &sorted {
            if !self.is_root(w)
                && let Some(parent) = &w.parent_workspace_id
                && *parent != w.id
                && ids.contains(parent)
            {
                children.entry(parent).or_insert_with(Vec::new).push(w);
            } else {
                roots.push(w);
            }
        }
        let mut visited = HashSet::new();
        let mut rows = Vec::new();
        for root in roots.into_iter().chain(sorted) {
            let mut stack = vec![(root, 0)];
            while let Some((w, depth)) = stack.pop() {
                if !visited.insert(&w.id) {
                    continue;
                }
                rows.push((w, depth));
                if let Some(list) = children.get(&w.id) {
                    stack.extend(list.iter().rev().map(|&child| (child, depth + 1)));
                }
            }
        }
        rows
    }

    /// Recognizes protected roots even when worktrees have no parent pointer.
    pub(crate) fn is_root(&self, w: &Workspace) -> bool {
        w.vcs_kind.is_project_folder()
            || self
                .projects
                .iter()
                .any(|p| p.id == w.project_id && p.root_workspace_id == w.id)
    }

    /// Resolves the project's root workspace, falling back to a root-kind checkout in the project.
    pub(crate) fn root_workspace(&self, project: &ProjectId) -> Option<&Workspace> {
        let proj = self.projects.iter().find(|p| p.id == *project)?;
        self.workspace(&proj.root_workspace_id).or_else(|| {
            self.workspaces
                .iter()
                .find(|w| w.project_id == *project && w.vcs_kind.is_project_folder())
        })
    }

    /// Derives the sidebar label from the workspace's own name, falling back to its branch.
    pub(crate) fn title<'a>(&'a self, w: &'a Workspace) -> &'a str {
        let name = w.name.trim();
        if name.is_empty() {
            &w.branch_or_change
        } else {
            name
        }
    }

    /// Nests only workers whose user parent appears in the same tab strip.
    pub(crate) fn tabs(&self, id: &WorkspaceId) -> Vec<(&Thread, bool)> {
        let local = self.threads.iter().filter(|t| t.workspace_id == *id);
        let parents: HashSet<_> = local
            .clone()
            .filter(|t| t.role == ThreadRole::User)
            .map(|t| &t.id)
            .collect();
        let mut children = HashMap::new();
        let mut roots = Vec::new();
        for t in local {
            if t.role.is_worker()
                && let Some(parent) = &t.parent_thread_id
                && parents.contains(parent)
            {
                children.entry(parent).or_insert_with(Vec::new).push(t);
            } else {
                roots.push(t);
            }
        }
        let mut rows = Vec::new();
        for t in roots {
            rows.push((t, false));
            if let Some(list) = children.remove(&t.id) {
                rows.extend(list.into_iter().map(|child| (child, true)));
            }
        }
        rows
    }

    /// Collects the removal subtree breadth first, excluding the root.
    pub(crate) fn collect_descendant_workspaces(&self, root: &Workspace) -> Vec<&Workspace> {
        let mut children = HashMap::new();
        for w in &self.workspaces {
            if w.project_id == root.project_id
                && let Some(parent) = &w.parent_workspace_id
            {
                children.entry(parent).or_insert_with(Vec::new).push(w);
            }
        }
        let mut queue = VecDeque::from([&root.id]);
        let mut seen = HashSet::from([&root.id]);
        let mut descendants = Vec::new();
        while let Some(id) = queue.pop_front() {
            for child in children.remove(id).into_iter().flatten() {
                if seen.insert(&child.id) {
                    descendants.push(child);
                    queue.push_back(&child.id);
                }
            }
        }
        descendants
    }
}
