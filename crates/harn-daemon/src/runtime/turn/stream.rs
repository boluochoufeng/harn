//! Background turn event stream consumption, driver event dispatch, and usage/quota updates.

use std::collections::HashSet;
use std::sync::Arc;

use harn_agent::{DriverError, DriverEvent, EventStream, TurnFailureKind};
use harn_protocol::{
    ApprovalRequestedEvent, ApprovalResolution, ApprovalResolvedEvent, AssistantMessagePhase,
    DriverKind, EventAppendedNotification, EventPayload, ProviderInstanceId, QuestionAskedEvent,
    ThreadId, ThreadStreamDeltaNotification, ToolCallStatus, TurnId, UsageReportedEvent,
    WorkerChangeReport, WorkerResultSummary, WorkerRunOutcome, WorkerRunWorkspace, WorkerTurnUsage,
    WorkspaceId,
};
use harn_store::{NewEvent, StoreError};

use super::{TurnEnd, TurnEventContext, TurnStep, terminal_error};
use crate::ids::now_unix_ms;
use crate::runtime::admission::TurnPermit;
use crate::runtime::mapping::{
    classify_driver_error_code, classify_turn_failure, map_durable_content_driver_event,
    map_stream_delta_driver_event, next_stream_item,
};
use crate::runtime::quotas::QuotaCommitOrder;
use crate::runtime::thread_runtime::{SessionSlot, close_session_bounded, take_slot_if_generation};
use crate::runtime::workers::{
    MAX_RESULT_SUMMARY_BYTES, summarize_worker_diff, truncate_utf8, unavailable_change_report,
};
use crate::runtime::{DaemonRuntime, PendingDecisionItem};

struct WorkerDiffTarget {
    workspace_path: std::path::PathBuf,
    base_ref: String,
}

/// Accumulates only the current assignment's committed output and usage.
pub(super) struct WorkerResult {
    diff_target: Option<WorkerDiffTarget>,
    changes: WorkerChangeReport,
    answer: Option<WorkerResultSummary>,
    final_answer: bool,
    denied_tool_count: u32,
    usage: Option<WorkerTurnUsage>,
}

impl WorkerResult {
    /// Tracks cumulative changes only for isolated assignments.
    pub(super) fn new(workspace: &WorkerRunWorkspace, path: &str) -> Self {
        let diff_target = match workspace {
            WorkerRunWorkspace::Isolated { base_ref, .. } => Some(WorkerDiffTarget {
                workspace_path: path.into(),
                base_ref: base_ref.clone(),
            }),
            _ => None,
        };
        Self {
            diff_target,
            changes: WorkerChangeReport::NotTracked,
            answer: None,
            final_answer: false,
            denied_tool_count: 0,
            usage: None,
        }
    }

    fn observe(&mut self, event: &DriverEvent) {
        match event {
            DriverEvent::AssistantMessageCompleted { text, phase, .. }
                if !text.trim().is_empty()
                    && (*phase == Some(AssistantMessagePhase::FinalAnswer)
                        || (phase.is_none() && !self.final_answer)) =>
            {
                let (text, truncated) = truncate_utf8(text, MAX_RESULT_SUMMARY_BYTES);
                self.answer = Some(WorkerResultSummary::Text { text, truncated });
                self.final_answer = phase.is_some();
            }
            DriverEvent::ToolCallCompleted { result, .. }
                if result.status == ToolCallStatus::Declined =>
            {
                self.denied_tool_count += 1;
            }
            _ => {}
        }
    }

    /// Converts final text, denied tools and committed deltas into a durable outcome.
    pub(super) fn outcome(self) -> WorkerRunOutcome {
        let summary = self.answer.unwrap_or(if self.denied_tool_count > 0 {
            WorkerResultSummary::EmptyAfterDenial {
                denied_tool_count: self.denied_tool_count,
            }
        } else {
            WorkerResultSummary::Empty
        });
        WorkerRunOutcome::Completed {
            summary,
            usage: self.usage,
            changes: self.changes,
        }
    }
}

