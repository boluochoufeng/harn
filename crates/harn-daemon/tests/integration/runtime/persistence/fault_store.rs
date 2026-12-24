//! Injects write failures before a transaction reaches the real Turso writer.

use std::collections::HashMap;
use std::sync::Arc;

use harn_protocol::{
    AnnotationBatchReceipt, AnnotationId, AnnotationReconcileBatchParams,
    AnnotationSettleBatchParams, AnnotationStatus, AutoWakeHold, ClientRequestId, DispatchOrigin,
    EnvironmentId, EventKind, EventSeq, FocusCounts, ProjectId, ProviderInstanceId, ThreadId,
    ThreadQueue, ThreadStatus, TurnId, WorkerBatchId, WorkerBatchSummary, WorkerCancelReason,
    WorkerRunWorkspace, WorkerWriteAccess, WorkspaceId,
};
use harn_store::{
    AnnotationPatch, AnnotationRecord, AnnotationSnapshot, BoxFuture, DeletedThread,
    EnvironmentRecord, LaunchReceipt, NewAnnotation, NewEvent, NewProject, NewProviderInstance,
    NewThread, NewWorkerBatch, NewWorkspace, ProjectRecord, ProviderInstanceRecord, ReconciledBoot,
    SettledBatch, Store, StoreError, StoredEvent, StoredWorkspaceEvent, ThreadRecord,
    ThreadTransitionCommit, TursoStore, WorkerDispatch, WorkspaceRecord,
};

/// Selects the read or write boundary exercised by one daemon instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Fault {
    Append(EventKind),
    UsageDelta(u64),
    Completion,
    BatchOutage,
    BatchCompletion,
    BatchAcknowledgement,
    Outage,
    RequireDecisionCompletion,
    /// Leaves writes unaffected while a test pauses reads.
    ReadGate(Arc<ReadGates>),
}

/// Forwards reads and unaffected writes to the Turso store.
#[derive(Debug)]
pub(super) struct FaultInjectingStore {
    /// Remains available for inspection after daemon shutdown.
    pub(super) inner: Arc<TursoStore>,
    /// Determines which writes are intercepted.
    pub(super) fault: Fault,
}

/// Coordinates one-shot read barriers shared with the test caller.
#[derive(Debug, Default)]
pub(super) struct ReadGates {
    /// Pauses after acceptance but before storing delivery.
    pub(super) before_sent: std::sync::Mutex<Option<ReadGate>>,
    /// Pauses after committing delivery but before returning to the caller.
    pub(super) after_sent: std::sync::Mutex<Option<ReadGate>>,
    /// Pauses after loading a batch for publication.
    pub(super) batch_gate: std::sync::Mutex<Option<ReadGate>>,
    /// Pauses the next lookup of the specified thread.
    pub(super) thread_gate: std::sync::Mutex<Option<(ThreadId, ReadGate)>>,
}

impl PartialEq for ReadGates {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for ReadGates {}

/// Suspends one completed read before returning its result.
#[derive(Debug, Default)]
pub(super) struct ReadGate {
    /// Signals that the store has captured the old projection.
    pub(super) entered: Arc<tokio::sync::Notify>,
    /// Lets the caller receive the captured projection.
    pub(super) release: Arc<tokio::sync::Notify>,
}

impl ReadGate {
    async fn pause(self) {
        self.entered.notify_one();
        self.release.notified().await;
    }
}

macro_rules! delegate {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $result:ty;)*) => {
        $(fn $name(&self, $($arg: $ty),*) -> BoxFuture<'_, Result<$result, StoreError>> {
            self.inner.$name($($arg),*)
        })*
    };
}

