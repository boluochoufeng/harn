//! Plans workspace removal independently of storage and checkout operations.

use std::collections::HashMap;

use harn_protocol::{RpcErrorObject, WorkspaceChildPolicy, WorkspaceId};
use harn_store::WorkspaceRecord;

/// Separates catalog response order from child-before-parent teardown order.
pub(super) struct WorkspaceRemovalPlan {
    removed_workspace_ids: Vec<WorkspaceId>,
    removal_order: Vec<WorkspaceRecord>,
    detached_child_ids: Vec<WorkspaceId>,
    descendant_ids: Vec<WorkspaceId>,
}

impl WorkspaceRemovalPlan {
    /// Applies the child policy to a target and its breadth-first descendants.
    ///
    /// # Errors
    ///
    /// Rejects unsupported child policies.
    pub(super) fn for_workspace(
        target: WorkspaceRecord,
        descendants: Vec<WorkspaceRecord>,
        child_policy: WorkspaceChildPolicy,
    ) -> Result<Self, RpcErrorObject> {
        let descendant_ids = descendants.iter().map(|ws| ws.id.clone()).collect();
        let (removed, detached_child_ids) = match child_policy {
            WorkspaceChildPolicy::KeepChildren => {
                let detached = descendants
                    .into_iter()
                    .filter(|ws| ws.parent_workspace_id.as_ref() == Some(&target.id))
                    .map(|ws| ws.id)
                    .collect();
                (vec![target], detached)
            }
            WorkspaceChildPolicy::RemoveChildren => {
                let removed = std::iter::once(target).chain(descendants).collect();
                (removed, Vec::new())
            }
            _ => {
                return Err(RpcErrorObject::invalid_params(
                    "unsupported workspace child policy",
                ));
            }
        };
        Ok(Self {
            detached_child_ids,
            descendant_ids,
            ..Self::for_project(removed)
        })
    }

    /// Plans teardown of a forest in arbitrary catalog order.
    pub(super) fn for_project(workspaces: Vec<WorkspaceRecord>) -> Self {
        let removed_workspace_ids = workspaces.iter().map(|ws| ws.id.clone()).collect();
        let mut child_counts = HashMap::new();
        for parent in workspaces
            .iter()
            .filter_map(|ws| ws.parent_workspace_id.as_ref())
        {
            *child_counts.entry(parent.clone()).or_insert(0_usize) += 1;
        }
        let mut parents = HashMap::new();
        let mut removal_order = Vec::with_capacity(workspaces.len());
        for ws in workspaces {
            if child_counts.contains_key(&ws.id) {
                parents.insert(ws.id.clone(), ws);
            } else {
                removal_order.push(ws);
            }
        }

        // A parent joins the queue only after its last child. Cycles cannot requeue a node.
        let mut index = 0;
        while index < removal_order.len() {
            if let Some(parent) = &removal_order[index].parent_workspace_id {
                let count = child_counts
                    .get_mut(parent)
                    .expect("every parent edge was counted");
                *count -= 1;
                if *count == 0
                    && let Some(ws) = parents.remove(parent)
                {
                    removal_order.push(ws);
                }
            }
            index += 1;
        }
        // Corrupt cycles have no topological ordering. Include each remaining row once.
        removal_order.extend(parents.into_values());
        Self {
            removed_workspace_ids,
            removal_order,
            detached_child_ids: Vec::new(),
            descendant_ids: Vec::new(),
        }
    }

    /// Lists removed IDs in RPC and catalog notification order.
    pub(super) fn removed_workspace_ids(&self) -> &[WorkspaceId] {
        &self.removed_workspace_ids
    }

    /// Orders disk and row deletion with children before their parents.
    pub(super) fn removal_order(&self) -> &[WorkspaceRecord] {
        &self.removal_order
    }

    /// Lists direct children retained without their removed parent.
    pub(super) fn detached_child_ids(&self) -> &[WorkspaceId] {
        &self.detached_child_ids
    }

    /// Lists all descendants that prevent safe workspace removal.
    pub(super) fn descendant_ids(&self) -> &[WorkspaceId] {
        &self.descendant_ids
    }