/// Owns a submitted turn until the provider stream terminates.
pub(in crate::runtime) struct TurnStream {
    /// Collects output only for a worker assignment.
    pub(super) result: Option<WorkerResult>,
    /// Identifies the conversation receiving committed events.
    pub(in crate::runtime) thread_id: ThreadId,
    /// Routes live updates to workspace subscribers.
    pub(super) workspace_id: WorkspaceId,
    /// Attributes usage and quota changes to the selected account.
    pub(super) instance_id: ProviderInstanceId,
    /// Classifies driver failures and quota reports.
    pub(super) driver_kind: DriverKind,
    /// Releases interrupted runtimes before the next turn can resume.
    pub(super) restart_session_after_interrupt: bool,
    /// Attributes usage to the configured model.
    pub(super) model_id: Option<String>,
    /// Scopes cumulative usage baselines to this session.
    pub(super) provider_session_id: Option<String>,
    /// Guards terminal writes against later turns.
    pub(in crate::runtime) turn_id: TurnId,
    /// Allows generation-checked eviction on stream failure.
    pub(in crate::runtime) slot: SessionSlot,
    /// Prevents evicting a replacement session.
    pub(in crate::runtime) session_generation: u64,
    /// Yields provider events until terminal convergence.
    pub(super) stream: EventStream,
    /// Keeps the active count elevated throughout consumption.
    pub(super) turn_permit: TurnPermit,
}

