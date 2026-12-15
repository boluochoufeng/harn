//! Embedded Turso (`0.8.4`) implementation of [`crate::Store`].

mod pool;
mod reads;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::Path;

use harn_protocol::{
    AnnotationId, AnnotationStatus, EnvironmentId, EventSeq, FocusCounts, ProjectId,
    ProviderInstanceId, ThreadId, ThreadQueue, ThreadStatus, TurnId, WorkspaceId,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use turso::Builder;

use crate::codec::map_turso_error;
use crate::error::StoreError;
use crate::models::{
    AnnotationPatch, AnnotationRecord, EnvironmentRecord, NewAnnotation, NewEvent, NewProject,
    NewProviderInstance, NewThread, NewWorkspace, ProjectRecord, ProviderInstanceRecord,
    ReconciledThread, StoredEvent, StoredWorkspaceEvent, ThreadRecord, ThreadTransitionCommit,
    WorkspaceRecord,
};
use crate::store::{BoxFuture, Store};
use crate::writer::{AnnotationWrite, CatalogWrite, ThreadWrite, WriteCommand, run_writer_loop};
use pool::{
    ReadPool, configure_connection, harden_database_file_permissions, prepare_database_path,
};

/// Per-connection SQLite/Turso busy timeout in milliseconds (§2.1).
const BUSY_TIMEOUT_MS: u64 = 5_000;

/// Bounded command queue depth for the single-writer actor.
const WRITER_CHANNEL_CAPACITY: usize = 256;

/// Maximum number of idle PRAGMA-initialized read connections retained in the pool.
const MAX_POOLED_READ_CONNECTIONS: usize = 8;

/// Special Turso path denoting an in-memory database without filesystem persistence.
const IN_MEMORY_PATH: &str = ":memory:";

/// Embedded Turso-backed [`Store`] using a single-writer actor and pooled read connections.
///
/// Dropping [`TursoStore`] drops the writer channel sender without blocking or panicking,
/// causing the background writer task to exit once pending work finishes. Call
/// [`TursoStore::close`] for deterministic cache flush and task teardown.
pub struct TursoStore {
    read_pool: ReadPool,
    writer_tx: mpsc::Sender<WriteCommand>,
    writer_handle: JoinHandle<()>,
}

impl fmt::Debug for TursoStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TursoStore")
            .field("writer_active", &!self.writer_tx.is_closed())
            .finish_non_exhaustive()
    }
}

impl TursoStore {
    /// Opens or creates a local Turso database at `path` and spawns the single-writer actor.
    ///
    /// On Unix systems, missing parent directories are created with mode `0o700` and the
    /// database file is locked down to mode `0o600`. Both the writer connection and every read
    /// connection execute `PRAGMA foreign_keys = ON` and `PRAGMA busy_timeout = 5000`.
    /// For file-backed databases the writer enables `PRAGMA journal_mode = WAL` and
    /// `PRAGMA synchronous = NORMAL`. A power loss may discard recent commits before
    /// the next WAL sync.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Io`] if directory creation or permission setup fails, or
    /// [`StoreError::Database`] if Turso fails to open or configure the database.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        let path_str = path.to_str().ok_or_else(|| {
            StoreError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "database path must be valid UTF-8",
            ))
        })?;

        let is_file_backed = path_str != IN_MEMORY_PATH;
        if is_file_backed {
            prepare_database_path(path)?;
        }

        let db = Builder::new_local(path_str)
            .build()
            .await
            .map_err(map_turso_error)?;

        let write_conn = db.connect().map_err(map_turso_error)?;
        if is_file_backed {
            write_conn
                .pragma_update("journal_mode", "WAL")
                .await
                .map_err(map_turso_error)?;
            write_conn
                .pragma_update("synchronous", "NORMAL")
                .await
                .map_err(map_turso_error)?;
        }
        configure_connection(&write_conn).await?;

        if is_file_backed {
            harden_database_file_permissions(path)?;
        }

        let (writer_tx, writer_rx) = mpsc::channel(WRITER_CHANNEL_CAPACITY);
        let writer_handle = tokio::spawn(run_writer_loop(write_conn, writer_rx));

        Ok(Self {
            read_pool: ReadPool::new(db),
            writer_tx,
            writer_handle,
        })
    }

    /// Flushes dirty WAL pages, shuts down the single-writer actor, and awaits clean teardown.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if flushing the writer connection fails or the writer task panicked.
    pub async fn close(self) -> Result<(), StoreError> {
        let Self {
            read_pool,
            writer_tx,
            writer_handle,
        } = self;

        let mut flush_result = Ok(());
        let (reply_tx, reply_rx) = oneshot::channel();
        if writer_tx
            .send(WriteCommand::Shutdown { reply: reply_tx })
            .await
            .is_ok()
            && let Ok(res) = reply_rx.await
        {
            flush_result = res;
        }
        drop(writer_tx);

        if let Err(join_err) = writer_handle.await {
            return Err(StoreError::Database(format!(
                "writer actor failed during shutdown: {join_err}"
            )));
        }

        read_pool.clear();
        flush_result
    }

    async fn send_write<T>(
        &self,
        make_command: impl FnOnce(oneshot::Sender<Result<T, StoreError>>) -> WriteCommand,
    ) -> Result<T, StoreError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.writer_tx
            .send(make_command(reply_tx))
            .await
            .map_err(|_| StoreError::Closed)?;
        reply_rx.await.map_err(|_| StoreError::Closed)?
    }
}

