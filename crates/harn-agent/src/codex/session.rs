//! Live `codex app-server --stdio` session handle backed by a single-task async I/O actor.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use harn_protocol::{ApprovalDecision, ApprovalId, TurnId};
use tokio::io::BufReader;
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};

use crate::codex::config::SecretRedactor;
use crate::codex::frame::{
    CodexInboundFrame, CodexOutboundFrame, CodexWireId, decode_inbound_line,
};
#[cfg(unix)]
use crate::codex::io::await_leader_exit_unreaped;
use crate::codex::io::{ProcessGroupChild, write_outbound_frame_with_timeout};
use crate::codex::permission::CodexPermissionMode;
use crate::codex::protocol::{
    CodexTurnStartParams, build_turn_interrupt_request, build_turn_start_request,
};
use crate::codex::translator::CodexTranslator;
use crate::driver::{AgentSession, BoxFuture, EventStream, TurnRequest};
use crate::error::DriverError;
use crate::event::DriverEvent;
use crate::io::{BoundedLineReader, LineReadError, StderrDrainer, format_exit_diagnostic};

/// Capacity of the command channel from [`CodexSession`] handles to the I/O actor.
const COMMAND_CHANNEL_CAPACITY: usize = 32;

/// Capacity of each turn's [`EventStream`] channel.
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Soft bound on in-actor queued events before pausing stdout reads to apply backpressure.
const MAX_BUFFERED_EVENTS: usize = 1024;

/// Bounded stream wrapper over a `tokio::sync::mpsc::Receiver` implementing [`Stream`].
struct ChannelEventStream {
    rx: mpsc::Receiver<Result<DriverEvent, DriverError>>,
}

impl Stream for ChannelEventStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

enum ActorCommand {
    SendTurn {
        turn_id: TurnId,
        prompt: String,
        effort: Option<String>,
        summary: Option<String>,
        reply: oneshot::Sender<Result<EventStream, DriverError>>,
    },
    ResolveApproval {
        approval_id: ApprovalId,
        decision: ApprovalDecision,
        reply: oneshot::Sender<Result<(), DriverError>>,
    },
    RespondUserInput {
        approval_id: ApprovalId,
        answers: BTreeMap<String, Vec<String>>,
        reply: oneshot::Sender<Result<(), DriverError>>,
    },
    CancelTurn {
        turn_id: TurnId,
        reply: oneshot::Sender<Result<(), DriverError>>,
    },
    Close {
        reply: oneshot::Sender<Result<(), DriverError>>,
    },
}

enum CommandOutcome {
    Continue,
    Close(oneshot::Sender<Result<(), DriverError>>),
    Terminate,
}

enum WriteResult {
    Ok,
    Aborted,
    Failed(DriverError),
}

struct ActiveTurn {
    turn_id: TurnId,
    start_request_id: CodexWireId,
    start_reply: Option<oneshot::Sender<Result<EventStream, DriverError>>>,
    pending_event_rx: Option<mpsc::Receiver<Result<DriverEvent, DriverError>>>,
    event_tx: Option<mpsc::Sender<Result<DriverEvent, DriverError>>>,
    outbound_events: VecDeque<Result<DriverEvent, DriverError>>,
    terminal_queued: bool,
}

impl ActiveTurn {
    fn deliver_start_ok(&mut self) {
        if let (Some(reply), Some(rx)) = (self.start_reply.take(), self.pending_event_rx.take()) {
            let stream: EventStream = Box::pin(ChannelEventStream { rx });
            let _ = reply.send(Ok(stream));
        }
    }

    fn deliver_start_err(&mut self, err: DriverError) {
        if let Some(reply) = self.start_reply.take() {
            let _ = reply.send(Err(err));
        }
        self.pending_event_rx = None;
        self.event_tx = None;
        self.outbound_events.clear();
    }

    fn ready_to_pump_events(&self) -> bool {
        self.start_reply.is_none() && self.event_tx.is_some() && !self.outbound_events.is_empty()
    }

    fn is_finished(&self) -> bool {
        self.terminal_queued
            && self.start_reply.is_none()
            && (self.outbound_events.is_empty() || self.event_tx.is_none())
    }
}

