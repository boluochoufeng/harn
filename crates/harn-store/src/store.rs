//! Object-safe asynchronous storage abstraction for Harn.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use harn_protocol::{
    AnnotationBatchReceipt, AnnotationId, AnnotationReconcileBatchParams,
    AnnotationSettleBatchParams, AnnotationStatus, AutoWakeHold, ClientRequestId, DispatchOrigin,
    EnvironmentId, EventSeq, FocusCounts, ProjectId, ProviderInstanceId, ThreadId, ThreadQueue,
    ThreadReconcileRequestParams, ThreadReconcileRequestResult, ThreadStatus, TurnId,
    WorkerBatchId, WorkerBatchSummary, WorkerCancelReason, WorkerRunWorkspace, WorkerWriteAccess,
    WorkspaceId,
};

use crate::error::StoreError;
use crate::models::{
    AnnotationPatch, AnnotationRecord, AnnotationSnapshot, DeletedThread, EnvironmentRecord,
    LaunchReceipt, NewAnnotation, NewEvent, NewProject, NewProviderInstance, NewRootWorkspace,
    NewThread, NewWorkerBatch, NewWorkspace, ProjectRecord, ProviderInstanceRecord,
    ProviderQuotaRecord, ReconciledBoot, SettledBatch, StoredEvent, StoredWorkspaceEvent,
    ThreadRecord, ThreadTransitionCommit, UpdateProviderInstance, WorkerDispatch, WorkspaceRecord,
};

/// Heap-allocated `Send` future returned by object-safe [`Store`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Object-safe asynchronous persistence boundary isolating storage engines (such as Turso).
pub trait Store: Send + Sync {
    /// Applies schema migrations idempotently and bootstraps the `"local"` environment record.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if applying DDL, recording the migration version, or bootstrapping
    /// the local environment fails.
    fn migrate(&self) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Lists all persisted execution environments ordered deterministically.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding environment rows fails.
    fn list_environments(&self) -> BoxFuture<'_, Result<Vec<EnvironmentRecord>, StoreError>>;

    /// Atomically inserts a project and its protected root workspace.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::ConstraintViolation`] if the primary key, foreign key, or
    /// `(environment_id, root_path)` uniqueness constraint fails.
    fn create_project_with_root_workspace(
        &self,
        project: NewProject,
        root: NewRootWorkspace,
    ) -> BoxFuture<'_, Result<(ProjectRecord, WorkspaceRecord), StoreError>>;

    /// Fetches a single project by identifier, returning `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CorruptedData`] if persisted columns violate domain invariants.
    fn get_project(
        &self,
        project_id: &ProjectId,
    ) -> BoxFuture<'_, Result<Option<ProjectRecord>, StoreError>>;

