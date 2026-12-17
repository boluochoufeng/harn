//! Live ACP session handle backed by a single-task async I/O actor.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use agent_client_protocol::v1::schema as acp;
use futures_core::Stream;
use harn_protocol::{ApprovalDecision, ApprovalId, TurnId};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

use crate::{
    AgentSession, BoxFuture, DriverError, DriverEvent, EventStream, ModelInfo, ToolCallStatus,
    TurnRequest,
};

use super::config::{AcpDialect, AcpDriverConfig};
use super::state::SessionState;
use super::transport::{Connection, Frame, response_id, runtime};
use super::turn::Turn;

type Reply = oneshot::Sender<Result<(), DriverError>>;
type EventSender = mpsc::Sender<Result<DriverEvent, DriverError>>;

/// Matches the Codex stream capacity for bursts of driver events.
const EVENT_CHANNEL_CAPACITY: usize = 256;
/// Stops reading agent stdout at the Codex backlog threshold until the consumer catches up.
const MAX_BUFFERED_EVENTS: usize = 1024;

enum Command {
    Prompt {
        request: TurnRequest,
        events: EventSender,
        reply: Reply,
    },
    Resolve {
        id: ApprovalId,
        decision: ApprovalDecision,
        reply: Reply,
    },
    Answer {
        id: ApprovalId,
        answers: BTreeMap<String, Vec<String>>,
        reply: Reply,
    },
    Cancel {
        id: TurnId,
        reply: Reply,
    },
    Close,
}

struct TurnStream(mpsc::Receiver<Result<DriverEvent, DriverError>>);

impl Stream for TurnStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

pub(super) struct AcpSession {
    id: acp::SessionId,
    commands: mpsc::Sender<Command>,
    model: watch::Receiver<Option<ModelInfo>>,
    task: JoinHandle<Result<(), DriverError>>,
}

impl AcpSession {
    /// Starts the I/O actor for an initialized ACP session.
    pub(super) fn spawn(
        connection: Connection,
        id: acp::SessionId,
        state: SessionState,
        capabilities: acp::SessionCapabilities,
        dialect: AcpDialect,
        config: &AcpDriverConfig,
    ) -> Self {
        let (commands, receiver) = mpsc::channel(32);
        let (model_tx, model) = watch::channel(state.active_model());
        let actor = SessionActor {
            connection,
            id: id.clone(),
            state,
            capabilities,
            model_tx,
            config_timeout: config.handshake_timeout,
            shutdown_timeout: config.shutdown_timeout,
            turn: None,
            dialect,
            cancel_deadline: None,
        };
        let task = tokio::spawn(actor.run(receiver));
        Self {
            id,
            commands,
            model,
            task,
        }
    }

    async fn request(&self, command: impl FnOnce(Reply) -> Command) -> Result<(), DriverError> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(command(reply))
            .await
            .map_err(|_| DriverError::SessionClosed)?;
        response.await.map_err(|_| DriverError::SessionClosed)?
    }
}

impl AgentSession for AcpSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.id.0)
    }

    fn model_updates(&self) -> Option<watch::Receiver<Option<ModelInfo>>> {
        Some(self.model.clone())
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        Box::pin(async move {
            let (events, receiver) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
            self.request(|reply| Command::Prompt {
                request,
                events,
                reply,
            })
            .await?;
            Ok(Box::pin(TurnStream(receiver)) as EventStream)
        })
    }

    fn resolve_approval(
        &self,
        approval_id: &ApprovalId,
        decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        let id = approval_id.clone();
        Box::pin(self.request(move |reply| Command::Resolve {
            id,
            decision,
            reply,
        }))
    }

    fn answer_question(
        &self,
        approval_id: &ApprovalId,
        answers: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        let id = approval_id.clone();
        Box::pin(self.request(move |reply| Command::Answer { id, answers, reply }))
    }

    fn cancel_turn(&self, turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        let id = turn_id.clone();
        Box::pin(self.request(move |reply| Command::Cancel { id, reply }))
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        Box::pin(async move {
            let _ = self.commands.send(Command::Close).await;
            self.task
                .await
                .map_err(|err| runtime(format!("ACP session task failed: {err}")))?
        })
    }
}

