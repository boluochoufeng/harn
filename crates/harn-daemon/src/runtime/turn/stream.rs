//! Background turn event stream consumption, driver event dispatch, and usage/quota updates.

use std::collections::HashSet;
use std::sync::Arc;

use harn_agent::{DriverError, DriverEvent, EventStream, TurnFailureKind};
use harn_protocol::{
    ApprovalRequestedEvent, ApprovalResolution, ApprovalResolvedEvent, DriverKind,
    EventAppendedNotification, EventPayload, ProviderInstanceId, QuestionAskedEvent, ThreadId,
    ThreadStreamDeltaNotification, TurnId, UsageReportedEvent, WorkspaceId,
};
use harn_store::{NewEvent, StoreError};

use super::{TurnEnd, TurnEventContext, TurnStep, terminal_error};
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
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let next_launch = loop {
            if *shutdown_rx.borrow() {
                let _guard = self.threads.lock_thread(&thread_id).await;
                self.flush_partial_in_flight_locked(&thread_id, &workspace_id, &turn_id)
                    .await;
                self.clear_turn_locked(&thread_id, &turn_id).await;
                break None;
            }
            let item = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => continue,
                item = next_stream_item(&mut stream) => item,
            };
            let event = match item {
                Some(Ok(event)) => event,
                error => {
                    self.handle_stream_error(
                        &ctx,
                        &slot,
                        session_generation,
                        error.transpose().err(),
                    )
                    .await;
                    break None;
                }
            };
            let guard = self.threads.lock_thread(&thread_id).await;
            match self.handle_driver_event_locked(&ctx, event).await {
                Ok(TurnStep::Continue) => {}
                Ok(TurnStep::CompletedCommitted) if !*shutdown_rx.borrow() => {
                    break self
                        .claim_after_success_locked(&thread_id, &workspace_id)
                        .await;
                }
                Ok(TurnStep::CompletedCommitted | TurnStep::Stopped) => break None,
                Err(_) => {
                    // Keep the durable turn active until its provider session is safe to resume.
                    let session = take_slot_if_generation(&slot, session_generation).await;
                    drop(guard);
                    drop(stream);
                    if let Some(session) = session {
                        close_session_bounded(&thread_id, session).await;
                    }
                    let _guard = self.threads.lock_thread(&thread_id).await;
                    self.finish_turn_locked(
                        &thread_id,
                        &workspace_id,
                        &turn_id,
                        TurnEnd::StoreError,
                    )
                    .await;
                    return;
                }
            }
        };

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
        }
    }

    async fn handle_driver_event_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        event: DriverEvent,
    ) -> Result<TurnStep, StoreError> {
        let (thread_id, workspace_id, turn_id) = (ctx.thread_id, ctx.workspace_id, ctx.turn_id);
        if !self.threads.is_streaming(ctx.thread_id, ctx.turn_id).await {
            return Ok(TurnStep::Stopped);
        }
        if let Some(delta) = map_stream_delta_driver_event(&event) {
            self.streams.push_delta(ThreadStreamDeltaNotification {
                thread_id: ctx.thread_id.clone(),
                workspace_id: ctx.workspace_id.clone(),
                turn_id: ctx.turn_id.clone(),
                delta,
                created_at_ms: now_unix_ms(),
            });
            return Ok(TurnStep::Continue);
        }
        // A resumed provider session can replay a prior turn's plan.
        if matches!(&event, DriverEvent::PlanUpdated { turn_id, .. } if turn_id != ctx.turn_id) {
            return Ok(TurnStep::Continue);
        }
        if let Some(mut payload) = map_durable_content_driver_event(&event) {
            if let EventPayload::Reasoning(reasoning) = &mut payload {
                reasoning.duration_ms = self.streams.reasoning_duration_ms(
                    ctx.thread_id,
                    ctx.turn_id,
                    &reasoning.item_id,
                );
            }
            self.append_and_broadcast_event(thread_id, workspace_id, turn_id, payload)
                .await?;
            return Ok(TurnStep::Continue);
        }

        match event {
            DriverEvent::TurnStarted {
                provider_turn_id, ..
            } => {
                tracing::trace!(thread_id = %ctx.thread_id, turn_id = %ctx.turn_id, ?provider_turn_id, "driver acknowledged turn start");
            }
            DriverEvent::TurnDiffUpdated { diff, .. } => {
                tracing::debug!(thread_id = %ctx.thread_id, turn_id = %ctx.turn_id, diff_bytes = diff.len(), "received turn diff update");
            }
            DriverEvent::ApprovalRequested {
                auto_review,
                approval_id,
                tool_call_id,
                action,
                options,
                ..
            } => {
                let item = PendingDecisionItem {
                    approval_id: approval_id.clone(),
                    secret_ids: HashSet::new(),
                    event_payload: EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                        approval_id,
                        tool_call_id,
                        action,
                        options,
                        auto_review,
                    }),
                };
                self.enqueue_blocking_decision_locked(ctx, item).await?;
            }
            DriverEvent::ApprovalResolved { approval_id, .. } => {
                if self
                    .threads
                    .provider_resolves_visible(thread_id, turn_id, &approval_id)
                    .await
                {
                    self.complete_decision_resolution_locked(
                        thread_id,
                        workspace_id,
                        turn_id,
                        &approval_id,
                        EventPayload::ApprovalResolved(ApprovalResolvedEvent {
                            approval_id: approval_id.clone(),
                            resolution: ApprovalResolution::Provider,
                        }),
                    )
                    .await?;
                }
            }
            DriverEvent::QuestionAsked {
                approval_id,
                tool_call_id,
                is_blocking,
                questions,
                ..
            } => {
                let secret_ids = questions
                    .iter()
                    .filter(|q| q.is_secret)
                    .map(|q| q.id.clone())
                    .collect();
                let payload = EventPayload::QuestionAsked(QuestionAskedEvent {
                    approval_id: approval_id.clone(),
                    tool_call_id,
                    is_blocking,
                    questions,
                });
                if is_blocking {
                    self.enqueue_blocking_decision_locked(
                        ctx,
                        PendingDecisionItem {
                            approval_id,
                            secret_ids,
                            event_payload: payload,
                        },
                    )
                    .await?;
                } else {
                    self.append_and_broadcast_event(thread_id, workspace_id, turn_id, payload)
                        .await?;
                }
            }
            DriverEvent::UsageReported { usage, .. } => {
                self.handle_usage_reported(ctx, usage).await;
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
            }
            DriverEvent::TurnCompleted { duration_ms, .. } => {
                return Ok(self
                    .finish_turn_locked(
                        thread_id,
                        workspace_id,
                        turn_id,
                        TurnEnd::Completed(duration_ms),
                    )
                    .await);
            }
            DriverEvent::TurnInterrupted { duration_ms, .. } => {
                return Ok(self
                    .finish_turn_locked(
                        thread_id,
                        workspace_id,
                        turn_id,
                        TurnEnd::Cancelled(duration_ms),
                    )
                    .await);
            }
            DriverEvent::TurnFailed { failure, .. } => {
                self.handle_turn_failed_locked(ctx, failure).await;
                return Ok(TurnStep::Stopped);
            }
            _ => {
                tracing::debug!(%thread_id, "ignoring forward-compatible DriverEvent variant");
            }
        }
        Ok(TurnStep::Continue)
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
        let mut error = terminal_error(&code, failure.message);
        error.additional_details = failure.additional_details;
        error.reset_at_ms = reset_at_ms;
        self.finish_turn_locked(
            ctx.thread_id,
            ctx.workspace_id,
            ctx.turn_id,
            TurnEnd::Failed(error),
        )
        .await;
    }

    async fn enqueue_blocking_decision_locked(
        &self,
        ctx: &TurnEventContext<'_>,
        item: PendingDecisionItem,
    ) -> Result<(), StoreError> {
        if let Some(item) = self
            .threads
            .defer_if_busy(ctx.thread_id, ctx.turn_id, item)
            .await
        {
            self.present_decision_locked(ctx.thread_id, ctx.workspace_id, ctx.turn_id, item)
                .await?;
        }
        Ok(())
    }

    async fn handle_usage_reported(
        &self,
        ctx: &TurnEventContext<'_>,
        usage: harn_protocol::UsageReport,
    ) {
        let delta = {
            let ledger = self
                .usage_ledger
                .lock()
                .expect("usage ledger mutex poisoned");
            ledger.usage_delta(ctx.thread_id, &usage)
        };
        let payload = EventPayload::UsageReported(UsageReportedEvent {
            provider_session_id: ctx.provider_session_id.map(str::to_owned),
            usage: usage.clone(),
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
                self.usage_ledger
                    .lock()
                    .expect("usage ledger mutex poisoned")
                    .record_usage(ctx.instance_id, ctx.thread_id, ctx.model_id, &usage);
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
                    turn_id = %ctx.turn_id,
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
        driver_err: Option<DriverError>,
    ) {
        // Because any stream `Err` ends turn consumption, always evict and close this session
        // generation BEFORE exposing `Error`/`Idle` so a subsequent retry never hits a stranded
        // `active_turn` inside the cached driver actor.
        if let Some(old_session) = take_slot_if_generation(slot, session_generation).await {
            close_session_bounded(ctx.thread_id, old_session).await;
        }

        let _thread_guard = self.threads.lock_thread(ctx.thread_id).await;
        let error = if let Some(driver_err) = driver_err {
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
            let mut error = terminal_error(code, driver_err.to_string());
            error.reset_at_ms = reset_at_ms;
            error
        } else {
            terminal_error(
                "driver_crashed",
                "agent session stream ended before turn completed".to_owned(),
            )
        };
        let cancel_requested = self
            .threads
            .cancel_requested(ctx.thread_id, Some(ctx.turn_id))
            .await;
        let end = if cancel_requested {
            TurnEnd::Cancelled(None)
        } else {
            TurnEnd::Failed(error)
        };
        self.finish_turn_locked(ctx.thread_id, ctx.workspace_id, ctx.turn_id, end)
            .await;
    }
}