impl Store for FaultInjectingStore {
    fn append_event_with_receipt(
        &self,
        event: NewEvent,
        receipt: Option<LaunchReceipt>,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        if self.fault == Fault::Append(event.payload.kind()) {
            return Box::pin(async { Err(StoreError::Database("injected append failure".into())) });
        }
        self.inner.append_event_with_receipt(event, receipt)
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

    fn get_worker_batch(
        &self,
        id: &WorkerBatchId,
    ) -> BoxFuture<'_, Result<Option<WorkerBatchSummary>, StoreError>> {
        let read = self.inner.get_worker_batch(id);
        let Fault::ReadGate(gates) = &self.fault else {
            return read;
        };
        Box::pin(async move {
            let batch = read.await?;
            let gate = gates
                .batch_gate
                .lock()
                .expect("test gate mutex must remain unpoisoned")
                .take();
            if let Some(gate) = gate {
                gate.pause().await;
            }
            Ok(batch)
        })
    }

    fn get_thread(&self, id: &ThreadId) -> BoxFuture<'_, Result<Option<ThreadRecord>, StoreError>> {
        let read = self.inner.get_thread(id);
        let Fault::ReadGate(gates) = &self.fault else {
            return read;
        };
        let gate = gates
            .thread_gate
            .lock()
            .expect("test gate mutex must remain unpoisoned")
            .take_if(|(target, _)| target == id);
        Box::pin(async move {
            let thread = read.await?;
            if let Some((_, gate)) = gate {
                gate.pause().await;
            }
            Ok(thread)
        })
    }

    fn complete_annotation_batch_sent(
        &self,
        id: ClientRequestId,
    ) -> BoxFuture<'_, Result<Vec<AnnotationRecord>, StoreError>> {
        Box::pin(async move {
            if self.fault == Fault::BatchOutage || self.fault == Fault::BatchCompletion {
                return Err(StoreError::Database(
                    "injected batch completion outage".into(),
                ));
            }
            let (before, after) = match &self.fault {
                Fault::ReadGate(gates) => (
                    gates
                        .before_sent
                        .lock()
                        .expect("gate mutex must remain unpoisoned")
                        .take(),
                    gates
                        .after_sent
                        .lock()
                        .expect("gate mutex must remain unpoisoned")
                        .take(),
                ),
                _ => (None, None),
            };
            if let Some(gate) = before {
                gate.pause().await;
            }
            let result = self.inner.complete_annotation_batch_sent(id).await?;
            if let Some(gate) = after {
                gate.pause().await;
            }
            if self.fault == Fault::BatchAcknowledgement {
                return Err(StoreError::Database("lost commit acknowledgement".into()));
            }
            Ok(result)
        })
    }

    fn mark_annotation_batch_uncertain(
        &self,
        id: ClientRequestId,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        if self.fault == Fault::BatchOutage {
            return Box::pin(async {
                Err(StoreError::Database("injected uncertain outage".into()))
            });
        }
        self.inner.mark_annotation_batch_uncertain(id)
    }

    delegate! {
            list_threads(workspace_id: Option<&WorkspaceId>) -> Vec<ThreadRecord>;
            migrate() -> ();
            set_thread_hold_auto_wake(thread_id: &ThreadId, hold: AutoWakeHold, updated_at_ms: i64) -> ();
            dispatch_worker_batch(batch: NewWorkerBatch) -> WorkerDispatch;
            confirm_worker_wake_submitted(parent_thread_id: &ThreadId, parent_turn_id: &TurnId) -> ();
            mark_worker_wake_uncertain(parent_thread_id: &ThreadId, parent_turn_id: &TurnId) -> ();
            release_worker_wake_claim(parent_thread_id: &ThreadId, parent_turn_id: &TurnId, hold: AutoWakeHold) -> ();
            settle_worker_runs_for_threads(thread_ids: &[ThreadId], reason: WorkerCancelReason, settled_at_ms: i64) -> Vec<WorkerBatchSummary>;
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
            lookup_worker_dispatch(parent: &ThreadId, origin: &DispatchOrigin, key: &str, hash: &str) -> Option<WorkerBatchSummary>;
            latest_worker_run_for_child(parent: &ThreadId, child: &ThreadId) -> Option<(WorkerRunWorkspace,WorkerWriteAccess)>;
            count_running_workers_outside(workspace_ids: &[WorkspaceId]) -> i64;
            delete_workspaces(workspace_ids: &[WorkspaceId]) -> Vec<WorkerBatchSummary>;
            create_provider_instance(instance: NewProviderInstance) -> ProviderInstanceRecord;
            get_provider_instance(instance_id: &ProviderInstanceId) -> Option<ProviderInstanceRecord>;
    update_provider_instance(update:harn_store::UpdateProviderInstance)->ProviderInstanceRecord;
    upsert_provider_quota(quota:harn_store::ProviderQuotaRecord)->();
    delete_provider_quota(instance_id:&ProviderInstanceId)->();
    list_provider_quotas()->Vec<harn_store::ProviderQuotaRecord>;
    list_provider_referencing_threads(instance_id:&ProviderInstanceId)->Vec<harn_protocol::ProviderReferencingThread>;
            list_provider_instances() -> Vec<ProviderInstanceRecord>;
            delete_provider_instance(instance_id: &ProviderInstanceId,expected_revision:u64) -> ();
            reconcile_request(params: harn_protocol::ThreadReconcileRequestParams) -> harn_protocol::ThreadReconcileRequestResult;
            create_thread(request: Option<harn_protocol::ClientRequestId>,thread: NewThread) -> ThreadRecord;

            delete_idle_thread(thread_id: &ThreadId) -> DeletedThread;
            thread_queues(thread_id: Option<&ThreadId>) -> HashMap<ThreadId, ThreadQueue>;
            save_thread_queue(request: Option<(harn_protocol::ClientRequestId,harn_protocol::TurnId)>,thread_id: &ThreadId, queue: ThreadQueue) -> ();
            transition_thread_status(request: Option<LaunchReceipt>,thread_id: &ThreadId, expected: &ThreadStatus, next: ThreadStatus) -> ();
            update_thread_provider_session(thread_id: &ThreadId, provider_session_id: &str) -> ();
            add_thread_token_usage(thread_id: &ThreadId, delta_input: u64, delta_output: u64) -> ();
            reconcile_interrupted_threads_on_boot(error_code: &str, error_message: &str) -> ReconciledBoot;
            list_events_after(after: EventSeq, limit: usize) -> Vec<StoredEvent>;
            list_thread_events(thread_id: &ThreadId, after_seq: Option<EventSeq>, limit: usize) -> Vec<StoredEvent>;
            list_thread_events_before(thread_id: &ThreadId, before: Option<EventSeq>, limit: usize) -> Vec<StoredEvent>;
            latest_turn_completed_seq(thread_id: &ThreadId) -> Option<EventSeq>;
            list_workspace_events_after(after: EventSeq, workspace_id: Option<&WorkspaceId>, limit: usize) -> Vec<StoredWorkspaceEvent>;
            latest_event_seq() -> EventSeq;
            focus_counts() -> FocusCounts;
            create_annotation(annotation: NewAnnotation) -> AnnotationRecord;
            get_annotation(annotation_id: &AnnotationId) -> Option<AnnotationRecord>;
            list_annotations(workspace_id: &WorkspaceId, status: Option<AnnotationStatus>, file_path: Option<&str>) -> AnnotationSnapshot;
            update_annotation(annotation_id: &AnnotationId, patch: AnnotationPatch) -> AnnotationRecord;
            delete_annotation(annotation_id: &AnnotationId, expected_revision: u64) -> ();
            abort_annotation_batch_launch(params: ClientRequestId) -> ();
            reconcile_annotation_batch(params: AnnotationReconcileBatchParams) -> AnnotationBatchReceipt;
            settle_annotation_batch(params: AnnotationSettleBatchParams) -> SettledBatch;
        }
}
