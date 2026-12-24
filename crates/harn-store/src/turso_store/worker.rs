//! Reads each worker projection from one joined snapshot in assignment order.

use harn_protocol::{
    DispatchOrigin, ProviderInstanceId, ThreadId, TurnId, WorkerBatchId, WorkerBatchSummary,
    WorkerDeliveryState, WorkerProviderSnapshot, WorkerRunId, WorkerRunOutcome, WorkerRunStatus,
    WorkerRunSummary, WorkerRunWorkspace, WorkerWakeMode, WorkerWriteAccess, WorkspaceId,
};
use turso::{Connection, IntoParams, Row};

use super::codec::{map_turso_error, opt_i64, opt_text, req_i64, req_text};
use crate::StoreError;

/// Restricts the scheduler to batches that can deliver without replaying uncertain attempts.
pub(super) const READY_AUTO: &str = "b.parent_thread_id = ?1 AND b.wake_mode = 'auto'
    AND NOT EXISTS (SELECT 1 FROM worker_runs x WHERE x.batch_id = b.id
                    AND (x.state = 'running' OR x.delivery_state = 'uncertain_delivery'))
    AND EXISTS (SELECT 1 FROM worker_runs y WHERE y.batch_id = b.id AND y.delivery_state = 'pending')";

pub(super) async fn batches(
    conn: &Connection,
    filter: &'static str,
    params: impl IntoParams,
) -> Result<Vec<WorkerBatchSummary>, StoreError> {
    let sql = format!("SELECT b.id, b.parent_thread_id, t.workspace_id, b.source_turn_id, b.wake_mode, b.created_at_ms,
        r.id, r.worker_thread_id, r.child_turn_id, r.provider_instance_id, r.provider_driver_kind,
        r.provider_label, r.brief, r.created_at_ms, r.state, r.outcome_json, r.settled_at_ms,
        r.delivery_state, r.delivered_to_turn_id, r.write_access, r.workspace_mode, r.workspace_id, r.workspace_json
        FROM worker_batches b JOIN threads t ON t.id = b.parent_thread_id
        JOIN worker_runs r ON r.batch_id = b.id WHERE {filter}
        ORDER BY b.created_at_ms DESC, b.id, r.ordinal");
    let mut rows = conn.query(&sql, params).await.map_err(map_turso_error)?;
    let mut result: Vec<WorkerBatchSummary> = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_turso_error)? {
        let id = req_text(&row, 0, "worker_batches.id")?;
        let run = decode_run(&row)?;
        if let Some(batch) = result.last_mut()
            && batch.batch_id.as_str() == id
        {
            batch.runs.push(run);
            continue;
        }
        let origin = match opt_text(&row, 3, "worker_batches.source_turn_id")? {
            Some(id) => DispatchOrigin::AgentTurn {
                source_turn_id: TurnId::try_new(id)?,
            },
            None => DispatchOrigin::Explicit,
        };
        let wake_mode = match req_text(&row, 4, "worker_batches.wake_mode")?.as_str() {
            "auto" => WorkerWakeMode::Auto,
            "manual" => WorkerWakeMode::Manual,
            other => {
                return Err(StoreError::CorruptedData {
                    location: "worker_batches.wake_mode",
                    detail: other.into(),
                });
            }
        };
        result.push(WorkerBatchSummary {
            batch_id: WorkerBatchId::try_new(id)?,
            parent_thread_id: ThreadId::try_new(req_text(
                &row,
                1,
                "worker_batches.parent_thread_id",
            )?)?,
            workspace_id: WorkspaceId::try_new(req_text(&row, 2, "threads.workspace_id")?)?,
            origin,
            wake_mode,
            runs: vec![run],
            created_at_ms: req_i64(&row, 5, "worker_batches.created_at_ms")?,
        });
    }
    Ok(result)
}

/// Reloads a complete batch, rejecting an empty or missing batch.
pub(super) async fn batch_by_id(
    conn: &Connection,
    id: &WorkerBatchId,
) -> Result<WorkerBatchSummary, StoreError> {
    batches(conn, "b.id = ?1", [id.as_str()])
        .await?
        .pop()
        .ok_or_else(|| StoreError::CorruptedData {
            location: "worker_batches",
            detail: format!("missing runs for batch {id}"),
        })
}

