//! Turn submission, session acquisition, stale-session retry, and startup failure handling.

use std::path::PathBuf;
use std::sync::Arc;

use harn_agent::{
    AgentSession, DriverError, EventStream, SandboxLaunchPolicy, SessionStartSpec, TurnRequest,
    WorkerBridgeSpec,
};
use harn_ledger::UsageTotals;
use harn_protocol::{
    EventPayload, EventSeq, McpServerSpec, QueuedMessage, RpcErrorKind, RpcErrorObject, ThreadId,
    ThreadSendMessageParams, ThreadSendMessageResult, ThreadStatus, TurnId, TurnStartedEvent,
    UsageReport, UsageScope,
};
use harn_store::{
    LaunchReceipt, ProviderInstanceRecord, StoreError, ThreadRecord, WorkspaceRecord,
};

use super::scheduler::{TurnInput, UserTurnSource, WakeSubmission};
use super::{QueueMutation, TurnEnd, TurnStream, TurnTransition, terminal_error};
use crate::ids::next_turn_id;
use crate::runtime::admission::TurnPermit;
use crate::runtime::mapping::{
    classify_driver_error_code, map_driver_error, map_store_error, user_message_payload,
};
use crate::runtime::thread_runtime::{SessionSlot, close_session_bounded, take_slot_if_generation};
use crate::runtime::workers::{
    auth::BridgeIdentity, build_worker_brief_prompt, build_worker_wake_prompt, can_dispatch_workers,
};
use crate::runtime::{DaemonRuntime, queue};

/// Batch size used when scanning persisted thread events to restore a resumed session's cumulative
/// token usage baseline.
const USAGE_BASELINE_SCAN_BATCH: usize = 256;

/// Carries a durable reservation from the scheduler to its launch task.
pub(in crate::runtime) struct ClaimedTurn {
    /// Supplies the reserved conversation and provider settings.
    pub(in crate::runtime) thread: ThreadRecord,
    /// Identifies the launch generation.
    pub(in crate::runtime) turn_id: TurnId,
    /// Counts the reservation until the consumer exits.
    pub(in crate::runtime) turn_permit: TurnPermit,
    /// Preserves preflight reads, deferring wake preparation until after claim.
    pub(in crate::runtime) context: Option<Result<SendContext, RpcErrorObject>>,
    /// Determines the provider prompt and terminal ownership.
    pub(in crate::runtime) input: TurnInput,
    /// Identifies an input already committed by the reservation.
    pub(in crate::runtime) input_seq: Option<EventSeq>,
}

/// Captures the workspace, account and driver used to start a session.
pub(in crate::runtime) struct SendContext {
    isolated_home_dir: Option<PathBuf>,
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
        isolated_home_dir: context.isolated_home_dir.clone(),
        system_prompt_append: provider.system_prompt.clone(),
        existing_session_id,
        shared_mcp_servers: shared_mcp_servers.clone(),
        worker_bridge: None,
        sandbox_scope: SandboxLaunchPolicy::Direct,
    }
}

impl DaemonRuntime {
    /// Owns a direct submission through provider acceptance, even if the caller disconnects.
    pub(crate) async fn thread_send_message(
        self: &Arc<Self>,
        params: ThreadSendMessageParams,
    ) -> Result<ThreadSendMessageResult, RpcErrorObject> {
        self.run_owned(move |runtime| async move {
            runtime
                .send_message_inner(
                    params.thread_id,
                    QueuedMessage {
                        text: params.text,
                        context: params.context,
                        reasoning_effort: params.reasoning_effort,
                    },
                    params.client_request_id.map(LaunchReceipt::Direct),
                )
                .await
        })
        .await
    }

    /// Returns the canonical user sequence after the provider accepts the prompt.
    pub(crate) async fn send_message_inner(
        self: &Arc<Self>,
        thread_id: ThreadId,
        message: QueuedMessage,
        receipt: Option<LaunchReceipt>,
    ) -> Result<ThreadSendMessageResult, RpcErrorObject> {
        let guard = self.threads.lock_thread(&thread_id).await;
        let thread = self.load_thread(&thread_id).await?;
        let message =
            queue::validated_message(message.text, message.context, message.reasoning_effort)?;
        let claim = self
            .claim_thread_for_launch_locked(thread, message, UserTurnSource::Direct(receipt))
            .await?;
        drop(guard);
        // Only a successful claim owns cleanup. A rejected duplicate must never change the winner.
        let batch = match &claim.input {
            TurnInput::User {
                receipt: Some(LaunchReceipt::AnnotationBatch(batch)),
                ..
            } => Some(harn_protocol::AnnotationReconcileBatchParams {
                workspace_id: batch.workspace_id.clone(),
                client_request_id: batch.client_request_id.clone(),
                target_thread_id: thread_id,
            }),
            _ => None,
        };
        let result = self.launch_turn(claim).await;
        if result.is_err()
            && let Some(batch) = batch
        {
            self.resolve_failed_batch(batch).await;
        }
        result
    }

