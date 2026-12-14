//! Serializes project mutations and annotation writes during workspace teardown.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use harn_protocol::{ProjectId, RpcErrorKind, RpcErrorObject, WorkspaceId};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// Coordinates project and annotation locks with in-flight removals.
#[derive(Default)]
pub(crate) struct WorkspaceGuards {
    project_locks: AsyncMutex<HashMap<ProjectId, Arc<AsyncMutex<()>>>>,
    removing_workspaces: Mutex<HashSet<WorkspaceId>>,
    annotation_locks: AsyncMutex<HashMap<WorkspaceId, Arc<AsyncMutex<()>>>>,
}

/// Holds exclusive access to a project's workspace lifecycle.
pub(super) struct ProjectLockGuard {
    project_id: ProjectId,
    _lock: OwnedMutexGuard<()>,
}

/// Non-blocking RAII guard marking a set of workspaces as actively undergoing teardown so
/// concurrent `thread.create` / `thread.send_message` calls cannot spawn new agent sessions inside
/// directories about to be removed.
pub(super) struct RemovingWorkspacesGuard<'a> {
    set: &'a Mutex<HashSet<WorkspaceId>>,
    ids: Vec<WorkspaceId>,
}

impl Drop for RemovingWorkspacesGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.set.lock().expect("removing workspaces mutex poisoned");
        for id in &self.ids {
            guard.remove(id);
        }
    }
}

impl WorkspaceGuards {
    /// Serializes lifecycle changes within a project.
    pub(super) async fn lock_project(&self, project_id: &ProjectId) -> ProjectLockGuard {
        let lock = {
            let mut map = self.project_locks.lock().await;
            Arc::clone(
                map.entry(project_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        ProjectLockGuard {
            project_id: project_id.clone(),
            _lock: lock.lock_owned().await,
        }
    }

    /// Retires a removed project's lock when no other caller is waiting on it.
    pub(super) async fn prune_project_lock(&self, guard: ProjectLockGuard) {
        let project_id = &guard.project_id;
        let mut map = self.project_locks.lock().await;
        // Count == 2 means only `map` and `guard` hold references; no waiter can observe removal.
        if map
            .get(project_id)
            .is_some_and(|arc| Arc::strong_count(arc) == 2)
        {
            map.remove(project_id);
        }
        drop(guard);
    }

    /// Marks workspaces for teardown while the project lock excludes overlapping removals.
    pub(super) fn guard_removing<'a>(
        &'a self,
        _project_lock: &'a ProjectLockGuard,
        ids: Vec<WorkspaceId>,
    ) -> RemovingWorkspacesGuard<'a> {
        {
            let mut guard = self
                .removing_workspaces
                .lock()
                .expect("removing workspaces mutex poisoned");
            for id in &ids {
                guard.insert(id.clone());
            }
        }
        RemovingWorkspacesGuard {
            set: &self.removing_workspaces,
            ids,
        }
    }

    /// Reports whether a launch must be cancelled for teardown.
    pub(crate) fn is_removing(&self, workspace_id: &WorkspaceId) -> bool {
        self.removing_workspaces
            .lock()
            .expect("removing workspaces mutex poisoned")
            .contains(workspace_id)
    }

    /// Checks that teardown has not started.
    ///
    /// # Errors
    ///
    /// Returns [`RpcErrorKind::InvalidStateTransition`] during removal.
    pub(crate) fn ensure_not_removing(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Result<(), RpcErrorObject> {
        if self.is_removing(workspace_id) {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                "workspace is currently being removed",
            ));
        }
        Ok(())
    }

    /// Serializes annotation changes before acquiring any thread locks.
    ///
    /// # Errors
    ///
    /// Rejects requests if removal started before the annotation lock was acquired.
    pub(crate) async fn lock_annotations_if_active(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Result<OwnedMutexGuard<()>, RpcErrorObject> {
        let lock = {
            let mut map = self.annotation_locks.lock().await;
            Arc::clone(
                map.entry(workspace_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        let guard = lock.lock_owned().await;
        self.ensure_not_removing(workspace_id)?;
        Ok(guard)
    }

    /// Retires unused annotation locks after workspace teardown.
    pub(super) async fn prune_annotation_locks(&self, workspace_ids: &[WorkspaceId]) {
        if workspace_ids.is_empty() {
            return;
        }
        let mut map = self.annotation_locks.lock().await;
        for workspace_id in workspace_ids {
            if map
                .get(workspace_id)
                .is_some_and(|arc| Arc::strong_count(arc) == 1)
            {
                map.remove(workspace_id);
            }
        }
    }
}