pub(crate) struct SessionRuntimeParts {
    pub(crate) child: ProcessGroupChild,
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: BoundedLineReader<BufReader<ChildStdout>>,
    pub(crate) stderr: StderrDrainer,
    pub(crate) translator: CodexTranslator,
    pub(crate) next_client_id: i64,
    pub(crate) shutdown_timeout: Duration,
    pub(crate) write_timeout: Duration,
    pub(crate) redactor: SecretRedactor,
}

/// Live `codex app-server --stdio` session handle implementing [`AgentSession`].
///
/// Communicates with a single-task async I/O actor that exclusively owns the child process pipes
/// and [`CodexTranslator`]. `Drop` is strictly non-blocking and infallible; call
/// [`AgentSession::close`] for graceful stdin-EOF teardown.
pub struct CodexSession {
    provider_session_id: String,
    effective_approval_policy: Option<String>,
    effective_sandbox_type: Option<String>,
    approvals_reviewer: Option<String>,
    reported_permission_mode: Option<CodexPermissionMode>,
    hydrated_turn_count: usize,
    cmd_tx: mpsc::Sender<ActorCommand>,
    abort_tx: Option<oneshot::Sender<()>>,
}

impl CodexSession {
    pub(crate) fn spawn_from_parts(parts: SessionRuntimeParts) -> Result<Self, DriverError> {
        let provider_session_id = parts
            .translator
            .provider_thread_id()
            .ok_or_else(|| {
                DriverError::protocol("codex session missing provider thread id after handshake")
            })?
            .to_owned();
        let effective_approval_policy = parts
            .translator
            .effective_approval_policy()
            .map(str::to_owned);
        let effective_sandbox_type = parts.translator.effective_sandbox_type().map(str::to_owned);
        let approvals_reviewer = parts.translator.approvals_reviewer().map(str::to_owned);
        let reported_permission_mode = parts.translator.reported_permission_mode();
        let hydrated_turn_count = parts.translator.hydrated_turn_count();

        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (abort_tx, abort_rx) = oneshot::channel();

        #[cfg(unix)]
        let sigchld = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child()) {
            Ok(sig) => Some(sig),
            Err(err) => {
                tracing::debug!(error = %err, "failed to register SIGCHLD listener for codex session");
                None
            }
        };

        let actor = CodexSessionActor {
            child: parts.child,
            #[cfg(unix)]
            sigchld,
            leader_exit_observed: false,
            stdin: Some(parts.stdin),
            stdout: parts.stdout,
            stderr: parts.stderr,
            translator: parts.translator,
            next_client_id: parts.next_client_id,
            shutdown_timeout: parts.shutdown_timeout,
            write_timeout: parts.write_timeout,
            redactor: parts.redactor,
            cmd_rx,
            abort_rx,
            active_turn: None,
            answered_approvals: HashSet::new(),
        };
        tokio::spawn(actor.run());

        Ok(Self {
            provider_session_id,
            effective_approval_policy,
            effective_sandbox_type,
            approvals_reviewer,
            reported_permission_mode,
            hydrated_turn_count,
            cmd_tx,
            abort_tx: Some(abort_tx),
        })
    }

    /// Returns the effective `approvalPolicy` reported by Codex when this session started.
    #[must_use]
    pub fn effective_approval_policy(&self) -> Option<&str> {
        self.effective_approval_policy.as_deref()
    }

    /// Returns the effective sandbox type reported by Codex when this session started.
    #[must_use]
    pub fn effective_sandbox_type(&self) -> Option<&str> {
        self.effective_sandbox_type.as_deref()
    }

    /// Returns the effective `approvalsReviewer` reported by Codex when this session started.
    #[must_use]
    pub fn approvals_reviewer(&self) -> Option<&str> {
        self.approvals_reviewer.as_deref()
    }

    /// Honestly classifies Codex's effective startup policy into a [`CodexPermissionMode`], or
    /// `None` if a custom `config.toml` combination does not match a named mode.
    #[must_use]
    pub const fn reported_permission_mode(&self) -> Option<CodexPermissionMode> {
        self.reported_permission_mode
    }

    /// Returns the number of hydrated historical turns reported when resuming an existing thread.
    #[must_use]
    pub const fn hydrated_turn_count(&self) -> usize {
        self.hydrated_turn_count
    }

    /// Submits a turn with optional Codex reasoning `effort` and `summary` parameters.
    ///
    /// Note on cancellation: dropping the returned future after the command reaches the actor does
    /// not automatically interrupt the provider turn; callers that abandon a turn must explicitly
    /// call [`AgentSession::cancel_turn`] or [`AgentSession::close`].
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::SessionClosed`] if the session has terminated, [`DriverError::Runtime`]
    /// if another turn is already active, or [`DriverError::ProviderRpc`] if Codex rejects `turn/start`.
    pub async fn send_turn_with_options(
        &mut self,
        turn_id: TurnId,
        prompt: String,
        effort: Option<String>,
        summary: Option<String>,
    ) -> Result<EventStream, DriverError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(ActorCommand::SendTurn {
                turn_id,
                prompt,
                effort,
                summary,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DriverError::SessionClosed)?;
        reply_rx.await.map_err(|_| DriverError::SessionClosed)?
    }

    /// Sends structured answers for a pending `item/tool/requestUserInput` prompt.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidApproval`] if `approval_id` is unknown, already answered, or
    /// is not a user-input prompt, or [`DriverError::SessionClosed`] if the session has terminated.
    pub async fn respond_user_input(
        &self,
        approval_id: &ApprovalId,
        answers: BTreeMap<String, Vec<String>>,
    ) -> Result<(), DriverError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(ActorCommand::RespondUserInput {
                approval_id: approval_id.clone(),
                answers,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DriverError::SessionClosed)?;
        reply_rx.await.map_err(|_| DriverError::SessionClosed)?
    }
}

