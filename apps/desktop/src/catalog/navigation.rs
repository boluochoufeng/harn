//! Derives attention order and preserves selection independently per workspace.

use super::{CatalogState, state::CatalogRemovals};
use harn_protocol::{ProjectId, Thread, ThreadId, ThreadRole, ThreadStatus, WorkspaceId};
use std::collections::{HashMap, HashSet};

/// Distinguishes actionable work from activity and idle conversations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attention {
    /// Requires a user decision.
    NeedsDecision,
    /// Reports a failed turn.
    Error,
    /// Has an active turn.
    Running,
    /// Has unread results.
    Ready,
    /// Has no pending activity.
    Idle,
}

impl From<&ThreadStatus> for Attention {
    fn from(s: &ThreadStatus) -> Self {
        match s {
            ThreadStatus::NeedsDecision { .. } => Self::NeedsDecision,
            ThreadStatus::Error { .. } => Self::Error,
            ThreadStatus::Running { .. } => Self::Running,
            ThreadStatus::Ready => Self::Ready,
            _ => Self::Idle,
        }
    }
}

impl CatalogState {
    /// Prioritizes active work over unread results in the sidebar.
    pub(crate) fn attention(&self, id: &WorkspaceId) -> Attention {
        self.threads
            .iter()
            .filter(|t| t.workspace_id == *id)
            .map(|t| Attention::from(&t.status))
            .min_by_key(|a| match a {
                Attention::NeedsDecision => 0,
                Attention::Error => 1,
                Attention::Running => 2,
                Attention::Ready => 3,
                Attention::Idle => 4,
            })
            .unwrap_or(Attention::Idle)
    }

    /// Preserves catalog order within each palette priority.
    pub(crate) fn palette_threads(&self) -> Vec<&Thread> {
        let mut threads: Vec<_> = self.threads.iter().collect();
        threads.sort_by_key(|t| match Attention::from(&t.status) {
            Attention::NeedsDecision => 0,
            Attention::Error => 1,
            Attention::Ready => 2,
            Attention::Running => 3,
            Attention::Idle => 4,
        });
        threads
    }

    /// Cycles actionable threads exclusively, wrapping to the first candidate.
    pub(crate) fn next_attention(&self, current: Option<&ThreadId>) -> Option<&Thread> {
        let candidates: Vec<_> = self
            .palette_threads()
            .into_iter()
            .filter(|t| {
                matches!(
                    Attention::from(&t.status),
                    Attention::NeedsDecision | Attention::Error | Attention::Ready
                )
            })
            .collect();
        let index = candidates
            .iter()
            .position(|t| Some(&t.id) == current)
            .map_or(0, |i| i + 1);
        candidates
            .get(index)
            .or_else(|| candidates.first())
            .copied()
    }
}

#[derive(Default, Debug)]
/// Retains selection and a single explicit jump origin across catalog replacements.
pub(crate) struct NavigationState {
    /// Identifies the workspace shown in the stage.
    pub(crate) active_workspace: Option<WorkspaceId>,
    new_drafts: HashSet<WorkspaceId>,
    active_thread_by_workspace: HashMap<WorkspaceId, ThreadId>,
    jump_origin: Option<(WorkspaceId, Option<ThreadId>)>,
    /// Holds only projects explicitly collapsed by the user.
    pub(crate) collapsed_projects: HashSet<ProjectId>,
}

impl NavigationState {
    /// Returns the remembered tab for the visible workspace.
    pub(crate) fn active_thread(&self) -> Option<&ThreadId> {
        self.active_thread_by_workspace
            .get(self.active_workspace.as_ref()?)
    }

    /// Prioritizes the preserved return destination during history recovery.
    pub(crate) fn jump_thread(&self) -> Option<&ThreadId> {
        self.jump_origin.as_ref()?.1.as_ref()
    }

    /// Pins a new draft across catalog insertions until an explicit tab selection.
    pub(crate) fn new_thread(&mut self, workspace: WorkspaceId) {
        self.active_thread_by_workspace.remove(&workspace);
        self.new_drafts.insert(workspace.clone());
        self.active_workspace = Some(workspace);
    }

