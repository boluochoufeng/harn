//! Serializes annotation delivery reservations, outcomes and manual settlement.

use super::super::codec::{map_turso_error, opt_i64, req_i64, req_text};
use super::{annotation, immediate, now_unix_ms, request};
use crate::{AnnotationBatchClaim, AnnotationRecord, SettledBatch, StoreError};
use harn_protocol::{
    AnnotationBatchItem, AnnotationBatchReceipt as Receipt, AnnotationReconcileBatchParams,
    AnnotationSettleBatchParams, AnnotationStatus, BatchSettlement, ClientRequestId, EventSeq,
    PendingAnnotationBatch, PendingBatchState, ThreadId, TurnId, WorkspaceId,
};
use tokio::sync::oneshot;
use turso::{Connection, Row, transaction::Transaction};

/// Routes receipt mutations through the single writer.
pub(in crate::turso_store) enum BatchWrite {
    Abort {
        params: ClientRequestId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Uncertain {
        params: ClientRequestId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Complete {
        params: ClientRequestId,
        reply: oneshot::Sender<Result<Vec<AnnotationRecord>, StoreError>>,
    },
    Reconcile {
        params: AnnotationReconcileBatchParams,
        reply: oneshot::Sender<Result<Receipt, StoreError>>,
    },
    Settle {
        params: AnnotationSettleBatchParams,
        reply: oneshot::Sender<Result<SettledBatch, StoreError>>,
    },
}

/// Commits each receipt mutation in an immediate transaction.
pub(super) async fn dispatch(conn: &mut Connection, write: BatchWrite) {
    match write {
        BatchWrite::Abort { params, reply } => {
            let _ = reply.send(immediate(conn, async |tx| abort(tx, params).await).await);
        }
        BatchWrite::Uncertain { params, reply } => {
            let _ = reply.send(immediate(conn, async |tx| uncertain(tx, params).await).await);
        }
        BatchWrite::Complete { params, reply } => {
            let _ = reply.send(immediate(conn, async |tx| complete(tx, params).await).await);
        }
        BatchWrite::Reconcile { params, reply } => {
            let _ = reply.send(immediate(conn, async |tx| reconcile(tx, params).await).await);
        }
        BatchWrite::Settle { params, reply } => {
            let _ = reply.send(immediate(conn, async |tx| settle(tx, params).await).await);
        }
    }
}

fn corrupt(detail: &str) -> StoreError {
    StoreError::CorruptedData {
        location: "annotation_batch_receipts",
        detail: detail.into(),
    }
}

fn items(row: &Row) -> Result<Vec<AnnotationBatchItem>, StoreError> {
    Ok(serde_json::from_str(&req_text(row, 4, "items_json")?)?)
}

/// Returns all protected notes, independently of the caller's annotation filters.
pub(in crate::turso_store) async fn pending_batches(
    conn: &Connection,
    workspace: &str,
) -> Result<Vec<PendingAnnotationBatch>, StoreError> {
    let mut rows = conn
        .query(
            "SELECT client_request_id, target_thread_id, turn_id, event_seq, items_json, \
             state, created_at_ms \
             FROM annotation_batch_receipts \
             WHERE workspace_id = ?1 \
             AND state IN ('launching', 'persisted', 'uncertain') \
             ORDER BY created_at_ms, client_request_id",
            [workspace],
        )
        .await
        .map_err(map_turso_error)?;
    let mut pending = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_turso_error)? {
        pending.push(PendingAnnotationBatch {
            client_request_id: req_text(&row, 0, "client_request_id")?.parse()?,
            target_thread_id: req_text(&row, 1, "target_thread_id")?.parse()?,
            turn_id: req_text(&row, 2, "turn_id")?.parse()?,
            event_seq: opt_i64(&row, 3, "event_seq")?.map(EventSeq::new),
            annotation_ids: items(&row)?.into_iter().map(|item| item.id).collect(),
            state: match req_text(&row, 5, "state")?.as_str() {
                "launching" => PendingBatchState::Launching,
                "persisted" => PendingBatchState::Persisted,
                "uncertain" => PendingBatchState::Uncertain,
                _ => return Err(corrupt("unknown active state")),
            },
            created_at_ms: req_i64(&row, 6, "created_at_ms")?,
        });
    }
    Ok(pending)
}

/// Checks occupancy under the same write reservation as the mutation.
pub(super) async fn ensure_available<'a>(
    tx: &Transaction<'_>,
    workspace: &WorkspaceId,
    ids: impl Iterator<Item = &'a harn_protocol::AnnotationId>,
) -> Result<(), StoreError> {
    let pending = pending_batches(tx, workspace.as_str()).await?;
    for id in ids {
        if pending
            .iter()
            .any(|batch| batch.annotation_ids.contains(id))
        {
            return Err(StoreError::InvalidStateTransition {
                entity: "annotation",
                id: id.to_string(),
                reason: "annotation has a pending delivery".into(),
            });
        }
    }
    Ok(())
}

