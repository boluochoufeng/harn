//! Project, workspace, and provider-instance write commands and SQL executors.

use harn_protocol::{
    ProjectId, ProviderInstanceId, WorkerBatchId, WorkerBatchSummary, WorkspaceId,
};
use tokio::sync::oneshot;
use turso::transaction::{Transaction, TransactionBehavior};
use turso::{Connection, Value};

use super::super::codec::{map_turso_error, opt_i64_value, opt_str_value, req_text};
use crate::error::StoreError;
use crate::models::{
    NewProject, NewProviderInstance, NewRootWorkspace, NewWorkspace, ProjectRecord,
    ProviderInstanceRecord, ProviderQuotaRecord, UpdateProviderInstance, WorkspaceRecord,
    validate_event_payload_json,
};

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
    UpdateProviderInstance {
        update: UpdateProviderInstance,
        reply: oneshot::Sender<Result<ProviderInstanceRecord, StoreError>>,
    },
    UpsertProviderQuota {
        quota: ProviderQuotaRecord,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    DeleteProviderQuota {
        instance_id: ProviderInstanceId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    DeleteProviderInstance {
        instance_id: ProviderInstanceId,
        expected_revision: u64,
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
        CatalogWrite::UpdateProviderInstance { update, reply } => {
            let _ = reply.send(exec_update_provider_instance(conn, update).await);
        }
        CatalogWrite::UpsertProviderQuota { quota, reply } => {
            let _ = reply.send(exec_upsert_provider_quota(conn, quota).await);
        }
        CatalogWrite::DeleteProviderQuota { instance_id, reply } => {
            let _ = reply.send(exec_delete_provider_quota(conn, instance_id).await);
        }
        CatalogWrite::DeleteProviderInstance {
            instance_id,
            expected_revision,
            reply,
        } => {
            let _ = reply
                .send(exec_delete_provider_instance(conn, instance_id, expected_revision).await);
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
                vcs_kind: root.kind.into_vcs_kind(),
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
            "DELETE FROM workspaces WHERE id = ?1 AND vcs_kind NOT IN ('project_folder', 'plain_directory')",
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

fn access_name(access: harn_protocol::WorkerAccess) -> &'static str {
    match access {
        harn_protocol::WorkerAccess::Enabled => "enabled",
        harn_protocol::WorkerAccess::Disabled => "disabled",
        _ => unreachable!("schema covers all worker policies"),
    }
}

async fn exec_create_provider_instance(
    conn: &Connection,
    instance: NewProviderInstance,
) -> Result<ProviderInstanceRecord, StoreError> {
    let isolation = match instance.isolation {
        harn_protocol::HomeIsolation::Managed => "managed",
        harn_protocol::HomeIsolation::HostDefault => "host_default",
        _ => unreachable!("schema covers all home policies"),
    };
    conn.execute(
        "INSERT INTO provider_instances
            (id, driver_kind, isolation, label, system_prompt, worker_access, revision, created_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7)",
        (
            instance.id.as_str(),
            instance.driver_kind.as_str(),
            isolation,
            instance.label.as_str(),
            instance.system_prompt.as_deref(),
            access_name(instance.worker_access),
            instance.created_at_ms,
        ),
    ).await.map_err(map_turso_error)?;
    Ok(ProviderInstanceRecord {
        id: instance.id,
        driver_kind: instance.driver_kind,
        label: instance.label,
        system_prompt: instance.system_prompt,
        worker_access: instance.worker_access,
        isolation: instance.isolation,
        revision: 1,
        created_at_ms: instance.created_at_ms,
        updated_at_ms: instance.created_at_ms,
    })
}

async fn checked_provider(
    conn: &Connection,
    id: &ProviderInstanceId,
    expected_revision: u64,
) -> Result<ProviderInstanceRecord, StoreError> {
    let mut rows = conn
        .query(
            "SELECT id, driver_kind, isolation, label, system_prompt, worker_access,
                revision, created_at_ms, updated_at_ms
         FROM provider_instances WHERE id = ?1",
            [id.as_str()],
        )
        .await
        .map_err(map_turso_error)?;
    let row = rows
        .next()
        .await
        .map_err(map_turso_error)?
        .ok_or_else(|| StoreError::NotFound {
            entity: "provider_instance",
            id: id.to_string(),
        })?;
    let current = super::super::codec::decode_provider_instance_row(&row)?;
    if current.revision != expected_revision {
        return Err(StoreError::ProviderConflict {
            current: Box::new(current),
        });
    }
    Ok(current)
}

async fn exec_update_provider_instance(
    conn: &mut Connection,
    update: UpdateProviderInstance,
) -> Result<ProviderInstanceRecord, StoreError> {
    super::immediate(conn, async |tx| {
        let current = checked_provider(tx, &update.instance_id, update.expected_revision).await?;
        if current.label == update.label
            && current.worker_access == update.worker_access
            && current.system_prompt == update.system_prompt
        {
            return Ok(current);
        }
        tx.execute(
            "UPDATE provider_instances
             SET label = ?1, system_prompt = ?2, worker_access = ?3,
                 revision = revision + 1, updated_at_ms = ?4
             WHERE id = ?5",
            (
                update.label.as_str(),
                update.system_prompt.as_deref(),
                access_name(update.worker_access),
                update.updated_at_ms,
                update.instance_id.as_str(),
            ),
        )
        .await
        .map_err(map_turso_error)?;
        Ok(ProviderInstanceRecord {
            label: update.label,
            system_prompt: update.system_prompt,
            worker_access: update.worker_access,
            revision: current.revision + 1,
            updated_at_ms: update.updated_at_ms,
            ..current
        })
    })
    .await
}

async fn exec_delete_provider_instance(
    conn: &mut Connection,
    id: ProviderInstanceId,
    expected_revision: u64,
) -> Result<(), StoreError> {
    super::immediate(conn, async |tx| {
        checked_provider(tx, &id, expected_revision).await?;
        tx.execute("DELETE FROM provider_instances WHERE id=?1", [id.as_str()])
            .await
            .map_err(map_turso_error)?;
        Ok(())
    })
    .await
}

async fn exec_upsert_provider_quota(
    conn: &Connection,
    q: ProviderQuotaRecord,
) -> Result<(), StoreError> {
    if let Some(json) = &q.snapshot_json {
        validate_event_payload_json(json)?;
    }
    conn.execute(
        "INSERT INTO provider_quotas
            (instance_id, snapshot_json, snapshot_at_ms, limited_at_ms, limit_reset_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(instance_id) DO UPDATE SET
            snapshot_json = excluded.snapshot_json,
            snapshot_at_ms = excluded.snapshot_at_ms,
            limited_at_ms = excluded.limited_at_ms,
            limit_reset_at_ms = excluded.limit_reset_at_ms",
        (
            q.instance_id.as_str(),
            q.snapshot_json,
            q.snapshot_at_ms,
            q.limited_at_ms,
            q.limit_reset_at_ms,
        ),
    )
    .await
    .map_err(map_turso_error)?;
    Ok(())
}
async fn exec_delete_provider_quota(
    conn: &Connection,
    id: ProviderInstanceId,
) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM provider_quotas WHERE instance_id=?1",
        [id.as_str()],
    )
    .await
    .map_err(map_turso_error)?;
    Ok(())
}
