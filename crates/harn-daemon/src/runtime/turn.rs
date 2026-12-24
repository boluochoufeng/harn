//! Turn execution coordination and shared status-transition and convergence primitives.

mod decisions;
mod launch;
mod scheduler;
mod stream;

use super::workers::{MAX_RESULT_SUMMARY_BYTES, truncate_utf8};
use harn_protocol::{
    DriverKind, ErrorEvent, EventAppendedNotification, EventPayload, EventSeq, ProviderInstanceId,
    ThreadId, ThreadQueue, ThreadStatus, TurnCancelledEvent, TurnCompletedEvent, TurnId,
    WorkerCancelReason, WorkerDeliveryState, WorkerRunOutcome, WorkerRunStatus, WorkerWakeMode,
    WorkspaceId,
};
use harn_store::{NewEvent, StoreError, ThreadTransitionCommit, WorkerCommitEffect};
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;

use super::DaemonRuntime;
use super::projection_hub::{EventOrder, Publication};
use super::thread_runtime::{SessionSlot, close_session_bounded, take_slot_if_generation};
use crate::ids::now_unix_ms;

pub(super) use launch::ClaimedTurn;
#[cfg(test)]
pub(super) use scheduler::WakeSubmission;
pub(super) use scheduler::{TurnInput, TurnOwnership, UserTurnSource};
pub(super) use stream::TurnStream;

/// Selects the queue write included in a turn transaction.
pub(super) enum QueueMutation {
    Unchanged,
    Replace(ThreadQueue),
    Pause,
}

/// Couples a status change with the event and queue update it commits.
pub(super) struct TurnTransition<'a> {
    /// Guards the transition against a different active turn or pending request.
    pub(super) expected: &'a ThreadStatus,
    /// Becomes visible with the appended event.
    pub(super) next: ThreadStatus,
    /// Links terminal events to the turn after its active ID is cleared.
    pub(super) turn_id: TurnId,
    /// Records the canonical history entry for this edge.
    pub(super) payload: EventPayload,
    /// Keeps dispatch and pause decisions atomic with the status change.
    pub(super) queue: QueueMutation,
    /// Commits worker ownership changes with the corresponding history entry.
    pub(super) worker_effect: Option<WorkerCommitEffect>,
}

struct TurnEventContext<'a> {
    thread_id: &'a ThreadId,
    workspace_id: &'a WorkspaceId,
    instance_id: &'a ProviderInstanceId,
    driver_kind: DriverKind,
    model_id: Option<&'a str>,
    provider_session_id: Option<&'a str>,
    turn_id: &'a TurnId,
}

enum TurnStep {
    Continue,
    CompletedCommitted,
    Stopped,
}

enum TurnEnd {
    Completed(Option<u64>, Option<stream::WorkerResult>),
    Cancelled(Option<u64>, Option<WorkerCancelReason>),
    Failed(ErrorEvent),
    StoreError,
}

fn terminal_error(code: &str, message: String) -> ErrorEvent {
    ErrorEvent {
        auth_guidance: None,
        code: code.to_owned(),
        message,
        transient: false,
        additional_details: None,
        reset_at_ms: None,
        limit_mb: None,
        install_hint: None,
    }
}

impl DaemonRuntime {
    /// Releases the exact turn's launch or stream state and transient content.
    async fn clear_turn_locked(&self, thread_id: &ThreadId, turn_id: &TurnId) {
        self.threads.cleanup_active_turn(thread_id, turn_id).await;
        self.streams.clear_turn(thread_id, turn_id);
    }

    async fn abort_stream_locked(
        self: &Arc<Self>,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        slot: &SessionSlot,
        generation: u64,
        guard: OwnedMutexGuard<()>,
    ) {
        // The decision RPC must settle the turn before closing can deliver EOF to its consumer.
        self.finish_turn_locked(thread_id, workspace_id, turn_id, TurnEnd::StoreError)
            .await;
        // Detach before another launch can reuse the session, then close outside the lock.
        let session = take_slot_if_generation(slot, generation).await;
        drop(guard);
        if let Some(session) = session {
            close_session_bounded(thread_id, session).await;
        }
    }