impl Drop for CodexSession {
    fn drop(&mut self) {
        // Non-blocking, infallible teardown signal; the actor kills and reaps the child.
        if let Some(tx) = self.abort_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl AgentSession for CodexSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.provider_session_id)
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        Box::pin(self.send_turn_with_options(
            request.turn_id,
            request.prompt,
            request.reasoning_effort,
            None,
        ))
    }

    fn resolve_approval(
        &self,
        approval_id: &ApprovalId,
        decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        let approval_id = approval_id.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            self.cmd_tx
                .send(ActorCommand::ResolveApproval {
                    approval_id,
                    decision,
                    reply: reply_tx,
                })
                .await
                .map_err(|_| DriverError::SessionClosed)?;
            reply_rx.await.map_err(|_| DriverError::SessionClosed)?
        })
    }

    fn answer_question(
        &self,
        approval_id: &ApprovalId,
        answers: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        let approval_id = approval_id.clone();
        Box::pin(async move { self.respond_user_input(&approval_id, answers).await })
    }

    fn cancel_turn(&self, turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        let turn_id = turn_id.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            self.cmd_tx
                .send(ActorCommand::CancelTurn {
                    turn_id,
                    reply: reply_tx,
                })
                .await
                .map_err(|_| DriverError::SessionClosed)?;
            reply_rx.await.map_err(|_| DriverError::SessionClosed)?
        })
    }

    fn close(mut self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        // Move `abort_tx` into the returned future so `abort_rx` stays pending during graceful
        // close, while dropping an uncompleted close future still triggers non-blocking teardown.
        let abort_guard = self.abort_tx.take();
        let cmd_tx = self.cmd_tx.clone();
        Box::pin(async move {
            let _abort_guard = abort_guard;
            let (reply_tx, reply_rx) = oneshot::channel();
            if cmd_tx
                .send(ActorCommand::Close { reply: reply_tx })
                .await
                .is_err()
            {
                // Actor already exited and reaped its child.
                return Ok(());
            }
            reply_rx.await.map_err(|_| DriverError::Runtime {
                message: "codex session actor terminated before completing graceful close"
                    .to_owned(),
            })?
        })
    }
}

struct CodexSessionActor {
    child: ProcessGroupChild,
    #[cfg(unix)]
    sigchld: Option<tokio::signal::unix::Signal>,
    leader_exit_observed: bool,
    stdin: Option<ChildStdin>,
    stdout: BoundedLineReader<BufReader<ChildStdout>>,
    stderr: StderrDrainer,
    translator: CodexTranslator,
    next_client_id: i64,
    shutdown_timeout: Duration,
    write_timeout: Duration,
    redactor: SecretRedactor,
    cmd_rx: mpsc::Receiver<ActorCommand>,
    abort_rx: oneshot::Receiver<()>,
    active_turn: Option<ActiveTurn>,
    answered_approvals: HashSet<ApprovalId>,
}

