//! Live ACP session handle backed by a single-task async I/O actor.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use agent_client_protocol::v1::schema as acp;
use futures_core::Stream;
use harn_protocol::{ApprovalDecision, ApprovalId, TurnId};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::{
    AgentSession, BoxFuture, DriverError, DriverEvent, EventStream, ModelInfo, ToolCallStatus,
    TurnRequest,
};

use super::config::AcpDriverConfig;
use super::state::SessionState;
use super::transport::{Connection, Frame, response_id, runtime};
use super::turn::Turn;

type Reply = oneshot::Sender<Result<(), DriverError>>;
type EventSender = mpsc::UnboundedSender<Result<DriverEvent, DriverError>>;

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
    Cancel {
        id: TurnId,
        reply: Reply,
    },
    Close,
}

struct TurnStream(mpsc::UnboundedReceiver<Result<DriverEvent, DriverError>>);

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
    pub fn spawn(
        connection: Connection,
        id: acp::SessionId,
        state: SessionState,
        capabilities: acp::SessionCapabilities,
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
            // Unbounded events keep cancel and approval commands responsive when the consumer stalls.
            let (events, receiver) = mpsc::unbounded_channel();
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
}

impl SessionActor {
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) -> Result<(), DriverError> {
        let mut failed_reply = None;
        let result = loop {
            let result = tokio::select! {
                command = commands.recv() => match command {
                    Some(Command::Close) => break self.close().await,
                    Some(command) => self.command(command).await.map_err(|(reply, err)| {
                        failed_reply = Some(reply);
                        err
                    }),
                    // Dropping the session closes the command channel. Terminate the child
                    // and its process group before asynchronous reaping.
                    None => {
                        self.connection.kill();
                        break Ok(());
                    }
                },
                frame = self.connection.read() => match frame {
                    Ok(frame) => self.frame(frame).await,
                    Err(err) => Err(err),
                }
            };
            if result.is_err() {
                break result;
            }
        };
        // Reject new commands immediately, even if process teardown needs to wait.
        drop(commands);
        if matches!(result, Err(DriverError::SessionClosed)) {
            self.connection.kill();
        }
        let result = self.connection.shutdown(result).await;
        if let Some(reply) = failed_reply {
            send_failure(
                reply,
                result
                    .as_ref()
                    .expect_err("failed command terminates the session"),
            );
        }
        if let Some(turn) = self.turn.take() {
            let error = result.as_ref().err().unwrap_or(&DriverError::SessionClosed);
            turn.finish(Err(error));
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
                    let _ = reply.send(Err(runtime("ACP session already has an active turn")));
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
                self.turn = Some(Turn::new(turn_id, request_id, events));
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
                if let Some(turn) = &mut self.turn {
                    turn.update(notification.update);
                }
            }
            Frame::Permission(id, request) => {
                if let Some(turn) = &mut self.turn
                    && request.session_id == self.id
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
                if self
                    .turn
                    .as_ref()
                    .is_some_and(|turn| &turn.request_id == response_id(&response)) =>
            {
                let turn = self
                    .turn
                    .take()
                    .expect("ACP prompt response matched active turn");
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
        if turn.cancelled {
            return Ok(());
        }
        self.connection
            .notify(acp::CancelNotification::new(self.id.clone()))
            .await?;
        turn.cancelled = true;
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
            self.cancel().await?;
            while self.turn.is_some() {
                let frame = self.connection.read().await?;
                self.frame(frame).await?;
            }
            if self.capabilities.close.is_some() {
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
        reason: "no pending ACP permission request".to_owned(),
    }
}
