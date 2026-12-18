//! Project, workspace, and provider-instance write commands and SQL executors.

use harn_protocol::{
    ProjectId, ProviderInstanceId, WorkerBatchId, WorkerBatchSummary, WorkspaceId,
};
use tokio::sync::oneshot;
use turso::transaction::{Transaction, TransactionBehavior};
use turso::{Connection, Value};

use super::super::codec::{
    map_turso_error, opt_i64_value, opt_str_value, opt_string_value, req_text,
};
use crate::error::StoreError;
use crate::models::{
    NewProject, NewProviderInstance, NewRootWorkspace, NewWorkspace, ProjectRecord,
    ProviderInstanceRecord, WorkspaceRecord, validate_event_payload_json,
};

use super::now_unix_ms;

/// Serializes project, workspace and provider mutations.
pub(in crate::turso_store) enum CatalogWrite {
    CreateProjectWithRootWorkspace {
        project: NewProject,
        root: NewRootWorkspace,
        reply: oneshot::Sender<Result<(ProjectRecord, WorkspaceRecord), StoreError>>,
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
        reply: oneshot::Sender<Result<Vec<WorkerBatchSummary>, StoreError>>,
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
}

pub(super) async fn dispatch_catalog(conn: &mut Connection, command: CatalogWrite) {
    match command {
        CatalogWrite::CreateProjectWithRootWorkspace {
            project,
            root,
            reply,
        } => {
            let _ = reply.send(exec_create_project_with_root_workspace(conn, project, root).await);
        }
        CatalogWrite::DeleteProject { project_id, reply } => {
            let _ = reply.send(exec_delete_project(conn, &project_id).await);
        }
        CatalogWrite::CreateWorkspace { workspace, reply } => {
            let _ = reply.send(exec_create_workspace(conn, workspace).await);
        }
        CatalogWrite::DeleteWorkspace {
            workspace_id,
            reply,
        } => {
            let _ = reply.send(exec_delete_workspace(conn, &workspace_id).await);
        }
        CatalogWrite::DeleteWorkspaces {
            workspace_ids,
            reply,
        } => {
            let _ = reply.send(exec_delete_workspaces(conn, &workspace_ids).await);
        }
        CatalogWrite::CreateProviderInstance { instance, reply } => {
            let _ = reply.send(exec_create_provider_instance(conn, instance).await);
        }
        CatalogWrite::DeleteProviderInstance { instance_id, reply } => {
            let _ = reply.send(exec_delete_provider_instance(conn, &instance_id).await);
        }
        CatalogWrite::SetProviderSystemPrompt {
            instance_id,
            append,
            updated_at_ms,
            reply,
        } => {
            let _ = reply.send(
                exec_set_provider_system_prompt(conn, &instance_id, append, updated_at_ms).await,
            );
        }
        CatalogWrite::UpdateProviderQuota {
            instance_id,
            quota_json,
            updated_at_ms,
            reply,
        } => {
            let _ = reply.send(
                exec_update_provider_quota(conn, &instance_id, quota_json, updated_at_ms).await,
            );
        }
    }
}

async fn exec_create_project_with_root_workspace(
    conn: &mut Connection,
    project: NewProject,
    root: NewRootWorkspace,
) -> Result<(ProjectRecord, WorkspaceRecord), StoreError> {
    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;
    let updated_at_ms = project.created_at_ms;
    let result = async {
        tx.execute(
            "INSERT INTO projects \
             (id, environment_id, name, root_path, default_base_ref, \
              shared_config_json, created_at_ms, updated_at_ms) \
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

        let workspace = exec_create_workspace(
            &tx,
            NewWorkspace {
                id: root.id,
                project_id: project.id.clone(),
                parent_workspace_id: None,
                name: project.name.clone(),
                vcs_kind: harn_protocol::VcsKind::ProjectFolder,
                path: project.root_path.clone(),
                branch_or_change: root.branch_or_change,
                base_ref: project.default_base_ref.clone(),
                preview_port: None,
                memory_limit_mb: None,
                sort_order: 0,
                created_at_ms: project.created_at_ms,
            },
        )
        .await?;
        Ok((
            ProjectRecord {
                root_workspace_id: workspace.id.clone(),
                id: project.id,
                environment_id: project.environment_id,
                name: project.name,
                root_path: project.root_path,
                default_base_ref: project.default_base_ref,
                shared_config_json: project.shared_config_json,
                created_at_ms: project.created_at_ms,
                updated_at_ms,
            },
            workspace,
        ))
    }
    .await;
    match result {
        Ok(records) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(records)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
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

/// Registers a workspace on the caller's connection or transaction.
pub(super) async fn exec_create_workspace(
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
            "DELETE FROM workspaces WHERE id = ?1 AND vcs_kind <> 'project_folder'",
            [Value::Text(workspace_id.as_str().to_owned())],
        )
        .await
        .map_err(map_turso_error)?;

    if affected == 0 {
        let mut rows = conn
            .query(
                "SELECT 1 FROM workspaces WHERE id = ?1",
                [Value::Text(workspace_id.to_string())],
            )
            .await
            .map_err(map_turso_error)?;
        if rows.next().await.map_err(map_turso_error)?.is_some() {
            return Err(StoreError::ConstraintViolation {
                message: format!("cannot delete project folder {workspace_id} separately"),
            });
        }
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
) -> Result<Vec<WorkerBatchSummary>, StoreError> {
    super::immediate(conn, async |tx| {
        let mut rows = tx
            .query(
                "SELECT DISTINCT r.batch_id FROM worker_runs r
                 JOIN worker_batches b ON b.id = r.batch_id
                 JOIN threads p ON p.id = b.parent_thread_id
                 LEFT JOIN threads c ON c.id = r.worker_thread_id
                 WHERE p.workspace_id NOT IN (SELECT value FROM json_each(?1))
                   AND (c.workspace_id IN (SELECT value FROM json_each(?1))
                        OR r.workspace_id IN (SELECT value FROM json_each(?1)))
                 ORDER BY r.batch_id ASC",
                [serde_json::to_string(workspace_ids)?],
            )
            .await
            .map_err(map_turso_error)?;
        let mut affected = Vec::new();
        while let Some(row) = rows.next().await.map_err(map_turso_error)? {
            affected.push(WorkerBatchId::try_new(req_text(
                &row,
                0,
                "worker_runs.batch_id",
            )?)?);
        }
        drop(rows);
        for workspace_id in workspace_ids {
            exec_delete_workspace(tx, workspace_id).await?;
        }
        let mut batches = Vec::with_capacity(affected.len());
        for id in affected {
            batches.push(super::super::worker::batch_by_id(tx, &id).await?);
        }
        Ok(batches)
    })
    .await
}

async fn exec_create_provider_instance(
    conn: &Connection,
    instance: NewProviderInstance,
) -> Result<ProviderInstanceRecord, StoreError> {
    let updated_at_ms = instance.created_at_ms;
    conn.execute(
        "INSERT INTO provider_instances \
         (id, driver_kind, label, isolated_home_dir, quota_snapshot_json, \
          quota_updated_at_ms, created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?6)",
        vec![
            Value::Text(instance.id.as_str().to_owned()),
            Value::Text(instance.driver_kind.as_str().to_owned()),
            Value::Text(instance.label.clone()),
            opt_str_value(instance.isolated_home_dir.as_deref()),
            Value::Integer(instance.created_at_ms),
            Value::Integer(updated_at_ms),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(ProviderInstanceRecord {
        allow_as_worker: true,
        id: instance.id,
        driver_kind: instance.driver_kind,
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
