//! Computes reviewed deletion scopes, operation conflicts and worker delivery blockers.

use super::{CatalogState, RemovalTarget as Target};
use harn_protocol::{
    ThreadId, WorkerDeliveryState as Delivery, WorkerRunStatus as Run, WorkerWakeMode, WorkspaceId,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Correlates RPC completions and removal locks independently of session identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct DaemonOpId(u64);

impl DaemonOpId {
    /// Allocates a fresh operation in submission order.
    pub(crate) fn next(&mut self) -> Self {
        self.0 += 1;
        *self
    }
}

/// Freezes reviewed names for differences even after removal.
#[derive(Debug, Clone)]
pub(crate) struct RemovalScope {
    target: Target,
    names: BTreeMap<WorkspaceId, String>,
    threads: BTreeSet<ThreadId>,
}

impl CatalogState {
    /// Resolves an existing deletable target against the committed catalog.
    pub(crate) fn scope(&self, target: Target) -> Option<RemovalScope> {
        let mut names = BTreeMap::new();
        let mut threads = BTreeSet::new();
        match &target {
            Target::Project(id) => {
                self.projects.iter().find(|p| p.id == *id)?;
                names.extend(
                    self.workspaces
                        .iter()
                        .filter(|w| w.project_id == *id)
                        .map(|w| (w.id.clone(), w.name.clone())),
                );
            }
            Target::Workspace(id) | Target::Subtree(id) => {
                let w = self.workspace(id)?;
                if self.is_root(w) {
                    return None;
                }
                names.insert(id.clone(), w.name.clone());
                if matches!(target, Target::Subtree(_)) {
                    for child in self.collect_descendant_workspaces(w) {
                        if self.is_root(child) {
                            return None;
                        }
                        names.insert(child.id.clone(), child.name.clone());
                    }
                }
            }
            Target::Thread(id) => {
                self.thread(id)?;
                threads.insert(id.clone());
            }
        }
        threads.extend(
            self.threads
                .iter()
                .filter(|t| names.contains_key(&t.workspace_id))
                .map(|t| t.id.clone()),
        );
        Some(RemovalScope {
            target,
            names,
            threads,
        })
    }
}

impl RemovalScope {
    /// Returns the reviewed workspace IDs in a deterministic order.
    pub(crate) fn ids(&self) -> Vec<WorkspaceId> {
        self.names.keys().cloned().collect()
    }

    /// Rechecks the reviewed scope and refreshes thread IDs for lock conflicts.
    pub(crate) fn revalidated(&self, catalog: &CatalogState, locks: &RemovalLocks) -> Option<Self> {
        if let Target::Thread(id) = &self.target
            && catalog.thread_deletion(id, Some(locks)).blocker.is_some()
        {
            return None;
        }
        catalog
            .scope(self.target.clone())
            .filter(|current| self.same_members(current))
    }

    /// Compares the target, child policy and reviewed workspace membership.
    pub(crate) fn same_members(&self, other: &Self) -> bool {
        self.target == other.target
            && self.names.keys().eq(other.names.keys())
            && (!matches!(self.target, Target::Thread(_)) || self.threads == other.threads)
    }

    /// Returns additions and removals for the daemon's submitted and actual ID sets.
    pub(crate) fn difference(
        &self,
        submitted: &[WorkspaceId],
        actual: &[WorkspaceId],
    ) -> (Vec<WorkspaceId>, Vec<(WorkspaceId, Option<&str>)>) {
        let left: BTreeSet<_> = submitted.iter().cloned().collect();
        let right: BTreeSet<_> = actual.iter().cloned().collect();
        (
            right.difference(&left).cloned().collect(),
            left.difference(&right)
                .map(|id| (id.clone(), self.names.get(id).map(String::as_str)))
                .collect(),
        )
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.target == other.target
            || !self.threads.is_disjoint(&other.threads)
            || self.names.keys().any(|id| other.names.contains_key(id))
    }
}

/// Keeps outstanding removals alive across snapshot replacements.
#[derive(Default, Debug)]
pub(crate) struct RemovalLocks(HashMap<DaemonOpId, RemovalScope>);
impl RemovalLocks {
    /// Checks pending removals before enabling a destructive control.
    pub(crate) fn conflicts(&self, scope: &RemovalScope) -> bool {
        self.0.values().any(|old| old.overlaps(scope))
    }

    /// Rejects an overlapping operation without disturbing previous locks.
    pub(crate) fn acquire(&mut self, id: DaemonOpId, scope: RemovalScope) -> bool {
        if self.0.contains_key(&id) || self.conflicts(&scope) {
            return false;
        }
        self.0.insert(id, scope);
        true
    }

    /// Releases only the completed operation.
    pub(crate) fn release(&mut self, id: DaemonOpId) {
        self.0.remove(&id);
    }
}

/// Identifies the first condition preventing thread deletion.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Blocker {
    /// The target conversation disappeared.
    MissingThread,
    /// The containing workspace disappeared.
    MissingWorkspace,
    /// The catalog cannot accept changes.
    Offline,
    /// An overlapping removal is outstanding.
    Locked,
    /// A turn or decision remains active.
    ActiveTurn,
    /// The thread has pending follow-ups.
    Queued,
    /// A dispatched worker is running.
    RunningChild,
    /// Delivery is in progress.
    Claimed,
    /// Automatic delivery is pending.
    Pending,
    /// Automatic delivery needs confirmation.
    Uncertain,
    /// The thread is executing an assignment.
    Assigned,
}

