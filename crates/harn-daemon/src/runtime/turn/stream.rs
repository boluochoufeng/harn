//! Background turn event stream consumption, driver event dispatch, and usage/quota updates.

use std::collections::HashSet;
use std::sync::Arc;

use harn_agent::{DriverError, DriverEvent, EventStream, TurnFailureKind};
use harn_protocol::{
    ApprovalId, ApprovalRequestedEvent, ApprovalResolution, ApprovalResolvedEvent, DriverKind,
    EventAppendedNotification, EventPayload, ProviderInstanceId, QuestionAskedEvent, ThreadId,
    ThreadStatus, ThreadStreamDeltaNotification, TurnCompletedEvent, TurnId, UsageReportedEvent,
    WorkspaceId,
};
use harn_store::{NewEvent, Store};

use super::{QueueMutation, TurnEventContext, TurnTransition};
use crate::ids::now_unix_ms;
use crate::runtime::mapping::{
    classify_driver_error_code, classify_turn_failure, map_durable_content_driver_event,
    map_stream_delta_driver_event, next_stream_item,
};
use crate::runtime::quotas::QuotaCommitOrder;
use crate::runtime::thread_runtime::{
    ActiveTurnCountGuard, SessionSlot, close_session_bounded, take_slot_if_generation,
};
use crate::runtime::{DaemonRuntime, PendingDecisionItem};

pub(in crate::runtime) struct TurnStream {
    pub(in crate::runtime) thread_id: ThreadId,
    pub(super) workspace_id: WorkspaceId,
    pub(super) instance_id: ProviderInstanceId,
    pub(super) driver_kind: DriverKind,
    pub(super) model_id: Option<String>,
    pub(super) provider_session_id: Option<String>,
    pub(in crate::runtime) turn_id: TurnId,
    pub(in crate::runtime) slot: SessionSlot,
    pub(in crate::runtime) session_generation: u64,
    pub(super) stream: EventStream,
    pub(super) turn_guard: ActiveTurnCountGuard,
}

impl DaemonRuntime {
    pub(in crate::runtime) async fn consume_turn_stream(self: Arc<Self>, turn: TurnStream) {
        let TurnStream {
            thread_id,
            workspace_id,
            instance_id,
            driver_kind,
            model_id,
            provider_session_id,
            turn_id,
            slot,
            session_generation,
            mut stream,
            turn_guard,
        } = turn;
        let ctx = TurnEventContext {
            thread_id: &thread_id,
            workspace_id: &workspace_id,
            instance_id: &instance_id,
            driver_kind,
            model_id: model_id.as_deref(),
            provider_session_id: provider_session_id.as_deref(),
            turn_id: &turn_id,
        };
        let mut shutdown_rx = self.shutdown_rx.clone();
        let mut terminal_reached = false;
        let mut next_launch = None;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let next_item = tokio::select! {
                item = next_stream_item(&mut stream) => item,
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
            };

            match next_item {
                Some(Ok(event)) => {
                    let _thread_guard = self.threads.lock_thread(&thread_id).await;
                    let completed = matches!(&event, DriverEvent::TurnCompleted { .. });
                    if self.handle_driver_event_locked(&ctx, event).await {
                        if completed && !*shutdown_rx.borrow() {
                            next_launch = self
                                .claim_after_success_locked(&thread_id, &workspace_id)
                                .await;
                        }
                        terminal_reached = true;
                        break;
                    }
                }
                Some(Err(driver_err)) => {
                    terminal_reached = true;
                    self.handle_stream_error(&ctx, &slot, session_generation, driver_err)
                        .await;
                    break;
                }
                None => break,
            }
        }

