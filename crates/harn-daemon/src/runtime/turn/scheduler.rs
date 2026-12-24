//! Arbitrates worker wakes and FIFO input at a single thread's launch boundary.

use std::sync::Arc;

use harn_protocol::{
    AutoWakeHold, EventPayload, QueuedMessage, RpcErrorKind, RpcErrorObject, ThreadId, ThreadQueue,
    ThreadStatus, TurnId, WorkerBatchId, WorkerBatchSummary, WorkerBriefEvent, WorkerDeliveryState,
    WorkerOutcomeKind, WorkerResultSummary, WorkerRunId, WorkerRunOutcome, WorkerRunStatus,
    WorkerWakeEvent, WorkerWakeItem, WorkerWakeMode,
};
use harn_store::{StoreError, ThreadRecord, WakeClaimMode, WorkerCommitEffect};

use super::{ClaimedTurn, QueueMutation, TurnTransition};
use crate::ids::{next_turn_id, now_unix_ms};
use crate::runtime::{DaemonRuntime, Publication, map_store_error, workers};

/// Specifies whether claiming the input must also commit a new queue revision.
pub(in crate::runtime) enum UserTurnSource {
    /// Defers the user event until the session is available.
    Direct(Option<harn_store::LaunchReceipt>),
    /// Commits the remaining queue together with the user event.
    Dequeued(ThreadQueue),
}

/// Carries the canonical input and driver options for a single launch.
pub(in crate::runtime) enum TurnInput {
    /// Carries direct or queued user input.
    User {
        /// Supplies text and per-turn options.
        message: QueuedMessage,
        /// Correlates the deferred user event with its reservation.
        receipt: Option<harn_store::LaunchReceipt>,
    },
    /// Links the child turn to its durable run and parent.
    WorkerBrief {
        /// Preserves the committed assignment.
        brief: WorkerBriefEvent,
        /// Determines the successful child status.
        wake_mode: WorkerWakeMode,
        /// Overrides the provider effort for this assignment.
        reasoning_effort: Option<String>,
    },
    /// Delivers one ordered set of claimed results.
    WorkerWake {
        /// Lists only the results claimed by this turn.
        runs: Vec<WorkerWakeItem>,
    },
}

/// Keeps only the information required for convergence after submission.
#[derive(Clone)]
pub(in crate::runtime) enum TurnOwnership {
    /// Leaves all worker assignments untouched.
    User,
    /// Links the child turn to its durable run and parent.
    WorkerBrief {
        /// Selects the projection to reload after settlement.
        batch_id: WorkerBatchId,
        /// Identifies the assignment to settle.
        run_id: WorkerRunId,
        /// Selects the parent to notify after unlocking.
        parent_thread_id: ThreadId,
        /// Determines the successful child status.
        wake_mode: WorkerWakeMode,
    },
    /// Completes a parent summary without settling a child.
    WorkerWake,
}

impl From<&TurnInput> for TurnOwnership {
    fn from(input: &TurnInput) -> Self {
        match input {
            TurnInput::User { .. } => Self::User,
            TurnInput::WorkerBrief {
                brief, wake_mode, ..
            } => Self::WorkerBrief {
                batch_id: brief.batch_id.clone(),
                run_id: brief.run_id.clone(),
                parent_thread_id: brief.parent_thread_id.clone(),
                wake_mode: *wake_mode,
            },
            TurnInput::WorkerWake { .. } => Self::WorkerWake,
        }
    }
}

/// Distinguishes proven pre-send failures from attempts that may have reached the provider.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum WakeSubmission {
    /// Returns claims to pending and suspends automatic delivery.
    Unsent,
    /// Confirms that the provider accepted the prompt.
    Submitted,
    /// Quarantines results until the caller confirms a retry.
    Uncertain,
}

fn wake_summary(outcome: &WorkerRunOutcome) -> (WorkerOutcomeKind, String) {
    match outcome {
        WorkerRunOutcome::Completed { summary, .. } => (
            WorkerOutcomeKind::Completed,
            match summary {
                WorkerResultSummary::Text { text, .. } => text.clone(),
                WorkerResultSummary::EmptyAfterDenial { denied_tool_count } => {
                    format!("No answer after {denied_tool_count} denied tool calls.")
                }
                WorkerResultSummary::Empty => "No answer.".into(),
                _ => unreachable!("worker result summaries are written by this daemon"),
            },
        ),
        WorkerRunOutcome::Failed { code, message } => {
            (WorkerOutcomeKind::Failed, format!("{code}: {message}"))
        }
        WorkerRunOutcome::Cancelled { reason } => {
            (WorkerOutcomeKind::Cancelled, format!("{reason:?}"))
        }
        _ => unreachable!("worker outcomes are written by this daemon"),
    }
}

