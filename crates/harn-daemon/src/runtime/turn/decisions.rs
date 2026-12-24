//! Interactive turn control RPCs for approvals, user questions, and turn cancellation.

use std::collections::HashSet;
use std::sync::Arc;

use harn_agent::DriverError;
use harn_protocol::{
    ApprovalId, ApprovalResolution, ApprovalResolvedEvent, EventKind, EventPayload,
    QuestionAnsweredEvent, RpcErrorKind, RpcErrorObject, ThreadAnswerQuestionParams,
    ThreadAnswerQuestionResult, ThreadCancelTurnParams, ThreadCancelTurnResult, ThreadId,
    ThreadResolveApprovalParams, ThreadResolveApprovalResult, ThreadStatus, TurnId,
    WorkerCancelReason, WorkspaceId,
};
use harn_store::{StoreError, ThreadRecord};

use super::{QueueMutation, TurnEnd, TurnTransition};
use crate::runtime::mapping::{map_driver_error, map_store_error};
use crate::runtime::thread_runtime::{CancelOwner, SessionSlot, close_session_bounded};
use crate::runtime::{DaemonRuntime, PendingDecisionItem};

impl DaemonRuntime {
    pub(crate) async fn thread_resolve_approval(
        self: &Arc<Self>,
        params: ThreadResolveApprovalParams,
    ) -> Result<ThreadResolveApprovalResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let thread_guard = runtime.threads.lock_thread(&params.thread_id).await;
            let (thread, turn_id, slot, _) = runtime
                .validate_pending_decision_locked(
                    &params.thread_id,
                    &params.approval_id,
                    EventKind::ApprovalRequested,
                )
                .await?;

            let generation = {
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
                record.generation
            };

