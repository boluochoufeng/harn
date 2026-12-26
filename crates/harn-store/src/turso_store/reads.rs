//! Read-pool SQL queries for [`super::TursoStore`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use harn_protocol::{
    AnnotationId, AnnotationStatus, EnvironmentId, EventKind, EventSeq, FocusCounts, ProjectId,
    ProviderInstanceId, ThreadId, ThreadQueue, WorkspaceId,
};
use turso::{IntoParams, Rows, Value};

use super::codec::{
    ANNOTATION_SELECT_COLUMNS, decode_annotation_row, decode_environment_row, decode_event_row,
    decode_project_row, decode_provider_instance_row, decode_thread_row,
    decode_workspace_event_row, decode_workspace_row, map_turso_error, req_i64, req_text, req_u32,
    req_u64,
};
use crate::error::StoreError;
use crate::models::{
    AnnotationRecord, EnvironmentRecord, ProjectRecord, ProviderInstanceRecord, StoredEvent,
    StoredWorkspaceEvent, ThreadRecord, WorkspaceRecord,
};
use crate::store::BoxFuture;

use super::TursoStore;
use super::pool::PooledReadConn;

impl PooledReadConn<'_> {
    // Only fixed SQL belongs in the per-connection statement cache.
    async fn query_cached(
        &self,
        sql: &'static str,
        params: impl IntoParams,
    ) -> turso::Result<Rows> {
        self.connection()
            .prepare_cached(sql)
            .await?
            .query(params)
            .await
    }
}

impl TursoStore {
    pub(super) fn list_environments_read(
        &self,
    ) -> BoxFuture<'_, Result<Vec<EnvironmentRecord>, StoreError>> {
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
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

    pub(super) fn get_project_read(
        &self,
        project_id: &ProjectId,
    ) -> BoxFuture<'_, Result<Option<ProjectRecord>, StoreError>> {
        let project_id = project_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
                    "SELECT p.id, p.environment_id, p.name, p.root_path, p.default_base_ref, \
                            p.shared_config_json, p.created_at_ms, p.updated_at_ms, w.id \
                     FROM projects p LEFT JOIN workspaces w \
                         ON w.project_id = p.id \
                        AND w.vcs_kind IN ('project_folder', 'plain_directory') \
                     WHERE p.id = ?1",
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

