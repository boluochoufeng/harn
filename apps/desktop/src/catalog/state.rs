//! Stages complete subscription snapshots and reduces ordered catalog changes.

use harn_protocol::{
    CatalogChangedNotification as Change, CatalogSnapshotNotification, FocusCounts, ModelInfo,
    Project, ProjectId, ProviderInstance, ProviderInstanceId, QuotaUpdatedNotification, Thread,
    ThreadId, ThreadModelChangedNotification, ThreadQueue, ThreadQueueChangedNotification,
    ThreadStatus, ThreadStatusChangedNotification, WorkerBatchChangedNotification, WorkerBatchId,
    WorkerBatchSummary, WorkerRunWorkspace, Workspace, WorkspaceId,
};
use std::collections::{HashMap, HashSet};

/// Holds the current global projection independently of selection and pending operations.
#[derive(Default, Debug)]
pub(crate) struct CatalogState {
    /// Preserves server project order.
    pub(crate) projects: Vec<Project>,
    /// Preserves catalog order for selection fallback.
    pub(crate) workspaces: Vec<Workspace>,
    /// Preserves catalog order for attention and tabs.
    pub(crate) threads: Vec<Thread>,
    /// Resolves account labels for thread metadata.
    pub(crate) provider_instances: Vec<ProviderInstance>,
    session_models: HashMap<ThreadId, ModelInfo>,
    focus_counts: FocusCounts,
    pub(super) queues: HashMap<ThreadId, ThreadQueue>,
    batch_generations: HashMap<ThreadId, HashMap<WorkerBatchId, u64>>,
    pub(super) worker_batches: HashMap<ThreadId, Vec<WorkerBatchSummary>>,
}

/// Describes the precise invalidation set of a change or full replacement.
#[derive(Default, Debug)]
pub(crate) struct CatalogRemovals {
    pub(super) projects: HashSet<ProjectId>,
    pub(super) workspaces: HashSet<WorkspaceId>,
    pub(crate) threads: HashSet<ThreadId>,
}

/// Represents the consumed subset of incremental projection messages.
#[derive(Debug)]
pub(crate) enum Update {
    /// Applies membership and metadata mutations in place.
    Catalog(Box<Change>),
    /// Updates a thread's attention state.
    Status(ThreadStatusChangedNotification),
    /// Tracks the selected model.
    Model(ThreadModelChangedNotification),
    /// Replaces an older queue revision.
    Queue(ThreadQueueChangedNotification),
    /// Replaces one batch belonging to a surviving parent.
    Batch(Box<WorkerBatchChangedNotification>),
    /// Updates aggregate attention counters.
    Focus(FocusCounts),
    /// Updates provider availability.
    Quota(QuotaUpdatedNotification),
}

#[derive(Default, Debug)]
enum ProjectionState {
    #[default]
    AwaitingSnapshot,
    Hydrating(Box<CatalogState>),
    AwaitingAck(Box<CatalogState>),
    Live,
    Resyncing(Box<CatalogState>),
}

/// Coordinates snapshot and subscription boundaries on the sole notification consumer.
#[derive(Default, Debug)]
pub(crate) struct Projection {
    phase: ProjectionState,
    acknowledged: bool,
}

impl Projection {
    /// Reports whether incremental pushes can be published immediately.
    pub(crate) fn live(&self) -> bool {
        matches!(self.phase, ProjectionState::Live)
    }