/// Prevents a thread request from claiming a batch identifier.
pub(super) async fn ensure_unclaimed(
    tx: &Transaction<'_>,
    id: &ClientRequestId,
) -> Result<(), StoreError> {
    reject_existing(
        tx,
        id,
        "SELECT 1 FROM annotation_batch_receipts WHERE client_request_id=?1",
    )
    .await
}

async fn reject_existing(
    tx: &Transaction<'_>,
    id: &ClientRequestId,
    sql: &str,
) -> Result<(), StoreError> {
    let mut rows = tx
        .query(sql, [id.as_str()])
        .await
        .map_err(map_turso_error)?;
    if rows.next().await.map_err(map_turso_error)?.is_some() {
        return Err(request::conflict(id));
    }
    Ok(())
}

async fn check_direct(tx: &Transaction<'_>, id: &ClientRequestId) -> Result<(), StoreError> {
    reject_existing(
        tx,
        id,
        "SELECT 1 FROM client_requests WHERE client_request_id=?1",
    )
    .await
}

async fn load_open(
    tx: &Transaction<'_>,
    workspace: &WorkspaceId,
    items: &[AnnotationBatchItem],
) -> Result<Vec<AnnotationRecord>, StoreError> {
    let mut records = Vec::with_capacity(items.len());
    for item in items {
        let record = annotation::load_annotation_in_tx(tx, &item.id)
            .await?
            .filter(|r| r.workspace_id == *workspace)
            .ok_or_else(|| StoreError::NotFound {
                entity: "annotation",
                id: item.id.to_string(),
            })?;
        annotation::check_revision(&record, item.expected_revision)?;
        if record.status != AnnotationStatus::Open {
            return Err(StoreError::InvalidStateTransition {
                entity: "annotation",
                id: item.id.to_string(),
                reason: "delivery requires an open note".into(),
            });
        }
        records.push(record);
    }
    Ok(records)
}

/// Reserves the reviewed versions before the thread enters Running.
pub(super) async fn claim(
    tx: &Transaction<'_>,
    batch: &AnnotationBatchClaim,
    thread: &ThreadId,
    turn: &TurnId,
) -> Result<(), StoreError> {
    let id = &batch.client_request_id;
    check_direct(tx, id).await?;
    ensure_unclaimed(tx, id).await?;
    ensure_available(tx, &batch.workspace_id, batch.items.iter().map(|i| &i.id)).await?;
    load_open(tx, &batch.workspace_id, &batch.items).await?;
    let changed = tx
        .execute(
            "INSERT INTO annotation_batch_receipts \
             (client_request_id, workspace_id, target_thread_id, request_fingerprint, items_json, \
             state, turn_id, created_at_ms, updated_at_ms) \
             SELECT ?1, ?2, ?3, ?4, ?5, 'launching', ?6, ?7, ?7 \
             FROM threads \
             WHERE id = ?3 AND workspace_id = ?2",
            (
                id.as_str(),
                batch.workspace_id.as_str(),
                thread.as_str(),
                batch.request_fingerprint.as_str(),
                serde_json::to_string(&batch.items)?,
                turn.as_str(),
                now_unix_ms(),
            ),
        )
        .await
        .map_err(map_turso_error)?;
    check_changed(id, changed)
}