impl CodexSessionActor {
    const fn allocate_client_id(&mut self) -> CodexWireId {
        let id = self.next_client_id;
        self.next_client_id = self.next_client_id.saturating_add(1);
        CodexWireId::Int(id)
    }

    async fn run(mut self) {
        loop {
            if self
                .active_turn
                .as_ref()
                .is_some_and(ActiveTurn::is_finished)
            {
                self.active_turn = None;
                self.answered_approvals.clear();
            }

            let can_read_stdout = self
                .active_turn
                .as_ref()
                .is_none_or(|turn| turn.outbound_events.len() < MAX_BUFFERED_EVENTS);
            let pump_tx = self.active_turn.as_ref().and_then(|turn| {
                if turn.ready_to_pump_events() {
                    turn.event_tx.clone()
                } else {
                    None
                }
            });
            let can_pump_event = pump_tx.is_some();

            let can_watch_leader_exit = self.can_watch_leader_exit();

            tokio::select! {
                biased;

                _ = &mut self.abort_rx => {
                    self.abort_and_reap().await;
                    return;
                }

                cmd = self.cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
                        self.abort_and_reap().await;
                        return;
                    };
                    match self.handle_command(cmd).await {
                        CommandOutcome::Continue => {}
                        CommandOutcome::Close(close_reply) => {
                            let res = self.graceful_shutdown().await;
                            let _ = close_reply.send(res);
                            return;
                        }
                        CommandOutcome::Terminate => return,
                    }
                }

                permit = reserve_active_event_slot(pump_tx), if can_pump_event => {
                    self.dispatch_reserved_event(permit);
                }

                line_res = self.stdout.next_line(), if can_read_stdout => {
                    if !self.handle_stdout_result(line_res).await {
                        return;
                    }
                }

                exited = wait_for_leader_exit_signal(
                    #[cfg(unix)]
                    self.sigchld.as_mut(),
                    #[cfg(unix)]
                    self.child.process_group_leader(),
                ), if can_watch_leader_exit => {
                    // Leader exited while still un-reaped: sweep any same-group grandchildren
                    // holding an inherited stdout pipe open so remaining buffered stdout frames
                    // drain cleanly to EOF before `handle_unexpected_termination` reaps the leader.
                    self.leader_exit_observed = true;
                    if exited {
                        self.child.kill_group();
                    }
                }
            }
        }
    }

    async fn handle_command(&mut self, cmd: ActorCommand) -> CommandOutcome {
        match cmd {
            ActorCommand::SendTurn {
                turn_id,
                prompt,
                effort,
                summary,
                reply,
            } => {
                self.handle_send_turn(turn_id, prompt, effort, summary, reply)
                    .await
            }
            ActorCommand::ResolveApproval {
                approval_id,
                decision,
                reply,
            } => {
                self.handle_resolve_approval(&approval_id, &decision, reply)
                    .await
            }
            ActorCommand::RespondUserInput {
                approval_id,
                answers,
                reply,
            } => {
                self.handle_respond_user_input(&approval_id, &answers, reply)
                    .await
            }
            ActorCommand::CancelTurn { turn_id, reply } => {
                self.handle_cancel_turn(turn_id, reply).await
            }
            ActorCommand::Close { reply } => CommandOutcome::Close(reply),
        }
    }

    async fn handle_send_turn(
        &mut self,
        turn_id: TurnId,
        prompt: String,
        effort: Option<String>,
        summary: Option<String>,
        reply: oneshot::Sender<Result<EventStream, DriverError>>,
    ) -> CommandOutcome {
        if let Some(active) = &self.active_turn {
            let _ = reply.send(Err(DriverError::Runtime {
                message: format!(
                    "turn `{}` is still active; wait for completion or cancel before starting `{turn_id}`",
                    active.turn_id
                ),
            }));
            return CommandOutcome::Continue;
        }
        let Some(provider_thread_id) = self.translator.provider_thread_id().map(str::to_owned)
        else {
            let _ = reply.send(Err(DriverError::SessionClosed));
            return CommandOutcome::Continue;
        };

        let request_id = self.allocate_client_id();
        let frame = build_turn_start_request(
            request_id.clone(),
            &CodexTurnStartParams {
                provider_thread_id: &provider_thread_id,
                prompt: &prompt,
                effort: effort.as_deref(),
                summary: summary.as_deref(),
            },
        );
        match self.write_stdin(&frame).await {
            WriteResult::Ok => {}
            WriteResult::Aborted => {
                let _ = reply.send(Err(DriverError::SessionClosed));
                self.abort_and_reap().await;
                return CommandOutcome::Terminate;
            }
            WriteResult::Failed(err) => {
                let _ = reply.send(Err(err));
                self.abort_and_reap().await;
                return CommandOutcome::Terminate;
            }
        }
        if let Err(err) = self
            .translator
            .register_outbound_frame(&frame, Some(turn_id.clone()))
        {
            let _ = reply.send(Err(err));
            return CommandOutcome::Continue;
        }

        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        self.answered_approvals.clear();
        self.active_turn = Some(ActiveTurn {
            turn_id,
            start_request_id: request_id,
            start_reply: Some(reply),
            pending_event_rx: Some(event_rx),
            event_tx: Some(event_tx),
            outbound_events: VecDeque::new(),
            terminal_queued: false,
        });
        CommandOutcome::Continue
    }

    async fn handle_resolve_approval(
        &mut self,
        approval_id: &ApprovalId,
        decision: &ApprovalDecision,
        reply: oneshot::Sender<Result<(), DriverError>>,
    ) -> CommandOutcome {
        if self.answered_approvals.contains(approval_id) {
            let _ = reply.send(Err(DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "approval response was already submitted".to_owned(),
            }));
            return CommandOutcome::Continue;
        }
        let frame = match self
            .translator
            .encode_approval_response(approval_id, decision)
        {
            Ok(frame) => frame,
            Err(err) => {
                let _ = reply.send(Err(err));
                return CommandOutcome::Continue;
            }
        };
        match self.write_stdin(&frame).await {
            WriteResult::Ok => {
                self.answered_approvals.insert(approval_id.clone());
                let _ = reply.send(Ok(()));
                CommandOutcome::Continue
            }
            WriteResult::Aborted => {
                let _ = reply.send(Err(DriverError::SessionClosed));
                self.abort_and_reap().await;
                CommandOutcome::Terminate
            }
            WriteResult::Failed(err) => {
                let msg = err.to_string();
                let _ = reply.send(Err(err));
                self.handle_unexpected_termination(Some(DriverError::Runtime { message: msg }))
                    .await;
                CommandOutcome::Terminate
            }
        }
    }

    async fn handle_respond_user_input(
        &mut self,
        approval_id: &ApprovalId,
        answers: &BTreeMap<String, Vec<String>>,
        reply: oneshot::Sender<Result<(), DriverError>>,
    ) -> CommandOutcome {
        if self.answered_approvals.contains(approval_id) {
            let _ = reply.send(Err(DriverError::InvalidApproval {
                approval_id: approval_id.as_str().to_owned(),
                reason: "user-input response was already submitted".to_owned(),
            }));
            return CommandOutcome::Continue;
        }
        let frame = match self
            .translator
            .encode_user_input_response(approval_id, answers)
        {
            Ok(frame) => frame,
            Err(err) => {
                let _ = reply.send(Err(err));
                return CommandOutcome::Continue;
            }
        };
        match self.write_stdin(&frame).await {
            WriteResult::Ok => {
                self.answered_approvals.insert(approval_id.clone());
                let _ = reply.send(Ok(()));
                CommandOutcome::Continue
            }
            WriteResult::Aborted => {
                let _ = reply.send(Err(DriverError::SessionClosed));
                self.abort_and_reap().await;
                CommandOutcome::Terminate
            }
            WriteResult::Failed(err) => {
                let msg = err.to_string();
                let _ = reply.send(Err(err));
                self.handle_unexpected_termination(Some(DriverError::Runtime { message: msg }))
                    .await;
                CommandOutcome::Terminate
            }
        }
    }

    async fn handle_cancel_turn(
        &mut self,
        turn_id: TurnId,
        reply: oneshot::Sender<Result<(), DriverError>>,
    ) -> CommandOutcome {
        let is_active = self
            .active_turn
            .as_ref()
            .is_some_and(|active| active.turn_id == turn_id && !active.terminal_queued);
        if !is_active {
            let _ = reply.send(Err(DriverError::UnknownTurn { turn_id }));
            return CommandOutcome::Continue;
        }
        let Some(provider_turn_id) = self
            .translator
            .provider_turn_id(&turn_id)
            .map(str::to_owned)
        else {
            let _ = reply.send(Err(DriverError::UnknownTurn { turn_id }));
            return CommandOutcome::Continue;
        };
        let Some(provider_thread_id) = self.translator.provider_thread_id().map(str::to_owned)
        else {
            let _ = reply.send(Err(DriverError::SessionClosed));
            return CommandOutcome::Continue;
        };

        let request_id = self.allocate_client_id();
        let frame =
            build_turn_interrupt_request(request_id, &provider_thread_id, &provider_turn_id);
        // Flush `turn/interrupt` without waiting on stdout so a saturated event buffer can never
        // deadlock cancellation; `TurnInterrupted` arrives on the turn's `EventStream`.
        match self.write_stdin(&frame).await {
            WriteResult::Ok => {
                let res = self
                    .translator
                    .register_outbound_frame(&frame, Some(turn_id));
                let _ = reply.send(res);
                CommandOutcome::Continue
            }
            WriteResult::Aborted => {
                let _ = reply.send(Err(DriverError::SessionClosed));
                self.abort_and_reap().await;
                CommandOutcome::Terminate
            }
            WriteResult::Failed(err) => {
                let msg = err.to_string();
                let _ = reply.send(Err(err));
                self.handle_unexpected_termination(Some(DriverError::Runtime { message: msg }))
                    .await;
                CommandOutcome::Terminate
            }
        }
    }

    fn dispatch_reserved_event(
        &mut self,
        permit: Result<
            mpsc::OwnedPermit<Result<DriverEvent, DriverError>>,
            mpsc::error::SendError<()>,
        >,
    ) {
        let Some(active) = &mut self.active_turn else {
            return;
        };
        if let Ok(slot) = permit {
            if let Some(item) = active.outbound_events.pop_front() {
                slot.send(item);
            }
        } else {
            active.event_tx = None;
            active.outbound_events.clear();
        }
        if active.is_finished() {
            self.active_turn = None;
            self.answered_approvals.clear();
        }
    }

    async fn handle_stdout_result(
        &mut self,
        line_res: Result<Option<String>, LineReadError>,
    ) -> bool {
        let line = match line_res {
            Ok(Some(line)) => line,
            Ok(None) => {
                self.handle_unexpected_termination(None).await;
                return false;
            }
            Err(read_err) => {
                let err = self.redactor.redact_error(DriverError::from(read_err));
                self.handle_unexpected_termination(Some(err)).await;
                return false;
            }
        };

        let frame = match decode_inbound_line(&line) {
            Ok(frame) => frame,
            Err(err) => {
                // Structurally undecodable wire framing breaks correlation (and would wedge a
                // pending `turn/start`); fail fast and tear down the transport cleanly.
                let err = self.redactor.redact_error(err);
                tracing::warn!(error = %err, "terminating codex session on malformed wire frame");
                self.handle_unexpected_termination(Some(err)).await;
                return false;
            }
        };

        let response_id = match &frame {
            CodexInboundFrame::ClientResponse(resp) => resp.id().cloned(),
            _ => None,
        };

        let feed_res = self.translator.feed_inbound_frame(frame);

        // Always flush automatic protocol replies (such as JSON-RPC -32601 for unsupported server
        // requests) immediately so Codex never deadlocks waiting for a response.
        let outbound_replies = self.translator.drain_outbound_responses();
        for reply_frame in outbound_replies {
            match self.write_stdin(&reply_frame).await {
                WriteResult::Ok => {}
                WriteResult::Aborted => {
                    self.abort_and_reap().await;
                    return false;
                }
                WriteResult::Failed(err) => {
                    self.handle_unexpected_termination(Some(err)).await;
                    return false;
                }
            }
        }

        match feed_res {
            Ok(events) => self.handle_translated_events(response_id, events),
            Err(err) => self.handle_translator_error(response_id, err),
        }
        true
    }

    fn handle_translated_events(
        &mut self,
        response_id: Option<CodexWireId>,
        events: Vec<DriverEvent>,
    ) {
        if let Some(id) = response_id
            && let Some(active) = &mut self.active_turn
            && active.start_request_id == id
        {
            active.deliver_start_ok();
        }

        for event in events {
            let event = redact_event(&self.redactor, event);
            if let DriverEvent::ApprovalResolved { approval_id, .. } = &event {
                self.answered_approvals.remove(approval_id);
            }
            if let Some(active) = &mut self.active_turn {
                let is_terminal = is_terminal_event_for_turn(&event, &active.turn_id);
                if active.event_tx.is_some() {
                    active.outbound_events.push_back(Ok(event));
                }
                if is_terminal {
                    active.terminal_queued = true;
                }
            }
        }
    }

    fn handle_translator_error(&mut self, response_id: Option<CodexWireId>, err: DriverError) {
        let err = self.redactor.redact_error(err);
        if let Some(id) = response_id {
            let Some(active) = &mut self.active_turn else {
                tracing::debug!(
                    request_id = %id,
                    error = %err,
                    "ignoring late provider RPC error with no active turn"
                );
                return;
            };
            if active.start_request_id == id {
                active.deliver_start_err(err);
                self.active_turn = None;
                return;
            }
            if is_older_client_request_id(&id, &active.start_request_id) {
                tracing::debug!(
                    request_id = %id,
                    active_start_id = %active.start_request_id,
                    error = %err,
                    "ignoring stale provider RPC error from an earlier turn"
                );
                return;
            }
            if !active.terminal_queued && active.event_tx.is_some() {
                active.outbound_events.push_back(Err(err));
            }
            return;
        }

        if let Some(active) = &mut self.active_turn
            && !active.terminal_queued
            && active.event_tx.is_some()
        {
            active.outbound_events.push_back(Err(err));
        }
    }

    async fn handle_unexpected_termination(&mut self, transport_error: Option<DriverError>) {
        let status = self
            .child
            .terminate_gracefully(
                &mut self.stdin,
                self.shutdown_timeout.min(Duration::from_secs(1)),
            )
            .await
            .ok()
            .flatten();
        let stderr_tail = self.redactor.redact_str(&self.stderr.collect_tail().await);
        let diagnostic = format_exit_diagnostic(status, &stderr_tail);

        let Some(mut active) = self.active_turn.take() else {
            return;
        };

        if active.start_reply.is_some() {
            let err = transport_error.unwrap_or_else(|| DriverError::Runtime {
                message: format!(
                    "codex app-server exited before turn/start completed ({diagnostic})"
                ),
            });
            active.deliver_start_err(self.redactor.redact_error(err));
            return;
        }

        if !active.terminal_queued {
            if let Some(mut failure) = self.translator.take_pending_terminal_error(&active.turn_id)
            {
                failure.message = self.redactor.redact_str(&failure.message);
                failure.additional_details = failure
                    .additional_details
                    .map(|details| self.redactor.redact_str(&details));
                active
                    .outbound_events
                    .push_back(Ok(DriverEvent::TurnFailed {
                        turn_id: active.turn_id.clone(),
                        failure,
                        duration_ms: None,
                    }));
            } else {
                let err = transport_error.unwrap_or_else(|| DriverError::Runtime {
                    message: format!(
                        "codex app-server terminated unexpectedly during turn `{}` ({diagnostic})",
                        active.turn_id
                    ),
                });
                active
                    .outbound_events
                    .push_back(Err(self.redactor.redact_error(err)));
            }
        }

        self.flush_final_events(active).await;
    }

    async fn flush_final_events(&mut self, mut active: ActiveTurn) {
        let Some(event_tx) = active.event_tx.take() else {
            return;
        };
        while !active.outbound_events.is_empty() {
            tokio::select! {
                biased;
                _ = &mut self.abort_rx => break,
                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(ActorCommand::Close { reply }) => {
                            let _ = reply.send(Ok(()));
                            break;
                        }
                        Some(other) => {
                            reply_session_closed(other);
                        }
                        None => break,
                    }
                }
                permit = event_tx.reserve() => {
                    let Ok(slot) = permit else {
                        break;
                    };
                    if let Some(item) = active.outbound_events.pop_front() {
                        slot.send(item);
                    }
                }
            }
        }
    }

    async fn write_stdin(&mut self, frame: &CodexOutboundFrame) -> WriteResult {
        let Some(stdin) = &mut self.stdin else {
            return WriteResult::Failed(DriverError::SessionClosed);
        };
        let timeout = self.write_timeout;
        tokio::select! {
            biased;
            _ = &mut self.abort_rx => WriteResult::Aborted,
            res = write_outbound_frame_with_timeout(stdin, frame, timeout) => match res {
                Ok(()) => WriteResult::Ok,
                Err(err) => WriteResult::Failed(self.redactor.redact_error(err)),
            },
        }
    }

    async fn graceful_shutdown(&mut self) -> Result<(), DriverError> {
        self.fail_pending_waiters();
        let res = self
            .child
            .terminate_gracefully(&mut self.stdin, self.shutdown_timeout)
            .await
            .map(|_| ());
        let _ = self.stderr.collect_tail().await;
        res
    }

    async fn abort_and_reap(&mut self) {
        self.fail_pending_waiters();
        let _ = self.stdin.take();
        let _ = self.child.force_kill_and_reap().await;
    }

    fn can_watch_leader_exit(&self) -> bool {
        #[cfg(unix)]
        {
            !self.leader_exit_observed
                && self.sigchld.is_some()
                && self.child.process_group_leader().is_some()
        }
        #[cfg(not(unix))]
        {
            let _ = self.leader_exit_observed;
            false
        }
    }

    fn fail_pending_waiters(&mut self) {
        if let Some(mut active) = self.active_turn.take() {
            active.deliver_start_err(DriverError::SessionClosed);
        }
    }
}