    /// Lists persisted projects, optionally filtered by `environment_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding project rows fails.
    fn list_projects(
        &self,
        environment_id: Option<&EnvironmentId>,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StoreError>>;

    /// Deletes a project by identifier, cascading to its workspaces, threads, events, annotations,
    /// checkpoints, and artifacts.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if no project with `project_id` exists.
    fn delete_project(&self, project_id: &ProjectId) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Inserts a new workspace row. Project folders are reserved for
    /// [`Self::create_project_with_root_workspace`].
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::ConstraintViolation`] if the primary key, foreign key, or
    /// `(project_id, path)` uniqueness constraint fails.
    fn create_workspace(
        &self,
        workspace: NewWorkspace,
    ) -> BoxFuture<'_, Result<WorkspaceRecord, StoreError>>;

    /// Fetches a single workspace by identifier, returning `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CorruptedData`] if persisted columns violate domain invariants.
    fn get_workspace(
        &self,
        workspace_id: &WorkspaceId,
    ) -> BoxFuture<'_, Result<Option<WorkspaceRecord>, StoreError>>;

    /// Lists persisted workspaces, optionally filtered by `project_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding workspace rows fails.
    fn list_workspaces(
        &self,
        project_id: Option<&ProjectId>,
    ) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StoreError>>;

    /// Lists all descendant workspaces rooted under `parent_workspace_id` (excluding the parent
    /// itself) in deterministic breadth-first lineage order.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding workspace rows fails.
    fn list_descendant_workspaces(
        &self,
        parent_workspace_id: &WorkspaceId,
    ) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StoreError>>;

    /// Deletes a workspace by identifier, cascading to threads and clearing child parent links.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if no workspace with `workspace_id` exists or
    /// [`StoreError::ConstraintViolation`] for the protected project folder.
    fn delete_workspace(&self, workspace_id: &WorkspaceId)
    -> BoxFuture<'_, Result<(), StoreError>>;

    /// Atomically deletes `workspace_ids` in caller-supplied order inside a single immediate
    /// transaction and returns surviving batches with detached links.
    ///
    /// Callers removing a parent/child subtree should order leaves before parents. Cascades to
    /// threads, events, annotations, checkpoints, and artifacts, and detaches any surviving direct
    /// children via `ON DELETE SET NULL`. An empty slice is a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] (and rolls back the entire transaction) if any identifier
    /// in `workspace_ids` does not exist. A protected project folder returns
    /// [`StoreError::ConstraintViolation`] and also rolls back the transaction.
    fn delete_workspaces(
        &self,
        workspace_ids: &[WorkspaceId],
    ) -> BoxFuture<'_, Result<Vec<WorkerBatchSummary>, StoreError>>;

    /// Inserts a new provider account instance row.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::ConstraintViolation`] if a schema constraint fails.
    fn create_provider_instance(
        &self,
        instance: NewProviderInstance,
    ) -> BoxFuture<'_, Result<ProviderInstanceRecord, StoreError>>;

    /// Fetches a single provider account instance by identifier, returning `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CorruptedData`] if persisted columns violate domain invariants.
    fn get_provider_instance(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> BoxFuture<'_, Result<Option<ProviderInstanceRecord>, StoreError>>;

    /// Replaces settings if the revision matches.
    ///
    /// # Errors
    ///
    /// Reports missing accounts, stale revisions and duplicate labels.
    fn update_provider_instance(
        &self,
        update: UpdateProviderInstance,
    ) -> BoxFuture<'_, Result<ProviderInstanceRecord, StoreError>>;

    /// Persists a snapshot or runtime limit.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid snapshot data or an unknown account.
    fn upsert_provider_quota(
        &self,
        quota: ProviderQuotaRecord,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Clears stored quota data.
    ///
    /// # Errors
    ///
    /// Propagates database write errors.
    fn delete_provider_quota(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Lists persisted quota data.
    ///
    /// # Errors
    ///
    /// Returns an error for unreadable or malformed rows.
    fn list_provider_quotas(&self) -> BoxFuture<'_, Result<Vec<ProviderQuotaRecord>, StoreError>>;

    /// Lists threads preventing account removal.
    ///
    /// # Errors
    ///
    /// Returns an error if a referenced thread cannot be decoded.
    fn list_provider_referencing_threads(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> BoxFuture<'_, Result<Vec<harn_protocol::ProviderReferencingThread>, StoreError>>;

    /// Deletes an unused account if its revision matches.
    ///
    /// # Errors
    ///
    /// Reports missing accounts, stale revisions and remaining thread references.
    fn delete_provider_instance(
        &self,
        instance_id: &ProviderInstanceId,
        expected_revision: u64,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Lists all persisted provider account instances ordered deterministically.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding provider instance rows fails.
    fn list_provider_instances(
        &self,
    ) -> BoxFuture<'_, Result<Vec<ProviderInstanceRecord>, StoreError>>;

    /// Reads a bound receipt or atomically seals an unseen write.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::InvalidStateTransition`] for a different target.
    fn reconcile_request(
        &self,
        params: ThreadReconcileRequestParams,
    ) -> BoxFuture<'_, Result<ThreadReconcileRequestResult, StoreError>>;

    /// Inserts a new conversation thread initialized in [`ThreadStatus::Idle`].
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::ConstraintViolation`] if a foreign key or primary key constraint fails.
    fn create_thread(
        &self,
        request: Option<ClientRequestId>,
        thread: NewThread,
    ) -> BoxFuture<'_, Result<ThreadRecord, StoreError>>;

    /// Fetches a single thread by identifier, returning `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CorruptedData`] if persisted columns violate domain invariants.
    fn get_thread(
        &self,
        thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<Option<ThreadRecord>, StoreError>>;

    /// Lists persisted threads, optionally filtered by `workspace_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding thread rows fails.
    fn list_threads(
        &self,
        workspace_id: Option<&WorkspaceId>,
    ) -> BoxFuture<'_, Result<Vec<ThreadRecord>, StoreError>>;

    /// Deletes an idle thread and its event stream, returning the committed catalog changes.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if no thread with `thread_id` exists.
    /// Returns [`StoreError::InvalidStateTransition`] for active turns, queued messages or blocking workers.
    fn delete_idle_thread(
        &self,
        thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<DeletedThread, StoreError>>;

    /// Loads the specified queue or all persisted queues for a subscription snapshot.
    ///
    /// # Errors
    ///
    /// Returns a store error when reading or decoding the snapshot fails.
    fn thread_queues(
        &self,
        thread_id: Option<&ThreadId>,
    ) -> BoxFuture<'_, Result<HashMap<ThreadId, ThreadQueue>, StoreError>>;

    /// Persists an ordered queue under the daemon's thread lock.
    ///
    /// # Errors
    ///
    /// Returns a store error if the parent thread is gone or the write fails.
    fn save_thread_queue(
        &self,
        request: Option<(ClientRequestId, TurnId)>,
        thread_id: &ThreadId,
        queue: ThreadQueue,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Atomically verifies `expected` status (CAS) and transitions a thread to `next`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if `thread_id` does not exist, or
    /// [`StoreError::InvalidStateTransition`] if the current persisted status does not match
    /// `expected` or the transition is disallowed by the thread state machine.
    fn transition_thread_status(
        &self,
        request: Option<LaunchReceipt>,
        thread_id: &ThreadId,
        expected: &ThreadStatus,
        next: ThreadStatus,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Applies a [`ThreadTransitionCommit`] atomically and returns the appended event sequence.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if `thread_id` does not exist,
    /// [`StoreError::InvalidStateTransition`] if the CAS or state machine check fails,
    /// [`StoreError::Json`] if the event or queue cannot be encoded, or
    /// [`StoreError::ConstraintViolation`] if `event.thread_id` does not match `thread_id`.
    fn transition_thread_status_with_event(
        &self,
        commit: ThreadTransitionCommit,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>>;

    /// Persists the provider-native session identifier for cross-restart thread resumption.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if `thread_id` does not exist.
    fn update_thread_provider_session(
        &self,
        thread_id: &ThreadId,
        provider_session_id: &str,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Adds incremental input and output token counts onto a thread's persisted cumulative totals.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if `thread_id` does not exist, or [`StoreError::Database`]
    /// if adding the deltas would overflow the store's signed 64-bit integer range.
    fn add_thread_token_usage(
        &self,
        thread_id: &ThreadId,
        delta_input: u64,
        delta_output: u64,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Atomically adds incremental token deltas (when non-zero) onto a thread's cumulative totals
    /// and appends the corresponding `usage_reported` canonical `event` within one immediate
    /// transaction.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if `thread_id` does not exist, [`StoreError::Json`] if
    /// `event.payload_json` is invalid, [`StoreError::ConstraintViolation`] if `event.thread_id`
    /// does not match `thread_id`, or [`StoreError::Database`] if token totals would overflow.
    fn record_thread_usage_with_event(
        &self,
        thread_id: &ThreadId,
        delta_input: u64,
        delta_output: u64,
        event: NewEvent,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>>;

    /// Changes the automatic delivery gate independently of thread status.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] for a missing thread.
    fn set_thread_hold_auto_wake(
        &self,
        thread_id: &ThreadId,
        hold: AutoWakeHold,
        updated_at_ms: i64,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Looks up a matching request and rejects reuse with different parameters.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::InvalidStateTransition`] for an invalid origin or conflicting key
    /// hash, or propagates storage and decoding failures.
    fn lookup_worker_dispatch(
        &self,
        parent: &ThreadId,
        origin: &DispatchOrigin,
        key: &str,
        hash: &str,
    ) -> BoxFuture<'_, Result<Option<WorkerBatchSummary>, StoreError>>;

    /// Recovers placement and access from the most recent dispatch by this parent.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CorruptedData`] for malformed workspace metadata, or propagates
    /// storage failures.
    fn latest_worker_run_for_child(
        &self,
        parent: &ThreadId,
        child: &ThreadId,
    ) -> BoxFuture<'_, Result<Option<(WorkerRunWorkspace, WorkerWriteAccess)>, StoreError>>;

    /// Counts running children outside the workspaces being removed with their parents.
    ///
    /// # Errors
    ///
    /// Propagates serialization or storage failures from the count query.
    fn count_running_workers_outside(
        &self,
        workspace_ids: &[WorkspaceId],
    ) -> BoxFuture<'_, Result<i64, StoreError>>;

    /// Replays an identical request or atomically reserves every child and appends the events.
    ///
    /// # Errors
    ///
    /// Rejects conflicting keys, unavailable accounts and busy or unrelated children.
    fn dispatch_worker_batch(
        &self,
        batch: NewWorkerBatch,
    ) -> BoxFuture<'_, Result<WorkerDispatch, StoreError>>;

    /// Confirms all claims of the accepted parent turn.
    ///
    /// # Errors
    ///
    /// Rejects attempts with no matching claims.
    fn confirm_worker_wake_submitted(
        &self,
        parent_thread_id: &ThreadId,
        parent_turn_id: &TurnId,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Marks a possibly sent attempt uncertain and suspends automatic delivery atomically.
    ///
    /// # Errors
    ///
    /// Rejects attempts with no matching claims.
    fn mark_worker_wake_uncertain(
        &self,
        parent_thread_id: &ThreadId,
        parent_turn_id: &TurnId,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Returns unsent results to pending and applies the chosen parent hold atomically.
    ///
    /// # Errors
    ///
    /// Rejects attempts with no matching claims.
    fn release_worker_wake_claim(
        &self,
        parent_thread_id: &ThreadId,
        parent_turn_id: &TurnId,
        hold: AutoWakeHold,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Cancels running assignments of removed parents or children before disk teardown.
    ///
    /// Suspends automatic wakes for removed parents that own cancelled assignments and
    /// returns each affected batch once, ordered by batch ID, with its final run states.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if any settlement fails.
    fn settle_worker_runs_for_threads(
        &self,
        thread_ids: &[ThreadId],
        reason: WorkerCancelReason,
        settled_at_ms: i64,
    ) -> BoxFuture<'_, Result<Vec<WorkerBatchSummary>, StoreError>>;

    /// Fetches a single batch with its runs in ordinal order.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the projection cannot be decoded.
    fn get_worker_batch(
        &self,
        batch_id: &WorkerBatchId,
    ) -> BoxFuture<'_, Result<Option<WorkerBatchSummary>, StoreError>>;

    /// Lists newest batches first, filtered by parent thread and parent workspace.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the projections cannot be decoded.
    fn list_worker_batches(
        &self,
        parent_thread_id: Option<&ThreadId>,
        workspace_id: Option<&WorkspaceId>,
    ) -> BoxFuture<'_, Result<Vec<WorkerBatchSummary>, StoreError>>;

    /// Lists complete automatic batches with pending results and no uncertain attempts.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the projections cannot be decoded.
    fn list_ready_auto_worker_batches(
        &self,
        parent_thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<Vec<WorkerBatchSummary>, StoreError>>;

    /// Checks whether a running automatic assignment blocks queued input.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the query fails.
    fn has_active_auto_workers(
        &self,
        parent_thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<bool, StoreError>>;

    /// Fails orphaned runs, quarantines abandoned claims and suspends outstanding automatic results.
    /// Reconciles any threads left in `running` or `needs_decision` after an abnormal daemon exit.
    ///
    /// Transitions each interrupted thread to [`ThreadStatus::Error`] and appends a canonical
    /// `error` event within a single immediate transaction.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or updating interrupted rows fails.
    fn reconcile_interrupted_threads_on_boot(
        &self,
        error_code: &str,
        error_message: &str,
    ) -> BoxFuture<'_, Result<ReconciledBoot, StoreError>>;

    /// Appends a canonical event and returns its strictly monotonic global [`EventSeq`].
    ///
    /// Sequence numbers never decrease or reuse deleted values across thread/workspace deletions
    /// or daemon restarts.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Json`] if `event.payload_json` is not valid JSON, or
    /// [`StoreError::ConstraintViolation`] if `event.thread_id` does not exist.
    fn append_event(&self, event: NewEvent) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        self.append_event_with_receipt(event, None)
    }

    /// Appends an event and persists its explicit launch receipt atomically.
    ///
    /// # Errors
    /// Returns an error if the event and reservation disagree or persistence fails.
    fn append_event_with_receipt(
        &self,
        event: NewEvent,
        receipt: Option<LaunchReceipt>,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>>;

    /// Reads canonical events strictly after `after` in ascending `seq` order, up to `limit` rows.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding event rows fails.
    fn list_events_after(
        &self,
        after: EventSeq,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>>;

    /// Reads canonical events for a single thread strictly after `after_seq` (or from the
    /// beginning when `None`) in ascending `seq` order, up to `limit` rows.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding event rows fails.
    fn list_thread_events(
        &self,
        thread_id: &ThreadId,
        after_seq: Option<EventSeq>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>>;

    /// Reads events in descending sequence order strictly before the bound, or from the end.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding events fails.
    fn list_thread_events_before(
        &self,
        thread_id: &ThreadId,
        before: Option<EventSeq>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>>;

    /// Finds the newest persisted turn completion in the thread.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding events fails.
    fn latest_turn_completed_seq(
        &self,
        thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<Option<EventSeq>, StoreError>>;

    /// Reads canonical events joined with their owning [`WorkspaceId`] strictly after `after`,
    /// optionally filtered to a single workspace, in ascending `seq` order up to `limit` rows.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding event rows fails.
    fn list_workspace_events_after(
        &self,
        after: EventSeq,
        workspace_id: Option<&WorkspaceId>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredWorkspaceEvent>, StoreError>>;

    /// Returns the highest persisted [`EventSeq`], or [`EventSeq::ZERO`] when `events` is empty.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the database query fails.
    fn latest_event_seq(&self) -> BoxFuture<'_, Result<EventSeq, StoreError>>;

    /// Computes Focus Bar attention counts (`needs_decision`, `ready`, `error`) using the
    /// partial index `idx_threads_focus`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the database query fails or returns unexpected counts.
    fn focus_counts(&self) -> BoxFuture<'_, Result<FocusCounts, StoreError>>;

    /// Inserts a new diff review annotation initialized in [`AnnotationStatus::Open`].
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Json`] if `annotation.anchor_json` is invalid JSON, or
    /// [`StoreError::ConstraintViolation`] if the primary key, foreign key, or line-range CHECK
    /// constraint fails.
    fn create_annotation(
        &self,
        annotation: NewAnnotation,
    ) -> BoxFuture<'_, Result<AnnotationRecord, StoreError>>;

    /// Fetches a single diff review annotation by identifier, returning `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CorruptedData`] if persisted columns violate domain invariants.
    fn get_annotation(
        &self,
        annotation_id: &AnnotationId,
    ) -> BoxFuture<'_, Result<Option<AnnotationRecord>, StoreError>>;

    /// Lists persisted diff annotations for `workspace_id`, optionally filtered by `status` and
    /// `file_path`, ordered deterministically by `file_path`, `start_line`, `created_at_ms`, and `id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if querying or decoding annotation rows fails.
    fn list_annotations(
        &self,
        workspace_id: &WorkspaceId,
        status: Option<AnnotationStatus>,
        file_path: Option<&str>,
    ) -> BoxFuture<'_, Result<AnnotationSnapshot, StoreError>>;

    /// Atomically updates an existing diff review annotation with the non-`None` fields in `patch`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if `annotation_id` does not exist,
    /// [`StoreError::InvalidStateTransition`] if the patch violates the annotation lifecycle,
    /// [`StoreError::Json`] if `patch.anchor_json` is invalid JSON, or
    /// [`StoreError::ConstraintViolation`] if the merged range violates `1 <= start_line <= end_line`.
    fn update_annotation(
        &self,
        annotation_id: &AnnotationId,
        patch: AnnotationPatch,
    ) -> BoxFuture<'_, Result<AnnotationRecord, StoreError>>;

    /// Deletes a diff review annotation by identifier.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`] if no annotation with `annotation_id` exists.
    fn delete_annotation(
        &self,
        annotation_id: &AnnotationId,
        expected_revision: u64,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Seals a reserved launch before its user message commits.
    ///
    /// # Errors
    /// Returns a storage error for a conflicting binding, invalid state or database failure.
    fn abort_annotation_batch_launch(
        &self,
        params: ClientRequestId,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Protects persisted notes after an ambiguous launch.
    ///
    /// # Errors
    /// Returns a storage error for a conflicting binding, invalid state or database failure.
    fn mark_annotation_batch_uncertain(
        &self,
        params: ClientRequestId,
    ) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Commits provider acceptance and note delivery together.
    ///
    /// # Errors
    /// Returns a storage error for a conflicting binding, invalid state or database failure.
    fn complete_annotation_batch_sent(
        &self,
        params: ClientRequestId,
    ) -> BoxFuture<'_, Result<Vec<AnnotationRecord>, StoreError>>;

    /// Reads the bound receipt or seals an unseen attempt.
    ///
    /// # Errors
    /// Returns a storage error for a conflicting binding, invalid state or database failure.
    fn reconcile_annotation_batch(
        &self,
        params: AnnotationReconcileBatchParams,
    ) -> BoxFuture<'_, Result<AnnotationBatchReceipt, StoreError>>;

    /// Applies one manual decision to an uncertain delivery.
    ///
    /// # Errors
    /// Returns a storage error for a conflicting binding, invalid state or database failure.
    fn settle_annotation_batch(
        &self,
        params: AnnotationSettleBatchParams,
    ) -> BoxFuture<'_, Result<SettledBatch, StoreError>>;
}

const _: () = {
    const fn assert_object_safe<T: ?Sized + Send + Sync>() {}
    assert_object_safe::<dyn Store>();
    assert_object_safe::<Arc<dyn Store>>();
};
