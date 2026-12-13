//! Single-writer actor serializing all Turso write statements on one dedicated connection.

use std::time::{SystemTime, UNIX_EPOCH};

use harn_protocol::{
    AnnotationId, AnnotationStatus, EnvironmentId, EventKind, EventSeq, ProjectId,
    ProviderInstanceId, ThreadId, ThreadQueue, ThreadStatus, TurnId, WorkspaceId,
};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, trace};
use turso::transaction::{Transaction, TransactionBehavior};
use turso::{BatchStatement, Connection, Value};

use crate::codec::{
    ANNOTATION_SELECT_COLUMNS, decode_annotation_row, decode_thread_status_at, map_turso_error,
    opt_i64_value, opt_str_value, opt_string_value, opt_text, req_i64, req_text,
};
use crate::error::StoreError;
use crate::models::{
    AnnotationPatch, AnnotationRecord, EnvironmentKind, NewAnnotation, NewEvent, NewProject,
    NewProviderInstance, NewThread, NewWorkspace, ProjectRecord, ProviderInstanceRecord,
    ReconciledThread, ThreadRecord, WorkspaceRecord, encode_thread_status, status_label,
    validate_event_payload_json, validate_thread_status_transition,
};

/// Embedded DDL for initial schema migration `0001_init`.
const MIGRATION_0001_INIT_SQL: &str = include_str!("../migrations/0001_init.sql");

/// Version number recorded in `schema_migrations` for `0001_init.sql`.
const MIGRATION_0001_VERSION: i64 = 1;

/// Canonical migration name recorded in `schema_migrations`.
const MIGRATION_0001_NAME: &str = "0001_init";

/// Adds durable follow-up queues to existing installations.
const MIGRATION_0002_SQL: &str = include_str!("../migrations/0002_thread_queues.sql");

/// Version number recorded in `schema_migrations` for the queue table.
const MIGRATION_0002_VERSION: i64 = 2;

/// Canonical migration name recorded in `schema_migrations`.
const MIGRATION_0002_NAME: &str = "0002_thread_queues";

/// Widens the events table constraint to accept provider plan snapshots.
const MIGRATION_0003_SQL: &str = include_str!("../migrations/0003_plan_updated.sql");

/// Schema version containing the expanded event vocabulary.
const MIGRATION_0003_VERSION: i64 = 3;

/// Canonical migration name recorded in `schema_migrations`.
const MIGRATION_0003_NAME: &str = "0003_plan_updated";

/// Adds receiving turn lineage (`sent_turn_id`) onto `diff_annotations`.
const MIGRATION_0004_SQL: &str = include_str!("../migrations/0004_annotation_sent_turn.sql");

/// Schema version adding `diff_annotations.sent_turn_id`.
const MIGRATION_0004_VERSION: i64 = 4;

/// Canonical migration name recorded in `schema_migrations`.
const MIGRATION_0004_NAME: &str = "0004_annotation_sent_turn";

/// Adds optional per-instance instructions to session handshakes.
const MIGRATION_0005_SQL: &str = include_str!("../migrations/0005_provider_system_prompt.sql");

/// Schema version containing the provider prompt column.
const MIGRATION_0005_VERSION: i64 = 5;

/// Canonical migration name recorded in `schema_migrations`.
const MIGRATION_0005_NAME: &str = "0005_provider_system_prompt";

/// Default display label for the bootstrapped local execution environment.
const LOCAL_ENVIRONMENT_LABEL: &str = "Local";