impl DaemonRuntime {
    /// Gives complete automatic batches priority over the next queued user input.
    pub(in crate::runtime) async fn schedule_next_turn_locked(
        &self,
        id: &ThreadId,
    ) -> Option<ClaimedTurn> {
        let result = async {
            let thread = self.load_thread(id).await?;
            if !matches!(thread.status, ThreadStatus::Idle | ThreadStatus::Ready)
                || thread.hold_auto_wake
                || self.workspaces.guards.is_removing(&thread.workspace_id)
                || self.admission.is_stopping(&self.shutdown_tx)
            {
                return Ok(None);
            }
            // Sample running first. A child settling between reads must never let the queue jump its wake.
            let active = self
                .store
                .has_active_auto_workers(id)
                .await
                .map_err(|e| map_store_error(&e))?;
            let ready = self
                .store
                .list_ready_auto_worker_batches(id)
                .await
                .map_err(|e| map_store_error(&e))?;
            if !ready.is_empty() {
                return self
                    .claim_wake_locked(thread, ready, WakeClaimMode::PendingOnly)
                    .await
                    .map(Some);
            }
            if active {
                return Ok(None);
            }
            let mut queue = self.load_queue(id).await.map_err(|e| map_store_error(&e))?;
            if queue.paused || queue.items.is_empty() {
                return Ok(None);
            }
            queue.revision += 1;
            let workspace = thread.workspace_id.clone();
            let claim = self.claim_queue_head_locked(thread, &mut queue).await;
            if claim.is_err()
                && let Err(error) = self.pause_queue_locked(id, &workspace).await
            {
                self.shutdown_on_store_error(error);
            }
            claim.map(Some)
        }
        .await;
        match result {
            Ok(claim) => claim,
            Err(error) => {
                tracing::warn!(%id, ?error, "automatic scheduling failed");
                None
            }
        }
    }