    async fn finish_turn_locked(
        self: &Arc<Self>,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        end: TurnEnd,
    ) -> TurnStep {
        match self
            .converge_turn_locked(thread_id, workspace_id, turn_id, end)
            .await
        {
            Ok(step) => step,
            Err(error) => {
                self.shutdown_on_store_error(error);
                TurnStep::Stopped
            }
        }
    }

    async fn converge_turn_locked(
        self: &Arc<Self>,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        mut end: TurnEnd,
    ) -> Result<TurnStep, StoreError> {
        loop {
            let completing = matches!(end, TurnEnd::Completed(..));
            match self
                .commit_terminal_locked(thread_id, workspace_id, turn_id, end)
                .await
            {
                Ok(Some(step)) => return Ok(step),
                Ok(None)
                | Err(StoreError::NotFound { .. } | StoreError::InvalidStateTransition { .. }) => {
                    break;
                }
                Err(error) if completing => {
                    tracing::error!(%thread_id, %turn_id, %error, "failed to persist turn completion");
                    end = TurnEnd::StoreError;
                }
                Err(error) => {
                    tracing::error!(%thread_id, %turn_id, %error, "failed to persist terminal turn state");
                    // Only boot reconciliation can repair an active row after its owner exits.
                    self.clear_turn_locked(thread_id, turn_id).await;
                    return Err(error);
                }
            }
        }
        self.clear_turn_locked(thread_id, turn_id).await;
        Ok(TurnStep::Stopped)
    }