impl Store for TursoStore {
    fn migrate(&self) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| WriteCommand::Migrate { reply })
                .await
        })
    }

    fn list_environments(&self) -> BoxFuture<'_, Result<Vec<EnvironmentRecord>, StoreError>> {
        self.list_environments_read()
    }

    fn create_project(
        &self,
        project: NewProject,
    ) -> BoxFuture<'_, Result<ProjectRecord, StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::CreateProject { project, reply })
            })
            .await
        })
    }

    fn get_project(
        &self,
        project_id: &ProjectId,
    ) -> BoxFuture<'_, Result<Option<ProjectRecord>, StoreError>> {
        self.get_project_read(project_id)
    }

    fn list_projects(
        &self,
        environment_id: Option<&EnvironmentId>,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StoreError>> {
        self.list_projects_read(environment_id)
    }

    fn delete_project(&self, project_id: &ProjectId) -> BoxFuture<'_, Result<(), StoreError>> {
        let project_id = project_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::DeleteProject { project_id, reply })
            })
            .await
        })
    }

    fn create_workspace(
        &self,
        workspace: NewWorkspace,
    ) -> BoxFuture<'_, Result<WorkspaceRecord, StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::CreateWorkspace { workspace, reply })
            })
            .await
        })
    }

    fn get_workspace(
        &self,
        workspace_id: &WorkspaceId,
    ) -> BoxFuture<'_, Result<Option<WorkspaceRecord>, StoreError>> {
        self.get_workspace_read(workspace_id)
    }

    fn list_workspaces(
        &self,
        project_id: Option<&ProjectId>,
    ) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StoreError>> {
        self.list_workspaces_read(project_id)
    }

    fn list_descendant_workspaces(
        &self,
        parent_workspace_id: &WorkspaceId,
    ) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StoreError>> {
        self.list_descendant_workspaces_read(parent_workspace_id)
    }

    fn delete_workspace(
        &self,
        workspace_id: &WorkspaceId,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let workspace_id = workspace_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::DeleteWorkspace {
                    workspace_id,
                    reply,
                })
            })
            .await
        })
    }

    fn delete_workspaces(
        &self,
        workspace_ids: &[WorkspaceId],
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let workspace_ids = workspace_ids.to_vec();
        Box::pin(async move {
            if workspace_ids.is_empty() {
                return Ok(());
            }
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::DeleteWorkspaces {
                    workspace_ids,
                    reply,
                })
            })
            .await
        })
    }

    fn create_provider_instance(
        &self,
        instance: NewProviderInstance,
    ) -> BoxFuture<'_, Result<ProviderInstanceRecord, StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::CreateProviderInstance { instance, reply })
            })
            .await
        })
    }

    fn get_provider_instance(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> BoxFuture<'_, Result<Option<ProviderInstanceRecord>, StoreError>> {
        self.get_provider_instance_read(instance_id)
    }

    fn set_provider_system_prompt(
        &self,
        instance_id: &ProviderInstanceId,
        append: Option<String>,
        updated_at_ms: i64,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let instance_id = instance_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::SetProviderSystemPrompt {
                    instance_id,
                    append,
                    updated_at_ms,
                    reply,
                })
            })
            .await
        })
    }

    fn update_provider_quota(
        &self,
        instance_id: &ProviderInstanceId,
        quota_json: String,
        updated_at_ms: i64,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let instance_id = instance_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::UpdateProviderQuota {
                    instance_id,
                    quota_json,
                    updated_at_ms,
                    reply,
                })
            })
            .await
        })
    }

    fn list_provider_instances(
        &self,
    ) -> BoxFuture<'_, Result<Vec<ProviderInstanceRecord>, StoreError>> {
        self.list_provider_instances_read()
    }

    fn delete_provider_instance(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let instance_id = instance_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Catalog(CatalogWrite::DeleteProviderInstance { instance_id, reply })
            })
            .await
        })
    }

    fn create_thread(&self, thread: NewThread) -> BoxFuture<'_, Result<ThreadRecord, StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::CreateThread { thread, reply })
            })
            .await
        })
    }

    fn get_thread(
        &self,
        thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<Option<ThreadRecord>, StoreError>> {
        self.get_thread_read(thread_id)
    }

    fn list_threads(
        &self,
        workspace_id: Option<&WorkspaceId>,
    ) -> BoxFuture<'_, Result<Vec<ThreadRecord>, StoreError>> {
        self.list_threads_read(workspace_id)
    }

    fn delete_thread(&self, thread_id: &ThreadId) -> BoxFuture<'_, Result<(), StoreError>> {
        let thread_id = thread_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::DeleteThread { thread_id, reply })
            })
            .await
        })
    }

    fn transition_thread_status(
        &self,
        thread_id: &ThreadId,
        expected: &ThreadStatus,
        next: ThreadStatus,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let thread_id = thread_id.clone();
        let expected = expected.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::TransitionThreadStatus {
                    thread_id,
                    expected,
                    next,
                    reply,
                })
            })
            .await
        })
    }

    fn thread_queues(
        &self,
        thread_id: Option<&ThreadId>,
    ) -> BoxFuture<'_, Result<HashMap<ThreadId, ThreadQueue>, StoreError>> {
        self.thread_queues_read(thread_id)
    }

    fn save_thread_queue(
        &self,
        thread_id: &ThreadId,
        queue: ThreadQueue,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let thread_id = thread_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::SaveThreadQueue {
                    thread_id,
                    queue,
                    reply,
                })
            })
            .await
        })
    }

    fn transition_thread_status_with_event(
        &self,
        commit: ThreadTransitionCommit,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::TransitionThreadStatusWithEvent {
                    commit: Box::new(commit),
                    reply,
                })
            })
            .await
        })
    }

    fn update_thread_provider_session(
        &self,
        thread_id: &ThreadId,
        provider_session_id: &str,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let thread_id = thread_id.clone();
        let provider_session_id = provider_session_id.to_owned();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::UpdateThreadProviderSession {
                    thread_id,
                    provider_session_id,
                    reply,
                })
            })
            .await
        })
    }

    fn add_thread_token_usage(
        &self,
        thread_id: &ThreadId,
        delta_input: u64,
        delta_output: u64,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let thread_id = thread_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::AddThreadTokenUsage {
                    thread_id,
                    delta_input,
                    delta_output,
                    reply,
                })
            })
            .await
        })
    }

    fn record_thread_usage_with_event(
        &self,
        thread_id: &ThreadId,
        delta_input: u64,
        delta_output: u64,
        event: NewEvent,
    ) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        let thread_id = thread_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::RecordThreadUsageWithEvent {
                    thread_id,
                    delta_input,
                    delta_output,
                    event,
                    reply,
                })
            })
            .await
        })
    }

    fn reconcile_interrupted_threads_on_boot(
        &self,
        error_code: &str,
        error_message: &str,
    ) -> BoxFuture<'_, Result<Vec<ReconciledThread>, StoreError>> {
        let error_code = error_code.to_owned();
        let error_message = error_message.to_owned();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Thread(ThreadWrite::ReconcileInterruptedThreads {
                    error_code,
                    error_message,
                    reply,
                })
            })
            .await
        })
    }

    fn append_event(&self, event: NewEvent) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| WriteCommand::Thread(ThreadWrite::AppendEvent { event, reply }))
                .await
        })
    }

    fn list_events_after(
        &self,
        after: EventSeq,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>> {
        self.list_events_after_read(after, limit)
    }

    fn list_thread_events(
        &self,
        thread_id: &ThreadId,
        after_seq: Option<EventSeq>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>> {
        self.list_thread_events_read(thread_id, after_seq, limit)
    }

    fn list_workspace_events_after(
        &self,
        after: EventSeq,
        workspace_id: Option<&WorkspaceId>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredWorkspaceEvent>, StoreError>> {
        self.list_workspace_events_after_read(after, workspace_id, limit)
    }

    fn latest_event_seq(&self) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        self.latest_event_seq_read()
    }

    fn focus_counts(&self) -> BoxFuture<'_, Result<FocusCounts, StoreError>> {
        self.focus_counts_read()
    }

    fn create_annotation(
        &self,
        annotation: NewAnnotation,
    ) -> BoxFuture<'_, Result<AnnotationRecord, StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Annotation(AnnotationWrite::CreateAnnotation { annotation, reply })
            })
            .await
        })
    }

    fn get_annotation(
        &self,
        annotation_id: &AnnotationId,
    ) -> BoxFuture<'_, Result<Option<AnnotationRecord>, StoreError>> {
        self.get_annotation_read(annotation_id)
    }

    fn list_annotations(
        &self,
        workspace_id: &WorkspaceId,
        status: Option<AnnotationStatus>,
        file_path: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<AnnotationRecord>, StoreError>> {
        self.list_annotations_read(workspace_id, status, file_path)
    }

    fn update_annotation(
        &self,
        annotation_id: &AnnotationId,
        patch: AnnotationPatch,
    ) -> BoxFuture<'_, Result<AnnotationRecord, StoreError>> {
        let annotation_id = annotation_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Annotation(AnnotationWrite::UpdateAnnotation {
                    annotation_id,
                    patch,
                    reply,
                })
            })
            .await
        })
    }

    fn delete_annotation(
        &self,
        annotation_id: &AnnotationId,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let annotation_id = annotation_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Annotation(AnnotationWrite::DeleteAnnotation {
                    annotation_id,
                    reply,
                })
            })
            .await
        })
    }

    fn mark_annotations_sent(
        &self,
        workspace_id: &WorkspaceId,
        annotation_ids: &[AnnotationId],
        sent_thread_id: &ThreadId,
        sent_turn_id: &TurnId,
        updated_at_ms: i64,
    ) -> BoxFuture<'_, Result<Vec<AnnotationRecord>, StoreError>> {
        let workspace_id = workspace_id.clone();
        let annotation_ids = annotation_ids.to_vec();
        let sent_thread_id = sent_thread_id.clone();
        let sent_turn_id = sent_turn_id.clone();
        Box::pin(async move {
            self.send_write(|reply| {
                WriteCommand::Annotation(AnnotationWrite::MarkAnnotationsSent {
                    workspace_id,
                    annotation_ids,
                    sent_thread_id,
                    sent_turn_id,
                    updated_at_ms,
                    reply,
                })
            })
            .await
        })
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TursoStore>();
};
