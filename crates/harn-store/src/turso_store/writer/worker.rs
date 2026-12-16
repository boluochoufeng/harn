//! Serializes worker reservations, turn effects, delivery attempts and restart recovery.

use std::collections::BTreeSet;
use std::num::NonZeroU8;

use harn_protocol::{
    AutoWakeHold, DispatchOrigin, EventPayload, EventSeq, ProviderInstanceId, ThreadId, ThreadRole,
    ThreadStatus, TurnId, WorkerAccess, WorkerBatchId, WorkerBatchSummary, WorkerBriefEvent,
    WorkerCancelReason, WorkerDispatchedEvent, WorkerDispatchedRun, WorkerRunOutcome,
    WorkerWakeMode, WorkspaceId,
};
use tokio::sync::oneshot;
use turso::Connection;
use turso::transaction::{Transaction, TransactionBehavior};

use super::super::codec::{decode_thread_row, map_turso_error, req_i64, req_text};
use super::super::worker::batches;
use super::now_unix_ms;
use super::thread::{append_events_in_tx, exec_create_thread};
use crate::{
    NewEvent, NewThread, NewWorkerBatch, ReconciledBoot, StoreError, StoredEvent, WakeClaimMode,
    WorkerCommitEffect, WorkerDispatch, WorkerThreadTarget,
};

pub(in crate::turso_store) enum DeliveryUpdate {
    Submitted,
    Uncertain,
    Release(AutoWakeHold),
}