fn reply_session_closed(cmd: ActorCommand) {
    match cmd {
        ActorCommand::SendTurn { reply, .. } => {
            let _ = reply.send(Err(DriverError::SessionClosed));
        }
        ActorCommand::ResolveApproval { reply, .. }
        | ActorCommand::RespondUserInput { reply, .. }
        | ActorCommand::CancelTurn { reply, .. } => {
            let _ = reply.send(Err(DriverError::SessionClosed));
        }
        ActorCommand::Close { reply } => {
            let _ = reply.send(Ok(()));
        }
    }
}

fn redact_event(redactor: &SecretRedactor, event: DriverEvent) -> DriverEvent {
    match event {
        DriverEvent::TurnFailed {
            turn_id,
            mut failure,
            duration_ms,
        } => {
            failure.message = redactor.redact_str(&failure.message);
            failure.additional_details = failure
                .additional_details
                .map(|details| redactor.redact_str(&details));
            DriverEvent::TurnFailed {
                turn_id,
                failure,
                duration_ms,
            }
        }
        DriverEvent::TransientError {
            turn_id,
            message,
            additional_details,
        } => DriverEvent::TransientError {
            turn_id,
            message: redactor.redact_str(&message),
            additional_details: additional_details.map(|details| redactor.redact_str(&details)),
        },
        other => other,
    }
}

