//! Binds single-use client requests to durable thread mutations in the writer transaction.

use super::super::codec::{map_turso_error, opt_text, req_i64, req_text};
use crate::StoreError;
use harn_protocol::{
    ClientRequestId, EventSeq, ThreadId, ThreadReconcileRequestParams,
    ThreadReconcileRequestResult as Receipt, ThreadRequestTarget as Target, TurnId,
};
use turso::Connection;
use turso::transaction::Transaction;

pub(super) fn conflict(id: &ClientRequestId) -> StoreError {
    StoreError::InvalidStateTransition {
        entity: "client_request",
        id: id.to_string(),
        reason: "request already claimed or bound to another target".into(),
    }
}

fn corrupt(detail: &str) -> StoreError {
    StoreError::CorruptedData {
        location: "client_requests",
        detail: detail.into(),
    }
}

fn binding(target: &Target) -> Result<(&'static str, &str, Option<&str>), StoreError> {
    Ok(match target {
        Target::Create { workspace_id } => ("create", workspace_id.as_str(), None),
        Target::SendMessage { thread_id } => ("send_message", thread_id.as_str(), None),
        Target::Enqueue { thread_id, turn_id } => {
            ("enqueue", thread_id.as_str(), Some(turn_id.as_str()))
        }
        _ => {
            return Err(StoreError::ConstraintViolation {
                message: "unsupported request target".into(),
            });
        }
    })
}

/// Claims the request before its mutation can become visible.
pub(super) async fn claim(
    tx: &Transaction<'_>,
    id: &ClientRequestId,
    target: Target,
    receipt: Receipt,
) -> Result<(), StoreError> {
    super::batch_receipt::ensure_unclaimed(tx, id).await?;
    let (kind, owner, turn) = binding(&target)?;
    let (state, created, turn, revision) = match &receipt {
        Receipt::Created { thread_id } => ("created", Some(thread_id.as_str()), None, None),
        Receipt::Launching { turn_id } => ("launching", None, Some(turn_id.as_str()), None),
        Receipt::Enqueued { revision } => (
            "enqueued",
            None,
            turn,
            Some(
                i64::try_from(*revision).map_err(|_| StoreError::ConstraintViolation {
                    message: "queue revision overflow".into(),
                })?,
            ),
        ),
        _ => {
            return Err(StoreError::ConstraintViolation {
                message: "invalid initial receipt".into(),
            });
        }
    };
    let inserted = tx
        .execute(
            "INSERT INTO client_requests \
             (client_request_id,kind,target_id,state,created_thread_id,turn_id,queue_revision) \
             VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(client_request_id) DO NOTHING",
            (id.as_str(), kind, owner, state, created, turn, revision),
        )
        .await
        .map_err(map_turso_error)?;
    if inserted == 0 {
        return Err(conflict(id));
    }
    Ok(())
}

/// Seals an unseen request before returning a definitive negative answer.
pub(super) async fn reconcile(
    tx: &Transaction<'_>,
    params: ThreadReconcileRequestParams,
) -> Result<Receipt, StoreError> {
    let id = params.client_request_id;
    let (kind, owner, turn) = binding(&params.target)?;
    let mut rows = tx
        .query(
            "SELECT kind,target_id,state,created_thread_id,turn_id,event_seq,queue_revision \
             FROM client_requests \
             WHERE client_request_id=?1",
            [id.as_str()],
        )
        .await
        .map_err(map_turso_error)?;
    let row = rows.next().await.map_err(map_turso_error)?;
    drop(rows);
    let Some(row) = row else {
        super::batch_receipt::ensure_unclaimed(tx, &id).await?;
        tx.execute(
            "INSERT INTO client_requests (client_request_id,kind,target_id,state,turn_id) \
             VALUES (?1,?2,?3,'not_committed',?4)",
            (id.as_str(), kind, owner, turn),
        )
        .await
        .map_err(map_turso_error)?;
        return Ok(Receipt::NotCommitted);
    };
    if req_text(&row, 0, "client_requests.kind")? != kind
        || req_text(&row, 1, "client_requests.target_id")? != owner
        || (turn.is_some() && opt_text(&row, 4, "client_requests.turn_id")?.as_deref() != turn)
    {
        return Err(conflict(&id));
    }
    Ok(match req_text(&row, 2, "client_requests.state")?.as_str() {
        "created" => Receipt::Created {
            thread_id: ThreadId::try_new(req_text(&row, 3, "client_requests.created_thread_id")?)?,
        },
        "launching" => Receipt::Launching {
            turn_id: TurnId::try_new(req_text(&row, 4, "client_requests.turn_id")?)?,
        },
        "persisted" => Receipt::Persisted {
            turn_id: TurnId::try_new(req_text(&row, 4, "client_requests.turn_id")?)?,
            event_seq: EventSeq(req_i64(&row, 5, "client_requests.event_seq")?),
        },
        "not_committed" => Receipt::NotCommitted,
        "enqueued" => Receipt::Enqueued {
            revision: u64::try_from(req_i64(&row, 6, "client_requests.queue_revision")?)
                .map_err(|_| corrupt("invalid queue revision"))?,
        },
        _ => return Err(corrupt("unknown request state")),
    })
}

/// Commits the user event only for its reserved generation.
pub(super) async fn persist(
    tx: &Transaction<'_>,
    id: &ClientRequestId,
    thread: &ThreadId,
    turn: Option<&TurnId>,
    seq: i64,
) -> Result<(), StoreError> {
    let changed = tx
        .execute(
            "UPDATE client_requests SET state='persisted', event_seq=?1 \
             WHERE client_request_id=?2 AND target_id=?3 AND turn_id=?4 AND state='launching'",
            (seq, id.as_str(), thread.as_str(), turn.map(TurnId::as_str)),
        )
        .await
        .map_err(map_turso_error)?;
    if changed != 1 {
        return Err(conflict(id));
    }
    Ok(())
}

/// Ends a launch that never reached its first user event.
pub(super) async fn finish(
    conn: &Connection,
    thread: &ThreadId,
    turn: &TurnId,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE client_requests SET state='not_committed', turn_id=NULL \
         WHERE target_id=?1 AND turn_id=?2 AND state='launching'",
        (thread.as_str(), turn.as_str()),
    )
    .await
    .map_err(map_turso_error)?;
    Ok(())
}

/// Validates outstanding reservations before interrupted threads lose their generation.
pub(super) async fn recover(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let mut rows = tx
        .query(
            "SELECT 1 FROM client_requests r WHERE state='launching' AND NOT EXISTS \
         (SELECT 1 FROM threads t WHERE t.id=r.target_id \
          AND t.active_turn_id=r.turn_id AND t.status='running') LIMIT 1",
            (),
        )
        .await
        .map_err(map_turso_error)?;
    if rows.next().await.map_err(map_turso_error)?.is_some() {
        return Err(corrupt("launch without matching active turn"));
    }
    drop(rows);
    tx.execute(
        "UPDATE client_requests SET state='not_committed', turn_id=NULL WHERE state='launching'",
        (),
    )
    .await
    .map_err(map_turso_error)?;
    Ok(())
}