impl DaemonRuntime {
    /// Commits provider events and schedules any successor after a successful turn.
    pub(in crate::runtime) async fn consume_turn_stream(self: Arc<Self>, turn: TurnStream) {
        let TurnStream {
            mut result,
            restart_session_after_interrupt,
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
            turn_permit,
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
            if matches!(event, DriverEvent::TurnCompleted { .. })
                && let Some(worker) = result.as_mut()
                && let Some(target) = worker.diff_target.take()
                // Non-restarting drivers still commit `TurnCompleted` after a cancel request.
                && !(restart_session_after_interrupt
                    && self
                        .threads
                        .cancel_requested(&thread_id, Some(&turn_id))
                        .await)
                && self.threads.is_streaming(&thread_id, &turn_id).await
            {
                worker.changes = match self
                    .vcs
                    .diff(
                        &target.workspace_path,
                        harn_vcs::VcsDiffScope::AgainstBase {
                            base_ref: target.base_ref,
                        },
                        harn_protocol::DiffDetail::Summary,
                    )
                    .await
                {
                    Ok(diff) => summarize_worker_diff(diff),
                    Err(error) => unavailable_change_report(&error.to_string()),
                };
            }
            let guard = self.threads.lock_thread(&thread_id).await;
            if restart_session_after_interrupt
                && let DriverEvent::TurnInterrupted { duration_ms, .. }
                | DriverEvent::TurnCompleted { duration_ms, .. }
                | DriverEvent::TurnFailed { duration_ms, .. } = &event
                && (matches!(event, DriverEvent::TurnInterrupted { .. })
                    || self
                        .threads
                        .cancel_requested(&thread_id, Some(&turn_id))
                        .await)
                && self.threads.is_streaming(&thread_id, &turn_id).await
            {
                // Keep the turn active until the provider and its worker bridge have exited.
                let session = take_slot_if_generation(&slot, session_generation).await;
                drop(guard);
                drop(stream);
                if let Some(session) = session {
                    close_session_bounded(&thread_id, session).await;
                }
                let _guard = self.threads.lock_thread(&thread_id).await;
                if self.threads.is_streaming(&thread_id, &turn_id).await {
                    self.finish_turn_locked(
                        &thread_id,
                        &workspace_id,
                        &turn_id,
                        TurnEnd::Cancelled(*duration_ms, None),
                    )
                    .await;
                }
                return;
            }
            match self
                .handle_driver_event_locked(&ctx, event, &mut result)
                .await
            {
                Ok(TurnStep::Continue) => {}
                Ok(TurnStep::CompletedCommitted) if !*shutdown_rx.borrow() => {
                    break self.schedule_next_turn_locked(&thread_id).await;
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
        if let Some(claim) = next_launch {
            self.spawn_launch(claim);
        }
        drop(turn_permit);
    }

    async fn handle_driver_event_locked(
        self: &Arc<Self>,
        ctx: &TurnEventContext<'_>,
        event: DriverEvent,
        result: &mut Option<WorkerResult>,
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
            self.append_and_broadcast_event(thread_id, workspace_id, turn_id, payload, None)
                .await?;
            if let Some(result) = result {
                result.observe(&event);
            }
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
                message,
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
                    message,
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
                    self.append_and_broadcast_event(
                        thread_id,
                        workspace_id,
                        turn_id,
                        payload,
                        None,
                    )
                    .await?;
                }
            }
            DriverEvent::UsageReported { usage, .. } => {
                self.handle_usage_reported(ctx, usage, result.as_mut())
                    .await;
            }
            DriverEvent::QuotaUpdated { snapshot } => {
                if let Err(err) = self
                    .quotas
                    .record(
                        self.store(),
                        &self.projections,
                        ctx.instance_id,
                        ctx.driver_kind,
                        snapshot,
                        QuotaCommitOrder::LiveStreamPush,
                    )
                    .await
                {
                    self.shutdown_on_store_error(err);
                }
            }
            DriverEvent::TurnCompleted { duration_ms, .. } => {
                return Ok(self
                    .finish_turn_locked(
                        thread_id,
                        workspace_id,
                        turn_id,
                        TurnEnd::Completed(duration_ms, result.take()),
                    )
                    .await);
            }
            DriverEvent::TurnInterrupted { duration_ms, .. } => {
                return Ok(self
                    .finish_turn_locked(
                        thread_id,
                        workspace_id,
                        turn_id,
                        TurnEnd::Cancelled(duration_ms, None),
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
        self: &Arc<Self>,
        ctx: &TurnEventContext<'_>,
        failure: harn_agent::TurnFailure,
    ) {
        let (code, reset_at_ms) = classify_turn_failure(&failure);
        if matches!(failure.kind, TurnFailureKind::RateLimited { .. })
            && let Err(err) = self
                .quotas
                .mark_rate_limited(
                    self.store(),
                    &self.projections,
                    ctx.instance_id,
                    ctx.driver_kind,
                    reset_at_ms,
                )
                .await
        {
            self.shutdown_on_store_error(err);
        }
        if matches!(failure.kind, TurnFailureKind::Unauthorized { .. }) {
            self.health_cache.invalidate_instance(ctx.instance_id);
        }
        let mut error = terminal_error(&code, failure.message);
        if let TurnFailureKind::Unauthorized { guidance } = failure.kind {
            error.auth_guidance = Some(guidance);
        }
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
        result: Option<&mut WorkerResult>,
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
                if let Some(result) = result {
                    let usage = result.usage.get_or_insert(WorkerTurnUsage {
                        input_tokens: 0,
                        output_tokens: 0,
                    });
                    usage.input_tokens = usage.input_tokens.saturating_add(delta.input_tokens);
                    usage.output_tokens = usage.output_tokens.saturating_add(delta.output_tokens);
                }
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
        self: &Arc<Self>,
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
            if matches!(driver_err, DriverError::RateLimited { .. })
                && let Err(err) = self
                    .quotas
                    .mark_rate_limited(
                        self.store(),
                        &self.projections,
                        ctx.instance_id,
                        ctx.driver_kind,
                        reset_at_ms,
                    )
                    .await
            {
                self.shutdown_on_store_error(err);
            }
            if matches!(
                driver_err,
                DriverError::CliNotInstalled { .. } | DriverError::Unauthenticated { .. }
            ) {
                self.health_cache.invalidate_instance(ctx.instance_id);
            }
            let mut error = terminal_error(code, driver_err.to_string());
            if let DriverError::Unauthenticated { guidance, .. } = driver_err {
                error.auth_guidance = Some(guidance);
            }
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
            TurnEnd::Cancelled(None, None)
        } else {
            TurnEnd::Failed(error)
        };
        self.finish_turn_locked(ctx.thread_id, ctx.workspace_id, ctx.turn_id, end)
            .await;
    }
}
