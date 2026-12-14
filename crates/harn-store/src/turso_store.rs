//! Embedded Turso (`0.8.4`) implementation of [`crate::Store`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::{self, Write as _};
use std::io;
use std::path::Path;
use std::sync::Mutex;

use harn_protocol::{
    AnnotationId, AnnotationStatus, EnvironmentId, EventSeq, FocusCounts, ProjectId,
    ProviderInstanceId, ThreadId, ThreadQueue, ThreadStatus, TurnId, WorkspaceId,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use turso::{Builder, Connection, Database, Value};

use crate::codec::{
    ANNOTATION_SELECT_COLUMNS, decode_annotation_row, decode_environment_row, decode_event_row,
    decode_project_row, decode_provider_instance_row, decode_thread_row,
    decode_workspace_event_row, decode_workspace_row, map_turso_error, req_i64, req_text, req_u32,
    req_u64,
};
use crate::error::StoreError;
use crate::models::{
    AnnotationPatch, AnnotationRecord, EnvironmentRecord, NewAnnotation, NewEvent, NewProject,
    NewProviderInstance, NewThread, NewWorkspace, ProjectRecord, ProviderInstanceRecord,
    ReconciledThread, StoredEvent, StoredWorkspaceEvent, ThreadRecord, ThreadTransitionCommit,
    WorkspaceRecord,
};
use crate::store::{BoxFuture, Store};
use crate::writer::{AnnotationWrite, CatalogWrite, ThreadWrite, WriteCommand, run_writer_loop};

/// Per-connection SQLite/Turso busy timeout in milliseconds (§2.1).
const BUSY_TIMEOUT_MS: u64 = 5_000;

/// Bounded command queue depth for the single-writer actor.
const WRITER_CHANNEL_CAPACITY: usize = 256;

/// Maximum number of idle PRAGMA-initialized read connections retained in the pool.
const MAX_POOLED_READ_CONNECTIONS: usize = 8;

/// Special Turso path denoting an in-memory database without filesystem persistence.
const IN_MEMORY_PATH: &str = ":memory:";

/// Lightweight pool of PRAGMA-initialized read connections isolated from the single writer.
struct ReadPool {
    db: Database,
    idle: Mutex<Vec<Connection>>,
}

impl ReadPool {
    fn new(db: Database) -> Self {
        Self {
            db,
            idle: Mutex::new(Vec::with_capacity(MAX_POOLED_READ_CONNECTIONS)),
        }
    }

    async fn acquire(&self) -> Result<PooledReadConn<'_>, StoreError> {
        // Turso futures are runtime-agnostic and complete synchronously on cache hits;
        // participate in Tokio's cooperative budget so tight read loops never starve the writer.
        tokio::task::coop::consume_budget().await;

        let cached = {
            let mut guard = self.idle.lock().expect("read pool mutex poisoned");
            guard.pop()
        };

        let conn = if let Some(conn) = cached {
            conn
        } else {
            let conn = self.db.connect().map_err(map_turso_error)?;
            configure_connection(&conn).await?;
            conn
        };

        Ok(PooledReadConn { pool: self, conn })
    }

    fn return_conn(&self, conn: Connection) {
        let mut guard = self.idle.lock().expect("read pool mutex poisoned");
        if guard.len() < MAX_POOLED_READ_CONNECTIONS {
            guard.push(conn);
        }
    }

    fn clear(&self) {
        let mut guard = self.idle.lock().expect("read pool mutex poisoned");
        guard.clear();
    }
}

/// Checked-out read connection that is only returned to the pool after a clean query completion.
struct PooledReadConn<'a> {
    pool: &'a ReadPool,
    conn: Connection,
}

impl PooledReadConn<'_> {
    fn connection(&self) -> &Connection {
        &self.conn
    }

    fn recycle(self) {
        self.pool.return_conn(self.conn);
    }
}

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
    /// connection execute `PRAGMA foreign_keys = ON` and `PRAGMA busy_timeout = 5000`, with
    /// `PRAGMA journal_mode = WAL` enabled on open.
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

async fn configure_connection(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update("foreign_keys", "ON")
        .await
        .map_err(map_turso_error)?;
    conn.pragma_update("busy_timeout", BUSY_TIMEOUT_MS)
        .await
        .map_err(map_turso_error)?;
    Ok(())
}