            if let Err(error) = runtime
                .complete_decision_resolution_locked(
                    &thread.id,
                    &thread.workspace_id,
                    &turn_id,
                    &params.approval_id,
                    EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                        approval_id: params.approval_id.clone(),
                        resolution: ApprovalResolution::User {
                            decision: params.decision,
                        },
                    }),
                )
                .await
            {
                runtime
                    .abort_stream_locked(
                        &thread.id,
                        &thread.workspace_id,
                        &turn_id,
                        &slot,
                        generation,
                        thread_guard,
                    )
                    .await;
                return Err(map_store_error(&error));
            }

            Ok(ThreadResolveApprovalResult { ok: true })
        })
        .await
    }

    pub(crate) async fn thread_answer_question(
        self: &Arc<Self>,
        params: ThreadAnswerQuestionParams,
    ) -> Result<ThreadAnswerQuestionResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            let thread_guard = runtime.threads.lock_thread(&params.thread_id).await;
            let (thread, turn_id, slot, secret_ids) = runtime
                .validate_pending_decision_locked(
                    &params.thread_id,
                    &params.approval_id,
                    EventKind::QuestionAsked,
                )
                .await?;

            let generation = {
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
                record.generation
            };

            // Only the provider receives secret values. Storage and subscribers share this payload.
            let mut answers = params.answers;
            for id in secret_ids {
                if let Some(values) = answers.get_mut(&id)
                    && !values.is_empty()
                {
                    *values = vec!["[REDACTED]".to_owned()];
                }
            }
            if let Err(error) = runtime
                .complete_decision_resolution_locked(
                    &thread.id,
                    &thread.workspace_id,
                    &turn_id,
                    &params.approval_id,
                    EventPayload::QuestionAnswered(QuestionAnsweredEvent {
                        approval_id: params.approval_id.clone(),
                        answers,
                    }),
                )
                .await
            {
                runtime
                    .abort_stream_locked(
                        &thread.id,
                        &thread.workspace_id,
                        &turn_id,
                        &slot,
                        generation,
                        thread_guard,
                    )
                    .await;
                return Err(map_store_error(&error));
            }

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

    /// Commits a blocking request before making its metadata available to RPC handlers.
    pub(super) async fn present_decision_locked(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        item: PendingDecisionItem,
    ) -> Result<(), StoreError> {
        let kind = item.event_payload.kind();
        self.transition_status_with_event_and_broadcast(
            thread_id,
            workspace_id,
            TurnTransition {
                worker_effect: None,
                expected: &ThreadStatus::Running {
                    turn_id: turn_id.clone(),
                },
                next: ThreadStatus::NeedsDecision {
                    turn_id: turn_id.clone(),
                    approval_id: item.approval_id.clone(),
                },
                turn_id: turn_id.clone(),
                payload: item.event_payload,
                queue: QueueMutation::Unchanged,
            },
            self.threads
                .show_decision(thread_id, turn_id, item.approval_id, kind, item.secret_ids),
        )
        .await?;
        Ok(())
    }

    /// Records either resolution source before presenting the next deferred request.
    pub(super) async fn complete_decision_resolution_locked(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        approval_id: &ApprovalId,
        resolved_payload: EventPayload,
    ) -> Result<(), StoreError> {
        let expected_echo = match &resolved_payload {
            EventPayload::ApprovalResolved(event)
                if event.resolution == ApprovalResolution::Provider =>
            {
                None
            }
            _ => Some(approval_id),
        };
        let (_, next) = self
            .transition_status_with_event_and_broadcast(
                thread_id,
                workspace_id,
                TurnTransition {
                    worker_effect: None,
                    expected: &ThreadStatus::NeedsDecision {
                        turn_id: turn_id.clone(),
                        approval_id: approval_id.clone(),
                    },
                    next: ThreadStatus::Running {
                        turn_id: turn_id.clone(),
                    },
                    turn_id: turn_id.clone(),
                    payload: resolved_payload,
                    queue: QueueMutation::Unchanged,
                },
                self.threads
                    .retire_decision(thread_id, turn_id, expected_echo),
            )
            .await?;
        if let Some(item) = next {
            self.present_decision_locked(thread_id, workspace_id, turn_id, item)
                .await?;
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

            match &params.target {
                harn_protocol::CancelTarget::ActiveTurn => {}
                harn_protocol::CancelTarget::Turn { turn_id: observed } if observed == turn_id => {}
                _ => {
                    return Err(RpcErrorObject::from_kind(
                        RpcErrorKind::InvalidStateTransition,
                        "observed turn is no longer active",
                    ));
                }
            }
            runtime
                .cancel_locked(&thread, turn_id, None, thread_guard)
                .await?;
            Ok(ThreadCancelTurnResult { ok: true })
        })
        .await
    }

    /// Signals only the active generation selected by the caller under its thread lock.
    pub(in crate::runtime) async fn cancel_locked(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        reason: Option<WorkerCancelReason>,
        thread_guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<(), RpcErrorObject> {
        self.pause_queue_locked(&thread.id, &thread.workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?;
        let owner = self
            .threads
            .request_cancel_with_reason(&thread.id, turn_id, reason)
            .await;

        // While launching or closing a caller-evicted session, that owner handles convergence
        // cleanly without detaching the slot again or prematurely exposing `Idle`.
        if matches!(owner, CancelOwner::Launcher | CancelOwner::Closing) {
            return Ok(());
        }
        if owner == CancelOwner::Caller {
            // Respect the workspace removal fence under `thread_guard` so `teardown_sessions_for_threads`
            // cannot pass this thread in its single-pass barrier before we detach the slot.
            self.workspaces
                .guards
                .ensure_not_removing(&thread.workspace_id)?;
        }

        let maybe_slot = self.threads.get_existing_session_slot(&thread.id).await;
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

        let evict = match cancel_outcome {
            Some((generation, Err(DriverError::SessionClosed))) => Some(generation),
            Some((generation, Ok(()) | Err(DriverError::UnknownTurn { .. })))
                if owner == CancelOwner::Caller =>
            {
                let provider = self.provider_record(&thread.provider_instance_id).await?;
                self.drivers
                    .get(provider.driver_kind)
                    .filter(|driver| driver.instance_profile().restart_session_after_interrupt)
                    .map(|_| generation)
            }
            None | Some((_, Ok(()) | Err(DriverError::UnknownTurn { .. }))) => None,
            Some((_, Err(err))) => return Err(map_driver_error(&err)),
        };
        // A live consumer owns buffered terminal events, including after UnknownTurn.
        if owner == CancelOwner::Caller {
            let mut thread_guard = thread_guard;
            let closing_guard = if let Some(generation) = evict
                && let Some(session) = self
                    .threads
                    .take_session_if_generation(&thread.id, generation)
                    .await
            {
                // Keep the turn active until the evicted session exits, blocking concurrent cancels
                // from exposing `Idle` early.
                let guard = self.admission.enter_closing_turn();
                self.threads
                    .claim_closing(&thread.id, turn_id, reason)
                    .await;
                drop(thread_guard);
                close_session_bounded(&thread.id, session).await;
                thread_guard = self.threads.lock_thread(&thread.id).await;
                Some(guard)
            } else {
                None
            };
            let result = self
                .converge_turn_locked(
                    &thread.id,
                    &thread.workspace_id,
                    turn_id,
                    TurnEnd::Cancelled(None, reason),
                )
                .await
                .map_err(|error| {
                    let rpc_error = map_store_error(&error);
                    self.shutdown_on_store_error(error);
                    rpc_error
                });
            drop(closing_guard);
            drop(thread_guard);
            result?;
        }
        Ok(())
    }
}