fn check_changed(id: &ClientRequestId, changed: u64) -> Result<(), StoreError> {
    if changed != 1 {
        return Err(request::conflict(id));
    }
    Ok(())
}

/// Commits the user message only for its reserved launch generation.
pub(super) async fn persist(
    tx: &Transaction<'_>,
    batch: &AnnotationBatchClaim,
    thread: &ThreadId,
    turn: Option<&TurnId>,
    seq: i64,
) -> Result<(), StoreError> {
    let id = &batch.client_request_id;
    let changed = tx
        .execute(
            "UPDATE annotation_batch_receipts \
             SET state = 'persisted', event_seq = ?1, updated_at_ms = ?2 \
             WHERE client_request_id = ?3 AND target_thread_id = ?4 AND turn_id = ?5 \
             AND state = 'launching' \
             AND request_fingerprint = ?6",
            (
                seq,
                now_unix_ms(),
                id.as_str(),
                thread.as_str(),
                turn.map(TurnId::as_str),
                batch.request_fingerprint.as_str(),
            ),
        )
        .await
        .map_err(map_turso_error)?;
    check_changed(id, changed)
}

async fn abort(tx: &Transaction<'_>, id: ClientRequestId) -> Result<(), StoreError> {
    let changed = tx
        .execute(
            "UPDATE annotation_batch_receipts \
             SET state = 'not_committed', updated_at_ms = ?1 \
             WHERE client_request_id = ?2 AND state = 'launching'",
            (now_unix_ms(), id.as_str()),
        )
        .await
        .map_err(map_turso_error)?;
    check_changed(&id, changed)
}

async fn uncertain(tx: &Transaction<'_>, id: ClientRequestId) -> Result<(), StoreError> {
    let changed = tx
        .execute(
            "UPDATE annotation_batch_receipts \
             SET state = 'uncertain', updated_at_ms = ?1 \
             WHERE client_request_id = ?2 AND state = 'persisted'",
            (now_unix_ms(), id.as_str()),
        )
        .await
        .map_err(map_turso_error)?;
    check_changed(&id, changed)
}

/// Resolves interrupted launches according to the atomic user-message boundary.
pub(super) async fn recover(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE annotation_batch_receipts \
         SET state = CASE state \
         WHEN 'launching' THEN 'not_committed' \
         ELSE 'uncertain' END, updated_at_ms = ?1 \
         WHERE state IN ('launching', 'persisted')",
        [now_unix_ms()],
    )
    .await
    .map_err(map_turso_error)?;
    Ok(())
}

async fn lookup(tx: &Transaction<'_>, id: &ClientRequestId) -> Result<Option<Row>, StoreError> {
    let mut rows = tx
        .query(
            "SELECT workspace_id, target_thread_id, turn_id, event_seq, items_json, state \
             FROM annotation_batch_receipts \
             WHERE client_request_id = ?1",
            [id.as_str()],
        )
        .await
        .map_err(map_turso_error)?;
    rows.next().await.map_err(map_turso_error)
}

fn receipt(row: &Row) -> Result<Receipt, StoreError> {
    let state = req_text(row, 5, "state")?;
    if state == "not_committed" {
        return Ok(Receipt::NotCommitted);
    }
    let turn_id = req_text(row, 2, "turn_id")?.parse()?;
    if state == "launching" {
        return Ok(Receipt::Launching { turn_id });
    }
    let event_seq = EventSeq::new(req_i64(row, 3, "event_seq")?);
    if state == "persisted" {
        return Ok(Receipt::Persisted { turn_id, event_seq });
    }
    let annotation_ids = items(row)?.into_iter().map(|item| item.id).collect();
    Ok(match state.as_str() {
        "sent" => Receipt::Sent {
            turn_id,
            event_seq,
            annotation_ids,
        },
        "uncertain" => Receipt::Uncertain {
            turn_id,
            event_seq,
            annotation_ids,
        },
        "released" => Receipt::Released {
            turn_id,
            event_seq,
            annotation_ids,
        },
        _ => return Err(corrupt("unknown receipt state")),
    })
}

