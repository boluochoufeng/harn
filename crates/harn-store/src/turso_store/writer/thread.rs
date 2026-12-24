//! Thread lifecycle, queue, token usage, boot reconciliation, and event SQL executors.

use harn_protocol::{
    ClientRequestId, ErrorEvent, EventPayload, EventSeq, QueuedMessage, ThreadId, ThreadQueue,
    ThreadReconcileRequestParams, ThreadReconcileRequestResult as Receipt,
    ThreadRequestTarget as Target, ThreadStatus, TurnId, WorkerBatchId, WorkspaceId,
};
use tokio::sync::oneshot;
use turso::transaction::{Transaction, TransactionBehavior};
use turso::{Connection, Value};

use super::super::codec::{
    decode_thread_status_at, map_turso_error, opt_str_value, opt_text, req_i64, req_text,
};
use crate::error::StoreError;
use crate::models::{
    DeletedThread, NewEvent, NewThread, ReconciledBoot, ReconciledThread, ThreadRecord,
    ThreadTransitionCommit, encode_thread_status,
};

use super::{batch_receipt, immediate, now_unix_ms, request};
use crate::LaunchReceipt;

/// Serializes thread, usage and event mutations.
pub(in crate::turso_store) enum ThreadWrite {
    Reconcile {
        params: ThreadReconcileRequestParams,
        reply: oneshot::Sender<Result<Receipt, StoreError>>,
    },
    CreateThread {
        request: Option<ClientRequestId>,
        thread: NewThread,
        reply: oneshot::Sender<Result<ThreadRecord, StoreError>>,
    },
    DeleteIdleThread {
        thread_id: ThreadId,
        reply: oneshot::Sender<Result<DeletedThread, StoreError>>,
    },
    TransitionThreadStatus {
        request: Option<LaunchReceipt>,
        thread_id: ThreadId,
        expected: ThreadStatus,
        next: ThreadStatus,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    SaveThreadQueue {
        request: Option<(ClientRequestId, TurnId)>,
        thread_id: ThreadId,
        queue: ThreadQueue,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    TransitionThreadStatusWithEvent {
        commit: Box<ThreadTransitionCommit>,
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
        reply: oneshot::Sender<Result<ReconciledBoot, StoreError>>,
    },
    AppendEvent {
        receipt: Option<Box<LaunchReceipt>>,
        event: NewEvent,
        reply: oneshot::Sender<Result<EventSeq, StoreError>>,
    },
}

pub(super) async fn dispatch_thread(conn: &mut Connection, command: ThreadWrite) {
    match command {
        ThreadWrite::Reconcile { params, reply } => {
            let _ =
                reply.send(immediate(conn, async |tx| request::reconcile(tx, params).await).await);
        }
        ThreadWrite::CreateThread {
            request,
            thread,
            reply,
        } => {
            let _ = reply.send(
                immediate(conn, async |tx| {
                    if let Some(id) = request {
                        request::claim(
                            tx,
                            &id,
                            Target::Create {
                                workspace_id: thread.workspace_id.clone(),
                            },
                            Receipt::Created {
                                thread_id: thread.id.clone(),
                            },
                        )
                        .await?;
                    }
                    exec_create_thread(tx, thread, ThreadStatus::Idle).await
                })
                .await,
            );
        }
        ThreadWrite::DeleteIdleThread { thread_id, reply } => {
            let result = super::immediate(conn, async |tx| {
                exec_delete_idle_thread(tx, &thread_id).await
            })
            .await;
            let _ = reply.send(result);
        }
        ThreadWrite::TransitionThreadStatus {
            request,
            thread_id,
            expected,
            next,
            reply,
        } => {
            let _ = reply.send(
                immediate(conn, async |tx| {
                    if let Some(receipt) = request {
                        let ThreadStatus::Running { turn_id } = &next else {
                            return Err(StoreError::ConstraintViolation {
                                message: "request requires a running turn".into(),
                            });
                        };
                        match receipt {
                            LaunchReceipt::AnnotationBatch(batch) => {
                                batch_receipt::claim(tx, &batch, &thread_id, turn_id).await?
                            }
                            LaunchReceipt::Direct(id) => {
                                request::claim(
                                    tx,
                                    &id,
                                    Target::SendMessage {
                                        thread_id: thread_id.clone(),
                                    },
                                    Receipt::Launching {
                                        turn_id: turn_id.clone(),
                                    },
                                )
                                .await?
                            }
                        }
                    }
                    exec_transition_thread_status(tx, &thread_id, &expected, &next).await
                })
                .await,
            );
        }
        ThreadWrite::SaveThreadQueue {
            request,
            thread_id,
            queue,
            reply,
        } => {
            let _ = reply.send(
                immediate(conn, async |tx| {
                    if let Some((id, turn_id)) = request {
                        request::claim(
                            tx,
                            &id,
                            Target::Enqueue {
                                thread_id: thread_id.clone(),
                                turn_id,
                            },
                            Receipt::Enqueued {
                                revision: queue.revision,
                            },
                        )
                        .await?;
                    }
                    exec_save_thread_queue(tx, &thread_id, &queue).await
                })
                .await,
            );
        }
        ThreadWrite::TransitionThreadStatusWithEvent { commit, reply } => {
            let _ = reply.send(exec_transition_thread_status_with_event(conn, *commit).await);
        }
        ThreadWrite::UpdateThreadProviderSession {
            thread_id,
            provider_session_id,
            reply,
        } => {
            let _ = reply.send(
                exec_update_thread_provider_session(conn, &thread_id, &provider_session_id).await,
            );
        }
        ThreadWrite::AddThreadTokenUsage {
            thread_id,
            delta_input,
            delta_output,
            reply,
        } => {
            let _ = reply.send(
                exec_add_thread_token_usage(conn, &thread_id, delta_input, delta_output).await,
            );
        }
        ThreadWrite::RecordThreadUsageWithEvent {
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
        ThreadWrite::ReconcileInterruptedThreads {
            error_code,
            error_message,
            reply,
        } => {
            let _ = reply
                .send(exec_reconcile_interrupted_threads(conn, &error_code, &error_message).await);
        }
        ThreadWrite::AppendEvent {
            event,
            receipt,
            reply,
        } => {
            let _ = reply.send(exec_append_events(conn, &[(event, receipt)]).await);
        }
    }
}

pub(super) async fn exec_create_thread(
    conn: &Connection,
    thread: NewThread,
    initial_status: ThreadStatus,
) -> Result<ThreadRecord, StoreError> {
    let status_cols = encode_thread_status(&initial_status)?;
    let updated_at_ms = thread.created_at_ms;

    conn.execute(
        "INSERT INTO threads \
         (id, workspace_id, parent_thread_id, provider_instance_id, model_id, permission_mode, \
          provider_session_id, title, status, active_turn_id, pending_approval_id, error_code, \
          error_message, total_input_tokens, total_output_tokens, created_at_ms, updated_at_ms, \
          dispatch_depth, hold_auto_wake) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, 0, ?14, ?15, ?16, 0)",
        vec![
            Value::Text(thread.id.as_str().to_owned()),
            Value::Text(thread.workspace_id.as_str().to_owned()),
            opt_str_value(thread.parent_thread_id.as_ref().map(ThreadId::as_str)),
            Value::Text(thread.provider_instance_id.as_str().to_owned()),
            opt_str_value(thread.model_id.as_deref()),
            opt_str_value(thread.permission_mode.as_deref()),
            opt_str_value(thread.provider_session_id.as_deref()),
            Value::Text(thread.title.clone()),
            Value::Text(status_cols.status.to_owned()),
            opt_str_value(status_cols.active_turn_id),
            opt_str_value(status_cols.pending_approval_id),
            opt_str_value(status_cols.error_code),
            opt_str_value(status_cols.error_message),
            Value::Integer(thread.created_at_ms),
            Value::Integer(updated_at_ms),
            Value::Integer(thread.role.dispatch_depth().into()),
        ],
    )
    .await
    .map_err(map_turso_error)?;

    Ok(ThreadRecord {
        role: thread.role,
        hold_auto_wake: false,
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

async fn exec_delete_idle_thread(
    tx: &Transaction<'_>,
    thread_id: &ThreadId,
) -> Result<DeletedThread, StoreError> {
    let id = thread_id.as_str();
    let invalid = |reason: String| StoreError::InvalidStateTransition {
        entity: "thread",
        id: id.to_owned(),
        reason,
    };
    let mut rows = tx
        .query(
            "SELECT workspace_id, status, hold_auto_wake FROM threads WHERE id = ?1",
            [id],
        )
        .await
        .map_err(map_turso_error)?;
    let row = rows
        .next()
        .await
        .map_err(map_turso_error)?
        .ok_or_else(|| StoreError::NotFound {
            entity: "thread",
            id: id.to_owned(),
        })?;
    drop(rows);
    let workspace_id = WorkspaceId::try_new(req_text(&row, 0, "threads.workspace_id")?)?;
    if !matches!(
        req_text(&row, 1, "threads.status")?.as_str(),
        "idle" | "ready" | "error"
    ) {
        return Err(invalid(
            "cannot delete thread with an active turn; cancel it or resolve the approval first"
                .into(),
        ));
    }
    let hold = req_i64(&row, 2, "threads.hold_auto_wake")? != 0;
    let mut rows = tx
        .query(
            "SELECT items_json FROM thread_queues WHERE thread_id = ?1",
            [id],
        )
        .await
        .map_err(map_turso_error)?;
    if let Some(row) = rows.next().await.map_err(map_turso_error)? {
        let items: Vec<QueuedMessage> =
            serde_json::from_str(&req_text(&row, 0, "thread_queues.items_json")?)?;
        if !items.is_empty() {
            return Err(invalid(format!(
                "cannot delete thread with {} queued message(s); remove queued messages first",
                items.len()
            )));
        }
    }
    drop(rows);
    let mut rows = tx
        .query(
            "SELECT COUNT(CASE WHEN r.state = 'running' THEN 1 END),
                    COUNT(CASE WHEN r.delivery_state = 'claimed' THEN 1 END),
                    COUNT(CASE WHEN b.wake_mode = 'auto' AND r.delivery_state = 'pending' THEN 1 END),
                    COUNT(CASE WHEN b.wake_mode = 'auto' AND r.delivery_state = 'uncertain_delivery' THEN 1 END)
             FROM worker_runs r JOIN worker_batches b ON b.id = r.batch_id
             WHERE b.parent_thread_id = ?1",
            [id],
        )
        .await
        .map_err(map_turso_error)?;
    let row = rows
        .next()
        .await
        .map_err(map_turso_error)?
        .expect("an aggregate without GROUP BY always returns one row");
    drop(rows);
    let running = req_i64(&row, 0, "running")?;
    let claimed = req_i64(&row, 1, "claimed")?;
    let pending = req_i64(&row, 2, "pending")?;
    let uncertain = req_i64(&row, 3, "uncertain_delivery")?;
    if running > 0 {
        return Err(invalid(format!(
            "cannot delete thread with {running} running worker run(s); cancel or stop workers first"
        )));
    }
    if claimed > 0 {
        return Err(invalid(
            "cannot delete thread while worker wake delivery is in flight".into(),
        ));
    }
    if !hold && pending > 0 {
        return Err(invalid(format!(
            "cannot delete thread while {pending} automatic worker result(s) await delivery; wait for delivery or run Wake now"
        )));
    }
    if !hold && uncertain > 0 {
        return Err(invalid(format!(
            "cannot delete thread while {uncertain} automatic worker result(s) have uncertain delivery; retry wake (may resend results)"
        )));
    }
    let mut rows = tx
        .query(
            "SELECT 1 FROM worker_runs WHERE worker_thread_id = ?1 AND state = 'running' LIMIT 1",
            [id],
        )
        .await
        .map_err(map_turso_error)?;
    if rows.next().await.map_err(map_turso_error)?.is_some() {
        return Err(invalid(
            "cannot delete worker thread while its assignment is running; cancel it first".into(),
        ));
    }
    drop(rows);
    let mut rows = tx
        .query(
            "SELECT id FROM threads WHERE parent_thread_id = ?1 AND id <> ?1
             ORDER BY created_at_ms ASC, id ASC",
            [id],
        )
        .await
        .map_err(map_turso_error)?;
    let mut detached_child_ids = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_turso_error)? {
        detached_child_ids.push(ThreadId::try_new(req_text(&row, 0, "threads.id")?)?);
    }
    let mut rows = tx
        .query(
            "SELECT DISTINCT r.batch_id FROM worker_runs r
             JOIN worker_batches b ON b.id = r.batch_id
             WHERE r.worker_thread_id = ?1 AND b.parent_thread_id <> ?1
             ORDER BY r.batch_id ASC",
            [id],
        )
        .await
        .map_err(map_turso_error)?;
    let mut affected_batch_ids = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_turso_error)? {
        affected_batch_ids.push(WorkerBatchId::try_new(req_text(
            &row,
            0,
            "worker_runs.batch_id",
        )?)?);
    }
    // The foreign key clears only the thread half of sent annotation links.
    tx.execute(
        "UPDATE diff_annotations SET sent_turn_id = NULL WHERE sent_thread_id = ?1",
        [id],
    )
    .await
    .map_err(map_turso_error)?;
    tx.execute("DELETE FROM threads WHERE id = ?1", [id])
        .await
        .map_err(map_turso_error)?;
    let mut affected_worker_batches = Vec::new();
    for batch_id in affected_batch_ids {
        affected_worker_batches.push(super::super::worker::batch_by_id(tx, &batch_id).await?);
    }
    Ok(DeletedThread {
        workspace_id,
        detached_child_ids,
        affected_worker_batches,
    })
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
        let reason = if expected.as_str() == current.as_str() {
            format!("expected {expected:?}, found {current:?}")
        } else {
            format!(
                "expected status {}, found {}",
                expected.as_str(),
                current.as_str()
            )
        };
        return Err(StoreError::InvalidStateTransition {
            entity: "thread",
            id: thread_id.to_string(),
            reason,
        });
    }

    current
        .validate_transition(next)
        .map_err(|reason| StoreError::InvalidStateTransition {
            entity: "thread",
            id: thread_id.to_string(),
            reason: reason.to_string(),
        })?;

    if let Some(turn) = expected.active_turn_id()
        && next.active_turn_id() != Some(turn)
    {
        request::finish(conn, thread_id, turn).await?;
    }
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
    commit: ThreadTransitionCommit,
) -> Result<EventSeq, StoreError> {
    let ThreadTransitionCommit {
        thread_id,
        expected,
        next,
        event,
        queue,
        worker_effect,
    } = commit;
    if event.thread_id != thread_id {
        return Err(StoreError::ConstraintViolation {
            message: format!(
                "event thread_id {} does not match transition thread_id {thread_id}",
                event.thread_id
            ),
        });
    }

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    let result = async {
        exec_transition_thread_status(&tx, &thread_id, &expected, &next).await?;
        if let Some(effect) = worker_effect {
            super::worker::apply_effect(&tx, &thread_id, &expected, &next, &event, effect).await?;
        }
        if let Some(queue) = queue {
            exec_save_thread_queue(&tx, &thread_id, &queue).await?;
        }
        append_events_in_tx(&tx, &[event]).await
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

    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    let result = async {
        if delta_input > 0 || delta_output > 0 {
            exec_add_thread_token_usage(&tx, thread_id, delta_input, delta_output).await?;
        }
        append_events_in_tx(&tx, &[event]).await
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
) -> Result<ReconciledBoot, StoreError> {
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
) -> Result<ReconciledBoot, StoreError> {
    request::recover(tx).await?;
    batch_receipt::recover(tx).await?;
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

    let now = now_unix_ms();
    let mut boot = super::worker::reconcile_workers(tx, now, error_code, error_message).await?;
    if targets.is_empty() {
        return Ok(boot);
    }

    let payload = EventPayload::Error(ErrorEvent {
        auth_guidance: None,
        code: error_code.to_owned(),
        message: error_message.to_owned(),
        transient: false,
        additional_details: None,
        reset_at_ms: None,
        limit_mb: None,
        install_hint: None,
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

        let event = NewEvent {
            thread_id: thread_id.clone(),
            turn_id: active_turn_id,
            payload: payload.clone(),
            created_at_ms: now,
        };
        let error_event_seq = append_events_in_tx(tx, &[event]).await?;
        reconciled.push(ReconciledThread {
            thread_id,
            workspace_id,
            error_event_seq,
        });
    }

    boot.threads = reconciled;
    Ok(boot)
}

/// Commits a nonempty run of events and returns its first sequence number.
pub(super) async fn exec_append_events(
    conn: &mut Connection,
    events: &[(NewEvent, Option<Box<LaunchReceipt>>)],
) -> Result<EventSeq, StoreError> {
    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;

    match append_reserved(&tx, events.iter().map(|(e, r)| (e, r.as_deref()))).await {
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

pub(super) async fn append_events_in_tx(
    tx: &Transaction<'_>,
    events: &[NewEvent],
) -> Result<EventSeq, StoreError> {
    append_reserved(tx, events.iter().map(|e| (e, None))).await
}

async fn append_reserved<'a>(
    tx: &Transaction<'_>,
    events: impl Iterator<Item = (&'a NewEvent, Option<&'a LaunchReceipt>)>,
) -> Result<EventSeq, StoreError> {
    let mut seq_rows = tx
        .prepare_cached("SELECT last_seq FROM event_seq_state WHERE id = 1")
        .await
        .map_err(map_turso_error)?
        .query(())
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
    let mut last_seq = current_seq;
    let mut insert = tx
        .prepare_cached(
            "INSERT INTO events (seq, thread_id, turn_id, kind, payload_json, created_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .await
        .map_err(map_turso_error)?;
    for (event, receipt) in events {
        last_seq = last_seq
            .checked_add(1)
            .ok_or_else(|| StoreError::Database("event sequence counter overflow".to_owned()))?;
        let id = match &event.payload {
            EventPayload::UserMessage(message) => message.client_request_id.as_ref(),
            _ => None,
        };
        if id != receipt.map(LaunchReceipt::id) {
            return Err(StoreError::ConstraintViolation {
                message: "event and launch receipt disagree".into(),
            });
        }
        match receipt {
            Some(LaunchReceipt::Direct(id)) => {
                request::persist(tx, id, &event.thread_id, event.turn_id.as_ref(), last_seq).await?
            }
            Some(LaunchReceipt::AnnotationBatch(batch)) => {
                batch_receipt::persist(
                    tx,
                    batch,
                    &event.thread_id,
                    event.turn_id.as_ref(),
                    last_seq,
                )
                .await?
            }
            None => {}
        }
        let (kind, payload_json) = event.payload.to_kind_and_json()?;
        insert
            .execute((
                last_seq,
                event.thread_id.as_str(),
                event.turn_id.as_ref().map(TurnId::as_str),
                kind.as_str(),
                payload_json,
                event.created_at_ms,
            ))
            .await
            .map_err(map_turso_error)?;
    }

    tx.prepare_cached("UPDATE event_seq_state SET last_seq = ?1 WHERE id = 1")
        .await
        .map_err(map_turso_error)?
        .execute([Value::Integer(last_seq)])
        .await
        .map_err(map_turso_error)?;

    Ok(EventSeq::new(current_seq + 1))
}