/// Selects the nullable source turn shared by request lookup and insertion.
pub(super) fn dispatch_source(
    parent: &ThreadId,
    origin: DispatchOrigin,
) -> Result<Option<TurnId>, StoreError> {
    match origin {
        DispatchOrigin::AgentTurn { source_turn_id } => Ok(Some(source_turn_id)),
        DispatchOrigin::Explicit => Ok(None),
        _ => Err(StoreError::InvalidStateTransition {
            entity: "worker",
            id: parent.to_string(),
            reason: "unsupported dispatch origin".into(),
        }),
    }
}

/// Checks a normalized request before reservation or inside the writer transaction.
pub(super) async fn lookup_dispatch(
    conn: &Connection,
    parent: &ThreadId,
    source: Option<&TurnId>,
    request_key: &str,
    request_hash: &str,
) -> Result<Option<WorkerBatchSummary>, StoreError> {
    let key = (parent.as_str(), source.map(TurnId::as_str), request_key);
    // Use NULL-safe equality so explicit requests share one namespace per parent.
    let mut rows = conn
        .query(
            "SELECT id, request_hash FROM worker_batches
        WHERE parent_thread_id=?1 AND source_turn_id IS ?2 AND request_key=?3",
            key,
        )
        .await
        .map_err(map_turso_error)?;
    let existing = rows.next().await.map_err(map_turso_error)?;
    drop(rows);
    if let Some(row) = existing {
        if req_text(&row, 1, "worker_batches.request_hash")? != request_hash {
            return Err(StoreError::InvalidStateTransition {
                entity: "worker",
                id: parent.to_string(),
                reason: "idempotency key already used with different parameters".into(),
            });
        }
        let id = WorkerBatchId::try_new(req_text(&row, 0, "worker_batches.id")?)?;
        return Ok(Some(batch_by_id(conn, &id).await?));
    }
    Ok(None)
}

#[derive(serde::Deserialize)]
struct IsolatedWorkspace {
    branch_or_change: String,
    base_ref: String,
}

fn decode_workspace(
    row: &Row,
    offset: usize,
) -> Result<(WorkerRunWorkspace, WorkerWriteAccess), StoreError> {
    let access = match req_text(row, offset, "worker_runs.write_access")?.as_str() {
        "read_only" => WorkerWriteAccess::ReadOnly,
        "read_write" => WorkerWriteAccess::ReadWrite,
        other => {
            return Err(StoreError::CorruptedData {
                location: "worker_runs.write_access",
                detail: other.into(),
            });
        }
    };
    let mode = req_text(row, offset + 1, "worker_runs.workspace_mode")?;
    let id = opt_text(row, offset + 2, "worker_runs.workspace_id")?;
    let json = opt_text(row, offset + 3, "worker_runs.workspace_json")?;
    let workspace = match (mode.as_str(), id, json) {
        ("inherit", None, None) => WorkerRunWorkspace::Inherit,
        ("isolated", id, Some(json)) => {
            let snapshot: IsolatedWorkspace =
                serde_json::from_str(&json).map_err(|e| StoreError::CorruptedData {
                    location: "worker_runs.workspace_json",
                    detail: e.to_string(),
                })?;
            WorkerRunWorkspace::Isolated {
                workspace_id: id.map(WorkspaceId::try_new).transpose().map_err(|e| {
                    StoreError::CorruptedData {
                        location: "worker_runs.workspace_id",
                        detail: e.to_string(),
                    }
                })?,
                branch_or_change: snapshot.branch_or_change,
                base_ref: snapshot.base_ref,
            }
        }
        _ => {
            return Err(StoreError::CorruptedData {
                location: "worker_runs.workspace_mode",
                detail: format!("invalid workspace metadata for {mode}"),
            });
        }
    };
    Ok((workspace, access))
}