    /// Reserves an ordered subset of settled results and its parent turn in one transaction.
    pub(in crate::runtime) async fn claim_wake_locked(
        &self,
        thread: ThreadRecord,
        mut batches: Vec<WorkerBatchSummary>,
        mode: WakeClaimMode,
    ) -> Result<ClaimedTurn, RpcErrorObject> {
        let held_auto = thread.hold_auto_wake
            && batches
                .iter()
                .any(|batch| batch.wake_mode == WorkerWakeMode::Auto);
        batches.sort_by_key(|b| b.created_at_ms);
        let mut runs = Vec::new();
        let mut first_retry = None;
        for batch in batches {
            for run in batch.runs {
                let WorkerRunStatus::Settled {
                    delivery, outcome, ..
                } = run.status
                else {
                    continue;
                };
                match (&mode, delivery) {
                    (_, WorkerDeliveryState::Pending) => {}
                    (
                        WakeClaimMode::RetryUncertain { attempt_turn_id },
                        WorkerDeliveryState::UncertainDelivery { parent_turn_id },
                    ) if *attempt_turn_id == parent_turn_id => {
                        first_retry.get_or_insert(runs.len());
                    }
                    _ => continue,
                }
                let (outcome_kind, summary) = wake_summary(&outcome);
                runs.push(WorkerWakeItem {
                    workspace: run.workspace,
                    changes: match outcome {
                        WorkerRunOutcome::Completed { changes, .. } => changes,
                        _ => harn_protocol::WorkerChangeReport::NotTracked,
                    },
                    batch_id: batch.batch_id.clone(),
                    run_id: run.run_id,
                    worker_thread_id: run.worker_thread_id,
                    child_turn_id: run.child_turn_id,
                    outcome_kind,
                    summary,
                });
            }
        }
        workers::bound_wake_items(&mut runs);
        // The bounded claim itself must contain a result from the confirmed attempt.
        if runs.is_empty()
            || (matches!(mode, WakeClaimMode::RetryUncertain { .. })
                && first_retry.is_none_or(|index| index >= runs.len()))
        {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                "no worker results eligible for this wake",
            ));
        }
        let turn_id = next_turn_id();
        let effect = WorkerCommitEffect::ClaimWake {
            run_ids: runs.iter().map(|r| r.run_id.clone()).collect(),
            mode,
        };
        let payload = EventPayload::WorkerWake(WorkerWakeEvent { runs: runs.clone() });
        let input = TurnInput::WorkerWake { runs };
        let turn_permit = self.admission.try_enter_turn(&self.shutdown_tx)?;
        let (seq, ()) = self
            .transition_status_with_event_and_broadcast(
                &thread.id,
                &thread.workspace_id,
                TurnTransition {
                    expected: &thread.status,
                    next: ThreadStatus::Running {
                        turn_id: turn_id.clone(),
                    },
                    turn_id: turn_id.clone(),
                    payload,
                    queue: QueueMutation::Unchanged,
                    worker_effect: Some(effect),
                },
                self.threads.claim(&thread.id, &turn_id, &input),
            )
            .await
            .map_err(|e| map_store_error(&e))?;
        let result = async {
            {
                let publication = self.lock_catalog_mutation().await;
                if let TurnInput::WorkerWake { runs } = &input {
                    self.publish_wake_batches(&publication, runs).await?;
                }
            }
            if held_auto
                && !self
                    .store
                    .list_worker_batches(Some(&thread.id), None)
                    .await?
                    .iter()
                    .filter(|batch| batch.wake_mode == WorkerWakeMode::Auto)
                    .flat_map(|batch| &batch.runs)
                    .any(|run| {
                        matches!(
                            run.status,
                            WorkerRunStatus::Settled {
                                delivery: WorkerDeliveryState::Pending
                                    | WorkerDeliveryState::UncertainDelivery { .. },
                                ..
                            }
                        )
                    })
            {
                self.set_hold_locked(&thread, AutoWakeHold::Clear).await?;
            }
            Ok(())
        }
        .await;
        self.check_wake_commit_locked(&thread.id, &turn_id, result)
            .await?;
        Ok(ClaimedTurn {
            thread,
            turn_id,
            turn_permit,
            input,
            context: None,
            input_seq: Some(seq),
        })
    }

    async fn check_wake_commit_locked(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        result: Result<(), StoreError>,
    ) -> Result<(), RpcErrorObject> {
        let Err(error) = result else { return Ok(()) };
        // The durable claim belongs to boot reconciliation. Release launch waiters immediately.
        self.clear_turn_locked(thread_id, turn_id).await;
        let rpc = map_store_error(&error);
        self.shutdown_on_store_error(error);
        Err(rpc)
    }

    async fn publish_wake_batches<T>(
        &self,
        publication: &Publication<'_, T>,
        runs: &[WorkerWakeItem],
    ) -> Result<(), StoreError> {
        for batch in runs.chunk_by(|a, b| a.batch_id == b.batch_id) {
            if let Some(batch) = self.store.get_worker_batch(&batch[0].batch_id).await? {
                publication.publish_worker_batch(batch);
            }
        }
        Ok(())
    }

    /// Commits the submission boundary before stream consumption or terminal convergence.
    pub(in crate::runtime) async fn record_wake_locked(
        &self,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        input: &TurnInput,
        state: WakeSubmission,
    ) -> Result<(), RpcErrorObject> {
        let TurnInput::WorkerWake { runs } = input else {
            return Ok(());
        };
        let id = &thread.id;
        let result = async {
            let publication = self.lock_catalog_mutation().await;
            match state {
                WakeSubmission::Submitted => {
                    self.store.confirm_worker_wake_submitted(id, turn_id).await
                }
                WakeSubmission::Uncertain => {
                    self.store.mark_worker_wake_uncertain(id, turn_id).await
                }
                WakeSubmission::Unsent => {
                    self.store
                        .release_worker_wake_claim(id, turn_id, AutoWakeHold::Hold)
                        .await
                }
            }?;
            if state != WakeSubmission::Submitted {
                let current = self
                    .store
                    .get_thread(id)
                    .await?
                    .expect("the delivery transaction holds the parent through launch");
                publication.publish_hold(&current, AutoWakeHold::Hold, current.updated_at_ms);
            }
            self.publish_wake_batches(&publication, runs).await
        }
        .await;
        self.check_wake_commit_locked(id, turn_id, result).await
    }

    /// Persists and publishes the explicit parent scheduling gate.
    pub(in crate::runtime) async fn set_hold_locked(
        &self,
        thread: &ThreadRecord,
        hold: AutoWakeHold,
    ) -> Result<(), StoreError> {
        let catalog = self.lock_catalog_mutation().await;
        let now = now_unix_ms();
        self.store
            .set_thread_hold_auto_wake(&thread.id, hold, now)
            .await?;
        catalog.publish_hold(thread, hold, now);
        Ok(())
    }

    /// Runs a claimed launch independently of the request or stream that scheduled it.
    pub(in crate::runtime) fn spawn_launch(self: &Arc<Self>, claim: ClaimedTurn) {
        let runtime = Arc::clone(self);
        if let Err(error) = self.spawn_owned_background(async move {
            if let Err(error) = runtime.launch_turn(claim).await {
                tracing::warn!(?error, "background turn failed to launch");
            }
        }) {
            tracing::debug!(?error, "leaving reserved turn for boot reconciliation");
        }
    }

    /// Reloads the result after releasing child and removal locks, then arbitrates parent input.
    pub(crate) async fn worker_settled(self: &Arc<Self>, parent: &ThreadId, id: &WorkerBatchId) {
        let guard = self.threads.lock_thread(parent).await;
        let publication = self.lock_catalog_mutation().await;
        let batch = match self.store.get_worker_batch(id).await {
            Ok(Some(batch)) => batch,
            Ok(None) => return,
            Err(error) => return self.shutdown_on_store_error(error),
        };
        let mode = batch.wake_mode;
        publication.publish_worker_batch(batch);
        drop(publication);
        if mode == WorkerWakeMode::Auto
            && !self.admission.is_stopping(&self.shutdown_tx)
            && let Some(claim) = self.schedule_next_turn_locked(parent).await
        {
            drop(guard);
            self.spawn_launch(claim);
        }
    }
}