/// Summarizes consequences that must remain visible even for a blocked operation.
#[derive(Default, Debug)]
pub(crate) struct ThreadDeletion {
    /// Identifies the highest priority blocker, if any.
    pub(crate) blocker: Option<Blocker>,
    /// Counts all direct children losing a parent.
    pub(crate) detached: usize,
    /// Counts nested tabs promoted to top level.
    pub(crate) promoted: usize,
    /// Counts pending and uncertain deliveries, including manual wake.
    pub(crate) undelivered: usize,
}

impl CatalogState {
    /// Evaluates removal against live locks, or read-only mode when no session is available.
    pub(crate) fn thread_deletion(
        &self,
        id: &ThreadId,
        online: Option<&RemovalLocks>,
    ) -> ThreadDeletion {
        let mut result = ThreadDeletion::default();
        let Some(t) = self.thread(id) else {
            result.blocker = Some(Blocker::MissingThread);
            return result;
        };
        let workspace = self.workspace(&t.workspace_id);
        for child in self
            .threads
            .iter()
            .filter(|child| child.parent_thread_id.as_ref() == Some(id))
        {
            result.detached += 1;
            if child.workspace_id == t.workspace_id && child.role.is_worker() && !t.role.is_worker()
            {
                result.promoted += 1;
            }
        }
        let (mut running, mut claimed, mut pending, mut uncertain, mut assigned) =
            (false, false, false, false, false);
        for batch in self.worker_batches.values().flatten() {
            for run in &batch.runs {
                assigned |=
                    run.worker_thread_id.as_ref() == Some(id) && matches!(run.status, Run::Running);
                if batch.parent_thread_id != *id {
                    continue;
                }
                match &run.status {
                    Run::Running => running = true,
                    Run::Settled {
                        delivery: Delivery::Claimed { .. },
                        ..
                    } => claimed = true,
                    Run::Settled {
                        delivery:
                            delivery @ (Delivery::Pending | Delivery::UncertainDelivery { .. }),
                        ..
                    } => {
                        result.undelivered += 1;
                        if batch.wake_mode == WorkerWakeMode::Auto && !t.hold_auto_wake {
                            pending |= matches!(delivery, Delivery::Pending);
                            uncertain |= matches!(delivery, Delivery::UncertainDelivery { .. });
                        }
                    }
                    _ => {}
                }
            }
        }
        let locked = online.is_some_and(|locks| {
            locks.0.values().any(|scope| {
                scope.threads.contains(id)
                    || scope.names.contains_key(&t.workspace_id)
                    || matches!(&scope.target, Target::Project(p) if workspace.is_some_and(|w| w.project_id == *p))
            })
        });
        result.blocker = [
            (workspace.is_none(), Blocker::MissingWorkspace),
            (online.is_none(), Blocker::Offline),
            (locked, Blocker::Locked),
            (!t.status.is_launchable(), Blocker::ActiveTurn),
            (
                self.queues.get(id).is_some_and(|q| !q.items.is_empty()),
                Blocker::Queued,
            ),
            (running, Blocker::RunningChild),
            (claimed, Blocker::Claimed),
            (pending, Blocker::Pending),
            (uncertain, Blocker::Uncertain),
            (assigned, Blocker::Assigned),
        ]
        .into_iter()
        .find_map(|(blocked, reason)| blocked.then_some(reason));
        result
    }
}
