//! Turn submission, session acquisition, stale-session retry, and startup failure handling.

use std::path::PathBuf;
use std::sync::Arc;

use harn_agent::{
    AgentSession, DriverError, EventStream, SandboxLaunchPolicy, SessionStartSpec, TurnRequest,
};
use harn_ledger::UsageTotals;
use harn_protocol::{
    ErrorEvent, EventPayload, EventSeq, McpServerSpec, QueuedMessage, RpcErrorKind, RpcErrorObject,
    ThreadId, ThreadQueue, ThreadSendMessageParams, ThreadSendMessageResult, ThreadStatus, TurnId,
    TurnStartedEvent, UsageReport, UsageScope,
};
use harn_store::{ProviderInstanceRecord, Store, ThreadRecord, WorkspaceRecord};

use super::{QueueMutation, TurnStream, TurnTransition};
use crate::ids::next_turn_id;
use crate::runtime::mapping::{
    classify_driver_error_code, map_driver_error, map_store_error, user_message_payload,
};
use crate::runtime::thread_runtime::{
    ActiveTurnCountGuard, SessionSlot, close_session_bounded, take_slot_if_generation,
};
use crate::runtime::{DaemonRuntime, queue};

/// Batch size used when scanning persisted thread events to restore a resumed session's cumulative
/// token usage baseline.
const USAGE_BASELINE_SCAN_BATCH: usize = 256;

pub(in crate::runtime) struct ClaimedTurn {
    thread: ThreadRecord,
    pub(super) turn_id: TurnId,
    running_status: ThreadStatus,
    turn_guard: ActiveTurnCountGuard,
    context: SendContext,
    message: QueuedMessage,
    user_seq: Option<EventSeq>,
}

struct SendContext {
    workspace: WorkspaceRecord,
    provider: ProviderInstanceRecord,
    driver: Arc<dyn harn_agent::AgentDriver>,
    shared_mcp_servers: Vec<McpServerSpec>,
}

fn launch_cancelled_error() -> RpcErrorObject {
    RpcErrorObject::from_kind(
        RpcErrorKind::InvalidStateTransition,
        "turn cancelled while starting",
    )
}

struct LaunchedSession {
    reused_existing: bool,
    generation: u64,
    provider_session_id: Option<String>,
}

enum SendTurnOutcome {
    Started {
        stream: EventStream,
        session_generation: u64,
        provider_session_id: Option<String>,
    },
    CancelledDuringLaunch,
}

fn build_session_start_spec(
    thread: &ThreadRecord,
    context: &SendContext,
    existing_session_id: Option<String>,
) -> SessionStartSpec {
    let SendContext {
        workspace,
        provider,
        shared_mcp_servers,
        ..
    } = context;
    SessionStartSpec {
        thread_id: thread.id.clone(),
        workspace_path: PathBuf::from(&workspace.path),
        model_id: thread.model_id.clone(),
        permission_mode: thread.permission_mode.clone(),
        isolated_home_dir: provider.isolated_home_dir.as_deref().map(PathBuf::from),
        system_prompt_append: provider.system_prompt_append.clone(),
        existing_session_id,
        shared_mcp_servers: shared_mcp_servers.clone(),
        sandbox_scope: SandboxLaunchPolicy::Direct,
    }
}