    /// Submits a reserved input and transfers its guard to the stream consumer.
    // A completed stream can launch its successor. Erase the recursive future at this boundary.
    pub(in crate::runtime) fn launch_turn(
        self: &Arc<Self>,
        claim: ClaimedTurn,
    ) -> harn_store::BoxFuture<'_, Result<ThreadSendMessageResult, RpcErrorObject>> {
        Box::pin(async move {
            let ClaimedTurn {
                thread,
                turn_id,
                turn_permit,
                context,
                input,
                input_seq,
            } = claim;
            let context = match context {
                Some(context) => context,
                None => self.prepare_send_context(&thread).await,
            };
            let context = match context {
                Ok(context) => context,
                Err(error) => {
                    let _guard = self.threads.lock_thread(&thread.id).await;
                    self.record_wake_locked(&thread, &turn_id, &input, WakeSubmission::Unsent)
                        .await?;
                    self.finish_turn_locked(
                        &thread.id,
                        &thread.workspace_id,
                        &turn_id,
                        TurnEnd::Failed(terminal_error("launch_failed", error.message.clone())),
                    )
                    .await;
                    return Err(error);
                }
            };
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
                            &driver_err,
                            &input,
                            WakeSubmission::Unsent,
                        )
                        .await;
                    drop(turn_permit);
                    return Err(err);
                }
            };

            if self
                .finish_launch_cancel_if_requested(&thread, &turn_id, &slot, &input)
                .await?
            {
                drop(turn_permit);
                return Err(launch_cancelled_error());
            }
            if let Some(sid) = launched.provider_session_id.as_deref() {
                self.ensure_resumed_usage_baseline(&thread, sid).await;
            }

            let user_event_seq = match self
                .persist_turn_start_events(&thread, &turn_id, &input, input_seq)
                .await
            {
                Ok(seq) => seq,
                Err(error) => {
                    let _guard = self.threads.lock_thread(&thread.id).await;
                    self.record_wake_locked(&thread, &turn_id, &input, WakeSubmission::Unsent)
                        .await?;
                    self.finish_turn_locked(
                        &thread.id,
                        &thread.workspace_id,
                        &turn_id,
                        TurnEnd::StoreError,
                    )
                    .await;
                    return Err(map_store_error(&error));
                }
            };

            let (text, effort) = match &input {
                TurnInput::User { message, .. } => {
                    (message.text.clone(), message.reasoning_effort.clone())
                }
                TurnInput::WorkerBrief {
                    brief,
                    reasoning_effort,
                    ..
                } => (
                    build_worker_brief_prompt(
                        &brief.brief,
                        &brief.paths,
                        &brief.workspace,
                        brief.write_access,
                    ),
                    reasoning_effort.clone(),
                ),
                TurnInput::WorkerWake { runs } => (build_worker_wake_prompt(runs), None),
            };
            let turn_request =
                TurnRequest::new(turn_id.clone(), text).with_reasoning_effort(effort);

            match self
                .send_turn_with_stale_session_retry(
                    &slot,
                    launched,
                    &thread,
                    &context,
                    turn_request,
                    &input,
                )
                .await
            {
                Ok(SendTurnOutcome::Started {
                    stream,
                    session_generation,
                    provider_session_id,
                }) => {
                    if matches!(input, TurnInput::WorkerWake { .. }) {
                        let _guard = self.threads.lock_thread(&thread.id).await;
                        self.record_wake_locked(
                            &thread,
                            &turn_id,
                            &input,
                            WakeSubmission::Submitted,
                        )
                        .await?;
                    }
                    self.threads
                        .start_stream(
                            Arc::clone(self),
                            TurnStream {
                                thread_id: thread.id,
                                workspace_id: thread.workspace_id,
                                instance_id: context.provider.id,
                                driver_kind: context.provider.driver_kind,
                                restart_session_after_interrupt: context
                                    .driver
                                    .instance_profile()
                                    .restart_session_after_interrupt,
                                model_id: thread.model_id,
                                turn_id: turn_id.clone(),
                                slot,
                                session_generation,
                                provider_session_id,
                                stream,
                                turn_permit,
                                result: match &input {
                                    TurnInput::WorkerBrief { brief, .. } => {
                                        Some(super::stream::WorkerResult::new(
                                            &brief.workspace,
                                            &context.workspace.path,
                                        ))
                                    }
                                    _ => None,
                                },
                            },
                        )
                        .await;
                    Ok(ThreadSendMessageResult {
                        turn_id,
                        event_seq: user_event_seq,
                    })
                }
                Ok(SendTurnOutcome::CancelledDuringLaunch) => {
                    self.finish_launch_cancel_if_requested(&thread, &turn_id, &slot, &input)
                        .await?;
                    drop(turn_permit);
                    Err(launch_cancelled_error())
                }
                Err(driver_err) => {
                    let err = self
                        .fail_turn_startup(
                            &thread,
                            provider,
                            &turn_id,
                            &driver_err,
                            &input,
                            WakeSubmission::Uncertain,
                        )
                        .await;
                    drop(turn_permit);
                    Err(err)
                }
            }
        })
    }

    /// Reserves direct or queued user input without claiming worker results.
    pub(in crate::runtime) async fn claim_thread_for_launch_locked(
        &self,
        current: ThreadRecord,
        message: QueuedMessage,
        source: UserTurnSource,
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
        let turn_permit = self.admission.try_enter_turn(&self.shutdown_tx)?;
        let (input, user_seq) = match source {
            UserTurnSource::Dequeued(queue) => {
                let payload = user_message_payload(&message, None);
                let input = TurnInput::User {
                    message,
                    receipt: None,
                };
                // Dequeue and record the prompt together so a restart cannot replay a claimed item.
                let (seq, ()) = self
                    .transition_status_with_event_and_broadcast(
                        &current.id,
                        &current.workspace_id,
                        TurnTransition {
                            expected: &current.status,
                            next: running_status,
                            turn_id: turn_id.clone(),
                            payload,
                            worker_effect: None,
                            queue: QueueMutation::Replace(queue),
                        },
                        self.threads.claim(&current.id, &turn_id, &input),
                    )
                    .await
                    .map_err(|err| map_store_error(&err))?;
                (input, Some(seq))
            }
            UserTurnSource::Direct(request) => {
                let publication = self.projections.mutation().await;
                self.store
                    .transition_thread_status(
                        request.clone(),
                        &current.id,
                        &current.status,
                        running_status.clone(),
                    )
                    .await
                    .map_err(|err| map_store_error(&err))?;
                let input = TurnInput::User {
                    message,
                    receipt: request,
                };
                self.threads.claim(&current.id, &turn_id, &input).await;
                publication
                    .publish_status_and_focus(
                        self.store(),
                        &current.id,
                        &current.workspace_id,
                        running_status,
                    )
                    .await;
                (input, None)
            }
        };
        Ok(ClaimedTurn {
            thread: current,
            turn_id,
            turn_permit,
            context: Some(Ok(context)),
            input,
            input_seq: user_seq,
        })
    }

    async fn finish_launch_cancel_if_requested(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        turn_id: &TurnId,
        slot: &SessionSlot,
        input: &TurnInput,
    ) -> Result<bool, RpcErrorObject> {
        let mut thread_guard = self.threads.lock_thread(&thread.id).await;
        let workspace_removing = self.workspaces.guards.is_removing(&thread.workspace_id);
        let cancel_requested = self
            .threads
            .cancel_requested(&thread.id, Some(turn_id))
            .await;
        if !cancel_requested && !workspace_removing {
            return Ok(false);
        }
        if workspace_removing {
            let evicted = {
                let mut guard = slot.write().await;
                guard.take().map(|record| record.session)
            };
            drop(thread_guard);
            if let Some(session) = evicted {
                close_session_bounded(&thread.id, session).await;
            }
            thread_guard = self.threads.lock_thread(&thread.id).await;
        }
        self.record_wake_locked(thread, turn_id, input, WakeSubmission::Unsent)
            .await?;
        self.finish_turn_locked(
            &thread.id,
            &thread.workspace_id,
            turn_id,
            TurnEnd::Cancelled(
                None,
                workspace_removing.then_some(harn_protocol::WorkerCancelReason::WorkspaceRemoved),
            ),
        )
        .await;
        drop(thread_guard);
        Ok(true)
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
        let workspace = self.load_workspace(&thread.workspace_id).await?;
        let provider = self.provider_record(&thread.provider_instance_id).await?;
        self.send_context(workspace, provider).await
    }

    /// Resolves the driver and project configuration before reserving child turns.
    pub(in crate::runtime) async fn send_context(
        &self,
        workspace: WorkspaceRecord,
        provider: ProviderInstanceRecord,
    ) -> Result<SendContext, RpcErrorObject> {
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
            isolated_home_dir: crate::runtime::mapping::managed_home(
                &self.account_homes,
                &provider,
            ),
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
        input: &TurnInput,
        user_seq: Option<EventSeq>,
    ) -> Result<EventSeq, StoreError> {
        let user_seq = match user_seq {
            Some(seq) => seq,
            None => {
                let TurnInput::User {
                    message,
                    receipt: request,
                } = input
                else {
                    unreachable!("worker inputs are committed during reservation")
                };
                self.append_and_broadcast_event(
                    &thread.id,
                    &thread.workspace_id,
                    turn_id,
                    user_message_payload(
                        message,
                        request.as_ref().map(|receipt| receipt.id().clone()),
                    ),
                    request.clone(),
                )
                .await?
            }
        };
        self.append_and_broadcast_event(
            &thread.id,
            &thread.workspace_id,
            turn_id,
            EventPayload::TurnStarted(TurnStartedEvent {
                turn_id: turn_id.clone(),
            }),
            None,
        )
        .await?;
        Ok(user_seq)
    }

    async fn ensure_live_session(
        self: &Arc<Self>,
        slot: &SessionSlot,
        thread: &ThreadRecord,
        context: &SendContext,
    ) -> Result<LaunchedSession, DriverError> {
        {
            let mut guard = slot.write().await;
            if let Some(record) = guard.as_ref() {
                let existing_sid = record
                    .session
                    .provider_session_id()
                    .map(str::to_owned)
                    .or_else(|| thread.provider_session_id.clone());
                if record.applied_system_prompt != context.provider.system_prompt {
                    let retired = guard.take().expect("occupied slot is exclusively locked");
                    drop(guard);
                    close_session_bounded(&thread.id, retired.session).await;
                    return self
                        .launch_session(slot, thread, context, existing_sid)
                        .await;
                }
                return Ok(LaunchedSession {
                    reused_existing: true,
                    generation: record.generation,
                    provider_session_id: existing_sid,
                });
            }
        }

        self.launch_session(slot, thread, context, thread.provider_session_id.clone())
            .await
    }

    async fn launch_session(
        &self,
        slot: &SessionSlot,
        thread: &ThreadRecord,
        context: &SendContext,
        previous_sid: Option<String>,
    ) -> Result<LaunchedSession, DriverError> {
        let generation = self.threads.allocate_session_generation();
        let mut spec = build_session_start_spec(thread, context, previous_sid.clone());
        let bridge = if let Some(socket) = &self.worker_bridge_socket
            && can_dispatch_workers(thread.role)
        {
            let driver_error = |e: std::io::Error| DriverError::Runtime {
                message: format!("worker bridge startup failed: {e}"),
            };
            let command = std::env::current_exe().map_err(driver_error)?;
            // The provider launches MCP servers from the workspace directory.
            let socket = std::path::absolute(socket).map_err(driver_error)?;
            let socket = socket.to_str().ok_or_else(|| DriverError::Runtime {
                message: "worker bridge socket must be UTF-8".into(),
            })?;
            let (bootstrap_token, lease) = self
                .threads
                .worker_auth
                .reserve(BridgeIdentity {
                    parent_thread_id: thread.id.clone(),
                    session_generation: generation,
                })
                .map_err(driver_error)?;
            spec.worker_bridge = Some(WorkerBridgeSpec {
                command,
                args: vec![
                    "mcp-worker-bridge".into(),
                    "--socket".into(),
                    socket.into(),
                    "--thread-id".into(),
                    thread.id.to_string(),
                ],
                bootstrap_token,
            });
            Some(lease)
        } else {
            None
        };
        let session = self
            .start_session_unless_shutdown(context.driver.as_ref(), spec)
            .await?;
        let new_sid = session.provider_session_id().map(str::to_owned);
        self.persist_provider_session_id(&thread.id, previous_sid.as_deref(), new_sid.as_deref())
            .await;

        if *self.shutdown_tx.borrow() {
            close_session_bounded(&thread.id, session).await;
            return Err(DriverError::SessionClosed);
        }

        self.threads
            .install_session(
                &self.projections,
                slot,
                thread,
                generation,
                session,
                bridge,
                context.provider.system_prompt.clone(),
            )
            .await;
        Ok(LaunchedSession {
            reused_existing: false,
            generation,
            provider_session_id: new_sid.or(previous_sid),
        })
    }

    /// Starts an agent session while aborting promptly on daemon shutdown, so neither initial
    /// launch nor stale-session replacement can stall teardown or submit prompts after shutdown.
    async fn start_session_unless_shutdown(
        &self,
        driver: &dyn harn_agent::AgentDriver,
        spec: SessionStartSpec,
    ) -> Result<Box<dyn AgentSession>, DriverError> {
        let mut shutdown_rx = self.shutdown_tx.subscribe();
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
        let mut shutdown_rx = self.shutdown_tx.subscribe();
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
        input: &TurnInput,
    ) -> Result<SendTurnOutcome, DriverError> {
        if self
            .threads
            .cancel_requested(&thread.id, Some(&request.turn_id))
            .await
        {
            return Ok(SendTurnOutcome::CancelledDuringLaunch);
        }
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
                if !matches!(
                    input,
                    TurnInput::WorkerWake { .. }
                        | TurnInput::User {
                            receipt: Some(LaunchReceipt::AnnotationBatch(_)),
                            ..
                        }
                ) && launched.reused_existing
                    && !*self.shutdown_tx.borrow() =>
            {
                // Idle cached session exited between turns; start a fresh session resuming the
                // persisted provider session ID and retry once.
                if let Some(old_session) = take_slot_if_generation(slot, launched.generation).await
                {
                    close_session_bounded(&thread.id, old_session).await;
                }
                let fresh = self
                    .launch_session(slot, thread, context, launched.provider_session_id)
                    .await?;
                let fresh_generation = fresh.generation;
                // If shutdown, cancel, or workspace removal arrived while replacing the stale
                // session, avoid submitting the prompt to the new session.
                if *self.shutdown_tx.borrow() {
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
                        provider_session_id: fresh.provider_session_id,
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
            // The live provider reset its counters even if saving the new ID failed.
            if previous_sid.is_some() {
                self.usage_ledger
                    .lock()
                    .expect("usage ledger mutex poisoned")
                    .reset_thread_cumulative_baseline(thread_id);
            }
        }
    }

    async fn fail_turn_startup(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        provider: &ProviderInstanceRecord,
        turn_id: &TurnId,
        driver_err: &DriverError,
        input: &TurnInput,
        state: WakeSubmission,
    ) -> RpcErrorObject {
        let _thread_guard = self.threads.lock_thread(&thread.id).await;
        if let Err(error) = self.record_wake_locked(thread, turn_id, input, state).await {
            return error;
        }
        let (error_code, reset_at_ms) = classify_driver_error_code(driver_err);
        if matches!(driver_err, DriverError::RateLimited { .. })
            && let Err(err) = self
                .quotas
                .mark_rate_limited(
                    self.store(),
                    &self.projections,
                    &provider.id,
                    provider.driver_kind,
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
            self.health_cache.invalidate_instance(&provider.id);
        }
        let install_hint = match driver_err {
            DriverError::CliNotInstalled { install_hint, .. } => install_hint.clone(),

            _ => None,
        };
        let mut error = terminal_error(error_code, driver_err.to_string());
        error.reset_at_ms = reset_at_ms;
        error.install_hint = install_hint;
        if let DriverError::Unauthenticated { guidance, .. } = driver_err {
            error.auth_guidance = Some(guidance.clone());
        }
        self.finish_turn_locked(
            &thread.id,
            &thread.workspace_id,
            turn_id,
            TurnEnd::Failed(error),
        )
        .await;
        map_driver_error(driver_err)
    }
}
