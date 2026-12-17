//! Injects write failures before a transaction reaches the real Turso writer.

use std::collections::HashMap;
use std::sync::Arc;

use harn_protocol::{
    AnnotationId, AnnotationStatus, AutoWakeHold, EnvironmentId, EventKind, EventSeq, FocusCounts,
    ProjectId, ProviderInstanceId, ThreadId, ThreadQueue, ThreadStatus, TurnId, WorkerAccess,
    WorkerBatchId, WorkerBatchSummary, WorkerCancelReason, WorkspaceId,
};
use harn_store::{
    AnnotationPatch, AnnotationRecord, BoxFuture, EnvironmentRecord, NewAnnotation, NewEvent,
    NewProject, NewProviderInstance, NewThread, NewWorkerBatch, NewWorkspace, ProjectRecord,
    ProviderInstanceRecord, ReconciledBoot, Store, StoreError, StoredEvent, StoredWorkspaceEvent,
    ThreadRecord, ThreadTransitionCommit, TursoStore, WorkerDispatch, WorkspaceRecord,
};

/// Selects the write boundary exercised by one daemon instance.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Fault {
    Append(EventKind),
    UsageDelta(u64),
    Completion,
    Outage,
    RequireDecisionCompletion,
    /// Projects worker children into the removal fixture's separate checkout.
    SeparateWorkerCheckout,
}

/// Forwards reads and unaffected writes to the Turso store.
#[derive(Debug)]
pub(super) struct FaultInjectingStore {
    /// Remains available for inspection after daemon shutdown.
    pub(super) inner: Arc<TursoStore>,
    /// Determines which writes are intercepted.
    pub(super) fault: Fault,
}

macro_rules! delegate {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $result:ty;)*) => {
        $(fn $name(&self, $($arg: $ty),*) -> BoxFuture<'_, Result<$result, StoreError>> {
            self.inner.$name($($arg),*)
        })*
    };
}