/// Write command processed sequentially by the single-writer actor.
pub(crate) enum WriteCommand {
    Migrate {
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    CreateProject {
        project: NewProject,
        reply: oneshot::Sender<Result<ProjectRecord, StoreError>>,
    },
    DeleteProject {
        project_id: ProjectId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    CreateWorkspace {
        workspace: NewWorkspace,
        reply: oneshot::Sender<Result<WorkspaceRecord, StoreError>>,
    },
    DeleteWorkspace {
        workspace_id: WorkspaceId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    DeleteWorkspaces {
        workspace_ids: Vec<WorkspaceId>,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    CreateProviderInstance {
        instance: NewProviderInstance,
        reply: oneshot::Sender<Result<ProviderInstanceRecord, StoreError>>,
    },
    DeleteProviderInstance {
        instance_id: ProviderInstanceId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    SetProviderSystemPrompt {
        instance_id: ProviderInstanceId,
        append: Option<String>,
        updated_at_ms: i64,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    UpdateProviderQuota {
        instance_id: ProviderInstanceId,
        quota_json: String,
        updated_at_ms: i64,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    CreateThread {
        thread: NewThread,
        reply: oneshot::Sender<Result<ThreadRecord, StoreError>>,
    },
    DeleteThread {
        thread_id: ThreadId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    TransitionThreadStatus {
        thread_id: ThreadId,
        expected: ThreadStatus,
        next: ThreadStatus,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    SaveThreadQueue {
        thread_id: ThreadId,
        queue: ThreadQueue,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    TransitionThreadStatusWithEvent {
        queue: Option<ThreadQueue>,
        thread_id: ThreadId,
        expected: ThreadStatus,
        next: ThreadStatus,
        event: NewEvent,
        reply: oneshot::Sender<Result<EventSeq, StoreError>>,
    },
    UpdateThreadProviderSession {
        thread_id: ThreadId,
        provider_session_id: String,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    AddThreadTokenUsage {
        thread_id: ThreadId,
        delta_input: u64,
        delta_output: u64,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    RecordThreadUsageWithEvent {
        thread_id: ThreadId,
        delta_input: u64,
        delta_output: u64,
        event: NewEvent,
        reply: oneshot::Sender<Result<EventSeq, StoreError>>,
    },
    ReconcileInterruptedThreads {
        error_code: String,
        error_message: String,
        reply: oneshot::Sender<Result<Vec<ReconciledThread>, StoreError>>,
    },
    AppendEvent {
        event: NewEvent,
        reply: oneshot::Sender<Result<EventSeq, StoreError>>,
    },
    CreateAnnotation {
        annotation: NewAnnotation,
        reply: oneshot::Sender<Result<AnnotationRecord, StoreError>>,
    },
    UpdateAnnotation {
        annotation_id: AnnotationId,
        patch: AnnotationPatch,
        reply: oneshot::Sender<Result<AnnotationRecord, StoreError>>,
    },
    DeleteAnnotation {
        annotation_id: AnnotationId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    MarkAnnotationsSent {
        workspace_id: WorkspaceId,
        annotation_ids: Vec<AnnotationId>,
        sent_thread_id: ThreadId,
        sent_turn_id: TurnId,
        updated_at_ms: i64,
        reply: oneshot::Sender<Result<Vec<AnnotationRecord>, StoreError>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
}

/// Runs the single-writer actor loop until `Shutdown` is received or all senders drop.
pub(crate) async fn run_writer_loop(mut conn: Connection, mut rx: mpsc::Receiver<WriteCommand>) {
    while let Some(command) = rx.recv().await {
        if matches!(command, WriteCommand::Shutdown { .. }) {
            if let WriteCommand::Shutdown { reply } = command {
                debug!("flushing turso writer connection before shutdown");
                let result = conn.cacheflush().map_err(map_turso_error);
                let _ = reply.send(result);
            }
            break;
        }
        dispatch_write_command(&mut conn, command).await;
    }
    trace!("turso single-writer actor exited");
}

async fn dispatch_write_command(conn: &mut Connection, command: WriteCommand) {
    match command {
        WriteCommand::Migrate { reply } => {
            let _ = reply.send(exec_migrate(conn).await);
        }
        WriteCommand::CreateProject { project, reply } => {
            let _ = reply.send(exec_create_project(conn, project).await);
        }
        WriteCommand::DeleteProject { project_id, reply } => {
            let _ = reply.send(exec_delete_project(conn, &project_id).await);
        }
        WriteCommand::CreateWorkspace { workspace, reply } => {
            let _ = reply.send(exec_create_workspace(conn, workspace).await);
        }
        WriteCommand::DeleteWorkspace {
            workspace_id,
            reply,
        } => {
            let _ = reply.send(exec_delete_workspace(conn, &workspace_id).await);
        }
        WriteCommand::DeleteWorkspaces {
            workspace_ids,
            reply,
        } => {
            let _ = reply.send(exec_delete_workspaces(conn, &workspace_ids).await);
        }
        WriteCommand::CreateProviderInstance { instance, reply } => {
            let _ = reply.send(exec_create_provider_instance(conn, instance).await);
        }
        WriteCommand::DeleteProviderInstance { instance_id, reply } => {
            let _ = reply.send(exec_delete_provider_instance(conn, &instance_id).await);
        }
        WriteCommand::SetProviderSystemPrompt {
            instance_id,
            append,
            updated_at_ms,
            reply,
        } => {
            let _ = reply.send(
                exec_set_provider_system_prompt(conn, &instance_id, append, updated_at_ms).await,
            );
        }
        WriteCommand::UpdateProviderQuota {
            instance_id,
            quota_json,
            updated_at_ms,
            reply,
        } => {
            let _ = reply.send(
                exec_update_provider_quota(conn, &instance_id, quota_json, updated_at_ms).await,
            );
        }
        WriteCommand::AppendEvent { event, reply } => {
            let _ = reply.send(exec_append_event(conn, event).await);
        }
        WriteCommand::CreateAnnotation { annotation, reply } => {
            let _ = reply.send(exec_create_annotation(conn, annotation).await);
        }
        WriteCommand::UpdateAnnotation {
            annotation_id,
            patch,
            reply,
        } => {
            let _ = reply.send(exec_update_annotation(conn, &annotation_id, patch).await);
        }
        WriteCommand::DeleteAnnotation {
            annotation_id,
            reply,
        } => {
            let _ = reply.send(exec_delete_annotation(conn, &annotation_id).await);
        }
        WriteCommand::MarkAnnotationsSent {
            workspace_id,
            annotation_ids,
            sent_thread_id,
            sent_turn_id,
            updated_at_ms,
            reply,
        } => {
            let _ = reply.send(
                exec_mark_annotations_sent(
                    conn,
                    &workspace_id,
                    &annotation_ids,
                    &sent_thread_id,
                    &sent_turn_id,
                    updated_at_ms,
                )
                .await,
            );
        }
        other => dispatch_thread_write_command(conn, other).await,
    }
}

async fn dispatch_thread_write_command(conn: &mut Connection, command: WriteCommand) {
    match command {
        WriteCommand::CreateThread { thread, reply } => {
            let _ = reply.send(exec_create_thread(conn, thread).await);
        }
        WriteCommand::DeleteThread { thread_id, reply } => {
            let _ = reply.send(exec_delete_thread(conn, &thread_id).await);
        }
        WriteCommand::TransitionThreadStatus {
            thread_id,
            expected,
            next,
            reply,
        } => {
            let _ =
                reply.send(exec_transition_thread_status(conn, &thread_id, &expected, &next).await);
        }
        WriteCommand::SaveThreadQueue {
            thread_id,
            queue,
            reply,
        } => {
            let _ = reply.send(exec_save_thread_queue(conn, &thread_id, &queue).await);
        }
        WriteCommand::TransitionThreadStatusWithEvent {
            queue,
            thread_id,
            expected,
            next,
            event,
            reply,
        } => {
            let _ = reply.send(
                exec_transition_thread_status_with_event(
                    conn,
                    &thread_id,
                    &expected,
                    &next,
                    event,
                    queue.as_ref(),
                )
                .await,
            );
        }
        WriteCommand::UpdateThreadProviderSession {
            thread_id,
            provider_session_id,
            reply,
        } => {
            let _ = reply.send(
                exec_update_thread_provider_session(conn, &thread_id, &provider_session_id).await,
            );
        }
        WriteCommand::AddThreadTokenUsage {
            thread_id,
            delta_input,
            delta_output,
            reply,
        } => {
            let _ = reply.send(
                exec_add_thread_token_usage(conn, &thread_id, delta_input, delta_output).await,
            );
        }
        WriteCommand::RecordThreadUsageWithEvent {
            thread_id,
            delta_input,
            delta_output,
            event,
            reply,
        } => {
            let _ = reply.send(
                exec_record_thread_usage_with_event(
                    conn,
                    &thread_id,
                    delta_input,
                    delta_output,
                    event,
                )
                .await,
            );
        }
        WriteCommand::ReconcileInterruptedThreads {
            error_code,
            error_message,
            reply,
        } => {
            let _ = reply
                .send(exec_reconcile_interrupted_threads(conn, &error_code, &error_message).await);
        }
        WriteCommand::Migrate { .. }
        | WriteCommand::CreateProject { .. }
        | WriteCommand::DeleteProject { .. }
        | WriteCommand::CreateWorkspace { .. }
        | WriteCommand::DeleteWorkspace { .. }
        | WriteCommand::DeleteWorkspaces { .. }
        | WriteCommand::CreateProviderInstance { .. }
        | WriteCommand::DeleteProviderInstance { .. }
        | WriteCommand::SetProviderSystemPrompt { .. }
        | WriteCommand::UpdateProviderQuota { .. }
        | WriteCommand::AppendEvent { .. }
        | WriteCommand::CreateAnnotation { .. }
        | WriteCommand::UpdateAnnotation { .. }
        | WriteCommand::DeleteAnnotation { .. }
        | WriteCommand::MarkAnnotationsSent { .. }
        | WriteCommand::Shutdown { .. } => {}
    }
}

fn now_unix_ms() -> i64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
}

async fn exec_migrate(conn: &mut Connection) -> Result<(), StoreError> {
    conn.execute_batch(MIGRATION_0001_INIT_SQL)
        .await
        .map_err(map_turso_error)?;

    conn.execute_batch(MIGRATION_0002_SQL)
        .await
        .map_err(map_turso_error)?;

    let now = now_unix_ms();
    let local_env_id = EnvironmentId::local();
    let statements = [
        BatchStatement::new(
            "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at_ms) \
             VALUES (?1, ?2, ?3)",
            (MIGRATION_0001_VERSION, MIGRATION_0001_NAME, now),
        )
        .map_err(map_turso_error)?,
        BatchStatement::new(
            "INSERT OR IGNORE INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            (MIGRATION_0002_VERSION, MIGRATION_0002_NAME, now),
        ).map_err(map_turso_error)?,
        BatchStatement::new(
            "INSERT OR IGNORE INTO environments (id, kind, label, created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                local_env_id.as_str(),
                EnvironmentKind::Local.as_str(),
                LOCAL_ENVIRONMENT_LABEL,
                now,
                now,
            ),
        )
        .map_err(map_turso_error)?,
        BatchStatement::new(
            "INSERT OR IGNORE INTO event_seq_state (id, last_seq) VALUES (1, 0)",
            (),
        )
        .map_err(map_turso_error)?,
    ];

    conn.transactional_batch(statements, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;
    for (version, name, sql) in [
        (
            MIGRATION_0003_VERSION,
            MIGRATION_0003_NAME,
            MIGRATION_0003_SQL,
        ),
        (
            MIGRATION_0004_VERSION,
            MIGRATION_0004_NAME,
            MIGRATION_0004_SQL,
        ),
        (
            MIGRATION_0005_VERSION,
            MIGRATION_0005_NAME,
            MIGRATION_0005_SQL,
        ),
    ] {
        let mut rows = tx
            .query(
                "SELECT 1 FROM schema_migrations WHERE version = ?1",
                [version],
            )
            .await
            .map_err(map_turso_error)?;
        let applied = rows.next().await.map_err(map_turso_error)?.is_some();
        drop(rows);
        if !applied {
            tx.execute_batch(sql).await.map_err(map_turso_error)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
                (version, name, now),
            )
            .await
            .map_err(map_turso_error)?;
        }
    }
    tx.commit().await.map_err(map_turso_error)?;
    Ok(())
}

async fn exec_create_project(
    conn: &Connection,
    project: NewProject,
) -> Result<ProjectRecord, StoreError> {
    let updated_at_ms = project.created_at_ms;
    conn.execute(
        "INSERT INTO projects \
         (id, environment_id, name, root_path, default_base_ref, shared_config_json, created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        vec![
            Value::Text(project.id.as_str().to_owned()),
            Value::Text(project.environment_id.as_str().to_owned()),
            Value::Text(project.name.clone()),
            Value::Text(project.root_path.clone()),
            Value::Text(project.default_base_ref.clone()),
            Value::Text(project.shared_config_json.clone()),
            Value::Integer(project.created_at_ms),
            Value::Integer(updated_at_ms),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(ProjectRecord {
        id: project.id,
        environment_id: project.environment_id,
        name: project.name,
        root_path: project.root_path,
        default_base_ref: project.default_base_ref,
        shared_config_json: project.shared_config_json,
        created_at_ms: project.created_at_ms,
        updated_at_ms,
    })
}

async fn exec_delete_project(conn: &Connection, project_id: &ProjectId) -> Result<(), StoreError> {
    let affected = conn
        .execute(
            "DELETE FROM projects WHERE id = ?1",
            [Value::Text(project_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;

    if affected == 0 {
        return Err(StoreError::NotFound {
            entity: "project",
            id: project_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_create_workspace(
    conn: &Connection,
    workspace: NewWorkspace,
) -> Result<WorkspaceRecord, StoreError> {
    let updated_at_ms = workspace.created_at_ms;
    conn.execute(
        "INSERT INTO workspaces \
         (id, project_id, parent_workspace_id, name, vcs_kind, path, branch_or_change, base_ref, \
          preview_port, memory_limit_mb, sort_order, created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        vec![
            Value::Text(workspace.id.as_str().to_owned()),
            Value::Text(workspace.project_id.as_str().to_owned()),
            opt_str_value(
                workspace
                    .parent_workspace_id
                    .as_ref()
                    .map(WorkspaceId::as_str),
            ),
            Value::Text(workspace.name.clone()),
            Value::Text(workspace.vcs_kind.as_str().to_owned()),
            Value::Text(workspace.path.clone()),
            Value::Text(workspace.branch_or_change.clone()),
            Value::Text(workspace.base_ref.clone()),
            opt_i64_value(workspace.preview_port.map(i64::from)),
            opt_i64_value(workspace.memory_limit_mb.map(i64::from)),
            Value::Integer(workspace.sort_order),
            Value::Integer(workspace.created_at_ms),
            Value::Integer(updated_at_ms),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(WorkspaceRecord {
        id: workspace.id,
        project_id: workspace.project_id,
        parent_workspace_id: workspace.parent_workspace_id,
        name: workspace.name,
        vcs_kind: workspace.vcs_kind,
        path: workspace.path,
        branch_or_change: workspace.branch_or_change,
        base_ref: workspace.base_ref,
        preview_port: workspace.preview_port,
        memory_limit_mb: workspace.memory_limit_mb,
        sort_order: workspace.sort_order,
        created_at_ms: workspace.created_at_ms,
        updated_at_ms,
    })
}

async fn exec_delete_workspace(
    conn: &Connection,
    workspace_id: &WorkspaceId,
) -> Result<(), StoreError> {
    let affected = conn
        .execute(
            "DELETE FROM workspaces WHERE id = ?1",
            [Value::Text(workspace_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;

    if affected == 0 {
        return Err(StoreError::NotFound {
            entity: "workspace",
            id: workspace_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_delete_workspaces(
    conn: &mut Connection,
    workspace_ids: &[WorkspaceId],
) -> Result<(), StoreError> {
    if workspace_ids.is_empty() {
        return Ok(());
    }

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    let result = async {
        for workspace_id in workspace_ids {
            let affected = tx
                .execute(
                    "DELETE FROM workspaces WHERE id = ?1",
                    [Value::Text(workspace_id.as_str().to_owned())],
                )
                .await
                .map_err(map_turso_error)?;
            if affected == 0 {
                return Err(StoreError::NotFound {
                    entity: "workspace",
                    id: workspace_id.to_string(),
                });
            }
        }
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(())
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn exec_create_provider_instance(
    conn: &Connection,
    instance: NewProviderInstance,
) -> Result<ProviderInstanceRecord, StoreError> {
    let updated_at_ms = instance.created_at_ms;
    conn.execute(
        "INSERT INTO provider_instances \
         (id, driver_kind, acp_registry_id, label, isolated_home_dir, quota_snapshot_json, \
          quota_updated_at_ms, created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, ?7)",
        vec![
            Value::Text(instance.id.as_str().to_owned()),
            Value::Text(instance.driver_kind.as_str().to_owned()),
            opt_str_value(instance.acp_registry_id.as_deref()),
            Value::Text(instance.label.clone()),
            opt_str_value(instance.isolated_home_dir.as_deref()),
            Value::Integer(instance.created_at_ms),
            Value::Integer(updated_at_ms),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(ProviderInstanceRecord {
        id: instance.id,
        driver_kind: instance.driver_kind,
        acp_registry_id: instance.acp_registry_id,
        label: instance.label,
        isolated_home_dir: instance.isolated_home_dir,
        system_prompt_append: None,
        quota_snapshot_json: None,
        quota_updated_at_ms: None,
        created_at_ms: instance.created_at_ms,
        updated_at_ms,
    })
}

async fn exec_delete_provider_instance(
    conn: &Connection,
    instance_id: &ProviderInstanceId,
) -> Result<(), StoreError> {
    let affected = conn
        .execute(
            "DELETE FROM provider_instances WHERE id = ?1",
            [Value::Text(instance_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;

    if affected == 0 {
        return Err(StoreError::NotFound {
            entity: "provider_instance",
            id: instance_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_set_provider_system_prompt(
    conn: &Connection,
    instance_id: &ProviderInstanceId,
    append: Option<String>,
    updated_at_ms: i64,
) -> Result<(), StoreError> {
    let affected = conn.execute(
        "UPDATE provider_instances SET system_prompt_append = ?1, updated_at_ms = ?2 WHERE id = ?3",
        vec![opt_string_value(append), Value::Integer(updated_at_ms), Value::Text(instance_id.to_string())],
    ).await.map_err(map_turso_error)?;
    if affected == 0 {
        return Err(StoreError::NotFound {
            entity: "provider_instance",
            id: instance_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_update_provider_quota(
    conn: &Connection,
    instance_id: &ProviderInstanceId,
    quota_json: String,
    updated_at_ms: i64,
) -> Result<(), StoreError> {
    validate_event_payload_json(&quota_json)?;
    let now = now_unix_ms().max(updated_at_ms);
    let affected = conn
        .execute(
            "UPDATE provider_instances \
             SET quota_snapshot_json = ?1, quota_updated_at_ms = ?2, updated_at_ms = ?3 \
             WHERE id = ?4",
            vec![
                Value::Text(quota_json),
                Value::Integer(updated_at_ms),
                Value::Integer(now),
                Value::Text(instance_id.as_str().to_owned()),
            ],
        )
        .await
        .map_err(map_turso_error)?;

    if affected == 0 {
        return Err(StoreError::NotFound {
            entity: "provider_instance",
            id: instance_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_create_thread(
    conn: &Connection,
    thread: NewThread,
) -> Result<ThreadRecord, StoreError> {
    let initial_status = ThreadStatus::Idle;
    let status_cols = encode_thread_status(&initial_status)?;
    let updated_at_ms = thread.created_at_ms;

    conn.execute(
        "INSERT INTO threads \
         (id, workspace_id, parent_thread_id, provider_instance_id, model_id, permission_mode, \
          provider_session_id, title, status, active_turn_id, pending_approval_id, error_code, \
          error_message, total_input_tokens, total_output_tokens, created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, 0, ?14, ?15)",
        vec![
            Value::Text(thread.id.as_str().to_owned()),
            Value::Text(thread.workspace_id.as_str().to_owned()),
            opt_str_value(thread.parent_thread_id.as_ref().map(ThreadId::as_str)),
            Value::Text(thread.provider_instance_id.as_str().to_owned()),
            Value::Text(thread.model_id.clone()),
            Value::Text(thread.permission_mode.clone()),
            opt_str_value(thread.provider_session_id.as_deref()),
            Value::Text(thread.title.clone()),
            Value::Text(status_cols.status.to_owned()),
            opt_str_value(status_cols.active_turn_id),
            opt_str_value(status_cols.pending_approval_id),
            opt_str_value(status_cols.error_code),
            opt_str_value(status_cols.error_message),
            Value::Integer(thread.created_at_ms),
            Value::Integer(updated_at_ms),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(ThreadRecord {
        id: thread.id,
        workspace_id: thread.workspace_id,
        parent_thread_id: thread.parent_thread_id,
        provider_instance_id: thread.provider_instance_id,
        model_id: thread.model_id,
        permission_mode: thread.permission_mode,
        provider_session_id: thread.provider_session_id,
        title: thread.title,
        status: initial_status,
        total_input_tokens: 0,
        total_output_tokens: 0,
        created_at_ms: thread.created_at_ms,
        updated_at_ms,
    })
}

async fn exec_delete_thread(conn: &mut Connection, thread_id: &ThreadId) -> Result<(), StoreError> {
    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;
    let result = async {
        // Clear `sent_turn_id` alongside the FK `ON DELETE SET NULL` on `sent_thread_id` so
        // deleted threads never leave orphaned turn backlinks on sent annotations.
        tx.execute(
            "UPDATE diff_annotations SET sent_turn_id = NULL WHERE sent_thread_id = ?1",
            [Value::Text(thread_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;
        let affected = tx
            .execute(
                "DELETE FROM threads WHERE id = ?1",
                [Value::Text(thread_id.as_str().to_owned())],
            )
            .await
            .map_err(map_turso_error)?;

        if affected == 0 {
            return Err(StoreError::NotFound {
                entity: "thread",
                id: thread_id.to_string(),
            });
        }
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(())
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn exec_transition_thread_status(
    conn: &Connection,
    thread_id: &ThreadId,
    expected: &ThreadStatus,
    next: &ThreadStatus,
) -> Result<(), StoreError> {
    let mut rows = conn
        .query(
            "SELECT status, active_turn_id, pending_approval_id, error_code, error_message \
             FROM threads WHERE id = ?1",
            [Value::Text(thread_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;

    let Some(row) = rows.next().await.map_err(map_turso_error)? else {
        return Err(StoreError::NotFound {
            entity: "thread",
            id: thread_id.to_string(),
        });
    };
    while rows.next().await.map_err(map_turso_error)?.is_some() {}
    drop(rows);

    let current = decode_thread_status_at(&row, 0)?;
    if &current != expected {
        let reason = if status_label(expected) == status_label(&current) {
            format!("expected {expected:?}, found {current:?}")
        } else {
            format!(
                "expected status {}, found {}",
                status_label(expected),
                status_label(&current)
            )
        };
        return Err(StoreError::InvalidStateTransition {
            thread_id: thread_id.clone(),
            reason,
        });
    }

    validate_thread_status_transition(thread_id, &current, next)?;

    let cols = encode_thread_status(next)?;
    let now = now_unix_ms();
    let updated = conn
        .execute(
            "UPDATE threads \
             SET status = ?1, active_turn_id = ?2, pending_approval_id = ?3, \
                 error_code = ?4, error_message = ?5, updated_at_ms = ?6 \
             WHERE id = ?7",
            vec![
                Value::Text(cols.status.to_owned()),
                opt_str_value(cols.active_turn_id),
                opt_str_value(cols.pending_approval_id),
                opt_str_value(cols.error_code),
                opt_str_value(cols.error_message),
                Value::Integer(now),
                Value::Text(thread_id.as_str().to_owned()),
            ],
        )
        .await
        .map_err(map_turso_error)?;

    if updated == 0 {
        return Err(StoreError::NotFound {
            entity: "thread",
            id: thread_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_save_thread_queue(
    conn: &Connection,
    thread_id: &ThreadId,
    queue: &ThreadQueue,
) -> Result<(), StoreError> {
    let revision =
        i64::try_from(queue.revision).map_err(|err| StoreError::ConstraintViolation {
            message: err.to_string(),
        })?;
    conn.execute(
        "INSERT INTO thread_queues (thread_id, revision, paused, items_json) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(thread_id) DO UPDATE SET revision = excluded.revision, paused = excluded.paused, items_json = excluded.items_json",
        (thread_id.as_str(), revision, i64::from(queue.paused), serde_json::to_string(&queue.items)?),
    ).await.map_err(map_turso_error)?;
    Ok(())
}

async fn exec_transition_thread_status_with_event(
    conn: &mut Connection,
    thread_id: &ThreadId,
    expected: &ThreadStatus,
    next: &ThreadStatus,
    event: NewEvent,
    queue: Option<&ThreadQueue>,
) -> Result<EventSeq, StoreError> {
    if &event.thread_id != thread_id {
        return Err(StoreError::ConstraintViolation {
            message: format!(
                "event thread_id {} does not match transition thread_id {thread_id}",
                event.thread_id
            ),
        });
    }
    validate_event_payload_json(&event.payload_json)?;

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    let result = async {
        exec_transition_thread_status(&tx, thread_id, expected, next).await?;
        if let Some(queue) = queue {
            exec_save_thread_queue(&tx, thread_id, queue).await?;
        }
        append_event_in_tx(&tx, event).await
    }
    .await;

    match result {
        Ok(seq) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(seq)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn exec_update_thread_provider_session(
    conn: &Connection,
    thread_id: &ThreadId,
    provider_session_id: &str,
) -> Result<(), StoreError> {
    let now = now_unix_ms();
    let updated = conn
        .execute(
            "UPDATE threads \
             SET provider_session_id = ?1, updated_at_ms = ?2 \
             WHERE id = ?3",
            vec![
                Value::Text(provider_session_id.to_owned()),
                Value::Integer(now),
                Value::Text(thread_id.as_str().to_owned()),
            ],
        )
        .await
        .map_err(map_turso_error)?;

    if updated == 0 {
        return Err(StoreError::NotFound {
            entity: "thread",
            id: thread_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_add_thread_token_usage(
    conn: &Connection,
    thread_id: &ThreadId,
    delta_input: u64,
    delta_output: u64,
) -> Result<(), StoreError> {
    let delta_in_i64 = i64::try_from(delta_input)
        .map_err(|_| StoreError::Database("input token delta exceeds i64::MAX".to_owned()))?;
    let delta_out_i64 = i64::try_from(delta_output)
        .map_err(|_| StoreError::Database("output token delta exceeds i64::MAX".to_owned()))?;

    let mut rows = conn
        .query(
            "SELECT total_input_tokens, total_output_tokens FROM threads WHERE id = ?1",
            [Value::Text(thread_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;

    let Some(row) = rows.next().await.map_err(map_turso_error)? else {
        return Err(StoreError::NotFound {
            entity: "thread",
            id: thread_id.to_string(),
        });
    };
    while rows.next().await.map_err(map_turso_error)?.is_some() {}
    drop(rows);

    let current_in = req_i64(&row, 0, "threads.total_input_tokens")?;
    let current_out = req_i64(&row, 1, "threads.total_output_tokens")?;
    let next_in = current_in
        .checked_add(delta_in_i64)
        .ok_or_else(|| StoreError::Database("total_input_tokens overflow".to_owned()))?;
    let next_out = current_out
        .checked_add(delta_out_i64)
        .ok_or_else(|| StoreError::Database("total_output_tokens overflow".to_owned()))?;

    let now = now_unix_ms();
    let updated = conn
        .execute(
            "UPDATE threads \
             SET total_input_tokens = ?1, total_output_tokens = ?2, updated_at_ms = ?3 \
             WHERE id = ?4",
            vec![
                Value::Integer(next_in),
                Value::Integer(next_out),
                Value::Integer(now),
                Value::Text(thread_id.as_str().to_owned()),
            ],
        )
        .await
        .map_err(map_turso_error)?;

    if updated == 0 {
        return Err(StoreError::NotFound {
            entity: "thread",
            id: thread_id.to_string(),
        });
    }
    Ok(())
}

async fn exec_record_thread_usage_with_event(
    conn: &mut Connection,
    thread_id: &ThreadId,
    delta_input: u64,
    delta_output: u64,
    event: NewEvent,
) -> Result<EventSeq, StoreError> {
    if &event.thread_id != thread_id {
        return Err(StoreError::ConstraintViolation {
            message: format!(
                "event thread_id {} does not match usage thread_id {thread_id}",
                event.thread_id
            ),
        });
    }
    validate_event_payload_json(&event.payload_json)?;

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    let result = async {
        if delta_input > 0 || delta_output > 0 {
            exec_add_thread_token_usage(&tx, thread_id, delta_input, delta_output).await?;
        }
        append_event_in_tx(&tx, event).await
    }
    .await;

    match result {
        Ok(seq) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(seq)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn exec_reconcile_interrupted_threads(
    conn: &mut Connection,
    error_code: &str,
    error_message: &str,
) -> Result<Vec<ReconciledThread>, StoreError> {
    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    match reconcile_interrupted_threads_in_tx(&tx, error_code, error_message).await {
        Ok(reconciled) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(reconciled)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn reconcile_interrupted_threads_in_tx(
    tx: &Transaction<'_>,
    error_code: &str,
    error_message: &str,
) -> Result<Vec<ReconciledThread>, StoreError> {
    // A restart must not silently run pending prompts, even between completion and dispatch.
    tx.execute(
        "UPDATE thread_queues SET paused = 1, revision = revision + 1 WHERE paused = 0 AND items_json <> '[]'",
        (),
    ).await.map_err(map_turso_error)?;
    let mut rows = tx
        .query(
            "SELECT id, workspace_id, active_turn_id \
             FROM threads \
             WHERE status IN ('running', 'needs_decision') \
             ORDER BY created_at_ms ASC, id ASC",
            (),
        )
        .await
        .map_err(map_turso_error)?;

    let mut targets = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_turso_error)? {
        let raw_thread_id = req_text(&row, 0, "threads.id")?;
        let raw_workspace_id = req_text(&row, 1, "threads.workspace_id")?;
        let raw_turn = opt_text(&row, 2, "threads.active_turn_id")?;

        let thread_id =
            ThreadId::try_new(raw_thread_id).map_err(|err| StoreError::CorruptedData {
                location: "threads.id",
                detail: err.to_string(),
            })?;
        let workspace_id =
            WorkspaceId::try_new(raw_workspace_id).map_err(|err| StoreError::CorruptedData {
                location: "threads.workspace_id",
                detail: err.to_string(),
            })?;
        let active_turn_id = raw_turn
            .map(|val| {
                TurnId::try_new(val).map_err(|err| StoreError::CorruptedData {
                    location: "threads.active_turn_id",
                    detail: err.to_string(),
                })
            })
            .transpose()?;
        targets.push((thread_id, workspace_id, active_turn_id));
    }
    drop(rows);

    if targets.is_empty() {
        return Ok(Vec::new());
    }

    let now = now_unix_ms();
    let payload = json!({
        "code": error_code,
        "message": error_message,
        "transient": false,
        "reconciled_on_boot": true,
    });
    let mut reconciled = Vec::with_capacity(targets.len());

    for (thread_id, workspace_id, active_turn_id) in targets {
        tx.execute(
            "UPDATE threads \
             SET status = 'error', active_turn_id = NULL, pending_approval_id = NULL, \
                 error_code = ?1, error_message = ?2, updated_at_ms = ?3 \
             WHERE id = ?4",
            vec![
                Value::Text(error_code.to_owned()),
                Value::Text(error_message.to_owned()),
                Value::Integer(now),
                Value::Text(thread_id.as_str().to_owned()),
            ],
        )
        .await
        .map_err(map_turso_error)?;

        let event = NewEvent::from_payload(
            thread_id.clone(),
            active_turn_id,
            EventKind::Error,
            &payload,
            now,
        )?;
        let error_event_seq = append_event_in_tx(tx, event).await?;
        reconciled.push(ReconciledThread {
            thread_id,
            workspace_id,
            error_event_seq,
        });
    }

    Ok(reconciled)
}

async fn exec_append_event(conn: &mut Connection, event: NewEvent) -> Result<EventSeq, StoreError> {
    validate_event_payload_json(&event.payload_json)?;

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    match append_event_in_tx(&tx, event).await {
        Ok(seq) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(seq)
        }
        Err(err) => {
            // Roll back explicitly so failed writes never leave a dangling transaction on the writer connection.
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn append_event_in_tx(tx: &Transaction<'_>, event: NewEvent) -> Result<EventSeq, StoreError> {
    let mut seq_rows = tx
        .query("SELECT last_seq FROM event_seq_state WHERE id = 1", ())
        .await
        .map_err(map_turso_error)?;
    let seq_row = seq_rows
        .next()
        .await
        .map_err(map_turso_error)?
        .ok_or_else(|| StoreError::CorruptedData {
            location: "event_seq_state",
            detail: "missing singleton event sequence counter row".to_owned(),
        })?;
    while seq_rows.next().await.map_err(map_turso_error)?.is_some() {}
    drop(seq_rows);

    let current_seq = req_i64(&seq_row, 0, "event_seq_state.last_seq")?;
    let next_seq = current_seq
        .checked_add(1)
        .ok_or_else(|| StoreError::Database("event sequence counter overflow".to_owned()))?;

    tx.execute(
        "UPDATE event_seq_state SET last_seq = ?1 WHERE id = 1",
        [Value::Integer(next_seq)],
    )
    .await
    .map_err(map_turso_error)?;

    tx.execute(
        "INSERT INTO events (seq, thread_id, turn_id, kind, payload_json, created_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        vec![
            Value::Integer(next_seq),
            Value::Text(event.thread_id.into_inner()),
            opt_string_value(event.turn_id.map(TurnId::into_inner)),
            Value::Text(event.kind.as_str().to_owned()),
            Value::Text(event.payload_json),
            Value::Integer(event.created_at_ms),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(EventSeq::new(next_seq))
}

async fn exec_create_annotation(
    conn: &Connection,
    annotation: NewAnnotation,
) -> Result<AnnotationRecord, StoreError> {
    validate_event_payload_json(&annotation.anchor_json)?;
    if annotation.start_line == 0 || annotation.end_line < annotation.start_line {
        return Err(StoreError::ConstraintViolation {
            message: format!(
                "invalid annotation line range {}..={}",
                annotation.start_line, annotation.end_line
            ),
        });
    }

    let created = AnnotationRecord {
        id: annotation.id,
        workspace_id: annotation.workspace_id,
        file_path: annotation.file_path,
        side: annotation.side,
        scope: annotation.scope,
        start_line: annotation.start_line,
        end_line: annotation.end_line,
        hunk_fingerprint: annotation.hunk_fingerprint,
        anchor_json: annotation.anchor_json,
        body_md: annotation.body_md,
        status: AnnotationStatus::Open,
        sent_thread_id: None,
        sent_turn_id: None,
        created_at_ms: annotation.created_at_ms,
        updated_at_ms: annotation.created_at_ms,
    };

    conn.execute(
        "INSERT INTO diff_annotations \
         (id, workspace_id, file_path, side, scope, start_line, end_line, hunk_fingerprint, \
          anchor_json, body_md, status, sent_thread_id, sent_turn_id, created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, NULL, ?12, ?13)",
        vec![
            Value::Text(created.id.as_str().to_owned()),
            Value::Text(created.workspace_id.as_str().to_owned()),
            Value::Text(created.file_path.clone()),
            Value::Text(created.side.as_str().to_owned()),
            Value::Text(created.scope.as_str().to_owned()),
            Value::Integer(i64::from(created.start_line)),
            Value::Integer(i64::from(created.end_line)),
            Value::Text(created.hunk_fingerprint.clone()),
            Value::Text(created.anchor_json.clone()),
            Value::Text(created.body_md.clone()),
            Value::Text(created.status.as_str().to_owned()),
            Value::Integer(created.created_at_ms),
            Value::Integer(created.updated_at_ms),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(created)
}

async fn exec_update_annotation(
    conn: &mut Connection,
    annotation_id: &AnnotationId,
    patch: AnnotationPatch,
) -> Result<AnnotationRecord, StoreError> {
    if let Some(ref anchor_json) = patch.anchor_json {
        validate_event_payload_json(anchor_json)?;
    }

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    match update_annotation_in_tx(&tx, annotation_id, patch).await {
        Ok(updated) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(updated)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn update_annotation_in_tx(
    tx: &Transaction<'_>,
    annotation_id: &AnnotationId,
    patch: AnnotationPatch,
) -> Result<AnnotationRecord, StoreError> {
    let mut record = load_annotation_in_tx(tx, annotation_id)
        .await?
        .ok_or_else(|| StoreError::NotFound {
            entity: "annotation",
            id: annotation_id.as_str().to_owned(),
        })?;

    if let Some(start_line) = patch.start_line {
        record.start_line = start_line;
    }
    if let Some(end_line) = patch.end_line {
        record.end_line = end_line;
    }
    if record.start_line == 0 || record.end_line < record.start_line {
        return Err(StoreError::ConstraintViolation {
            message: format!(
                "invalid annotation line range {}..={}",
                record.start_line, record.end_line
            ),
        });
    }
    if let Some(hunk_fingerprint) = patch.hunk_fingerprint {
        record.hunk_fingerprint = hunk_fingerprint;
    }
    if let Some(anchor_json) = patch.anchor_json {
        record.anchor_json = anchor_json;
    }
    if let Some(body_md) = patch.body_md {
        record.body_md = body_md;
    }
    if let Some(status) = patch.status {
        record.status = status;
        // Reopening an annotation clears prior delivery lineage so an open note never exposes a
        // stale receiving-turn backlink.
        if status == AnnotationStatus::Open {
            record.sent_thread_id = None;
            record.sent_turn_id = None;
        }
    }
    record.updated_at_ms = patch.updated_at_ms;

    tx.execute(
        "UPDATE diff_annotations \
         SET start_line = ?1, end_line = ?2, hunk_fingerprint = ?3, anchor_json = ?4, \
             body_md = ?5, status = ?6, sent_thread_id = ?7, sent_turn_id = ?8, updated_at_ms = ?9 \
         WHERE id = ?10",
        vec![
            Value::Integer(i64::from(record.start_line)),
            Value::Integer(i64::from(record.end_line)),
            Value::Text(record.hunk_fingerprint.clone()),
            Value::Text(record.anchor_json.clone()),
            Value::Text(record.body_md.clone()),
            Value::Text(record.status.as_str().to_owned()),
            opt_str_value(record.sent_thread_id.as_ref().map(ThreadId::as_str)),
            opt_str_value(record.sent_turn_id.as_ref().map(TurnId::as_str)),
            Value::Integer(record.updated_at_ms),
            Value::Text(record.id.as_str().to_owned()),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(record)
}

async fn exec_delete_annotation(
    conn: &Connection,
    annotation_id: &AnnotationId,
) -> Result<(), StoreError> {
    let affected = conn
        .execute(
            "DELETE FROM diff_annotations WHERE id = ?1",
            [Value::Text(annotation_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;
    if affected == 0 {
        return Err(StoreError::NotFound {
            entity: "annotation",
            id: annotation_id.as_str().to_owned(),
        });
    }
    Ok(())
}

async fn exec_mark_annotations_sent(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    annotation_ids: &[AnnotationId],
    sent_thread_id: &ThreadId,
    sent_turn_id: &TurnId,
    updated_at_ms: i64,
) -> Result<Vec<AnnotationRecord>, StoreError> {
    if annotation_ids.is_empty() {
        return Ok(Vec::new());
    }

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    match mark_annotations_sent_in_tx(
        &tx,
        workspace_id,
        annotation_ids,
        sent_thread_id,
        sent_turn_id,
        updated_at_ms,
    )
    .await
    {
        Ok(updated) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(updated)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn mark_annotations_sent_in_tx(
    tx: &Transaction<'_>,
    workspace_id: &WorkspaceId,
    annotation_ids: &[AnnotationId],
    sent_thread_id: &ThreadId,
    sent_turn_id: &TurnId,
    updated_at_ms: i64,
) -> Result<Vec<AnnotationRecord>, StoreError> {
    let mut updated = Vec::with_capacity(annotation_ids.len());

    for annotation_id in annotation_ids {
        let mut record = load_annotation_in_tx(tx, annotation_id)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "annotation",
                id: annotation_id.as_str().to_owned(),
            })?;
        if record.workspace_id != *workspace_id {
            return Err(StoreError::NotFound {
                entity: "annotation",
                id: annotation_id.as_str().to_owned(),
            });
        }
        if record.status != AnnotationStatus::Open {
            return Err(StoreError::ConstraintViolation {
                message: format!(
                    "annotation `{}` is in status `{}`, expected `open`",
                    record.id, record.status
                ),
            });
        }

        tx.execute(
            "UPDATE diff_annotations \
             SET status = 'sent', sent_thread_id = ?1, sent_turn_id = ?2, updated_at_ms = ?3 \
             WHERE id = ?4",
            vec![
                Value::Text(sent_thread_id.as_str().to_owned()),
                Value::Text(sent_turn_id.as_str().to_owned()),
                Value::Integer(updated_at_ms),
                Value::Text(record.id.as_str().to_owned()),
            ],
        )
        .await
        .map_err(map_turso_error)?;

        record.status = AnnotationStatus::Sent;
        record.sent_thread_id = Some(sent_thread_id.clone());
        record.sent_turn_id = Some(sent_turn_id.clone());
        record.updated_at_ms = updated_at_ms;
        updated.push(record);
    }

    Ok(updated)
}

async fn load_annotation_in_tx(
    tx: &Transaction<'_>,
    annotation_id: &AnnotationId,
) -> Result<Option<AnnotationRecord>, StoreError> {
    let sql = format!("SELECT {ANNOTATION_SELECT_COLUMNS} FROM diff_annotations WHERE id = ?1");
    let mut rows = tx
        .query(&sql, [Value::Text(annotation_id.as_str().to_owned())])
        .await
        .map_err(map_turso_error)?;
    let record = match rows.next().await.map_err(map_turso_error)? {
        Some(row) => Some(decode_annotation_row(&row)?),
        None => None,
    };
    while rows.next().await.map_err(map_turso_error)?.is_some() {}
    drop(rows);
    Ok(record)
}