fn prepare_database_path(path: &Path) -> Result<(), StoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        #[cfg(unix)]
        let parent_existed = parent.exists();
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder.create(parent)?;
        #[cfg(unix)]
        if !parent_existed {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

fn harden_database_file_permissions(path: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(path, mode.clone())?;
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let sidecar_path = std::path::PathBuf::from(sidecar);
            if sidecar_path.exists() {
                std::fs::set_permissions(&sidecar_path, mode.clone())?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;

    Ok(())
}

impl Store for TursoStore {
    fn migrate(&self) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.send_write(|reply| WriteCommand::Migrate { reply })
                .await
        })
    }

    fn list_environments(&self) -> BoxFuture<'_, Result<Vec<EnvironmentRecord>, StoreError>> {
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT id, kind, label, ssh_alias, ssh_target, remote_arch, harnd_version, \
                            created_at_ms, updated_at_ms \
                     FROM environments \
                     ORDER BY created_at_ms ASC, id ASC",
                    (),
                )
                .await
                .map_err(map_turso_error)?;

            let mut records = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                records.push(decode_environment_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(records)
        })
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
        let project_id = project_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT id, environment_id, name, root_path, default_base_ref, \
                            shared_config_json, created_at_ms, updated_at_ms \
                     FROM projects \
                     WHERE id = ?1",
                    [Value::Text(project_id)],
                )
                .await
                .map_err(map_turso_error)?;

            let record = match rows.next().await.map_err(map_turso_error)? {
                Some(row) => Some(decode_project_row(&row)?),
                None => None,
            };
            while rows.next().await.map_err(map_turso_error)?.is_some() {}
            drop(rows);
            guard.recycle();
            Ok(record)
        })
    }

    fn list_projects(
        &self,
        environment_id: Option<&EnvironmentId>,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StoreError>> {
        let env_filter = environment_id.map(|id| id.as_str().to_owned());
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match env_filter {
                Some(env_id) => guard
                    .connection()
                    .query(
                        "SELECT id, environment_id, name, root_path, default_base_ref, \
                                shared_config_json, created_at_ms, updated_at_ms \
                         FROM projects \
                         WHERE environment_id = ?1 \
                         ORDER BY created_at_ms ASC, id ASC",
                        [Value::Text(env_id)],
                    )
                    .await
                    .map_err(map_turso_error)?,
                None => guard
                    .connection()
                    .query(
                        "SELECT id, environment_id, name, root_path, default_base_ref, \
                                shared_config_json, created_at_ms, updated_at_ms \
                         FROM projects \
                         ORDER BY created_at_ms ASC, id ASC",
                        (),
                    )
                    .await
                    .map_err(map_turso_error)?,
            };

            let mut records = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                records.push(decode_project_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(records)
        })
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
        let workspace_id = workspace_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT id, project_id, parent_workspace_id, name, vcs_kind, path, \
                            branch_or_change, base_ref, preview_port, memory_limit_mb, \
                            sort_order, created_at_ms, updated_at_ms \
                     FROM workspaces \
                     WHERE id = ?1",
                    [Value::Text(workspace_id)],
                )
                .await
                .map_err(map_turso_error)?;

            let record = match rows.next().await.map_err(map_turso_error)? {
                Some(row) => Some(decode_workspace_row(&row)?),
                None => None,
            };
            while rows.next().await.map_err(map_turso_error)?.is_some() {}
            drop(rows);
            guard.recycle();
            Ok(record)
        })
    }

    fn list_workspaces(
        &self,
        project_id: Option<&ProjectId>,
    ) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StoreError>> {
        let project_filter = project_id.map(|id| id.as_str().to_owned());
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match project_filter {
                Some(pid) => guard
                    .connection()
                    .query(
                        "SELECT id, project_id, parent_workspace_id, name, vcs_kind, path, \
                                branch_or_change, base_ref, preview_port, memory_limit_mb, \
                                sort_order, created_at_ms, updated_at_ms \
                         FROM workspaces \
                         WHERE project_id = ?1 \
                         ORDER BY sort_order ASC, created_at_ms ASC, id ASC",
                        [Value::Text(pid)],
                    )
                    .await
                    .map_err(map_turso_error)?,
                None => guard
                    .connection()
                    .query(
                        "SELECT id, project_id, parent_workspace_id, name, vcs_kind, path, \
                                branch_or_change, base_ref, preview_port, memory_limit_mb, \
                                sort_order, created_at_ms, updated_at_ms \
                         FROM workspaces \
                         ORDER BY project_id ASC, sort_order ASC, created_at_ms ASC, id ASC",
                        (),
                    )
                    .await
                    .map_err(map_turso_error)?,
            };

            let mut records = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                records.push(decode_workspace_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(records)
        })
    }

    fn list_descendant_workspaces(
        &self,
        parent_workspace_id: &WorkspaceId,
    ) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StoreError>> {
        let root_id = parent_workspace_id.clone();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut visited = HashSet::from([root_id.clone()]);
            let mut queue = VecDeque::from([root_id]);
            let mut descendants = Vec::new();

            while let Some(parent_id) = queue.pop_front() {
                let mut rows = guard
                    .connection()
                    .query(
                        "SELECT id, project_id, parent_workspace_id, name, vcs_kind, path, \
                                branch_or_change, base_ref, preview_port, memory_limit_mb, \
                                sort_order, created_at_ms, updated_at_ms \
                         FROM workspaces \
                         WHERE parent_workspace_id = ?1 \
                         ORDER BY sort_order ASC, created_at_ms ASC, id ASC",
                        [Value::Text(parent_id.as_str().to_owned())],
                    )
                    .await
                    .map_err(map_turso_error)?;

                while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                    let record = decode_workspace_row(&row)?;
                    if visited.insert(record.id.clone()) {
                        queue.push_back(record.id.clone());
                        descendants.push(record);
                    }
                }
                drop(rows);
            }

            guard.recycle();
            Ok(descendants)
        })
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
        let instance_id = instance_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT id, driver_kind, acp_registry_id, label, isolated_home_dir, \
                            quota_snapshot_json, quota_updated_at_ms, created_at_ms, updated_at_ms, system_prompt_append \
                     FROM provider_instances \
                     WHERE id = ?1",
                    [Value::Text(instance_id)],
                )
                .await
                .map_err(map_turso_error)?;

            let record = match rows.next().await.map_err(map_turso_error)? {
                Some(row) => Some(decode_provider_instance_row(&row)?),
                None => None,
            };
            while rows.next().await.map_err(map_turso_error)?.is_some() {}
            drop(rows);
            guard.recycle();
            Ok(record)
        })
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
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT id, driver_kind, acp_registry_id, label, isolated_home_dir, \
                            quota_snapshot_json, quota_updated_at_ms, created_at_ms, updated_at_ms, system_prompt_append \
                     FROM provider_instances \
                     ORDER BY created_at_ms ASC, id ASC",
                    (),
                )
                .await
                .map_err(map_turso_error)?;

            let mut records = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                records.push(decode_provider_instance_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(records)
        })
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
        let thread_id = thread_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT id, workspace_id, parent_thread_id, provider_instance_id, model_id, \
                            permission_mode, provider_session_id, title, status, active_turn_id, \
                            pending_approval_id, error_code, error_message, total_input_tokens, \
                            total_output_tokens, created_at_ms, updated_at_ms \
                     FROM threads \
                     WHERE id = ?1",
                    [Value::Text(thread_id)],
                )
                .await
                .map_err(map_turso_error)?;

            let record = match rows.next().await.map_err(map_turso_error)? {
                Some(row) => Some(decode_thread_row(&row)?),
                None => None,
            };
            while rows.next().await.map_err(map_turso_error)?.is_some() {}
            drop(rows);
            guard.recycle();
            Ok(record)
        })
    }

    fn list_threads(
        &self,
        workspace_id: Option<&WorkspaceId>,
    ) -> BoxFuture<'_, Result<Vec<ThreadRecord>, StoreError>> {
        let ws_filter = workspace_id.map(|id| id.as_str().to_owned());
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match ws_filter {
                Some(wid) => guard
                    .connection()
                    .query(
                        "SELECT id, workspace_id, parent_thread_id, provider_instance_id, model_id, \
                                permission_mode, provider_session_id, title, status, active_turn_id, \
                                pending_approval_id, error_code, error_message, total_input_tokens, \
                                total_output_tokens, created_at_ms, updated_at_ms \
                         FROM threads \
                         WHERE workspace_id = ?1 \
                         ORDER BY created_at_ms ASC, id ASC",
                        [Value::Text(wid)],
                    )
                    .await
                    .map_err(map_turso_error)?,
                None => guard
                    .connection()
                    .query(
                        "SELECT id, workspace_id, parent_thread_id, provider_instance_id, model_id, \
                                permission_mode, provider_session_id, title, status, active_turn_id, \
                                pending_approval_id, error_code, error_message, total_input_tokens, \
                                total_output_tokens, created_at_ms, updated_at_ms \
                         FROM threads \
                         ORDER BY created_at_ms ASC, id ASC",
                        (),
                    )
                    .await
                    .map_err(map_turso_error)?,
            };

            let mut records = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                records.push(decode_thread_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(records)
        })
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
        let id = thread_id.cloned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match id {
                Some(id) => guard.connection().query(
                    "SELECT thread_id, revision, paused, items_json FROM thread_queues WHERE thread_id = ?1",
                    [id.as_str()],
                ).await,
                None => guard.connection().query(
                    "SELECT thread_id, revision, paused, items_json FROM thread_queues", (),
                ).await,
            }.map_err(map_turso_error)?;
            let mut queues = HashMap::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                let id = ThreadId::try_new(req_text(&row, 0, "thread_queues.thread_id")?)?;
                queues.insert(
                    id,
                    ThreadQueue {
                        revision: req_u64(&row, 1, "thread_queues.revision")?,
                        paused: req_i64(&row, 2, "thread_queues.paused")? != 0,
                        items: serde_json::from_str(&req_text(
                            &row,
                            3,
                            "thread_queues.items_json",
                        )?)?,
                    },
                );
            }
            drop(rows);
            guard.recycle();
            Ok(queues)
        })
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
        Box::pin(async move {
            if limit == 0 {
                return Ok(Vec::new());
            }

            let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT seq, thread_id, turn_id, kind, payload_json, created_at_ms \
                     FROM events \
                     WHERE seq > ?1 \
                     ORDER BY seq ASC \
                     LIMIT ?2",
                    [Value::Integer(after.as_i64()), Value::Integer(sql_limit)],
                )
                .await
                .map_err(map_turso_error)?;

            let mut events = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                events.push(decode_event_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(events)
        })
    }

    fn list_thread_events(
        &self,
        thread_id: &ThreadId,
        after_seq: Option<EventSeq>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>> {
        let thread_id = thread_id.as_str().to_owned();
        let after = after_seq.unwrap_or(EventSeq::ZERO);
        Box::pin(async move {
            if limit == 0 {
                return Ok(Vec::new());
            }

            let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT seq, thread_id, turn_id, kind, payload_json, created_at_ms \
                     FROM events \
                     WHERE thread_id = ?1 AND seq > ?2 \
                     ORDER BY seq ASC \
                     LIMIT ?3",
                    [
                        Value::Text(thread_id),
                        Value::Integer(after.as_i64()),
                        Value::Integer(sql_limit),
                    ],
                )
                .await
                .map_err(map_turso_error)?;

            let mut events = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                events.push(decode_event_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(events)
        })
    }

    fn list_workspace_events_after(
        &self,
        after: EventSeq,
        workspace_id: Option<&WorkspaceId>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredWorkspaceEvent>, StoreError>> {
        let ws_filter = workspace_id.map(|id| id.as_str().to_owned());
        Box::pin(async move {
            if limit == 0 {
                return Ok(Vec::new());
            }

            let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let guard = self.read_pool.acquire().await?;
            let mut rows = match ws_filter {
                Some(wid) => guard
                    .connection()
                    .query(
                        "SELECT e.seq, e.thread_id, t.workspace_id, e.turn_id, e.kind, \
                                e.payload_json, e.created_at_ms \
                         FROM events e \
                         JOIN threads t ON t.id = e.thread_id \
                         WHERE e.seq > ?1 AND t.workspace_id = ?2 \
                         ORDER BY e.seq ASC \
                         LIMIT ?3",
                        [
                            Value::Integer(after.as_i64()),
                            Value::Text(wid),
                            Value::Integer(sql_limit),
                        ],
                    )
                    .await
                    .map_err(map_turso_error)?,
                None => guard
                    .connection()
                    .query(
                        "SELECT e.seq, e.thread_id, t.workspace_id, e.turn_id, e.kind, \
                                e.payload_json, e.created_at_ms \
                         FROM events e \
                         JOIN threads t ON t.id = e.thread_id \
                         WHERE e.seq > ?1 \
                         ORDER BY e.seq ASC \
                         LIMIT ?2",
                        [Value::Integer(after.as_i64()), Value::Integer(sql_limit)],
                    )
                    .await
                    .map_err(map_turso_error)?,
            };

            let mut events = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                events.push(decode_workspace_event_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(events)
        })
    }

    fn latest_event_seq(&self) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query("SELECT last_seq FROM event_seq_state WHERE id = 1", ())
                .await
                .map_err(map_turso_error)?;

            let seq = match rows.next().await.map_err(map_turso_error)? {
                Some(row) => EventSeq::new(req_i64(&row, 0, "event_seq_state.last_seq")?),
                None => EventSeq::ZERO,
            };
            while rows.next().await.map_err(map_turso_error)?.is_some() {}
            drop(rows);
            guard.recycle();
            Ok(seq)
        })
    }

    fn focus_counts(&self) -> BoxFuture<'_, Result<FocusCounts, StoreError>> {
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .connection()
                .query(
                    "SELECT status, COUNT(*) \
                     FROM threads \
                     WHERE status IN ('needs_decision', 'ready', 'error') \
                     GROUP BY status",
                    (),
                )
                .await
                .map_err(map_turso_error)?;

            let mut counts = FocusCounts::default();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                let status = req_text(&row, 0, "threads.status")?;
                let count = req_u32(&row, 1, "threads.focus_count")?;
                match status.as_str() {
                    "needs_decision" => counts.needs_decision = count,
                    "ready" => counts.ready = count,
                    "error" => counts.error = count,
                    other => {
                        return Err(StoreError::CorruptedData {
                            location: "threads.status",
                            detail: format!("unexpected status in focus_counts query: {other:?}"),
                        });
                    }
                }
            }
            drop(rows);
            guard.recycle();
            Ok(counts)
        })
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
        let id = annotation_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let sql =
                format!("SELECT {ANNOTATION_SELECT_COLUMNS} FROM diff_annotations WHERE id = ?1");
            let mut rows = guard
                .connection()
                .query(&sql, [Value::Text(id)])
                .await
                .map_err(map_turso_error)?;
            let record = match rows.next().await.map_err(map_turso_error)? {
                Some(row) => Some(decode_annotation_row(&row)?),
                None => None,
            };
            while rows.next().await.map_err(map_turso_error)?.is_some() {}
            drop(rows);
            guard.recycle();
            Ok(record)
        })
    }

    fn list_annotations(
        &self,
        workspace_id: &WorkspaceId,
        status: Option<AnnotationStatus>,
        file_path: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<AnnotationRecord>, StoreError>> {
        let wid = workspace_id.as_str().to_owned();
        let status_str = status.map(|s| s.as_str().to_owned());
        let path_filter = file_path.map(str::to_owned);
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut sql = format!(
                "SELECT {ANNOTATION_SELECT_COLUMNS} FROM diff_annotations WHERE workspace_id = ?1"
            );
            let mut params = vec![Value::Text(wid)];
            if let Some(status_val) = status_str {
                params.push(Value::Text(status_val));
                let idx = params.len();
                let _ = write!(sql, " AND status = ?{idx}");
            }
            if let Some(path_val) = path_filter {
                params.push(Value::Text(path_val));
                let idx = params.len();
                let _ = write!(sql, " AND file_path = ?{idx}");
            }
            sql.push_str(" ORDER BY file_path ASC, start_line ASC, created_at_ms ASC, id ASC");

            let mut rows = guard
                .connection()
                .query(&sql, params)
                .await
                .map_err(map_turso_error)?;
            let mut annotations = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                annotations.push(decode_annotation_row(&row)?);
            }
            drop(rows);
            guard.recycle();
            Ok(annotations)
        })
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