        if !terminal_reached && *shutdown_rx.borrow() {
            let _thread_guard = self.threads.lock_thread(&thread_id).await;
            self.flush_partial_in_flight_locked(&thread_id, &workspace_id, &turn_id)
                .await;
        } else if !terminal_reached {
            // Unexpected premature EOF without terminal event: evict and close the broken session
            // BEFORE exposing `Error` / `Idle` so retries start a clean resumed session.
            if let Some(old_session) = take_slot_if_generation(&slot, session_generation).await {
                close_session_bounded(&thread_id, old_session).await;
            }
            let _thread_guard = self.threads.lock_thread(&thread_id).await;
            let cancel_requested = self
                .threads
                .cancel_requested(&thread_id, Some(&turn_id))
                .await;
            if cancel_requested {
                let _ = self
                    .converge_turn_cancelled_locked(&thread_id, &workspace_id, &turn_id, None)
                    .await;
            } else {
                self.converge_turn_error_locked(
                    &ctx,
                    "driver_crashed",
                    "agent session stream ended before turn completed",
                    None,
                    None,
                )
                .await;
            }
        }

        drop(stream);
        drop(turn_guard);
        if let Some(claim) = next_launch {
            if *shutdown_rx.borrow() {
                let _thread_guard = self.threads.lock_thread(&thread_id).await;
                self.threads
                    .cleanup_active_turn(&thread_id, &claim.turn_id)
                    .await;
            } else if let Err(err) = self.launch_turn(claim).await {
                tracing::warn!(%thread_id, error = ?err, "queued turn failed to launch");
            }
        } else {
            let _thread_guard = self.threads.lock_thread(&thread_id).await;
            self.threads.cleanup_active_turn(&thread_id, &turn_id).await;
        }
    }

    /// Processes a single normalized [`DriverEvent`] while holding `thread_lock`, returning `true`
    /// if a terminal turn boundary was handled (or the turn is no longer active).
    async fn handle_driver_event_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        event: DriverEvent,
    ) -> bool {
        if !self.threads.is_streaming(ctx.thread_id, ctx.turn_id).await {
            return true;
        }
        if let Some(delta) = map_stream_delta_driver_event(&event) {
            self.streams.push_delta(ThreadStreamDeltaNotification {
                thread_id: ctx.thread_id.clone(),
                workspace_id: ctx.workspace_id.clone(),
                turn_id: ctx.turn_id.clone(),
                delta,
                created_at_ms: now_unix_ms(),
            });
            return false;
        }
        // A resumed provider session can replay a prior turn's plan.
        if matches!(&event, DriverEvent::PlanUpdated { turn_id, .. } if turn_id != ctx.turn_id) {
            return false;
        }
        if let Some(mut payload) = map_durable_content_driver_event(&event) {
            if let EventPayload::Reasoning(reasoning) = &mut payload {
                reasoning.duration_ms = self.streams.reasoning_duration_ms(
                    ctx.thread_id,
                    ctx.turn_id,
                    &reasoning.item_id,
                );
            }
            let publication = self.projections.append().await;
            match self
                .append_under_publication(
                    &publication,
                    ctx.thread_id,
                    ctx.workspace_id,
                    ctx.turn_id,
                    payload,
                )
                .await
            {
                Ok(_) => match event {
                    DriverEvent::AssistantMessageCompleted { item_id, .. } => self
                        .streams
                        .clear_assistant_item(ctx.thread_id, ctx.turn_id, &item_id),
                    DriverEvent::ReasoningCompleted { item_id, .. } => self
                        .streams
                        .clear_reasoning_item(ctx.thread_id, ctx.turn_id, &item_id),
                    DriverEvent::ToolCallCompleted { tool_call_id, .. } => self
                        .streams
                        .clear_tool_output(ctx.thread_id, ctx.turn_id, &tool_call_id),
                    _ => {}
                },
                Err(err) => {
                    tracing::warn!(thread_id = %ctx.thread_id, error = %err, "failed to append turn content")
                }
            }
            return false;
        }

        match event {
            DriverEvent::TurnStarted {
                provider_turn_id, ..
            } => {
                tracing::trace!(thread_id = %ctx.thread_id, turn_id = %ctx.turn_id, ?provider_turn_id, "driver acknowledged turn start");
                false
            }
            DriverEvent::TurnDiffUpdated { diff, .. } => {
                tracing::debug!(thread_id = %ctx.thread_id, turn_id = %ctx.turn_id, diff_bytes = diff.len(), "received turn diff update");
                false
            }
            DriverEvent::ApprovalRequested {
                auto_review,
                approval_id,
                tool_call_id,
                action,
                options,
                ..
            } => {
                self.handle_approval_requested_locked(
                    ctx,
                    auto_review,
                    approval_id,
                    tool_call_id,
                    action,
                    options,
                )
                .await;
                false
            }
            DriverEvent::ApprovalResolved { approval_id, .. } => {
                self.handle_provider_approval_resolved_locked(ctx, approval_id)
                    .await;
                false
            }
            DriverEvent::QuestionAsked {
                approval_id,
                tool_call_id,
                is_blocking,
                questions,
                ..
            } => {
                self.handle_question_asked_locked(
                    ctx,
                    approval_id,
                    tool_call_id,
                    is_blocking,
                    questions,
                )
                .await;
                false
            }
            DriverEvent::UsageReported { usage, .. } => {
                self.handle_usage_reported(ctx, usage).await;
                false
            }
            DriverEvent::QuotaUpdated { snapshot } => {
                self.quotas
                    .record(
                        self.store(),
                        &self.projections,
                        ctx.instance_id,
                        ctx.driver_kind,
                        snapshot,
                        QuotaCommitOrder::LiveStreamPush,
                    )
                    .await;
                false
            }
            DriverEvent::TurnCompleted { .. }
            | DriverEvent::TurnInterrupted { .. }
            | DriverEvent::TurnFailed { .. } => {
                self.handle_terminal_driver_event_locked(ctx, event).await;
                true
            }
            _ => {
                tracing::debug!(thread_id = %ctx.thread_id, "ignoring forward-compatible DriverEvent variant");
                false
            }
        }
    }

    async fn handle_terminal_driver_event_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        event: DriverEvent,
    ) {
        match event {
            DriverEvent::TurnCompleted { duration_ms, .. } => {
                self.handle_turn_completed_locked(ctx, duration_ms).await;
            }
            DriverEvent::TurnInterrupted { duration_ms, .. } => {
                let _ = self
                    .converge_turn_cancelled_locked(
                        ctx.thread_id,
                        ctx.workspace_id,
                        ctx.turn_id,
                        duration_ms,
                    )
                    .await;
            }
            DriverEvent::TurnFailed { failure, .. } => {
                self.handle_turn_failed_locked(ctx, failure).await;
            }
            _ => {}
        }
    }

    async fn handle_turn_completed_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        duration_ms: Option<u64>,
    ) {
        let Ok(Some(current)) = self.store.get_thread(ctx.thread_id).await else {
            return;
        };
        if current.status.active_turn_id() != Some(ctx.turn_id) {
            return;
        }
        let running_from = match &current.status {
            ThreadStatus::Running { .. } => Some(current.status),
            ThreadStatus::NeedsDecision { .. } => {
                // Rare provider sequence where turn completed without an explicit resolve echo.
                // Hold the read barrier across this DB status change so concurrent projection
                // snapshots never observe `NeedsDecision` paired with post-transition focus counts,
                // then drop it before `transition_status_with_event_and_broadcast` acquires its own.
                let running = ThreadStatus::Running {
                    turn_id: ctx.turn_id.clone(),
                };
                let _publication = self.projections.mutation().await;
                self.store
                    .transition_thread_status(ctx.thread_id, &current.status, running.clone())
                    .await
                    .is_ok()
                    .then_some(running)
            }
            _ => None,
        };
        if let Some(expected) = running_from {
            let _ = self
                .transition_status_with_event_and_broadcast(
                    ctx.thread_id,
                    ctx.workspace_id,
                    TurnTransition {
                        expected: &expected,
                        next: ThreadStatus::Ready,
                        turn_id: ctx.turn_id.clone(),
                        payload: EventPayload::TurnCompleted(TurnCompletedEvent {
                            turn_id: ctx.turn_id.clone(),
                            duration_ms,
                        }),
                        queue: QueueMutation::Unchanged,
                    },
                )
                .await;
            self.threads
                .cleanup_active_turn(ctx.thread_id, ctx.turn_id)
                .await;
        }
    }

    async fn handle_turn_failed_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        failure: harn_agent::TurnFailure,
    ) {
        let (code, reset_at_ms) = classify_turn_failure(&failure);
        if matches!(failure.kind, TurnFailureKind::RateLimited { .. }) {
            self.quotas
                .mark_rate_limited(
                    &self.projections,
                    ctx.instance_id,
                    ctx.driver_kind,
                    reset_at_ms,
                )
                .await;
        }
        if matches!(failure.kind, TurnFailureKind::Unauthorized { .. }) {
            self.health_cache.invalidate_instance(ctx.instance_id);
        }
        self.converge_turn_error_locked(
            ctx,
            &code,
            &failure.message,
            failure.additional_details.as_deref(),
            reset_at_ms,
        )
        .await;
    }

    async fn enqueue_blocking_decision_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        item: PendingDecisionItem,
    ) {
        if !self
            .threads
            .enqueue(ctx.thread_id, ctx.turn_id, &item)
            .await
        {
            return;
        }

        let expected = ThreadStatus::Running {
            turn_id: ctx.turn_id.clone(),
        };
        let next = ThreadStatus::NeedsDecision {
            turn_id: ctx.turn_id.clone(),
            approval_id: item.approval_id.clone(),
        };
        if let Err(err) = self
            .transition_status_with_event_and_broadcast(
                ctx.thread_id,
                ctx.workspace_id,
                TurnTransition {
                    expected: &expected,
                    next,
                    turn_id: ctx.turn_id.clone(),
                    payload: item.event_payload,
                    queue: QueueMutation::Unchanged,
                },
            )
            .await
        {
            tracing::warn!(
                thread_id = %ctx.thread_id,
                error = %err,
                "failed to transition thread to needs_decision on blocking decision"
            );
        }
    }

    async fn handle_approval_requested_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        auto_review: Option<harn_protocol::ToolAutoReview>,
        approval_id: ApprovalId,
        tool_call_id: Option<String>,
        action: harn_protocol::ApprovalAction,
        options: Vec<harn_protocol::ApprovalOption>,
    ) {
        let payload = EventPayload::ApprovalRequested(ApprovalRequestedEvent {
            approval_id: approval_id.clone(),
            tool_call_id,
            action,
            options,
            auto_review,
        });
        let item = PendingDecisionItem {
            approval_id,
            secret_ids: HashSet::new(),
            event_payload: payload,
        };
        self.enqueue_blocking_decision_locked(ctx, item).await;
    }

    async fn handle_provider_approval_resolved_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        approval_id: ApprovalId,
    ) {
        let (was_front, next_queued) = self
            .threads
            .resolve_provider(ctx.thread_id, ctx.turn_id, &approval_id)
            .await;
        if was_front {
            let expected = ThreadStatus::NeedsDecision {
                turn_id: ctx.turn_id.clone(),
                approval_id: approval_id.clone(),
            };
            let running = ThreadStatus::Running {
                turn_id: ctx.turn_id.clone(),
            };
            if self
                .transition_status_with_event_and_broadcast(
                    ctx.thread_id,
                    ctx.workspace_id,
                    TurnTransition {
                        expected: &expected,
                        next: running.clone(),
                        turn_id: ctx.turn_id.clone(),
                        payload: EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                            approval_id,
                            resolution: ApprovalResolution::Provider,
                        }),
                        queue: QueueMutation::Unchanged,
                    },
                )
                .await
                .is_ok()
                && let Some(next_item) = next_queued
            {
                let next_status = ThreadStatus::NeedsDecision {
                    turn_id: ctx.turn_id.clone(),
                    approval_id: next_item.approval_id.clone(),
                };
                let _ = self
                    .transition_status_with_event_and_broadcast(
                        ctx.thread_id,
                        ctx.workspace_id,
                        TurnTransition {
                            expected: &running,
                            next: next_status,
                            turn_id: ctx.turn_id.clone(),
                            payload: next_item.event_payload,
                            queue: QueueMutation::Unchanged,
                        },
                    )
                    .await;
            }
        }
    }

    async fn handle_question_asked_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        approval_id: ApprovalId,
        tool_call_id: Option<String>,
        is_blocking: bool,
        questions: Vec<harn_protocol::QuestionItem>,
    ) {
        let secret_ids: HashSet<String> = questions
            .iter()
            .filter(|question| question.is_secret)
            .map(|question| question.id.clone())
            .collect();
        let payload = EventPayload::QuestionAsked(QuestionAskedEvent {
            approval_id: approval_id.clone(),
            tool_call_id,
            is_blocking,
            questions,
        });

        if !is_blocking {
            let _ = self
                .append_and_broadcast_event(ctx.thread_id, ctx.workspace_id, ctx.turn_id, payload)
                .await;
            return;
        }

        let item = PendingDecisionItem {
            approval_id,
            secret_ids,
            event_payload: payload,
        };
        self.enqueue_blocking_decision_locked(ctx, item).await;
    }

    async fn handle_usage_reported(
        &self,
        ctx: &TurnEventContext<'_>,
        usage: harn_protocol::UsageReport,
    ) {
        let delta = {
            let mut ledger = self
                .usage_ledger
                .lock()
                .expect("usage ledger mutex poisoned");
            ledger.record_usage(ctx.instance_id, ctx.thread_id, ctx.model_id, &usage)
        };
        let payload = EventPayload::UsageReported(UsageReportedEvent {
            provider_session_id: ctx.provider_session_id.map(str::to_owned),
            usage,
            delta_input_tokens: delta.input_tokens,
            delta_output_tokens: delta.output_tokens,
        });
        let created_at_ms = now_unix_ms();
        let new_event = NewEvent {
            thread_id: ctx.thread_id.clone(),
            turn_id: Some(ctx.turn_id.clone()),
            payload: payload.clone(),
            created_at_ms,
        };

        let publication = self.projections.append().await;
        match self
            .store
            .record_thread_usage_with_event(
                ctx.thread_id,
                delta.input_tokens,
                delta.output_tokens,
                new_event,
            )
            .await
        {
            Ok(seq) => {
                publication.publish_event(EventAppendedNotification {
                    seq,
                    thread_id: ctx.thread_id.clone(),
                    workspace_id: ctx.workspace_id.clone(),
                    turn_id: Some(ctx.turn_id.clone()),
                    payload,
                    created_at_ms,
                });
            }
            Err(err) => {
                tracing::warn!(
                    thread_id = %ctx.thread_id,
                    error = %err,
                    "failed to atomically persist thread token usage and event"
                );
            }
        }
    }

    async fn handle_stream_error(
        &self,
        ctx: &TurnEventContext<'_>,
        slot: &SessionSlot,
        session_generation: u64,
        driver_err: DriverError,
    ) {
        // Because any stream `Err` ends turn consumption, always evict and close this session
        // generation BEFORE exposing `Error`/`Idle` so a subsequent retry never hits a stranded
        // `active_turn` inside the cached driver actor.
        if let Some(old_session) = take_slot_if_generation(slot, session_generation).await {
            close_session_bounded(ctx.thread_id, old_session).await;
        }

        let _thread_guard = self.threads.lock_thread(ctx.thread_id).await;
        let (code, reset_at_ms) = classify_driver_error_code(&driver_err);
        if matches!(driver_err, DriverError::RateLimited { .. }) {
            self.quotas
                .mark_rate_limited(
                    &self.projections,
                    ctx.instance_id,
                    ctx.driver_kind,
                    reset_at_ms,
                )
                .await;
        }
        if matches!(
            driver_err,
            DriverError::CliNotInstalled { .. } | DriverError::Unauthenticated { .. }
        ) {
            self.health_cache.invalidate_instance(ctx.instance_id);
        }
        let cancel_requested = self
            .threads
            .cancel_requested(ctx.thread_id, Some(ctx.turn_id))
            .await;
        if cancel_requested {
            let _ = self
                .converge_turn_cancelled_locked(ctx.thread_id, ctx.workspace_id, ctx.turn_id, None)
                .await;
            return;
        }

        self.converge_turn_error_locked(ctx, code, &driver_err.to_string(), None, reset_at_ms)
            .await;
    }
}
