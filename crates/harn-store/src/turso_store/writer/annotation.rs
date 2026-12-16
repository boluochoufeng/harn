//! Diff annotation write commands and transactional SQL executors.

use harn_protocol::{
    AnnotationAnchorChange, AnnotationId, AnnotationStatus, AnnotationTransitionActor,
    AnnotationTransitionError, ThreadId, TurnId, WorkspaceId,
};
use tokio::sync::oneshot;
use turso::transaction::{Transaction, TransactionBehavior};
use turso::{Connection, Value};

use super::super::codec::{
    ANNOTATION_SELECT_COLUMNS, decode_annotation_row, map_turso_error, opt_str_value,
};
use crate::error::StoreError;
use crate::models::{
    AnnotationPatch, AnnotationRecord, NewAnnotation, validate_event_payload_json,
};

/// Serializes diff annotation mutations.
pub(in crate::turso_store) enum AnnotationWrite {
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
}

pub(super) async fn dispatch_annotation(conn: &mut Connection, command: AnnotationWrite) {
    match command {
        AnnotationWrite::CreateAnnotation { annotation, reply } => {
            let _ = reply.send(exec_create_annotation(conn, annotation).await);
        }
        AnnotationWrite::UpdateAnnotation {
            annotation_id,
            patch,
            reply,
        } => {
            let _ = reply.send(exec_update_annotation(conn, &annotation_id, patch).await);
        }
        AnnotationWrite::DeleteAnnotation {
            annotation_id,
            reply,
        } => {
            let _ = reply.send(exec_delete_annotation(conn, &annotation_id).await);
        }
        AnnotationWrite::MarkAnnotationsSent {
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
    }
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

    let invalid_transition = |reason| StoreError::InvalidStateTransition {
        entity: "annotation",
        id: annotation_id.as_str().to_owned(),
        reason,
    };
    let range_changed = patch.start_line.is_some() || patch.end_line.is_some();
    let content_or_anchor_changed = patch.body_md.is_some()
        || range_changed
        || patch.hunk_fingerprint.is_some()
        || patch.anchor_json.is_some();
    if record.status == AnnotationStatus::Sent && content_or_anchor_changed {
        return Err(invalid_transition(
            AnnotationTransitionError::SentImmutable.to_string(),
        ));
    }
    if let Some(status) = patch.status {
        let anchor_change = if range_changed {
            AnnotationAnchorChange::Reanchored
        } else {
            AnnotationAnchorChange::Unchanged
        };
        record
            .status
            .validate_transition(status, patch.actor, anchor_change)
            .map_err(|err| invalid_transition(err.to_string()))?;
    } else if patch.actor == AnnotationTransitionActor::Reconcile
        && record.status != AnnotationStatus::Open
    {
        return Err(invalid_transition(format!(
            "reconciliation requires an open annotation, found `{}`",
            record.status
        )));
    }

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