    async fn commit_terminal_locked(
        self: &Arc<Self>,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        end: TurnEnd,
    ) -> Result<Option<TurnStep>, StoreError> {
        let Some(current) = self.store.get_thread(thread_id).await? else {
            return Ok(None);
        };
        if current.status.active_turn_id() != Some(turn_id) {
            return Ok(None);
        }

        if matches!(end, TurnEnd::Cancelled(..) | TurnEnd::Failed(_)) {
            self.flush_partial_in_flight_locked(thread_id, workspace_id, turn_id)
                .await;
        }
        let (recorded_ownership, reason) = self
            .threads
            .ownership(thread_id, turn_id)
            .await
            .unwrap_or((None, None));
        let ownership = match recorded_ownership {
            Some(ownership) => ownership,
            None => {
                // A caller-owned cancellation can outlive a drained consumer.
                let mut ownership = TurnOwnership::User;
                if current.role.is_worker()
                    && let Some(parent) = &current.parent_thread_id
                {
                    for batch in self.store.list_worker_batches(Some(parent), None).await? {
                        if let Some(run) = batch.runs.into_iter().find(|run| {
                            run.child_turn_id == *turn_id
                                && matches!(run.status, WorkerRunStatus::Running)
                        }) {
                            ownership = TurnOwnership::WorkerBrief {
                                batch_id: batch.batch_id,
                                run_id: run.run_id,
                                parent_thread_id: parent.clone(),
                                wake_mode: batch.wake_mode,
                            };
                            break;
                        }
                    }
                }
                ownership
            }
        };
        let failed = |error: ErrorEvent| {
            (
                ThreadStatus::Error {
                    code: error.code.clone(),
                    message: error.message.clone(),
                },
                EventPayload::Error(error),
                QueueMutation::Pause,
                TurnStep::Stopped,
            )
        };
        let mut result = None;
        let mut cancel_reason = reason;
        let (next, payload, queue, step) = match end {
            TurnEnd::Completed(duration_ms, metrics) => {
                result = metrics;
                let outstanding = self
                    .store
                    .list_worker_batches(Some(thread_id), None)
                    .await?
                    .iter()
                    .any(|batch| {
                        batch.wake_mode == WorkerWakeMode::Auto
                            && batch.runs.iter().any(|run| {
                                matches!(
                                    run.status,
                                    WorkerRunStatus::Running
                                        | WorkerRunStatus::Settled {
                                            delivery: WorkerDeliveryState::Pending,
                                            ..
                                        }
                                )
                            })
                    });
                let idle = outstanding
                    || matches!(
                        ownership,
                        TurnOwnership::WorkerBrief {
                            wake_mode: WorkerWakeMode::Auto,
                            ..
                        }
                    );
                (
                    if idle {
                        ThreadStatus::Idle
                    } else {
                        ThreadStatus::Ready
                    },
                    EventPayload::TurnCompleted(TurnCompletedEvent {
                        turn_id: turn_id.clone(),
                        duration_ms,
                    }),
                    QueueMutation::Unchanged,
                    TurnStep::CompletedCommitted,
                )
            }
            TurnEnd::Cancelled(duration_ms, requested) => {
                cancel_reason = cancel_reason.or(requested);
                (
                    ThreadStatus::Idle,
                    EventPayload::TurnCancelled(TurnCancelledEvent {
                        turn_id: turn_id.clone(),
                        duration_ms,
                    }),
                    QueueMutation::Pause,
                    TurnStep::Stopped,
                )
            }
            TurnEnd::Failed(error) => failed(error),
            TurnEnd::StoreError => failed(terminal_error(
                "store_error",
                "failed to persist turn".to_owned(),
            )),
        };
        let worker_effect = if let TurnOwnership::WorkerBrief { run_id, .. } = &ownership {
            let outcome = match &payload {
                EventPayload::TurnCompleted(_) => result
                    .expect("a completed worker stream tracks its result")
                    .outcome(),
                EventPayload::TurnCancelled(_) => WorkerRunOutcome::Cancelled {
                    reason: cancel_reason.unwrap_or(WorkerCancelReason::WorkerCancel),
                },
                EventPayload::Error(error) => WorkerRunOutcome::Failed {
                    code: error.code.clone(),
                    message: truncate_utf8(&error.message, MAX_RESULT_SUMMARY_BYTES).0,
                },
                _ => unreachable!(
                    "terminal transitions have a completion, cancellation or error event"
                ),
            };
            Some(WorkerCommitEffect::SettleRun {
                run_id: run_id.clone(),
                expected_child_turn_id: turn_id.clone(),
                outcome,
                settled_at_ms: now_unix_ms(),
            })
        } else {
            None
        };
        self.transition_status_with_event_and_broadcast(
            thread_id,
            workspace_id,
            TurnTransition {
                expected: &current.status,
                next,
                turn_id: turn_id.clone(),
                payload,
                queue,
                worker_effect,
            },
            self.clear_turn_locked(thread_id, turn_id),
        )
        .await?;
        if let TurnOwnership::WorkerBrief {
            batch_id,
            parent_thread_id,
            ..
        } = ownership
        {
            let runtime = Arc::clone(self);
            let child = thread_id.clone();
            let workspace = workspace_id.clone();
            // Fence the finishing critical section without ever nesting two thread locks.
            if let Err(error) = self.spawn_owned_background(async move {
                drop(runtime.threads.lock_thread(&child).await);
                // Graceful cancellation may settle before teardown reaches its residual sweep.
                if runtime.workspaces.guards.is_removing(&workspace) {
                    match runtime.store.get_workspace(&workspace).await {
                        Ok(Some(ws)) => {
                            drop(runtime.workspaces.guards.lock_project(&ws.project_id).await)
                        }
                        Ok(None) => {}
                        Err(error) => return runtime.shutdown_on_store_error(error),
                    }
                }
                runtime.worker_settled(&parent_thread_id, &batch_id).await;
            }) {
                tracing::debug!(?error, "leaving settled worker for boot reconciliation");
            }
        }
        Ok(Some(step))
    }