/// Reads the last placement regardless of wake mode.
pub(super) async fn latest_run(
    conn: &Connection,
    parent: &ThreadId,
    child: &ThreadId,
) -> Result<Option<(WorkerRunWorkspace, WorkerWriteAccess)>, StoreError> {
    let mut rows = conn
        .query(
            "SELECT r.write_access,r.workspace_mode,r.workspace_id,r.workspace_json
        FROM worker_runs r JOIN worker_batches b ON b.id=r.batch_id
        WHERE b.parent_thread_id=?1 AND r.worker_thread_id=?2
        ORDER BY r.created_at_ms DESC, r.id DESC LIMIT 1",
            (parent.as_str(), child.as_str()),
        )
        .await
        .map_err(map_turso_error)?;
    rows.next()
        .await
        .map_err(map_turso_error)?
        .map(|row| decode_workspace(&row, 0))
        .transpose()
}

/// Counts running children that would lose their parent during removal.
pub(super) async fn outside_workers(
    conn: &Connection,
    ids: &[WorkspaceId],
) -> Result<i64, StoreError> {
    let mut rows = conn
        .query(
            "SELECT COUNT(*) FROM worker_runs r JOIN worker_batches b ON b.id=r.batch_id
        JOIN threads p ON p.id=b.parent_thread_id JOIN threads c ON c.id=r.worker_thread_id
        WHERE r.state='running' AND p.workspace_id IN (SELECT value FROM json_each(?1))
        AND c.workspace_id NOT IN (SELECT value FROM json_each(?1))",
            [serde_json::to_string(ids)?],
        )
        .await
        .map_err(map_turso_error)?;
    let row = rows
        .next()
        .await
        .map_err(map_turso_error)?
        .expect("COUNT without grouping produces one row");
    req_i64(&row, 0, "worker_runs.count")
}

fn decode_run(row: &Row) -> Result<WorkerRunSummary, StoreError> {
    let state = req_text(row, 14, "worker_runs.state")?;
    let delivery_state = req_text(row, 17, "worker_runs.delivery_state")?;
    let delivered_to = opt_text(row, 18, "worker_runs.delivered_to_turn_id")?;
    let status = match state.as_str() {
        "running" => {
            if opt_text(row, 15, "worker_runs.outcome_json")?.is_some()
                || opt_i64(row, 16, "worker_runs.settled_at_ms")?.is_some()
                || delivery_state != "pending"
                || delivered_to.is_some()
            {
                return Err(StoreError::CorruptedData {
                    location: "worker_runs",
                    detail: "running assignment has settlement or delivery data".into(),
                });
            }
            WorkerRunStatus::Running
        }
        "completed" | "failed" | "cancelled" => {
            let outcome: WorkerRunOutcome =
                serde_json::from_str(&req_text(row, 15, "worker_runs.outcome_json")?).map_err(
                    |err| StoreError::CorruptedData {
                        location: "worker_runs.outcome_json",
                        detail: err.to_string(),
                    },
                )?;
            if !matches!(
                (state.as_str(), &outcome),
                ("completed", WorkerRunOutcome::Completed { .. })
                    | ("failed", WorkerRunOutcome::Failed { .. })
                    | ("cancelled", WorkerRunOutcome::Cancelled { .. })
            ) {
                return Err(StoreError::CorruptedData {
                    location: "worker_runs.outcome_json",
                    detail: format!("outcome does not match state {state}"),
                });
            }
            let turn = delivered_to
                .map(TurnId::try_new)
                .transpose()
                .map_err(|err| StoreError::CorruptedData {
                    location: "worker_runs.delivered_to_turn_id",
                    detail: err.to_string(),
                })?;
            let delivery = match (delivery_state.as_str(), turn) {
                ("pending", None) => WorkerDeliveryState::Pending,
                ("claimed", Some(parent_turn_id)) => {
                    WorkerDeliveryState::Claimed { parent_turn_id }
                }
                ("uncertain_delivery", Some(parent_turn_id)) => {
                    WorkerDeliveryState::UncertainDelivery { parent_turn_id }
                }
                ("submitted", Some(parent_turn_id)) => {
                    WorkerDeliveryState::Submitted { parent_turn_id }
                }
                _ => {
                    return Err(StoreError::CorruptedData {
                        location: "worker_runs.delivery_state",
                        detail: format!("invalid delivery state or turn for {delivery_state}"),
                    });
                }
            };
            WorkerRunStatus::Settled {
                outcome,
                settled_at_ms: req_i64(row, 16, "worker_runs.settled_at_ms")?,
                delivery,
            }
        }
        _ => {
            return Err(StoreError::CorruptedData {
                location: "worker_runs.state",
                detail: state,
            });
        }
    };
    let (workspace, write_access) = decode_workspace(row, 19)?;
    Ok(WorkerRunSummary {
        workspace,
        write_access,
        run_id: WorkerRunId::try_new(req_text(row, 6, "worker_runs.id")?)?,
        worker_thread_id: opt_text(row, 7, "worker_runs.worker_thread_id")?
            .map(ThreadId::try_new)
            .transpose()?,
        child_turn_id: TurnId::try_new(req_text(row, 8, "worker_runs.child_turn_id")?)?,
        provider: WorkerProviderSnapshot {
            instance_id: ProviderInstanceId::try_new(req_text(
                row,
                9,
                "worker_runs.provider_instance_id",
            )?)?,
            driver_kind: req_text(row, 10, "worker_runs.provider_driver_kind")?
                .parse()
                .map_err(
                    |err: harn_protocol::ParseKindError| StoreError::CorruptedData {
                        location: "worker_runs.provider_driver_kind",
                        detail: err.to_string(),
                    },
                )?,
            label: req_text(row, 11, "worker_runs.provider_label")?,
        },
        brief: req_text(row, 12, "worker_runs.brief")?,
        created_at_ms: req_i64(row, 13, "worker_runs.created_at_ms")?,
        status,
    })
}