    /// Selects only daemon-owned checkouts in teardown order.
    pub(super) fn managed_worktrees_leaf_first(&self) -> impl Iterator<Item = &WorkspaceRecord> {
        self.removal_order()
            .iter()
            .filter(|ws| ws.vcs_kind.is_managed_worktree())
    }
}

#[cfg(test)]
mod tests {
    use harn_protocol::{ProjectId, VcsKind};

    use super::*;

    fn record(name: &str, parent: Option<&str>, sort_order: i64) -> WorkspaceRecord {
        WorkspaceRecord {
            id: WorkspaceId::try_new(name).unwrap(),
            project_id: ProjectId::try_new("project").unwrap(),
            parent_workspace_id: parent.map(|id| WorkspaceId::try_new(id).unwrap()),
            name: name.to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: name.to_owned(),
            branch_or_change: name.to_owned(),
            base_ref: "main".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn child_policy_preserves_breadth_first_response_and_all_safe_mode_blockers() {
        let target = record("parent", None, 3);
        let child = record("child", Some("parent"), 1);
        let sibling = record("sibling", Some("parent"), 2);
        let leaf = record("leaf", Some("child"), 0);
        let descendants = vec![child.clone(), sibling.clone(), leaf.clone()];
        let keep = WorkspaceRemovalPlan::for_workspace(
            target.clone(),
            descendants.clone(),
            WorkspaceChildPolicy::KeepChildren,
        )
        .unwrap();
        assert_eq!(keep.removal_order(), std::slice::from_ref(&target));
        assert_eq!(
            keep.removed_workspace_ids(),
            std::slice::from_ref(&target.id)
        );
        assert_eq!(
            keep.detached_child_ids(),
            &[child.id.clone(), sibling.id.clone()]
        );
        assert_eq!(
            keep.descendant_ids(),
            &[child.id.clone(), sibling.id.clone(), leaf.id.clone()]
        );

        let remove = WorkspaceRemovalPlan::for_workspace(
            target.clone(),
            descendants,
            WorkspaceChildPolicy::RemoveChildren,
        )
        .unwrap();
        assert_eq!(
            remove.removed_workspace_ids(),
            &[target.id, child.id, sibling.id, leaf.id]
        );
        assert_eq!(remove.descendant_ids(), keep.descendant_ids());
        assert!(remove.detached_child_ids().is_empty());
        let order: Vec<_> = remove
            .removal_order()
            .iter()
            .map(|ws| ws.name.as_str())
            .collect();
        assert!(order.ends_with(&["child", "parent"]));
        assert!(order[..2].contains(&"leaf"));
    }

    #[test]
    fn project_orders_multiple_roots_by_edges_and_filters_unmanaged_checkouts() {
        let mut local = record("local", None, 2);
        local.vcs_kind = VcsKind::GitBranch;
        let plan = WorkspaceRemovalPlan::for_project(vec![
            record("middle", Some("root"), -5),
            local,
            record("root", None, 4),
            record("leaf", Some("middle"), 10),
            record("other", Some("local"), 15),
        ]);
        assert_eq!(
            plan.removed_workspace_ids()
                .iter()
                .map(WorkspaceId::as_str)
                .collect::<Vec<_>>(),
            ["middle", "local", "root", "leaf", "other"]
        );
        let order = plan.removal_order();
        for (index, ws) in order.iter().enumerate() {
            if let Some(parent) = &ws.parent_workspace_id {
                assert!(
                    order[index + 1..]
                        .iter()
                        .any(|candidate| &candidate.id == parent)
                );
            }
        }
        let managed: Vec<_> = plan
            .managed_worktrees_leaf_first()
            .map(|ws| ws.name.as_str())
            .collect();
        assert_eq!(managed, ["leaf", "other", "middle", "root"]);
    }

    #[test]
    fn cyclic_parent_edges_terminate_and_retain_every_row_once() {
        let plan = WorkspaceRemovalPlan::for_project(vec![
            record("first", Some("second"), 1),
            record("second", Some("first"), 2),
            record("leaf", Some("first"), 3),
        ]);
        let mut order: Vec<_> = plan
            .removal_order()
            .iter()
            .map(|ws| ws.name.as_str())
            .collect();
        assert_eq!(order[0], "leaf");
        order.sort_unstable();
        assert_eq!(order, ["first", "leaf", "second"]);
    }
}