async fn reconcile(
    tx: &Transaction<'_>,
    params: AnnotationReconcileBatchParams,
) -> Result<Receipt, StoreError> {
    let id = params.client_request_id;
    if let Some(row) = lookup(tx, &id).await? {
        if req_text(&row, 0, "workspace_id")? != params.workspace_id.as_str()
            || req_text(&row, 1, "target_thread_id")? != params.target_thread_id.as_str()
        {
            return Err(request::conflict(&id));
        }
        return receipt(&row);
    }
    check_direct(tx, &id).await?;
    tx.execute(
        "INSERT INTO annotation_batch_receipts \
         (client_request_id, workspace_id, target_thread_id, state, created_at_ms, updated_at_ms) \
         VALUES (?1, ?2, ?3, 'not_committed', ?4, ?4)",
        (
            id.as_str(),
            params.workspace_id.as_str(),
            params.target_thread_id.as_str(),
            now_unix_ms(),
        ),
    )
    .await
    .map_err(map_turso_error)?;
    Ok(Receipt::NotCommitted)
}

async fn complete(
    tx: &Transaction<'_>,
    id: ClientRequestId,
) -> Result<Vec<AnnotationRecord>, StoreError> {
    let now = now_unix_ms();
    let changed = tx
        .execute(
            "UPDATE annotation_batch_receipts \
             SET state = 'sent', updated_at_ms = ?1 \
             WHERE client_request_id = ?2 AND state = 'persisted'",
            (now, id.as_str()),
        )
        .await
        .map_err(map_turso_error)?;
    check_changed(&id, changed)?;
    Ok(finish(tx, &id, now).await?.annotations)
}

async fn settle(
    tx: &Transaction<'_>,
    params: AnnotationSettleBatchParams,
) -> Result<SettledBatch, StoreError> {
    let now = now_unix_ms();
    let id = params.client_request_id;
    let state = match params.resolution {
        BatchSettlement::MarkSent => "sent",
        BatchSettlement::ReleaseToOpen => "released",
        _ => {
            return Err(StoreError::ConstraintViolation {
                message: "unknown settlement".into(),
            });
        }
    };
    let changed = tx
        .execute(
            "UPDATE annotation_batch_receipts \
             SET state = ?1, updated_at_ms = ?2 \
             WHERE client_request_id = ?3 AND workspace_id = ?4 AND state = 'uncertain'",
            (state, now, id.as_str(), params.workspace_id.as_str()),
        )
        .await
        .map_err(map_turso_error)?;
    check_changed(&id, changed)?;
    finish(tx, &id, now).await
}

async fn finish(
    tx: &Transaction<'_>,
    id: &ClientRequestId,
    now: i64,
) -> Result<SettledBatch, StoreError> {
    let row = lookup(tx, id)
        .await?
        .ok_or_else(|| corrupt("missing settled receipt"))?;
    let workspace = req_text(&row, 0, "workspace_id")?.parse()?;
    let receipt = receipt(&row)?;
    let mut annotations = load_open(tx, &workspace, &items(&row)?).await?;
    if let Receipt::Sent { turn_id, .. } = &receipt {
        let thread: ThreadId = req_text(&row, 1, "target_thread_id")?.parse()?;
        let mut rows = tx
            .query(
                "SELECT 1 FROM threads WHERE id=?1 AND workspace_id=?2",
                (thread.as_str(), workspace.as_str()),
            )
            .await
            .map_err(map_turso_error)?;
        let destination = rows
            .next()
            .await
            .map_err(map_turso_error)?
            .map(|_| (&thread, turn_id));
        drop(rows);
        for record in &mut annotations {
            annotation::mark_sent(tx, record, destination, now).await?;
        }
    }
    Ok(SettledBatch {
        receipt,
        annotations,
    })
}