impl DaemonRuntime {
    pub(crate) async fn thread_send_message(
        self: &Arc<Self>,
        params: ThreadSendMessageParams,
    ) -> Result<ThreadSendMessageResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move { runtime.send_message_inner(params).await })
            .await
    }

    pub(crate) async fn send_message_inner(
        self: &Arc<Self>,
        params: ThreadSendMessageParams,
    ) -> Result<ThreadSendMessageResult, RpcErrorObject> {
        let guard = self.threads.lock_thread(&params.thread_id).await;
        let thread = self.load_thread(&params.thread_id).await?;
        let message =
            queue::validated_message(params.text, params.context, params.reasoning_effort)?;
        let claim = self
            .claim_thread_for_launch_locked(thread, message, None)
            .await?;
        drop(guard);
        self.launch_turn(claim).await
    }

    // A completed stream can launch its successor. Erase the recursive future at this boundary.
    pub(in crate::runtime) fn launch_turn(
        self: &Arc<Self>,
        claim: ClaimedTurn,
    ) -> harn_store::BoxFuture<'_, Result<ThreadSendMessageResult, RpcErrorObject>> {
        Box::pin(async move {
            let ClaimedTurn {
                thread,
                turn_id,
                running_status,
                turn_guard,
                context,
                message,
                user_seq,
            } = claim;
            let provider = &context.provider;
            let slot = self.threads.session_slot(&thread.id).await;
            let launched = match self.ensure_live_session(&slot, &thread, &context).await {
                Ok(info) => info,
                Err(driver_err) => {
                    let err = self
                        .fail_turn_startup(
                            &thread,
                            provider,
                            &turn_id,
                            &running_status,
                            &driver_err,
                        )
                        .await;
                    drop(turn_guard);
                    return Err(err);
                }
            };

            if self
                .finish_launch_cancel_if_requested(&thread, &turn_id, &slot)
                .await
            {
                drop(turn_guard);
                return Err(launch_cancelled_error());
            }
            if let Some(sid) = launched.provider_session_id.as_deref() {
                self.ensure_resumed_usage_baseline(&thread, sid).await;
            }

            let user_event_seq = match self
                .persist_turn_start_events(&thread, &turn_id, &running_status, &message, user_seq)
                .await
            {
                Ok(seq) => seq,
                Err(rpc_err) => {
                    drop(turn_guard);
                    return Err(rpc_err);
                }
            };

            let turn_request = TurnRequest::new(turn_id.clone(), message.text)
                .with_reasoning_effort(message.reasoning_effort);

            match self
                .send_turn_with_stale_session_retry(
                    &slot,
                    launched,
                    &thread,
                    &context,
                    turn_request,
                )
                .await
            {
                Ok(SendTurnOutcome::Started {
                    stream,
                    session_generation,
                    provider_session_id,
                }) => {
                    self.threads
                        .start_stream(
                            Arc::clone(self),
                            TurnStream {
                                thread_id: thread.id,
                                workspace_id: thread.workspace_id,
                                instance_id: context.provider.id,
                                driver_kind: context.provider.driver_kind,
                                model_id: thread.model_id,
                                turn_id: turn_id.clone(),
                                slot,
                                session_generation,
                                provider_session_id,
                                stream,
                                turn_guard,
                            },
                        )
                        .await;
                    Ok(ThreadSendMessageResult {
                        turn_id,
                        event_seq: user_event_seq,
                    })
                }
                Ok(SendTurnOutcome::CancelledDuringLaunch) => {
                    self.finish_launch_cancel_if_requested(&thread, &turn_id, &slot)
                        .await;
                    drop(turn_guard);
                    Err(launch_cancelled_error())
                }
                Err(driver_err) => {
                    let err = self
                        .fail_turn_startup(
                            &thread,
                            provider,
                            &turn_id,
                            &running_status,
                            &driver_err,
                        )
                        .await;
                    drop(turn_guard);
                    Err(err)
                }
            }
        })
    }

    pub(in crate::runtime) async fn claim_thread_for_launch_locked(
        &self,
        current: ThreadRecord,
        message: QueuedMessage,
        queue: Option<ThreadQueue>,
    ) -> Result<ClaimedTurn, RpcErrorObject> {
        self.workspaces
            .guards
            .ensure_not_removing(&current.workspace_id)?;
        if !current.status.is_launchable() {
            return Err(RpcErrorObject::from_kind(
                RpcErrorKind::InvalidStateTransition,
                format!(
                    "cannot send message while thread {} is in state {:?}",
                    current.id, current.status
                ),
            ));
        }

        let context = self.prepare_send_context(&current).await?;
        let turn_id = next_turn_id();
        let running_status = ThreadStatus::Running {
            turn_id: turn_id.clone(),
        };
        let user_seq = if let Some(queue) = queue {
            // Dequeue and record the prompt together so a restart cannot replay a claimed item.
            Some(
                self.transition_status_with_event_and_broadcast(
                    &current.id,
                    &current.workspace_id,
                    TurnTransition {
                        expected: &current.status,
                        next: running_status.clone(),
                        turn_id: turn_id.clone(),
                        payload: user_message_payload(&message),
                        queue: QueueMutation::Replace(queue),
                    },
                )
                .await
                .map_err(|err| map_store_error(&err))?,
            )
        } else {
            let publication = self.projections.mutation().await;
            self.store
                .transition_thread_status(&current.id, &current.status, running_status.clone())
                .await
                .map_err(|err| map_store_error(&err))?;
            publication
                .publish_status_and_focus(
                    self.store(),
                    &current.id,
                    &current.workspace_id,
                    running_status.clone(),
                )
                .await;
            None
        };
        let turn_guard = self.threads.claim(&current.id, &turn_id).await;
        Ok(ClaimedTurn {
            thread: current,
            turn_id,
            running_status,
            turn_guard,
            context,
            message,
            user_seq,
        })
    }

    async fn finish_launch_cancel_if_requested(
        &self,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        slot: &SessionSlot,
    ) -> bool {
        let _thread_guard = self.threads.lock_thread(&thread.id).await;
        let workspace_removing = self.workspaces.guards.is_removing(&thread.workspace_id);
        let cancel_requested = self
            .threads
            .cancel_requested(&thread.id, Some(turn_id))
            .await;
        if !cancel_requested && !workspace_removing {
            return false;
        }
        if workspace_removing {
            let evicted = {
                let mut guard = slot.write().await;
                guard.take().map(|record| record.session)
            };
            if let Some(session) = evicted {
                close_session_bounded(&thread.id, session).await;
            }
        }
        let _ = self
            .converge_turn_cancelled_locked(&thread.id, &thread.workspace_id, turn_id, None)
            .await;
        true
    }

    async fn ensure_resumed_usage_baseline(
        &self,
        thread: &ThreadRecord,
        provider_session_id: &str,
    ) {
        let already_initialized = {
            let ledger = self
                .usage_ledger
                .lock()
                .expect("usage ledger mutex poisoned");
            ledger.has_thread(&thread.id)
        };
        if already_initialized || thread.provider_session_id.as_deref() != Some(provider_session_id)
        {
            return;
        }

        let mut cursor: Option<EventSeq> = None;
        let mut seeded_from_events = false;
        let mut historical_reports: Vec<UsageReport> = Vec::new();
        loop {
            let Ok(batch) = self
                .store
                .list_thread_events(&thread.id, cursor, USAGE_BASELINE_SCAN_BATCH)
                .await
            else {
                break;
            };
            let count = batch.len();
            for row in batch {
                cursor = Some(row.seq);
                let EventPayload::UsageReported(usage_ev) = row.payload else {
                    continue;
                };
                if let Some(event_sid) = usage_ev.provider_session_id.as_deref()
                    && event_sid != provider_session_id
                {
                    continue;
                }
                if usage_ev.usage.scope == UsageScope::Cumulative {
                    historical_reports.push(usage_ev.usage);
                    seeded_from_events = true;
                }
            }
            if count < USAGE_BASELINE_SCAN_BATCH {
                break;
            }
        }

        let mut ledger = self
            .usage_ledger
            .lock()
            .expect("usage ledger mutex poisoned");
        if ledger.has_thread(&thread.id) {
            return;
        }
        if seeded_from_events {
            for report in &historical_reports {
                ledger.seed_thread_cumulative_report(&thread.id, report);
            }
        } else if thread.total_input_tokens > 0 || thread.total_output_tokens > 0 {
            let input_tokens = thread.total_input_tokens;
            let output_tokens = thread.total_output_tokens;
            ledger.seed_thread_cumulative_baseline(
                &thread.id,
                UsageTotals {
                    input_tokens,
                    output_tokens,
                    total_tokens: input_tokens.saturating_add(output_tokens),
                    ..UsageTotals::default()
                },
            );
        }
    }

    async fn prepare_send_context(
        &self,
        thread: &ThreadRecord,
    ) -> Result<SendContext, RpcErrorObject> {
        let workspace = self
            .store
            .get_workspace(&thread.workspace_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!("workspace not found: {}", thread.workspace_id),
                )
            })?;

        let provider = self
            .store
            .get_provider_instance(&thread.provider_instance_id)
            .await
            .map_err(|err| map_store_error(&err))?
            .ok_or_else(|| {
                RpcErrorObject::from_kind(
                    RpcErrorKind::NotFound,
                    format!(
                        "provider_instance not found: {}",
                        thread.provider_instance_id
                    ),
                )
            })?;

        let driver = self.drivers.get(provider.driver_kind).ok_or_else(|| {
            RpcErrorObject::from_kind(
                RpcErrorKind::DriverUnavailable { install_hint: None },
                format!(
                    "agent driver `{}` is not registered in harnd",
                    provider.driver_kind
                ),
            )
        })?;

        let shared_mcp_servers = self.load_project_mcp_servers(&workspace.project_id).await;
        Ok(SendContext {
            workspace,
            provider,
            driver,
            shared_mcp_servers,
        })
    }

    async fn persist_turn_start_events(
        &self,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        running_status: &ThreadStatus,
        message: &QueuedMessage,
        user_seq: Option<EventSeq>,
    ) -> Result<EventSeq, RpcErrorObject> {
        let user_seq = if let Some(seq) = user_seq {
            seq
        } else {
            match self
                .append_and_broadcast_event(
                    &thread.id,
                    &thread.workspace_id,
                    Some(turn_id.clone()),
                    user_message_payload(message),
                )
                .await
            {
                Ok(seq) => seq,
                Err(store_err) => {
                    let _thread_guard = self.threads.lock_thread(&thread.id).await;
                    self.threads.cleanup_active_turn(&thread.id, turn_id).await;
                    let _ = self
                        .transition_to_error_and_broadcast(
                            &thread.id,
                            &thread.workspace_id,
                            running_status,
                            "store_error",
                            &store_err.to_string(),
                        )
                        .await;
                    return Err(map_store_error(&store_err));
                }
            }
        };

        if let Err(store_err) = self
            .append_and_broadcast_event(
                &thread.id,
                &thread.workspace_id,
                Some(turn_id.clone()),
                EventPayload::TurnStarted(TurnStartedEvent {
                    turn_id: turn_id.clone(),
                }),
            )
            .await
        {
            let _thread_guard = self.threads.lock_thread(&thread.id).await;
            self.threads.cleanup_active_turn(&thread.id, turn_id).await;
            let _ = self
                .transition_to_error_and_broadcast(
                    &thread.id,
                    &thread.workspace_id,
                    running_status,
                    "store_error",
                    &store_err.to_string(),
                )
                .await;
            return Err(map_store_error(&store_err));
        }

        Ok(user_seq)
    }

    async fn ensure_live_session(
        self: &Arc<Self>,
        slot: &SessionSlot,
        thread: &ThreadRecord,
        context: &SendContext,
    ) -> Result<LaunchedSession, DriverError> {
        {
            let guard = slot.read().await;
            if let Some(record) = guard.as_ref() {
                let existing_sid = record
                    .session
                    .provider_session_id()
                    .map(str::to_owned)
                    .or_else(|| thread.provider_session_id.clone());
                return Ok(LaunchedSession {
                    reused_existing: true,
                    generation: record.generation,
                    provider_session_id: existing_sid,
                });
            }
        }

        let spec = build_session_start_spec(thread, context, thread.provider_session_id.clone());
        let session = self
            .start_session_unless_shutdown(context.driver.as_ref(), spec)
            .await?;
        let new_sid = session.provider_session_id().map(str::to_owned);
        self.persist_provider_session_id(
            &thread.id,
            thread.provider_session_id.as_deref(),
            new_sid.as_deref(),
        )
        .await;

        if *self.shutdown_rx.borrow() {
            close_session_bounded(&thread.id, session).await;
            return Err(DriverError::SessionClosed);
        }

        let generation = self
            .threads
            .install_session(&self.projections, slot, thread, session)
            .await;
        Ok(LaunchedSession {
            reused_existing: false,
            generation,
            provider_session_id: new_sid.or_else(|| thread.provider_session_id.clone()),
        })
    }

    /// Starts an agent session while aborting promptly on daemon shutdown, so neither initial
    /// launch nor stale-session replacement can stall teardown or submit prompts after shutdown.
    async fn start_session_unless_shutdown(
        &self,
        driver: &dyn harn_agent::AgentDriver,
        spec: SessionStartSpec,
    ) -> Result<Box<dyn AgentSession>, DriverError> {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return Err(DriverError::SessionClosed);
        }
        tokio::select! {
            res = driver.start_session(spec) => res,
            _ = shutdown_rx.changed() => Err(DriverError::SessionClosed),
        }
    }

    /// Sends a turn on `slot` while watching `shutdown_rx` so a stalled driver RPC releases the
    /// session slot write lock immediately when daemon shutdown begins.
    async fn send_turn_in_slot_unless_shutdown(
        &self,
        slot: &SessionSlot,
        expected_generation: u64,
        request: TurnRequest,
    ) -> Result<EventStream, DriverError> {
        let mut shutdown_rx = self.shutdown_rx.clone();
        if *shutdown_rx.borrow() {
            return Err(DriverError::SessionClosed);
        }
        let mut guard = tokio::select! {
            guard = slot.write() => guard,
            _ = shutdown_rx.changed() => return Err(DriverError::SessionClosed),
        };
        if *shutdown_rx.borrow() {
            return Err(DriverError::SessionClosed);
        }
        match guard.as_mut() {
            Some(record) if record.generation == expected_generation => {
                tokio::select! {
                    res = record.session.send_turn(request) => res,
                    _ = shutdown_rx.changed() => Err(DriverError::SessionClosed),
                }
            }
            _ => Err(DriverError::SessionClosed),
        }
    }

    async fn send_turn_with_stale_session_retry(
        self: &Arc<Self>,
        slot: &SessionSlot,
        launched: LaunchedSession,
        thread: &ThreadRecord,
        context: &SendContext,
        request: TurnRequest,
    ) -> Result<SendTurnOutcome, DriverError> {
        let first_attempt = self
            .send_turn_in_slot_unless_shutdown(slot, launched.generation, request.clone())
            .await;

        match first_attempt {
            Ok(stream) => Ok(SendTurnOutcome::Started {
                stream,
                session_generation: launched.generation,
                provider_session_id: launched.provider_session_id,
            }),
            Err(DriverError::SessionClosed)
                if launched.reused_existing && !*self.shutdown_rx.borrow() =>
            {
                // Idle cached session exited between turns; start a fresh session resuming the
                // persisted provider session ID and retry once.
                if let Some(old_session) = take_slot_if_generation(slot, launched.generation).await
                {
                    close_session_bounded(&thread.id, old_session).await;
                }
                let spec =
                    build_session_start_spec(thread, context, launched.provider_session_id.clone());
                let fresh_session = self
                    .start_session_unless_shutdown(context.driver.as_ref(), spec)
                    .await?;
                let fresh_sid = fresh_session.provider_session_id().map(str::to_owned);
                self.persist_provider_session_id(
                    &thread.id,
                    launched.provider_session_id.as_deref(),
                    fresh_sid.as_deref(),
                )
                .await;
                if *self.shutdown_rx.borrow() {
                    close_session_bounded(&thread.id, fresh_session).await;
                    return Err(DriverError::SessionClosed);
                }
                let fresh_generation = self
                    .threads
                    .install_session(&self.projections, slot, thread, fresh_session)
                    .await;

                // If shutdown, cancel, or workspace removal arrived while replacing the stale
                // session, avoid submitting the prompt to the new session.
                if *self.shutdown_rx.borrow() {
                    if let Some(old) = take_slot_if_generation(slot, fresh_generation).await {
                        close_session_bounded(&thread.id, old).await;
                    }
                    return Err(DriverError::SessionClosed);
                }
                let cancel_requested = self.workspaces.guards.is_removing(&thread.workspace_id)
                    || self
                        .threads
                        .cancel_requested(&thread.id, Some(&request.turn_id))
                        .await;
                if cancel_requested {
                    return Ok(SendTurnOutcome::CancelledDuringLaunch);
                }

                let second_attempt = self
                    .send_turn_in_slot_unless_shutdown(slot, fresh_generation, request)
                    .await;
                match second_attempt {
                    Ok(stream) => Ok(SendTurnOutcome::Started {
                        stream,
                        session_generation: fresh_generation,
                        provider_session_id: fresh_sid.or(launched.provider_session_id),
                    }),
                    Err(err) => {
                        if matches!(err, DriverError::SessionClosed)
                            && let Some(old) = take_slot_if_generation(slot, fresh_generation).await
                        {
                            close_session_bounded(&thread.id, old).await;
                        }
                        Err(err)
                    }
                }
            }
            Err(err) => {
                if matches!(err, DriverError::SessionClosed)
                    && let Some(old) = take_slot_if_generation(slot, launched.generation).await
                {
                    close_session_bounded(&thread.id, old).await;
                }
                Err(err)
            }
        }
    }

    async fn persist_provider_session_id(
        &self,
        thread_id: &ThreadId,
        previous_sid: Option<&str>,
        new_sid: Option<&str>,
    ) {
        let Some(sid) = new_sid.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        if previous_sid != Some(sid) {
            if previous_sid.is_some() {
                let mut ledger = self
                    .usage_ledger
                    .lock()
                    .expect("usage ledger mutex poisoned");
                ledger.reset_thread_cumulative_baseline(thread_id);
            }
            if let Err(err) = self
                .store
                .update_thread_provider_session(thread_id, sid)
                .await
            {
                tracing::warn!(
                    thread_id = %thread_id,
                    error = %err,
                    "failed to persist provider_session_id"
                );
            }
        }
    }

    async fn fail_turn_startup(
        &self,
        thread: &ThreadRecord,
        provider: &ProviderInstanceRecord,
        turn_id: &TurnId,
        running_status: &ThreadStatus,
        driver_err: &DriverError,
    ) -> RpcErrorObject {
        let _thread_guard = self.threads.lock_thread(&thread.id).await;
        let (error_code, reset_at_ms) = classify_driver_error_code(driver_err);
        if matches!(driver_err, DriverError::RateLimited { .. }) {
            self.quotas
                .mark_rate_limited(
                    &self.projections,
                    &provider.id,
                    provider.driver_kind,
                    reset_at_ms,
                )
                .await;
        }
        if matches!(
            driver_err,
            DriverError::CliNotInstalled { .. } | DriverError::Unauthenticated { .. }
        ) {
            self.health_cache.invalidate_instance(&provider.id);
        }
        let install_hint = match driver_err {
            DriverError::CliNotInstalled { install_hint, .. } => install_hint.clone(),
            DriverError::Unauthenticated { login_hint, .. } => login_hint.clone(),
            _ => None,
        };
        let message = driver_err.to_string();
        self.threads.cleanup_active_turn(&thread.id, turn_id).await;
        let _ = self
            .transition_status_with_event_and_broadcast(
                &thread.id,
                &thread.workspace_id,
                TurnTransition {
                    expected: running_status,
                    next: ThreadStatus::Error {
                        code: error_code.to_owned(),
                        message: message.clone(),
                    },
                    turn_id: turn_id.clone(),
                    payload: EventPayload::Error(ErrorEvent {
                        code: error_code.to_owned(),
                        message,
                        transient: false,
                        additional_details: None,
                        reset_at_ms,
                        limit_mb: None,
                        install_hint,
                    }),
                    queue: QueueMutation::Pause,
                },
            )
            .await;
        map_driver_error(driver_err)
    }
}