    /// Starts a fresh snapshot, reporting whether it replaces a live projection.
    pub(crate) fn start(
        &mut self,
        snapshot: CatalogSnapshotNotification,
    ) -> Result<bool, &'static str> {
        let mut focus_counts = FocusCounts::default();
        for thread in &snapshot.threads {
            match thread.status {
                ThreadStatus::NeedsDecision { .. } => focus_counts.needs_decision += 1,
                ThreadStatus::Ready => focus_counts.ready += 1,
                ThreadStatus::Error { .. } => focus_counts.error += 1,
                _ => {}
            }
        }
        let pending = Box::new(CatalogState {
            focus_counts,
            projects: snapshot.projects,
            workspaces: snapshot.workspaces,
            threads: snapshot.threads,
            provider_instances: snapshot.provider_instances,
            ..Default::default()
        });
        self.phase = match self.phase {
            // An immediate lag recovery can outrun the subscription task's wakeup.
            ProjectionState::AwaitingSnapshot | ProjectionState::AwaitingAck(_) => {
                ProjectionState::Hydrating(pending)
            }
            ProjectionState::Live | ProjectionState::Resyncing(_) => {
                ProjectionState::Resyncing(pending)
            }
            _ => return Err("Overlapping catalog snapshots"),
        };
        Ok(matches!(self.phase, ProjectionState::Resyncing(_)))
    }

    /// Forwards only changes outside an atomic snapshot.
    pub(crate) fn update(&mut self, update: Update) -> Result<Option<Update>, &'static str> {
        match &mut self.phase {
            ProjectionState::AwaitingSnapshot => Err("Update before catalog snapshot"),
            ProjectionState::Live => Ok(Some(update)),
            ProjectionState::Hydrating(state)
            | ProjectionState::Resyncing(state)
            | ProjectionState::AwaitingAck(state) => {
                state.apply(update);
                Ok(None)
            }
        }
    }

    /// Commits only if the initial snapshot has already ended.
    pub(crate) fn acknowledge(&mut self) -> Option<Box<CatalogState>> {
        self.acknowledged = true;
        match std::mem::replace(&mut self.phase, ProjectionState::Live) {
            ProjectionState::AwaitingAck(state) => Some(state),
            phase => {
                self.phase = phase;
                None
            }
        }
    }

    /// Completes a coordinated snapshot without exposing partial data.
    pub(crate) fn end(&mut self) -> Result<Option<Box<CatalogState>>, &'static str> {
        match std::mem::replace(&mut self.phase, ProjectionState::Live) {
            ProjectionState::Hydrating(state) if !self.acknowledged => {
                self.phase = ProjectionState::AwaitingAck(state);
                Ok(None)
            }
            ProjectionState::Hydrating(state) | ProjectionState::Resyncing(state) => {
                Ok(Some(state))
            }
            _ => Err("Unexpected projection snapshot end"),
        }
    }
}

fn upsert<T>(items: &mut Vec<T>, item: T, same: impl Fn(&T, &T) -> bool) {
    if let Some(slot) = items.iter_mut().find(|i| same(i, &item)) {
        *slot = item;
    } else {
        items.push(item);
    }
}

impl CatalogState {
    /// Returns snapshot-derived counts until the daemon publishes an aggregate update.
    pub(crate) fn focus_counts(&self) -> FocusCounts {
        self.focus_counts
    }