#[cfg(unix)]
async fn wait_for_leader_exit_signal(
    sigchld: Option<&mut tokio::signal::unix::Signal>,
    leader: Option<rustix::process::Pid>,
) -> bool {
    if let (Some(sigchld), Some(leader)) = (sigchld, leader) {
        return await_leader_exit_unreaped(sigchld, leader).await;
    }
    std::future::pending().await
}

#[cfg(not(unix))]
async fn wait_for_leader_exit_signal() -> bool {
    std::future::pending().await
}

async fn reserve_active_event_slot(
    tx: Option<mpsc::Sender<Result<DriverEvent, DriverError>>>,
) -> Result<mpsc::OwnedPermit<Result<DriverEvent, DriverError>>, mpsc::error::SendError<()>> {
    if let Some(tx) = tx {
        tx.reserve_owned().await
    } else {
        std::future::pending().await
    }
}

const fn is_older_client_request_id(id: &CodexWireId, active_start_id: &CodexWireId) -> bool {
    matches!(
        (id, active_start_id),
        (CodexWireId::Int(lhs), CodexWireId::Int(rhs)) if *lhs < *rhs
    )
}

fn is_terminal_event_for_turn(event: &DriverEvent, expected_turn_id: &TurnId) -> bool {
    match event {
        DriverEvent::TurnCompleted { turn_id, .. }
        | DriverEvent::TurnInterrupted { turn_id, .. }
        | DriverEvent::TurnFailed { turn_id, .. } => turn_id == expected_turn_id,
        _ => false,
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CodexSession>();
};