impl Store for FaultInjectingStore {
    fn append_event(&self, event: NewEvent) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        if self.fault == Fault::Append(event.payload.kind()) {
            return Box::pin(async { Err(StoreError::Database("injected append failure".into())) });
        }
        self.inner.append_event(event)
    }

    fn record_thread_usage_with_event(
        &self,
        thread_id: &ThreadId,
        delta_input: u64,
        delta_output: u64,
        event: NewEvent,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        if self.fault == Fault::UsageDelta(delta_input) {
            return Box::pin(async { Err(StoreError::Database("injected usage failure".into())) });
        }
        self.inner
            .record_thread_usage_with_event(thread_id, delta_input, delta_output, event)
    }

    fn transition_thread_status_with_event(
        &self,
        commit: ThreadTransitionCommit,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        match &commit.next {
            ThreadStatus::Ready
                if self.fault == Fault::Completion || self.fault == Fault::Outage =>
            {
                return Box::pin(async {
                    Err(StoreError::Database("injected completion failure".into()))
                });
            }
            ThreadStatus::Error { .. } | ThreadStatus::Idle if self.fault == Fault::Outage => {
                return Box::pin(async {
                    Err(StoreError::Database("injected terminal failure".into()))
                });
            }
            ThreadStatus::Ready if self.fault == Fault::RequireDecisionCompletion => {
                assert!(matches!(
                    commit.expected,
                    ThreadStatus::NeedsDecision { .. }
                ));
                assert_eq!(commit.event.payload.kind(), EventKind::TurnCompleted);
            }
            _ => {}
        }
        self.inner.transition_thread_status_with_event(commit)
    }

    fn list_threads(
        &self,
        workspace_id: Option<&WorkspaceId>,
    ) -> BoxFuture<'_, Result<Vec<ThreadRecord>, StoreError>> {
        if self.fault == Fault::SeparateWorkerCheckout
            && workspace_id.is_some_and(|id| id.as_str() == "ws_workers")
        {
            // W1 always creates children beside the parent. Only override teardown membership.
            return Box::pin(async {
                let mut threads = self.inner.list_threads(None).await?;
                threads.retain(|t| t.role.is_worker());
                Ok(threads)
            });
        }
        self.inner.list_threads(workspace_id)
    }

    delegate! {
        migrate() -> ();
        set_provider_worker_access(instance_id: &ProviderInstanceId, access: WorkerAccess, updated_at_ms: i64) -> ();
        set_thread_hold_auto_wake(thread_id: &ThreadId, hold: AutoWakeHold, updated_at_ms: i64) -> ();
        dispatch_worker_batch(batch: NewWorkerBatch) -> WorkerDispatch;
        confirm_worker_wake_submitted(parent_thread_id: &ThreadId, parent_turn_id: &TurnId) -> ();
        mark_worker_wake_uncertain(parent_thread_id: &ThreadId, parent_turn_id: &TurnId) -> ();
        release_worker_wake_claim(parent_thread_id: &ThreadId, parent_turn_id: &TurnId, hold: AutoWakeHold) -> ();
        settle_worker_runs_for_threads(thread_ids: &[ThreadId], reason: WorkerCancelReason, settled_at_ms: i64) -> Vec<WorkerBatchSummary>;
        get_worker_batch(batch_id: &WorkerBatchId) -> Option<WorkerBatchSummary>;
        list_worker_batches(parent_thread_id: Option<&ThreadId>, workspace_id: Option<&WorkspaceId>) -> Vec<WorkerBatchSummary>;
        list_ready_auto_worker_batches(parent_thread_id: &ThreadId) -> Vec<WorkerBatchSummary>;
        has_active_auto_workers(parent_thread_id: &ThreadId) -> bool;

        list_environments() -> Vec<EnvironmentRecord>;
        create_project_with_root_workspace(project: NewProject, root: harn_store::NewRootWorkspace) -> (ProjectRecord, WorkspaceRecord);
        get_project(project_id: &ProjectId) -> Option<ProjectRecord>;
        list_projects(environment_id: Option<&EnvironmentId>) -> Vec<ProjectRecord>;
        delete_project(project_id: &ProjectId) -> ();
        create_workspace(workspace: NewWorkspace) -> WorkspaceRecord;
        get_workspace(workspace_id: &WorkspaceId) -> Option<WorkspaceRecord>;
        list_workspaces(project_id: Option<&ProjectId>) -> Vec<WorkspaceRecord>;
        list_descendant_workspaces(parent_workspace_id: &WorkspaceId) -> Vec<WorkspaceRecord>;
        delete_workspace(workspace_id: &WorkspaceId) -> ();
        delete_workspaces(workspace_ids: &[WorkspaceId]) -> ();
        create_provider_instance(instance: NewProviderInstance) -> ProviderInstanceRecord;
        get_provider_instance(instance_id: &ProviderInstanceId) -> Option<ProviderInstanceRecord>;
        set_provider_system_prompt(instance_id: &ProviderInstanceId, append: Option<String>, updated_at_ms: i64) -> ();
        update_provider_quota(instance_id: &ProviderInstanceId, quota_json: String, updated_at_ms: i64) -> ();
        list_provider_instances() -> Vec<ProviderInstanceRecord>;
        delete_provider_instance(instance_id: &ProviderInstanceId) -> ();
        create_thread(thread: NewThread) -> ThreadRecord;
        get_thread(thread_id: &ThreadId) -> Option<ThreadRecord>;

        delete_thread(thread_id: &ThreadId) -> ();
        thread_queues(thread_id: Option<&ThreadId>) -> HashMap<ThreadId, ThreadQueue>;
        save_thread_queue(thread_id: &ThreadId, queue: ThreadQueue) -> ();
        transition_thread_status(thread_id: &ThreadId, expected: &ThreadStatus, next: ThreadStatus) -> ();
        update_thread_provider_session(thread_id: &ThreadId, provider_session_id: &str) -> ();
        add_thread_token_usage(thread_id: &ThreadId, delta_input: u64, delta_output: u64) -> ();
        reconcile_interrupted_threads_on_boot(error_code: &str, error_message: &str) -> ReconciledBoot;
        list_events_after(after: EventSeq, limit: usize) -> Vec<StoredEvent>;
        list_thread_events(thread_id: &ThreadId, after_seq: Option<EventSeq>, limit: usize) -> Vec<StoredEvent>;
        list_workspace_events_after(after: EventSeq, workspace_id: Option<&WorkspaceId>, limit: usize) -> Vec<StoredWorkspaceEvent>;
        latest_event_seq() -> EventSeq;
        focus_counts() -> FocusCounts;
        create_annotation(annotation: NewAnnotation) -> AnnotationRecord;
        get_annotation(annotation_id: &AnnotationId) -> Option<AnnotationRecord>;
        list_annotations(workspace_id: &WorkspaceId, status: Option<AnnotationStatus>, file_path: Option<&str>) -> Vec<AnnotationRecord>;
        update_annotation(annotation_id: &AnnotationId, patch: AnnotationPatch) -> AnnotationRecord;
        delete_annotation(annotation_id: &AnnotationId) -> ();
        mark_annotations_sent(workspace_id: &WorkspaceId, annotation_ids: &[AnnotationId], sent_thread_id: &ThreadId, sent_turn_id: &TurnId, updated_at_ms: i64) -> Vec<AnnotationRecord>;
    }
}