    /// Looks up the current workspace by stable identifier.
    pub(crate) fn workspace(&self, id: &WorkspaceId) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id == *id)
    }

    /// Resolves a thread against the current membership.
    pub(crate) fn thread(&self, id: &ThreadId) -> Option<&Thread> {
        self.threads.iter().find(|t| t.id == *id)
    }

    /// Resolves a configured account from the current snapshot.
    pub(crate) fn provider(&self, id: &ProviderInstanceId) -> Option<&ProviderInstance> {
        self.provider_instances.iter().find(|p| p.id == *id)
    }

    /// Returns the last accepted queue revision for a thread.
    pub(crate) fn queue(&self, id: &ThreadId) -> Option<&ThreadQueue> {
        self.queues.get(id)
    }

    /// Accepts only newer daemon revisions, including empty queues after a final removal.
    pub(crate) fn merge_queue(&mut self, id: ThreadId, queue: ThreadQueue) {
        if self.thread(&id).is_some() && self.queue(&id).is_none_or(|q| queue.revision > q.revision)
        {
            self.queues.insert(id, queue);
        }
    }

    /// Resolves one live dispatch belonging to its original parent.
    pub(crate) fn worker_batch(
        &self,
        parent: &ThreadId,
        id: &WorkerBatchId,
    ) -> Option<&WorkerBatchSummary> {
        self.worker_batches(parent)
            .iter()
            .find(|b| b.batch_id == *id)
    }

    /// Returns the local write generation for one batch within this projection.
    pub(crate) fn batch_gen(&self, parent: &ThreadId, id: &WorkerBatchId) -> u64 {
        self.batch_generations
            .get(parent)
            .and_then(|m| m.get(id))
            .copied()
            .unwrap_or_default()
    }

    /// Applies a response only if no push or newer merge has intervened.
    pub(crate) fn merge_worker_batch(
        &mut self,
        parent: &ThreadId,
        batch: WorkerBatchSummary,
        expected_gen: u64,
    ) -> bool {
        if batch.parent_thread_id != *parent
            || self.thread(parent).is_none()
            || self.batch_gen(parent, &batch.batch_id) != expected_gen
        {
            return false;
        }
        self.batch_generations
            .entry(parent.clone())
            .or_default()
            .insert(batch.batch_id.clone(), expected_gen + 1);
        upsert(
            self.worker_batches.entry(parent.clone()).or_default(),
            batch,
            |a, b| a.batch_id == b.batch_id,
        );
        true
    }

    /// Lists batches owned by the parent thread.
    pub(crate) fn worker_batches(&self, id: &ThreadId) -> &[WorkerBatchSummary] {
        self.worker_batches.get(id).map_or(&[], Vec::as_slice)
    }

    /// Returns the live session override separately from the immutable thread settings.
    pub(crate) fn session_model(&self, id: &ThreadId) -> Option<&ModelInfo> {
        self.session_models.get(id)
    }

    /// Computes invalidations across an atomic replacement.
    pub(crate) fn removed_by(&self, next: &Self) -> CatalogRemovals {
        let projects: HashSet<_> = next.projects.iter().map(|p| &p.id).collect();
        let workspaces: HashSet<_> = next.workspaces.iter().map(|w| &w.id).collect();
        let threads: HashSet<_> = next.threads.iter().map(|t| &t.id).collect();
        CatalogRemovals {
            projects: self
                .projects
                .iter()
                .filter(|p| !projects.contains(&p.id))
                .map(|p| p.id.clone())
                .collect(),
            workspaces: self
                .workspaces
                .iter()
                .filter(|w| !workspaces.contains(&w.id))
                .map(|w| w.id.clone())
                .collect(),
            threads: self
                .threads
                .iter()
                .filter(|t| !threads.contains(&t.id))
                .map(|t| t.id.clone())
                .collect(),
        }
    }

    /// Applies a single ordered push without changing unaffected rows.
    pub(crate) fn apply(&mut self, update: Update) -> CatalogRemovals {
        match update {
            Update::Catalog(change) => return self.change(*change),
            Update::Focus(counts) => self.focus_counts = counts,
            Update::Status(n) => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == n.thread_id) {
                    t.status = n.status
                }
            }
            Update::Model(n) => {
                if self.thread(&n.thread_id).is_some() {
                    if let Some(model) = n.model {
                        self.session_models.insert(n.thread_id, model);
                    } else {
                        self.session_models.remove(&n.thread_id);
                    }
                }
            }
            Update::Quota(n) => {
                if let Some(p) = self
                    .provider_instances
                    .iter_mut()
                    .find(|p| p.id == n.provider_instance_id)
                {
                    p.quota_availability = n.quota_availability;
                    p.quota_snapshot = n.quota_snapshot;
                    p.quota_updated_at_ms = n.updated_at_ms;
                }
            }
            Update::Queue(n) => self.merge_queue(n.thread_id, n.queue),
            Update::Batch(n) => {
                let gen_before = self.batch_gen(&n.parent_thread_id, &n.batch.batch_id);
                self.merge_worker_batch(&n.parent_thread_id, n.batch, gen_before);
            }
        }
        CatalogRemovals::default()
    }

    fn change(&mut self, change: Change) -> CatalogRemovals {
        let mut removed = CatalogRemovals::default();
        let mut detached_threads = HashSet::new();
        let mut detached_workspaces = HashSet::new();
        match change {
            Change::ProjectUpserted { project } => {
                upsert(&mut self.projects, project, |a, b| a.id == b.id)
            }
            Change::WorkspaceUpserted { workspace } => {
                upsert(&mut self.workspaces, workspace, |a, b| a.id == b.id)
            }
            Change::ThreadUpserted { thread } => {
                upsert(&mut self.threads, thread, |a, b| a.id == b.id)
            }
            Change::ProviderInstanceUpserted { instance } => {
                upsert(&mut self.provider_instances, instance, |a, b| a.id == b.id)
            }
            Change::ProviderInstanceRemoved { instance_id } => {
                self.provider_instances.retain(|p| p.id != instance_id)
            }
            Change::ProviderWorkerAccessUpdated {
                instance_id,
                allow_as_worker,
                updated_at_ms,
            } => {
                if let Some(p) = self
                    .provider_instances
                    .iter_mut()
                    .find(|p| p.id == instance_id)
                {
                    p.allow_as_worker = allow_as_worker;
                    p.updated_at_ms = updated_at_ms;
                }
            }
            Change::ProviderSystemPromptUpdated {
                instance_id,
                system_prompt_append,
                updated_at_ms,
            } => {
                if let Some(p) = self
                    .provider_instances
                    .iter_mut()
                    .find(|p| p.id == instance_id)
                {
                    p.system_prompt_append = system_prompt_append;
                    p.updated_at_ms = updated_at_ms;
                }
            }
            Change::ThreadHoldAutoWakeUpdated {
                thread_id,
                hold_auto_wake,
                updated_at_ms,
                ..
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.hold_auto_wake = hold_auto_wake;
                    t.updated_at_ms = updated_at_ms;
                }
            }
            Change::ThreadRemoved {
                thread_id,
                detached_child_ids,
                ..
            } => {
                detached_threads.extend(detached_child_ids);
                removed.threads.insert(thread_id);
            }
            Change::WorkspacesRemoved {
                removed_workspace_ids,
                detached_child_ids,
            } => {
                detached_workspaces.extend(detached_child_ids);
                removed.workspaces.extend(removed_workspace_ids);
            }
            Change::ProjectRemoved {
                project_id,
                removed_workspace_ids,
            } => {
                self.projects.retain(|p| p.id != project_id);
                removed.workspaces.extend(
                    self.workspaces
                        .iter()
                        .filter(|w| w.project_id == project_id)
                        .map(|w| w.id.clone()),
                );
                removed.workspaces.extend(removed_workspace_ids);
                removed.projects.insert(project_id);
            }
            _ => {}
        }
        if !removed.workspaces.is_empty() || !detached_workspaces.is_empty() {
            self.workspaces.retain_mut(|w| {
                if detached_workspaces.contains(&w.id)
                    || w.parent_workspace_id
                        .as_ref()
                        .is_some_and(|id| removed.workspaces.contains(id))
                {
                    w.parent_workspace_id = None;
                }
                !removed.workspaces.contains(&w.id)
            });
            removed.threads.extend(
                self.threads
                    .iter()
                    .filter(|t| removed.workspaces.contains(&t.workspace_id))
                    .map(|t| t.id.clone()),
            );
        }
        if !removed.threads.is_empty() || !removed.workspaces.is_empty() {
            self.threads.retain_mut(|t| {
                if detached_threads.contains(&t.id)
                    || t.parent_thread_id
                        .as_ref()
                        .is_some_and(|id| removed.threads.contains(id))
                {
                    t.parent_thread_id = None;
                }
                !removed.threads.contains(&t.id)
            });
            for id in &removed.threads {
                self.session_models.remove(id);
                self.queues.remove(id);
                self.worker_batches.remove(id);
                self.batch_generations.remove(id);
            }
            for batch in self.worker_batches.values_mut().flatten() {
                let mut changed = false;
                for run in &mut batch.runs {
                    if run
                        .worker_thread_id
                        .as_ref()
                        .is_some_and(|id| removed.threads.contains(id))
                    {
                        run.worker_thread_id = None;
                        changed = true;
                    }
                    if let WorkerRunWorkspace::Isolated { workspace_id, .. } = &mut run.workspace
                        && workspace_id
                            .as_ref()
                            .is_some_and(|id| removed.workspaces.contains(id))
                    {
                        *workspace_id = None;
                        changed = true;
                    }
                }
                // A pre-removal lookup must not reattach a deleted child or worktree.
                if changed {
                    *self
                        .batch_generations
                        .entry(batch.parent_thread_id.clone())
                        .or_default()
                        .entry(batch.batch_id.clone())
                        .or_default() += 1;
                }
            }
        }
        removed
    }
}