    /// Commits status, event and queue together, then applies the in-memory change before
    /// publishing under the same projection barrier and append lock.
    ///
    /// # Errors
    ///
    /// Returns the store failure without polling `after_commit` or publishing the transition.
    pub(super) async fn transition_status_with_event_and_broadcast<T>(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        transition: TurnTransition<'_>,
        after_commit: impl Future<Output = T>,
    ) -> Result<(EventSeq, T), StoreError> {
        let TurnTransition {
            expected,
            next,
            turn_id,
            payload,
            queue,
            worker_effect,
        } = transition;
        let queue = match queue {
            QueueMutation::Unchanged => None,
            QueueMutation::Replace(queue) => Some(queue),
            QueueMutation::Pause => self.queue_to_pause(thread_id).await?,
        };
        let created_at_ms = now_unix_ms();
        let new_event = NewEvent {
            thread_id: thread_id.clone(),
            turn_id: Some(turn_id.clone()),
            payload: payload.clone(),
            created_at_ms,
        };

        let publication = self.projections.append().await;
        let seq = self
            .store
            .transition_thread_status_with_event(ThreadTransitionCommit {
                worker_effect,
                thread_id: thread_id.clone(),
                expected: expected.clone(),
                next: next.clone(),
                event: new_event,
                queue: queue.clone(),
            })
            .await
            .inspect_err(|error| {
                if next.active_turn_id().is_some()
                    && !matches!(error, StoreError::InvalidStateTransition { .. })
                {
                    tracing::error!(
                        %thread_id, %turn_id, event_kind = %payload.kind(), %error,
                        "failed to commit active turn transition"
                    );
                }
            })?;
        let applied = after_commit.await;
        if let Some(queue) = queue {
            publication.publish_queue(thread_id, workspace_id, queue);
        }
        publication
            .publish_status_and_focus(self.store(), thread_id, workspace_id, next)
            .await;
        publication.publish_event(EventAppendedNotification {
            seq,
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id: Some(turn_id),
            payload,
            created_at_ms,
        });
        Ok((seq, applied))
    }

    async fn flush_partial_in_flight_locked(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
    ) {
        let publication = self.projections.append().await;
        for payload in self.streams.partial_milestones(thread_id, turn_id) {
            if self
                .append_under_publication(
                    &publication,
                    thread_id,
                    workspace_id,
                    turn_id,
                    payload,
                    None,
                )
                .await
                .is_err()
            {
                // The terminal event still takes priority over interrupted partial text.
                break;
            }
        }
    }

    async fn append_and_broadcast_event(
        &self,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        payload: EventPayload,
        receipt: Option<harn_store::LaunchReceipt>,
    ) -> Result<EventSeq, StoreError> {
        let publication = self.projections.append().await;
        self.append_under_publication(
            &publication,
            thread_id,
            workspace_id,
            turn_id,
            payload,
            receipt,
        )
        .await
    }

    async fn append_under_publication(
        &self,
        publication: &Publication<'_, EventOrder<'_>>,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        turn_id: &TurnId,
        payload: EventPayload,
        receipt: Option<harn_store::LaunchReceipt>,
    ) -> Result<EventSeq, StoreError> {
        let created_at_ms = now_unix_ms();
        let new_event = NewEvent {
            thread_id: thread_id.clone(),
            turn_id: Some(turn_id.clone()),
            payload: payload.clone(),
            created_at_ms,
        };
        let seq = self
            .store
            .append_event_with_receipt(new_event, receipt)
            .await
            .inspect_err(|error| {
                tracing::error!(
                    %thread_id, %turn_id, event_kind = %payload.kind(), %error,
                    "failed to append turn event"
                );
            })?;
        match &payload {
            EventPayload::AssistantMessage(item) => {
                self.streams
                    .clear_assistant_item(thread_id, turn_id, &item.item_id)
            }
            EventPayload::Reasoning(item) => {
                self.streams
                    .clear_reasoning_item(thread_id, turn_id, &item.item_id)
            }
            EventPayload::ToolResult(item) => {
                self.streams
                    .clear_tool_output(thread_id, turn_id, &item.tool_call_id)
            }
            _ => {}
        }
        publication.publish_event(EventAppendedNotification {
            seq,
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id: Some(turn_id.clone()),
            payload,
            created_at_ms,
        });
        Ok(seq)
    }
}