    pub(super) fn list_projects_read(
        &self,
        environment_id: Option<&EnvironmentId>,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StoreError>> {
        let env_filter = environment_id.map(|id| id.as_str().to_owned());
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match env_filter {
                Some(env_id) => guard
                    .query_cached(
                        "SELECT p.id, p.environment_id, p.name, p.root_path, p.default_base_ref, \
                                p.shared_config_json, p.created_at_ms, p.updated_at_ms, w.id \
                         FROM projects p LEFT JOIN workspaces w \
                         ON w.project_id = p.id \
                        AND w.vcs_kind IN ('project_folder', 'plain_directory') \
                         WHERE p.environment_id = ?1 \
                         ORDER BY p.created_at_ms ASC, p.id ASC",
                        [Value::Text(env_id)],
                    )
                    .await
                    .map_err(map_turso_error)?,
                None => guard
                    .query_cached(
                        "SELECT p.id, p.environment_id, p.name, p.root_path, p.default_base_ref, \
                                p.shared_config_json, p.created_at_ms, p.updated_at_ms, w.id \
                         FROM projects p LEFT JOIN workspaces w \
                         ON w.project_id = p.id \
                        AND w.vcs_kind IN ('project_folder', 'plain_directory') \
                         ORDER BY p.created_at_ms ASC, p.id ASC",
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

    pub(super) fn get_workspace_read(
        &self,
        workspace_id: &WorkspaceId,
    ) -> BoxFuture<'_, Result<Option<WorkspaceRecord>, StoreError>> {
        let workspace_id = workspace_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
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

    pub(super) fn list_workspaces_read(
        &self,
        project_id: Option<&ProjectId>,
    ) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StoreError>> {
        let project_filter = project_id.map(|id| id.as_str().to_owned());
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match project_filter {
                Some(pid) => guard
                    .query_cached(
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
                    .query_cached(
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

    pub(super) fn list_descendant_workspaces_read(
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
                    .query_cached(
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

    pub(super) fn get_provider_instance_read(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> BoxFuture<'_, Result<Option<ProviderInstanceRecord>, StoreError>> {
        let instance_id = instance_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
                    "SELECT id, driver_kind, isolation, label, system_prompt, worker_access, revision, created_at_ms, updated_at_ms \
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

    pub(super) fn list_provider_instances_read(
        &self,
    ) -> BoxFuture<'_, Result<Vec<ProviderInstanceRecord>, StoreError>> {
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
                    "SELECT id, driver_kind, isolation, label, system_prompt, worker_access, revision, created_at_ms, updated_at_ms \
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

    /// Reads durable quota reports and runtime limits in account order.
    pub(super) fn list_provider_quotas_read(
        &self,
    ) -> BoxFuture<'_, Result<Vec<crate::ProviderQuotaRecord>, StoreError>> {
        use super::codec::{opt_i64, opt_text, req_text};
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard.query_cached(
                "SELECT instance_id, snapshot_json, snapshot_at_ms, limited_at_ms, limit_reset_at_ms
                 FROM provider_quotas ORDER BY instance_id", (),
            ).await.map_err(map_turso_error)?;
            let mut records = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                records.push(crate::ProviderQuotaRecord {
                    instance_id: ProviderInstanceId::try_new(req_text(
                        &row,
                        0,
                        "provider_quotas.instance_id",
                    )?)?,
                    snapshot_json: opt_text(&row, 1, "provider_quotas.snapshot_json")?,
                    snapshot_at_ms: opt_i64(&row, 2, "provider_quotas.snapshot_at_ms")?,
                    limited_at_ms: opt_i64(&row, 3, "provider_quotas.limited_at_ms")?,
                    limit_reset_at_ms: opt_i64(&row, 4, "provider_quotas.limit_reset_at_ms")?,
                });
            }
            drop(rows);
            guard.recycle();
            Ok(records)
        })
    }
    /// Resolves workspace and project names for threads blocking account removal.
    pub(super) fn list_provider_referencing_threads_read(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> BoxFuture<'_, Result<Vec<harn_protocol::ProviderReferencingThread>, StoreError>> {
        let id = instance_id.to_string();
        use super::codec::{decode_role, decode_thread_status_at, req_text};
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard.query_cached(
                "SELECT t.id, w.id, w.name, p.id, p.name, t.title, t.status, t.active_turn_id,
                        t.pending_approval_id, t.error_code, t.error_message, t.dispatch_depth
                 FROM threads t
                 JOIN workspaces w ON w.id = t.workspace_id
                 JOIN projects p ON p.id = w.project_id
                 WHERE t.provider_instance_id = ?1
                 ORDER BY CASE WHEN t.status IN ('running', 'needs_decision', 'error') THEN 0 ELSE 1 END,
                          t.updated_at_ms DESC, t.id ASC",
                [id],
            ).await.map_err(map_turso_error)?;
            let mut records = Vec::new();
            while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                records.push(harn_protocol::ProviderReferencingThread {
                    thread_id: ThreadId::try_new(req_text(&row, 0, "threads.id")?)?,
                    workspace_id: WorkspaceId::try_new(req_text(&row, 1, "workspaces.id")?)?,
                    workspace_name: req_text(&row, 2, "workspaces.name")?,
                    project_id: ProjectId::try_new(req_text(&row, 3, "projects.id")?)?,
                    project_name: req_text(&row, 4, "projects.name")?,
                    title: req_text(&row, 5, "threads.title")?,
                    status: decode_thread_status_at(&row, 6)?,
                    role: decode_role(&row, 11)?,
                });
            }
            drop(rows);
            guard.recycle();
            Ok(records)
        })
    }
    pub(super) fn get_thread_read(
        &self,
        thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<Option<ThreadRecord>, StoreError>> {
        let thread_id = thread_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
                    "SELECT id, workspace_id, parent_thread_id, provider_instance_id, model_id, \
                            permission_mode, provider_session_id, title, status, active_turn_id, \
                            pending_approval_id, error_code, error_message, total_input_tokens, \
                            total_output_tokens, created_at_ms, updated_at_ms, dispatch_depth, hold_auto_wake \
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

    pub(super) fn list_threads_read(
        &self,
        workspace_id: Option<&WorkspaceId>,
    ) -> BoxFuture<'_, Result<Vec<ThreadRecord>, StoreError>> {
        let ws_filter = workspace_id.map(|id| id.as_str().to_owned());
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match ws_filter {
                Some(wid) => guard
                    .query_cached(
                        "SELECT id, workspace_id, parent_thread_id, provider_instance_id, model_id, \
                                permission_mode, provider_session_id, title, status, active_turn_id, \
                                pending_approval_id, error_code, error_message, total_input_tokens, \
                                total_output_tokens, created_at_ms, updated_at_ms, dispatch_depth, hold_auto_wake \
                         FROM threads \
                         WHERE workspace_id = ?1 \
                         ORDER BY created_at_ms ASC, id ASC",
                        [Value::Text(wid)],
                    )
                    .await
                    .map_err(map_turso_error)?,
                None => guard
                    .query_cached(
                        "SELECT id, workspace_id, parent_thread_id, provider_instance_id, model_id, \
                                permission_mode, provider_session_id, title, status, active_turn_id, \
                                pending_approval_id, error_code, error_message, total_input_tokens, \
                                total_output_tokens, created_at_ms, updated_at_ms, dispatch_depth, hold_auto_wake \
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

    pub(super) fn thread_queues_read(
        &self,
        thread_id: Option<&ThreadId>,
    ) -> BoxFuture<'_, Result<HashMap<ThreadId, ThreadQueue>, StoreError>> {
        let id = thread_id.cloned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = match id {
                Some(id) => guard.query_cached(
                    "SELECT thread_id, revision, paused, items_json FROM thread_queues WHERE thread_id = ?1",
                    [id.as_str()],
                ).await,
                None => guard.query_cached(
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

    pub(super) fn list_events_after_read(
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
                .query_cached(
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

    pub(super) fn list_thread_events_read(
        &self,
        thread_id: &ThreadId,
        after_seq: Option<EventSeq>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>> {
        self.thread_page(
            thread_id,
            "SELECT seq, thread_id, turn_id, kind, payload_json, created_at_ms \
             FROM events WHERE thread_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
            Some(after_seq.unwrap_or(EventSeq::ZERO)),
            limit,
        )
    }

    pub(super) fn list_thread_events_before_read(
        &self,
        thread_id: &ThreadId,
        before: Option<EventSeq>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>> {
        let sql = if before.is_some() {
            "SELECT seq, thread_id, turn_id, kind, payload_json, created_at_ms \
             FROM events WHERE thread_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3"
        } else {
            "SELECT seq, thread_id, turn_id, kind, payload_json, created_at_ms \
             FROM events WHERE thread_id = ?1 ORDER BY seq DESC LIMIT ?2"
        };
        self.thread_page(thread_id, sql, before, limit)
    }

    pub(super) fn latest_turn_completed_seq_read(
        &self,
        thread_id: &ThreadId,
    ) -> BoxFuture<'_, Result<Option<EventSeq>, StoreError>> {
        let id = thread_id.as_str().to_owned();
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
                    "SELECT seq FROM events WHERE thread_id = ?1 AND kind = ?2 \
                     ORDER BY seq DESC LIMIT 1",
                    [
                        Value::Text(id),
                        Value::Text(EventKind::TurnCompleted.as_str().to_owned()),
                    ],
                )
                .await
                .map_err(map_turso_error)?;
            let seq = rows
                .next()
                .await
                .map_err(map_turso_error)?
                .map(|row| req_i64(&row, 0, "events.seq").map(EventSeq::new))
                .transpose()?;
            drop(rows);
            guard.recycle();
            Ok(seq)
        })
    }

    fn thread_page(
        &self,
        thread_id: &ThreadId,
        sql: &'static str,
        bound: Option<EventSeq>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<StoredEvent>, StoreError>> {
        if limit == 0 {
            return Box::pin(async { Ok(Vec::new()) });
        }
        let thread_id = Value::Text(thread_id.as_str().to_owned());
        Box::pin(async move {
            let limit = Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX));
            let guard = self.read_pool.acquire().await?;
            let mut rows = match bound {
                Some(seq) => {
                    guard
                        .query_cached(sql, [thread_id, Value::Integer(seq.as_i64()), limit])
                        .await
                }
                None => guard.query_cached(sql, [thread_id, limit]).await,
            }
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

    pub(super) fn list_workspace_events_after_read(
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
                    .query_cached(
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
                    .query_cached(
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

    pub(super) fn latest_event_seq_read(&self) -> BoxFuture<'_, Result<EventSeq, StoreError>> {
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached("SELECT last_seq FROM event_seq_state WHERE id = 1", ())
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

    pub(super) fn focus_counts_read(&self) -> BoxFuture<'_, Result<FocusCounts, StoreError>> {
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut rows = guard
                .query_cached(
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

    pub(super) fn get_annotation_read(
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

    pub(super) fn list_annotations_read(
        &self,
        workspace_id: &WorkspaceId,
        status: Option<AnnotationStatus>,
        file_path: Option<&str>,
    ) -> BoxFuture<'_, Result<crate::AnnotationSnapshot, StoreError>> {
        let wid = workspace_id.as_str().to_owned();
        let status_str = status.map(|s| s.as_str().to_owned());
        let path_filter = file_path.map(str::to_owned);
        Box::pin(async move {
            let guard = self.read_pool.acquire().await?;
            let mut sql = format!(
                "SELECT {ANNOTATION_SELECT_COLUMNS} FROM diff_annotations WHERE workspace_id = ?1"
            );
            guard
                .connection()
                .execute("BEGIN DEFERRED", ())
                .await
                .map_err(map_turso_error)?;
            let pending_batches = super::writer::pending_batches(guard.connection(), &wid).await?;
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
            guard
                .connection()
                .execute("COMMIT", ())
                .await
                .map_err(map_turso_error)?;
            guard.recycle();
            Ok(crate::AnnotationSnapshot {
                annotations,
                pending_batches,
            })
        })
    }
}