struct SessionActor {
    connection: Connection,
    id: acp::SessionId,
    state: SessionState,
    capabilities: acp::SessionCapabilities,
    model_tx: watch::Sender<Option<ModelInfo>>,
    config_timeout: Duration,
    shutdown_timeout: Duration,
    turn: Option<Turn>,
    dialect: AcpDialect,
    cancel_deadline: Option<Instant>,
}

impl SessionActor {
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) -> Result<(), DriverError> {
        let mut failed_reply = None;
        let mut reaped = false;
        let result = loop {
            let can_read_stdout = self
                .turn
                .as_ref()
                .is_none_or(|turn| turn.outbound.len() < MAX_BUFFERED_EVENTS);
            let pump_tx = self
                .turn
                .as_ref()
                .filter(|turn| !turn.outbound.is_empty())
                .and_then(|turn| turn.event_tx.clone());
            let can_pump_event = pump_tx.is_some();
            let result = tokio::select! {
                biased;
                () = async {
                    sleep_until(self.cancel_deadline.expect("only cancelled turns arm a deadline")).await;
                }, if self.cancel_deadline.is_some() => {
                    self.turn.as_mut().expect("an armed deadline belongs to an active turn").finish_cancelled();
                    self.cancel_deadline = None;
                    // Reap immediately, then keep pumping even if the event channel was full.
                    reaped = true;
                    self.connection.force_shutdown().await
                }
                command = commands.recv() => match command {
                    Some(Command::Close) => break self.close().await,
                    Some(command) => self.command(command).await.map_err(|(reply, err)| {
                        failed_reply = Some(reply);
                        err
                    }),
                    None => break Err(DriverError::SessionClosed),
                },
                permit = reserve_active_event_slot(pump_tx), if can_pump_event => {
                    let turn = self.turn.as_mut().expect("only an active turn can reserve an event slot");
                    if let Ok(slot) = permit {
                        slot.send(turn.outbound.pop_front().expect("a reserved slot has a queued event"));
                    } else {
                        turn.discard_events();
                    }
                    Ok(())
                }
                frame = self.connection.read(), if can_read_stdout && !reaped => match frame {
                    Ok(frame) => self.frame(frame).await,
                    Err(err) => Err(err),
                }
            };
            if self.turn.as_ref().is_some_and(Turn::is_finished) {
                let finished = self.turn.take().expect("the finished turn is active");
                if self.dialect.restart_runtime_after_interrupt && finished.cancelled {
                    break result;
                }
            }
            if result.is_err() {
                break result;
            }
        };
        // Reject new commands immediately, even if process teardown needs to wait.
        drop(commands);
        let result = if reaped {
            result
        } else {
            self.connection.shutdown(result).await
        };
        if let Some(reply) = failed_reply {
            send_failure(
                reply,
                result
                    .as_ref()
                    .expect_err("failed command terminates the session"),
            );
        }
        if let Some(mut turn) = self.turn.take() {
            if !turn.terminal_queued {
                let error = result.as_ref().err().unwrap_or(&DriverError::SessionClosed);
                turn.finish(Err(error));
            }
            if let Some(tx) = turn.event_tx {
                for event in turn.outbound {
                    if tx.try_send(event).is_err() {
                        break;
                    }
                }
            }
        }
        result
    }

    fn publish_model(&self) {
        let next = self.state.active_model();
        self.model_tx.send_if_modified(|current| {
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
    }

    async fn command(&mut self, command: Command) -> Result<(), (Reply, DriverError)> {
        match command {
            Command::Prompt {
                request,
                events,
                reply,
            } => {
                if self.turn.is_some() {
                    let _ = reply.send(Err(DriverError::TurnAlreadyActive));
                    return Ok(());
                }
                let TurnRequest {
                    turn_id,
                    prompt,
                    reasoning_effort,
                } = request;
                if let Some(effort) = reasoning_effort {
                    let selection = self.state.select(
                        &mut self.connection,
                        &self.id,
                        &acp::SessionConfigOptionCategory::ThoughtLevel,
                        &effort,
                    );
                    let result = timeout(self.config_timeout, selection).await;
                    self.publish_model();
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(
                            err @ (DriverError::ProviderRpc { .. } | DriverError::Protocol { .. }),
                        )) => {
                            let _ = reply.send(Err(err));
                            return Ok(());
                        }
                        Ok(Err(err)) => return Err((reply, err)),
                        Err(_) => {
                            return Err((
                                reply,
                                runtime("ACP reasoning effort selection timed out"),
                            ));
                        }
                    }
                }
                let request = acp::PromptRequest::new(
                    self.id.clone(),
                    vec![acp::ContentBlock::Text(acp::TextContent::new(prompt))],
                );
                let request_id = match self.connection.send_request(request).await {
                    Ok(id) => id,
                    Err(err) => return Err((reply, err)),
                };
                self.turn = Some(Turn::new(turn_id, request_id, self.dialect, events));
                let _ = reply.send(Ok(()));
            }
            Command::Resolve {
                id,
                decision,
                reply,
            } => {
                let Some(turn) = &mut self.turn else {
                    let _ = reply.send(Err(unknown_approval(&id)));
                    return Ok(());
                };
                let Some(permission) = turn.permissions.get(&id) else {
                    let _ = reply.send(Err(unknown_approval(&id)));
                    return Ok(());
                };
                let (outcome, status) = match permission.decision(&id, decision) {
                    Ok(decision) => decision,
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        return Ok(());
                    }
                };
                if let Err(err) = self
                    .connection
                    .permission_response(&permission.request_id, outcome)
                    .await
                {
                    return Err((reply, err));
                }
                turn.resolve_permission(&id, status);
                let _ = reply.send(Ok(()));
            }
            Command::Answer { id, answers, reply } => {
                let Some(turn) = &mut self.turn else {
                    let _ = reply.send(Err(unknown_approval(&id)));
                    return Ok(());
                };
                let Some(form) = turn.elicitations.get(&id) else {
                    let _ = reply.send(Err(unknown_approval(&id)));
                    return Ok(());
                };
                let action = match form.answer(&answers, &mut self.connection.redactor) {
                    Ok(action) => action,
                    Err(reason) => {
                        let _ = reply.send(Err(DriverError::InvalidApproval {
                            approval_id: id.to_string(),
                            reason: reason.to_owned(),
                        }));
                        return Ok(());
                    }
                };
                if let Err(err) = self
                    .connection
                    .elicitation_response(&form.request_id, action)
                    .await
                {
                    return Err((reply, err));
                }
                turn.resolve_question(id);
                let _ = reply.send(Ok(()));
            }
            Command::Cancel { id, reply } => {
                if self.turn.as_ref().is_none_or(|turn| turn.id != id) {
                    let _ = reply.send(Err(DriverError::UnknownTurn { turn_id: id }));
                    return Ok(());
                }
                if let Err(err) = self.cancel().await {
                    return Err((reply, err));
                }
                let _ = reply.send(Ok(()));
            }
            Command::Close => unreachable!("close handled directly in the session loop"),
        }
        Ok(())
    }

    async fn frame(&mut self, frame: Frame) -> Result<(), DriverError> {
        match frame {
            Frame::Update(notification) if notification.session_id == self.id => {
                self.state.update(&notification.update);
                if matches!(
                    notification.update,
                    acp::SessionUpdate::ConfigOptionUpdate(_)
                ) {
                    self.publish_model();
                }
                if let Some(turn) = &mut self.turn
                    && !turn.terminal_queued
                {
                    turn.update(&mut self.connection.drift, notification.update);
                }
            }
            Frame::Elicitation(id, request) => {
                let response = match &mut self.turn {
                    Some(turn) if !turn.terminal_queued && !turn.cancelled => {
                        request.present(id.clone(), &self.id, turn, &mut self.connection.drift)
                    }
                    _ => Some(acp::ElicitationAction::Cancel),
                };
                if let Some(action) = response {
                    self.connection.elicitation_response(&id, action).await?;
                }
            }
            Frame::Permission(id, request) => {
                if let Some(turn) = &mut self.turn
                    && request.session_id == self.id
                    && !turn.terminal_queued
                    && !turn.cancelled
                {
                    turn.request_permission(id, request)?;
                } else {
                    self.connection
                        .permission_response(&id, acp::RequestPermissionOutcome::Cancelled)
                        .await?;
                }
            }
            Frame::Response(response)
                if self.turn.as_ref().is_some_and(|turn| {
                    !turn.terminal_queued && &turn.request_id == response_id(&response)
                }) =>
            {
                let turn = self
                    .turn
                    .as_mut()
                    .expect("ACP prompt response matched active turn");
                self.cancel_deadline = None;
                cancel_forms(turn, &mut self.connection).await?;
                let result = self.connection.prompt_response(response);
                turn.finish(result.as_ref());
            }
            Frame::UnsupportedRequest(id) => self.connection.unsupported_request(&id).await?,
            _ => {}
        }
        Ok(())
    }

    async fn cancel(&mut self) -> Result<(), DriverError> {
        let Some(turn) = &mut self.turn else {
            return Ok(());
        };
        if turn.cancelled || turn.terminal_queued {
            return Ok(());
        }
        self.connection
            .notify(acp::CancelNotification::new(self.id.clone()))
            .await?;
        turn.cancelled = true;
        if self.dialect.restart_runtime_after_interrupt {
            self.cancel_deadline = Some(Instant::now() + self.shutdown_timeout);
        }
        cancel_forms(turn, &mut self.connection).await?;
        for id in turn.permissions.keys().cloned().collect::<Vec<_>>() {
            let permission = &turn.permissions[&id];
            self.connection
                .permission_response(
                    &permission.request_id,
                    acp::RequestPermissionOutcome::Cancelled,
                )
                .await?;
            turn.resolve_permission(&id, Some(ToolCallStatus::Cancelled));
        }
        Ok(())
    }

    async fn close(&mut self) -> Result<(), DriverError> {
        timeout(self.shutdown_timeout, async {
            if let Some(turn) = &mut self.turn {
                turn.discard_events();
            }
            self.cancel().await?;
            while self.turn.as_ref().is_some_and(|turn| !turn.terminal_queued) {
                let frame = self.connection.read().await?;
                self.frame(frame).await?;
            }
            if self.capabilities.close.is_some()
                && !(self.dialect.restart_runtime_after_interrupt
                    && self.turn.as_ref().is_some_and(|t| t.cancelled))
            {
                self.connection
                    .call(
                        acp::CloseSessionRequest::new(self.id.clone()),
                        &mut self.state,
                    )
                    .await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| runtime("ACP session close timed out"))
        .and_then(|result| result)
    }
}

async fn cancel_forms(turn: &mut Turn, connection: &mut Connection) -> Result<(), DriverError> {
    while let Some((id, form)) = turn.elicitations.first_key_value() {
        connection
            .elicitation_response(&form.request_id, acp::ElicitationAction::Cancel)
            .await?;
        turn.resolve_question(id.clone());
    }
    Ok(())
}

async fn reserve_active_event_slot(
    tx: Option<EventSender>,
) -> Result<mpsc::OwnedPermit<Result<DriverEvent, DriverError>>, mpsc::error::SendError<()>> {
    tx.expect("the pump branch is enabled only with a sender")
        .reserve_owned()
        .await
}

fn send_failure(reply: Reply, error: &DriverError) {
    let response = match error {
        DriverError::SessionClosed => DriverError::SessionClosed,
        DriverError::Runtime { message } => runtime(message.clone()),
        other => runtime(other.to_string()),
    };
    let _ = reply.send(Err(response));
}

fn unknown_approval(id: &ApprovalId) -> DriverError {
    DriverError::InvalidApproval {
        approval_id: id.to_string(),
        reason: "no pending ACP decision with this ID".to_owned(),
    }
}