pub(in crate::turso_store) enum WorkerWrite {
    Access {
        instance_id: ProviderInstanceId,
        access: WorkerAccess,
        updated_at_ms: i64,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Hold {
        thread_id: ThreadId,
        hold: AutoWakeHold,
        updated_at_ms: i64,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Dispatch {
        batch: NewWorkerBatch,
        reply: oneshot::Sender<Result<WorkerDispatch, StoreError>>,
    },
    Delivery {
        parent_thread_id: ThreadId,
        parent_turn_id: TurnId,
        update: DeliveryUpdate,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Teardown {
        thread_ids: Vec<ThreadId>,
        reason: WorkerCancelReason,
        settled_at_ms: i64,
        reply: oneshot::Sender<Result<Vec<WorkerBatchSummary>, StoreError>>,
    },
}

pub(super) async fn dispatch_worker(conn: &mut Connection, command: WorkerWrite) {
    match command {
        WorkerWrite::Access {
            instance_id,
            access,
            updated_at_ms,
            reply,
        } => {
            let result = conn
                .execute(
                    "UPDATE provider_instances SET allow_as_worker = ?1, updated_at_ms = ?2 WHERE id = ?3",
                    (i64::from(access == WorkerAccess::Enabled), updated_at_ms, instance_id.as_str()),
                )
                .await
                .map_err(map_turso_error)
                .and_then(|count| match count {
                    0 => Err(StoreError::NotFound {
                        entity: "provider_instance",
                        id: instance_id.to_string(),
                    }),
                    _ => Ok(()),
                });
            let _ = reply.send(result);
        }
        WorkerWrite::Hold {
            thread_id,
            hold,
            updated_at_ms,
            reply,
        } => {
            let _ = reply.send(set_hold(conn, &thread_id, hold, updated_at_ms).await);
        }
        WorkerWrite::Dispatch { batch, reply } => {
            let _ = reply.send(immediate(conn, async |tx| reserve_batch(tx, batch).await).await);
        }
        WorkerWrite::Delivery {
            parent_thread_id,
            parent_turn_id,
            update,
            reply,
        } => {
            let _ = reply.send(
                immediate(conn, async |tx| {
                    update_delivery(tx, &parent_thread_id, &parent_turn_id, update).await
                })
                .await,
            );
        }
        WorkerWrite::Teardown {
            thread_ids,
            reason,
            settled_at_ms,
            reply,
        } => {
            let result = immediate(conn, async |tx| {
                let outcome = serde_json::to_string(&WorkerRunOutcome::Cancelled { reason })?;
                let mut affected = BTreeSet::new();
                let mut removing: BTreeSet<_> = thread_ids.into_iter().collect();
                for id in &removing {
                    let mut rows = tx
                        .query(
                            "UPDATE worker_runs \
                             SET state = 'cancelled', outcome_json = ?1, settled_at_ms = ?2 \
                             WHERE state = 'running' AND (worker_thread_id = ?3 OR batch_id IN \
                                 (SELECT id FROM worker_batches WHERE parent_thread_id = ?3)) \
                             RETURNING batch_id",
                            (outcome.as_str(), settled_at_ms, id.as_str()),
                        )
                        .await
                        .map_err(map_turso_error)?;
                    while let Some(row) = rows.next().await.map_err(map_turso_error)? {
                        affected.insert(WorkerBatchId::try_new(req_text(
                            &row,
                            0,
                            "worker_runs.batch_id",
                        )?)?);
                    }
                }
                let mut summaries = Vec::with_capacity(affected.len());
                for id in affected {
                    let batch = batch_by_id(tx, &id).await?;
                    if removing.remove(&batch.parent_thread_id) {
                        set_hold(
                            tx,
                            &batch.parent_thread_id,
                            AutoWakeHold::Hold,
                            settled_at_ms,
                        )
                        .await?;
                    }
                    summaries.push(batch);
                }
                Ok(summaries)
            })
            .await;
            let _ = reply.send(result);
        }
    }
}

async fn immediate<T>(
    conn: &mut Connection,
    operation: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let tx = Transaction::new(conn, TransactionBehavior::Immediate)
        .await
        .map_err(map_turso_error)?;
    match operation(&tx).await {
        Ok(result) => {
            tx.commit().await.map_err(map_turso_error)?;
            Ok(result)
        }
        Err(err) => {
            let _ = tx.rollback().await;
            Err(err)
        }
    }
}

async fn set_hold(
    conn: &Connection,
    thread: &ThreadId,
    hold: AutoWakeHold,
    now: i64,
) -> Result<(), StoreError> {
    let count = conn
        .execute(
            "UPDATE threads SET hold_auto_wake=?1, updated_at_ms=?2 WHERE id=?3",
            (i64::from(hold == AutoWakeHold::Hold), now, thread.as_str()),
        )
        .await
        .map_err(map_turso_error)?;
    if count == 0 {
        return Err(StoreError::NotFound {
            entity: "thread",
            id: thread.to_string(),
        });
    }
    Ok(())
}

fn invalid(id: impl ToString, reason: &str) -> StoreError {
    StoreError::InvalidStateTransition {
        entity: "worker",
        id: id.to_string(),
        reason: reason.into(),
    }
}

async fn batch_by_id(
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

async fn reserve_batch(
    tx: &Transaction<'_>,
    batch: NewWorkerBatch,
) -> Result<WorkerDispatch, StoreError> {
    let parent = &batch.parent_thread_id;
    let source = match batch.origin {
        DispatchOrigin::AgentTurn { source_turn_id } => Some(source_turn_id),
        DispatchOrigin::Explicit => None,
        _ => return Err(invalid(parent, "unsupported dispatch origin")),
    };
    let key = (
        parent.as_str(),
        source.as_ref().map(TurnId::as_str),
        batch.request_key.as_str(),
    );
    // Use NULL-safe equality so explicit requests share one namespace per parent.
    let mut rows = tx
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
        if req_text(&row, 1, "worker_batches.request_hash")? != batch.request_hash {
            return Err(invalid(
                parent,
                "idempotency key already used with different parameters",
            ));
        }
        let id = WorkerBatchId::try_new(req_text(&row, 0, "worker_batches.id")?)?;
        return Ok(WorkerDispatch::Replayed(batch_by_id(tx, &id).await?));
    }
    if batch.runs.is_empty() {
        return Err(invalid(parent, "empty dispatch"));
    }
    let mut rows = tx
        .query(
            "SELECT workspace_id,dispatch_depth FROM threads WHERE id=?1",
            [parent.as_str()],
        )
        .await
        .map_err(map_turso_error)?;
    let row = rows
        .next()
        .await
        .map_err(map_turso_error)?
        .ok_or_else(|| StoreError::NotFound {
            entity: "thread",
            id: parent.to_string(),
        })?;
    drop(rows);
    let workspace = WorkspaceId::try_new(req_text(&row, 0, "threads.workspace_id")?)?;
    let depth = u8::try_from(req_i64(&row, 1, "threads.dispatch_depth")?)
        .ok()
        .and_then(|d| d.checked_add(1))
        .and_then(NonZeroU8::new)
        .ok_or_else(|| invalid(parent, "worker depth exceeds the supported range"))?;
    let mode = match batch.wake_mode {
        WorkerWakeMode::Auto => "auto",
        WorkerWakeMode::Manual => "manual",
        _ => return Err(invalid(parent, "unsupported wake mode")),
    };
    let now = batch.created_at_ms;
    tx.execute(
        "INSERT INTO worker_batches \
         (id, parent_thread_id, source_turn_id, wake_mode, request_key, request_hash, created_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        (
            batch.batch_id.as_str(),
            parent.as_str(),
            source.as_ref().map(TurnId::as_str),
            mode,
            batch.request_key,
            batch.request_hash,
            now,
        ),
    )
    .await
    .map_err(map_turso_error)?;

    let mut created_threads = Vec::new();
    let mut reused_threads = Vec::new();
    let mut events = Vec::with_capacity(batch.runs.len() + 1);
    let mut previews = Vec::with_capacity(batch.runs.len());
    for (ordinal, run) in (0_i64..).zip(batch.runs) {
        let child = match run.target {
            WorkerThreadTarget::NewThread {
                thread_id,
                provider_instance_id,
                model_id,
                permission_mode,
                title,
            } => {
                let thread = NewThread {
                    id: thread_id,
                    workspace_id: workspace.clone(),
                    parent_thread_id: Some(parent.clone()),
                    role: ThreadRole::Worker {
                        dispatch_depth: depth,
                    },
                    provider_instance_id,
                    model_id,
                    permission_mode,
                    provider_session_id: None,
                    title,
                    created_at_ms: now,
                };
                let created = exec_create_thread(
                    tx,
                    thread,
                    ThreadStatus::Running {
                        turn_id: run.child_turn_id.clone(),
                    },
                )
                .await?;
                let child = created.id.clone();
                created_threads.push(created);
                child
            }
            WorkerThreadTarget::ExistingWorker(child) => {
                let mut rows = tx
                    .query(
                        "UPDATE threads SET status = 'running', active_turn_id = ?1, \
                             error_code = NULL, error_message = NULL, updated_at_ms = ?2 \
                         WHERE id = ?3 AND parent_thread_id = ?4 AND workspace_id = ?5 \
                             AND dispatch_depth = ?6 AND status IN ('idle', 'ready', 'error') \
                         RETURNING id, workspace_id, parent_thread_id, provider_instance_id, \
                             model_id, permission_mode, provider_session_id, title, status, \
                             active_turn_id, pending_approval_id, error_code, error_message, \
                             total_input_tokens, total_output_tokens, created_at_ms, updated_at_ms, \
                             dispatch_depth, hold_auto_wake",
                        (
                            run.child_turn_id.as_str(),
                            now,
                            child.as_str(),
                            parent.as_str(),
                            workspace.as_str(),
                            i64::from(depth.get()),
                        ),
                    )
                    .await
                    .map_err(map_turso_error)?;
                let row = rows.next().await.map_err(map_turso_error)?.ok_or_else(|| {
                    invalid(&child, "child is busy or does not belong to this parent")
                })?;
                reused_threads.push(decode_thread_row(&row)?);
                while rows.next().await.map_err(map_turso_error)?.is_some() {}
                child
            }
        };
        let inserted = tx
            .execute(
                "INSERT INTO worker_runs \
             (id, batch_id, ordinal, worker_thread_id, child_turn_id, provider_instance_id, \
              provider_driver_kind, provider_label, brief, state, created_at_ms) \
             SELECT ?1, ?2, ?3, t.id, ?4, p.id, p.driver_kind, p.label, ?5, 'running', ?6 \
             FROM threads t JOIN provider_instances p ON p.id = t.provider_instance_id \
             WHERE t.id = ?7 AND p.allow_as_worker = 1",
                (
                    run.run_id.as_str(),
                    batch.batch_id.as_str(),
                    ordinal,
                    run.child_turn_id.as_str(),
                    run.brief.as_str(),
                    now,
                    child.as_str(),
                ),
            )
            .await
            .map_err(map_turso_error)?;
        if inserted == 0 {
            return Err(invalid(&child, "provider does not allow worker dispatch"));
        }
        previews.push(run.brief_preview);
        events.push(NewEvent {
            thread_id: child,
            turn_id: Some(run.child_turn_id),
            created_at_ms: now,
            payload: EventPayload::WorkerBrief(WorkerBriefEvent {
                batch_id: batch.batch_id.clone(),
                run_id: run.run_id,
                parent_thread_id: parent.clone(),
                brief: run.brief,
                paths: run.paths,
                readonly_hint: run.readonly_hint,
            }),
        });
    }
    let summary = batch_by_id(tx, &batch.batch_id).await?;
    let runs = summary
        .runs
        .iter()
        .zip(previews)
        .map(|(run, brief_preview)| WorkerDispatchedRun {
            run_id: run.run_id.clone(),
            worker_thread_id: run
                .worker_thread_id
                .clone()
                .expect("a newly reserved child exists until the dispatch commits"),
            child_turn_id: run.child_turn_id.clone(),
            workspace_id: workspace.clone(),
            provider: run.provider.clone(),
            brief_preview,
        })
        .collect();
    events.push(NewEvent {
        thread_id: batch.parent_thread_id,
        turn_id: source,
        created_at_ms: now,
        payload: EventPayload::WorkerDispatched(WorkerDispatchedEvent {
            batch_id: batch.batch_id,
            wake_mode: batch.wake_mode,
            runs,
        }),
    });
    let first = append_events_in_tx(tx, &events).await?;
    let events = (first.as_i64()..)
        .zip(events)
        .map(|(seq, event)| StoredEvent {
            seq: EventSeq::new(seq),
            thread_id: event.thread_id,
            turn_id: event.turn_id,
            payload: event.payload,
            created_at_ms: now,
        })
        .collect();
    Ok(WorkerDispatch::Created {
        batch: summary,
        created_threads,
        reused_threads,
        events,
    })
}

pub(super) async fn apply_effect(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    expected: &ThreadStatus,
    next: &ThreadStatus,
    event: &NewEvent,
    effect: WorkerCommitEffect,
) -> Result<(), StoreError> {
    match effect {
        WorkerCommitEffect::ClaimWake { run_ids, mode } => {
            let (ThreadStatus::Running { turn_id }, EventPayload::WorkerWake(wake)) =
                (next, &event.payload)
            else {
                return Err(invalid(
                    thread,
                    "a wake claim requires a new parent wake turn",
                ));
            };
            if !expected.is_launchable()
                || event.turn_id.as_ref() != Some(turn_id)
                || run_ids.is_empty()
                || !run_ids.iter().eq(wake.runs.iter().map(|item| &item.run_id))
            {
                return Err(invalid(thread, "wake event does not match the claim"));
            }
            let retry = match &mode {
                WakeClaimMode::PendingOnly => None,
                WakeClaimMode::RetryUncertain { attempt_turn_id } => Some(attempt_turn_id.as_str()),
            };
            for id in run_ids {
                let count = tx
                    .execute(
                        "UPDATE worker_runs SET delivery_state = 'claimed', delivered_to_turn_id = ?1 \
                         WHERE id = ?2 AND state <> 'running' \
                             AND batch_id IN (SELECT id FROM worker_batches WHERE parent_thread_id = ?3) \
                             AND (delivery_state = 'pending' OR \
                                 (delivery_state = 'uncertain_delivery' AND delivered_to_turn_id = ?4))",
                        (turn_id.as_str(), id.as_str(), thread.as_str(), retry),
                    )
                    .await
                    .map_err(map_turso_error)?;
                if count == 0 {
                    return Err(invalid(id, "result is ineligible for this wake attempt"));
                }
            }
        }
        WorkerCommitEffect::SettleRun {
            run_id,
            expected_child_turn_id,
            outcome,
            settled_at_ms,
        } => {
            if expected.active_turn_id() != Some(&expected_child_turn_id)
                || next.active_turn_id().is_some()
            {
                return Err(invalid(
                    run_id,
                    "settlement must terminate the reserved turn",
                ));
            }
            let state = match outcome {
                WorkerRunOutcome::Completed { .. } => "completed",
                WorkerRunOutcome::Failed { .. } => "failed",
                WorkerRunOutcome::Cancelled { .. } => "cancelled",
                _ => return Err(invalid(run_id, "unsupported outcome")),
            };
            let count = tx
                .execute(
                    "UPDATE worker_runs SET state=?1, outcome_json=?2, settled_at_ms=?3
                WHERE id=?4 AND worker_thread_id=?5 AND child_turn_id=?6 AND state='running'",
                    (
                        state,
                        serde_json::to_string(&outcome)?,
                        settled_at_ms,
                        run_id.as_str(),
                        thread.as_str(),
                        expected_child_turn_id.as_str(),
                    ),
                )
                .await
                .map_err(map_turso_error)?;
            if count == 0 {
                return Err(invalid(
                    run_id,
                    "assignment is not running on this child turn",
                ));
            }
        }
    }
    Ok(())
}

async fn update_delivery(
    tx: &Transaction<'_>,
    parent: &ThreadId,
    turn: &TurnId,
    update: DeliveryUpdate,
) -> Result<(), StoreError> {
    let (delivery, attempt, hold) = match update {
        DeliveryUpdate::Submitted => ("submitted", Some(turn.as_str()), None),
        DeliveryUpdate::Uncertain => (
            "uncertain_delivery",
            Some(turn.as_str()),
            Some(AutoWakeHold::Hold),
        ),
        DeliveryUpdate::Release(hold) => ("pending", None, Some(hold)),
    };
    let count = tx
        .execute(
            "UPDATE worker_runs SET delivery_state=?1,delivered_to_turn_id=?2
        WHERE delivery_state='claimed' AND delivered_to_turn_id=?3
        AND batch_id IN (SELECT id FROM worker_batches WHERE parent_thread_id=?4)",
            (delivery, attempt, turn.as_str(), parent.as_str()),
        )
        .await
        .map_err(map_turso_error)?;
    if count == 0 {
        return Err(invalid(turn, "no matching wake claim"));
    }
    if let Some(hold) = hold {
        set_hold(tx, parent, hold, now_unix_ms()).await?;
    }
    Ok(())
}

pub(super) async fn reconcile_workers(
    tx: &Transaction<'_>,
    now: i64,
    error_code: &str,
    message: &str,
) -> Result<ReconciledBoot, StoreError> {
    let outcome = WorkerRunOutcome::Failed {
        code: error_code.into(),
        message: message.into(),
    };
    let failed_runs = tx
        .execute(
            "UPDATE worker_runs SET state = 'failed', outcome_json = ?1, settled_at_ms = ?2 \
         WHERE state = 'running'",
            (serde_json::to_string(&outcome)?, now),
        )
        .await
        .map_err(map_turso_error)?;
    let uncertain_deliveries = tx
        .execute(
            "UPDATE worker_runs SET delivery_state = 'uncertain_delivery' \
         WHERE delivery_state = 'claimed'",
            (),
        )
        .await
        .map_err(map_turso_error)?;
    let held_parents = tx.execute(
        "UPDATE threads SET hold_auto_wake = 1, updated_at_ms = ?1 WHERE hold_auto_wake = 0 \
         AND id IN (SELECT b.parent_thread_id FROM worker_batches b \
                    JOIN worker_runs r ON r.batch_id = b.id \
                    WHERE b.wake_mode = 'auto' AND r.delivery_state IN ('pending','uncertain_delivery'))",
        [now],
    ).await.map_err(map_turso_error)?;
    Ok(ReconciledBoot {
        threads: Vec::new(),
        failed_runs,
        uncertain_deliveries,
        held_parents,
    })
}