    /// Restores a remembered tab or prioritizes a decision, then a user conversation.
    pub(crate) fn select_workspace(&mut self, c: &CatalogState, id: &WorkspaceId) {
        if c.workspace(id).is_none() {
            return;
        }
        self.active_workspace = Some(id.clone());
        if self.active_thread().is_none() && !self.new_drafts.contains(id) {
            let local = c.threads.iter().filter(|t| t.workspace_id == *id);
            if let Some(t) = local.min_by_key(|t| match t.status {
                ThreadStatus::NeedsDecision { .. } => 0,
                _ if t.role == ThreadRole::User => 1,
                _ => 2,
            }) {
                self.select_thread(t);
            } else {
                self.new_thread(id.clone());
            }
        }
    }

    /// Changes the active tab without overwriting jump history.
    pub(crate) fn select_thread(&mut self, t: &Thread) {
        self.new_drafts.remove(&t.workspace_id);
        self.active_workspace = Some(t.workspace_id.clone());
        self.active_thread_by_workspace
            .insert(t.workspace_id.clone(), t.id.clone());
    }

    /// Records the current location only for a distinct explicit jump.
    pub(crate) fn jump(&mut self, t: &Thread) {
        if self.active_thread() != Some(&t.id) {
            self.jump_origin = self
                .active_workspace
                .clone()
                .map(|w| (w, self.active_thread().cloned()));
            self.select_thread(t);
        }
    }

    /// Shows the return control only away from a surviving origin.
    pub(crate) fn can_return(&self) -> bool {
        self.jump_origin.as_ref().is_some_and(|(w, t)| {
            Some(w) != self.active_workspace.as_ref() || t.as_ref() != self.active_thread()
        })
    }

    /// Consumes a valid distinct origin.
    pub(crate) fn jump_back(&mut self, c: &CatalogState) {
        if let Some((w, t)) = &self.jump_origin
            && (Some(w) != self.active_workspace.as_ref() || t.as_ref() != self.active_thread())
        {
            if let Some(thread) = t.as_ref().and_then(|id| c.thread(id)) {
                self.select_thread(thread);
            } else {
                self.new_thread(w.clone());
            }
            self.jump_origin = None;
        }
    }

    /// Prunes stale references and chooses a deterministic fallback only when necessary.
    pub(crate) fn reconcile(
        &mut self,
        c: &CatalogState,
        removed: &CatalogRemovals,
        preferred: Option<&ProjectId>,
    ) {
        let lost_thread = self
            .active_thread()
            .is_some_and(|t| removed.threads.contains(t));
        self.new_drafts.retain(|w| c.workspace(w).is_some());
        self.collapsed_projects
            .retain(|id| !removed.projects.contains(id));
        self.active_thread_by_workspace
            .retain(|w, t| !removed.workspaces.contains(w) && !removed.threads.contains(t));
        if self.jump_origin.as_ref().is_some_and(|(w, t)| {
            removed.workspaces.contains(w)
                || t.as_ref().is_some_and(|t| removed.threads.contains(t))
        }) {
            self.jump_origin = None;
        }
        if let Some(id) = self.active_workspace.clone()
            && c.workspace(&id).is_some()
        {
            if lost_thread {
                if let Some(t) = c
                    .threads
                    .iter()
                    .filter(|t| t.workspace_id == id)
                    .min_by_key(|t| t.role != ThreadRole::User)
                {
                    self.select_thread(t);
                } else {
                    self.new_thread(id);
                }
            } else if self.active_thread().is_none() {
                self.select_workspace(c, &id);
            }
            return;
        }
        if self.active_workspace.is_none()
            && let Some(t) = c.threads.iter().find(|t| {
                matches!(t.status, ThreadStatus::NeedsDecision { .. })
                    && c.workspace(&t.workspace_id).is_some()
            })
        {
            self.select_thread(t);
            return;
        }
        self.active_workspace = None;
        if let Some(w) = c
            .workspaces
            .iter()
            .find(|w| Some(&w.project_id) == preferred)
            .or_else(|| c.workspaces.first())
        {
            self.select_workspace(c, &w.id);
        }
    }
}
