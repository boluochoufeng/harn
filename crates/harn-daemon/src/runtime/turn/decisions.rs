//! Interactive turn control RPCs for approvals, user questions, and turn cancellation.

use std::collections::HashSet;
use std::sync::Arc;

use harn_agent::DriverError;
use harn_protocol::{
    ApprovalId, ApprovalResolution, ApprovalResolvedEvent, EventKind, EventPayload,
    QuestionAnsweredEvent, RpcErrorKind, RpcErrorObject, ThreadAnswerQuestionParams,
    ThreadAnswerQuestionResult, ThreadCancelTurnParams, ThreadCancelTurnResult, ThreadId,
    ThreadResolveApprovalParams, ThreadResolveApprovalResult, ThreadStatus, TurnId,
};
use harn_store::ThreadRecord;

use super::{QueueMutation, TurnTransition};
use crate::runtime::DaemonRuntime;
use crate::runtime::mapping::{map_driver_error, map_store_error};
use crate::runtime::thread_runtime::{CancelOwner, SessionSlot, close_session_bounded};

impl DaemonRuntime {
    pub(crate) async fn thread_resolve_approval(
        self: &Arc<Self>,
        params: ThreadResolveApprovalParams,
    ) -> Result<ThreadResolveApprovalResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let _thread_guard = runtime.threads.lock_thread(&params.thread_id).await;
            let (thread, turn_id, slot, _) = runtime
                .validate_pending_decision_locked(
                    &params.thread_id,
                    &params.approval_id,
                    EventKind::ApprovalRequested,
                )
                .await?;