#[cfg(test)]
mod tests {
    //! Exercises decoder failures independently of the schema's write constraints.

    use super::*;

    #[tokio::test]
    async fn rejects_inconsistent_run_and_delivery_columns() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        let failure = r#"{"kind":"failed","code":"error","message":"failed"}"#;
        for (state, outcome, settled, delivery, turn) in [
            ("running", Some(failure), None, "pending", None),
            ("running", None, Some(1), "pending", None),
            ("running", None, None, "claimed", Some("attempt")),
            ("failed", Some(failure), Some(1), "pending", Some("attempt")),
            ("completed", Some(failure), Some(1), "pending", None),
            ("unknown", Some(failure), Some(1), "pending", None),
        ] {
            let mut rows = conn
                .query(
                    "SELECT NULL, NULL, NULL, NULL, NULL, NULL, \
                 'run', 'child', 'turn', NULL, 'codex', 'account', 'brief', 0, \
                 ?1, ?2, ?3, ?4, ?5",
                    (state, outcome, settled, delivery, turn),
                )
                .await
                .unwrap();
            let row = rows.next().await.unwrap().unwrap();
            assert!(
                matches!(decode_run(&row), Err(StoreError::CorruptedData { .. })),
                "accepted {state} with {outcome:?}, {settled:?}, {delivery} and {turn:?}"
            );
        }
    }

    #[tokio::test]
    async fn rejects_inconsistent_workspace_columns() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        for columns in [
            "'other','inherit',NULL,NULL",
            "'read_only','inherit','ws',NULL",
            "'read_only','inherit',NULL,'{}'",
            "'read_write','isolated',NULL,NULL",
            "'read_write','isolated','ws','{}'",
            "'read_write','unknown',NULL,NULL",
        ] {
            let sql = format!(
                "SELECT NULL,NULL,NULL,NULL,NULL,NULL,'run','child','turn',NULL,'codex','account','brief',0,'running',NULL,NULL,'pending',NULL,{columns}"
            );
            let mut rows = conn.query(&sql, ()).await.unwrap();
            let row = rows.next().await.unwrap().unwrap();
            assert!(
                matches!(decode_run(&row), Err(StoreError::CorruptedData { .. })),
                "{columns}"
            );
        }
    }
}