            {
                let guard = slot.read().await;
                let record = guard.as_ref().ok_or_else(|| {
                    RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        format!("agent session is closed for thread {}", thread.id),
                    )
                })?;
                record
                    .session
                    .resolve_approval(&params.approval_id, params.decision.clone())
                    .await
                    .map_err(|err| map_driver_error(&err))?;
            }

            runtime
                .complete_decision_resolution_locked(
                    &thread,
                    &turn_id,
                    &params.approval_id,
                    EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                        approval_id: params.approval_id.clone(),
                        resolution: ApprovalResolution::User {
                            decision: params.decision,
                        },
                    }),
                )
                .await?;

            Ok(ThreadResolveApprovalResult { ok: true })
        })
        .await
    }

    pub(crate) async fn thread_answer_question(
        self: &Arc<Self>,
        params: ThreadAnswerQuestionParams,
    ) -> Result<ThreadAnswerQuestionResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let _thread_guard = runtime.threads.lock_thread(&params.thread_id).await;
            let (thread, turn_id, slot, secret_ids) = runtime
                .validate_pending_decision_locked(
                    &params.thread_id,
                    &params.approval_id,
                    EventKind::QuestionAsked,
                )
                .await?;

            {
                let guard = slot.read().await;
                let record = guard.as_ref().ok_or_else(|| {
                    RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        format!("agent session is closed for thread {}", thread.id),
                    )
                })?;
                record
                    .session
                    .answer_question(&params.approval_id, params.answers.clone())
                    .await
                    .map_err(|err| map_driver_error(&err))?;
            }

            // Only the provider receives secret values. Storage and subscribers share this payload.
            let mut answers = params.answers;
            for id in secret_ids {
                if let Some(values) = answers.get_mut(&id) {
                    *values = vec!["[REDACTED]".to_owned()];
                }
            }
            runtime
                .complete_decision_resolution_locked(
                    &thread,
                    &turn_id,
                    &params.approval_id,
                    EventPayload::QuestionAnswered(QuestionAnsweredEvent {
                        approval_id: params.approval_id.clone(),
                        answers,
                    }),
                )
                .await?;

            Ok(ThreadAnswerQuestionResult { ok: true })
        })
        .await
    }

    async fn validate_pending_decision_locked(
        &self,
        thread_id: &ThreadId,
        approval_id: &ApprovalId,
        expected_kind: EventKind,
    ) -> Result<(ThreadRecord, TurnId, SessionSlot, HashSet<String>), RpcErrorObject> {
        let thread = self.load_thread(thread_id).await?;
        let ThreadStatus::NeedsDecision {
            turn_id,
            approval_id: pending_id,
        } = &thread.status
        else {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "thread {} is not awaiting a decision (status={:?})",
                    thread.id, thread.status
                ),
            ));
        };

        if pending_id != approval_id {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "approval_id mismatch for thread {}: expected {}, got {}",
                    thread.id, pending_id, approval_id
                ),
            ));
        }

        let secret_ids = self
            .threads
            .decision_secrets(thread_id, turn_id, approval_id, expected_kind)
            .await?;

        let slot = self
            .threads
            .get_existing_session_slot(&thread.id)
            .await
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    format!("no active agent session for thread {}", thread.id),
                )
            })?;
        let turn_id = turn_id.clone();
        Ok((thread, turn_id, slot, secret_ids))
    }

    /// Commits `NeedsDecision -> Running` (and promotes the next queued decision if another
    /// simultaneous server request is waiting), publishes status/focus, and appends the canonical
    /// resolution event before releasing the per-thread lock so reply chronology strictly precedes
    /// any subsequent provider output.
    async fn complete_decision_resolution_locked(
        &self,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        approval_id: &ApprovalId,
        resolved_payload: EventPayload,
    ) -> Result<(), RpcErrorObject> {
        let next_queued = self
            .threads
            .resolve_user(&thread.id, turn_id, approval_id)
            .await;
        let running = ThreadStatus::Running {
            turn_id: turn_id.clone(),
        };
        self.transition_status_with_event_and_broadcast(
            &thread.id,
            &thread.workspace_id,
            TurnTransition {
                expected: &thread.status,
                next: running.clone(),
                turn_id: turn_id.clone(),
                payload: resolved_payload,
                queue: QueueMutation::Unchanged,
            },
        )
        .await
        .map_err(|err| map_store_error(&err))?;

        if let Some(next_item) = next_queued {
            let next_status = ThreadStatus::NeedsDecision {
                turn_id: turn_id.clone(),
                approval_id: next_item.approval_id.clone(),
            };
            self.transition_status_with_event_and_broadcast(
                &thread.id,
                &thread.workspace_id,
                TurnTransition {
                    expected: &running,
                    next: next_status,
                    turn_id: turn_id.clone(),
                    payload: next_item.event_payload,
                    queue: QueueMutation::Unchanged,
                },
            )
            .await
            .map_err(|err| map_store_error(&err))?;
        }

        Ok(())
    }

    pub(crate) async fn thread_cancel_turn(
        self: &Arc<Self>,
        params: ThreadCancelTurnParams,
    ) -> Result<ThreadCancelTurnResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let thread_guard = runtime.threads.lock_thread(&params.thread_id).await;
            let thread = runtime.load_thread(&params.thread_id).await?;
            let Some(turn_id) = thread.status.active_turn_id() else {
                return Err(RpcErrorObject::from_kind(
                    RpcErrorKind::InvalidStateTransition,
                    format!(
                        "cannot cancel turn when thread {} is in state {:?}",
                        thread.id, thread.status
                    ),
                ));
            };

            runtime
                .pause_queue_locked(&thread.id, &thread.workspace_id)
                .await
                .map_err(|err| map_store_error(&err))?;
            let owner = runtime.threads.request_cancel(&thread.id, turn_id).await;

            // While launching, the `thread_send_message` owner checks `cancel_requested` and owns
            // convergence cleanly without detaching the slot or prematurely exposing `Idle`.
            if owner == CancelOwner::Launcher {
                return Ok(ThreadCancelTurnResult { ok: true });
            }

            let maybe_slot = runtime.threads.get_existing_session_slot(&thread.id).await;
            let cancel_outcome = if let Some(slot) = maybe_slot {
                let guard = slot.read().await;
                if let Some(record) = guard.as_ref() {
                    Some((record.generation, record.session.cancel_turn(turn_id).await))
                } else {
                    None
                }
            } else {
                None
            };

            match cancel_outcome {
                Some((_, Ok(()))) => Ok(ThreadCancelTurnResult { ok: true }),
                Some((_, Err(DriverError::UnknownTurn { .. }))) => {
                    // `UnknownTurn` means the provider already finished or queued a terminal event;
                    // preserve the healthy session and let the active consumer stream converge.
                    Ok(ThreadCancelTurnResult { ok: true })
                }
                None | Some((_, Err(DriverError::SessionClosed))) => {
                    // When a Streaming consumer owns this turn, it exclusively owns session close and
                    // terminal convergence so `Idle` is never exposed while the broken process is
                    // still closing or still draining buffered events.
                    if owner == CancelOwner::Consumer {
                        return Ok(ThreadCancelTurnResult { ok: true });
                    }
                    let evicted = if let Some((generation, _)) = cancel_outcome {
                        runtime
                            .threads
                            .take_session_if_generation(&thread.id, generation)
                            .await
                    } else {
                        None
                    };
                    runtime
                        .converge_turn_cancelled_locked(
                            &thread.id,
                            &thread.workspace_id,
                            turn_id,
                            None,
                        )
                        .await?;
                    drop(thread_guard);
                    if let Some(old_session) = evicted {
                        close_session_bounded(&thread.id, old_session).await;
                    }
                    Ok(ThreadCancelTurnResult { ok: true })
                }
                Some((_, Err(err))) => Err(map_driver_error(&err)),
            }
        })
        .await
    }
}
