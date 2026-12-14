//! Per-connection JSON-RPC 2.0 dispatch, mandatory `system.hello` handshake, and live event push.

use std::future::Future;
use std::io;
use std::sync::Arc;

use harn_protocol::{
    AnnotationCreateParams, AnnotationDeleteParams, AnnotationListParams,
    AnnotationSendBatchParams, AnnotationUpdateParams, ClientKind, EventAppendedNotification,
    EventSeq, FsListDirParams, MAX_FRAME_BYTES, METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE,
    METHOD_ANNOTATION_LIST, METHOD_ANNOTATION_SEND_BATCH, METHOD_ANNOTATION_UPDATE,
    METHOD_FS_LIST_DIR, METHOD_PROJECT_ADD, METHOD_PROJECT_LIST, METHOD_PROJECT_REMOVE,
    METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH,
    METHOD_PROVIDER_REFRESH_QUOTA, METHOD_PROVIDER_SET_SYSTEM_PROMPT, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_ANSWER_QUESTION,
    METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE, METHOD_THREAD_EVENTS, METHOD_THREAD_LIST,
    METHOD_THREAD_MARK_READ, METHOD_THREAD_QUEUE, METHOD_THREAD_RESOLVE_APPROVAL,
    METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_DIFF,
    METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_REGISTER_LOCAL, METHOD_WORKSPACE_REMOVE,
    NOTIF_EVENT_APPENDED, PROTOCOL_VERSION, ProjectAddParams, ProjectListParams,
    ProjectRemoveParams, ProviderAddInstanceParams, ProviderProbeHealthParams,
    ProviderRefreshQuotaParams, ProviderSetSystemPromptParams, RpcErrorData, RpcErrorObject,
    RpcFrame, RpcNotification, RpcRequest, RpcResponse, SystemHelloParams, SystemHelloResult,
    SystemStatusResult, SystemSubscribeEventsParams, SystemSubscribeEventsResult,
    ThreadAnswerQuestionParams, ThreadCancelTurnParams, ThreadCreateParams, ThreadEventsParams,
    ThreadListParams, ThreadMarkReadParams, ThreadQueueParams, ThreadResolveApprovalParams,
    ThreadSendMessageParams, WorkspaceCreateParams, WorkspaceDiffParams, WorkspaceId,
    WorkspaceListParams, WorkspaceRegisterLocalParams, WorkspaceRemoveParams, decode_frame,
};
use harn_store::Store;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::{broadcast, watch};
use tokio::task::{JoinError, JoinSet};

use crate::events::{BroadcastEnvelope, BroadcastMessage};
use crate::framing::{BoundedLineReader, FramingError, map_protocol_error, write_rpc_frame};
use crate::runtime::{DaemonRuntime, map_store_error, stored_event_to_dto};
use crate::system_probe;

/// Maximum UTF-8 bytes of a client-supplied method name echoed in error messages.
const MAX_ECHOED_METHOD_BYTES: usize = 128;

/// Page size used when replaying historical events after `after_seq` or broadcast lag.
const REPLAY_BATCH_SIZE: usize = 256;

/// Maximum concurrent in-flight JSON-RPC requests accepted on a single client connection before
/// pausing frame reads for backpressure.
const MAX_IN_FLIGHT_REQUESTS_PER_CONN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionPhase {
    AwaitingHello,
    Ready { client_kind: ClientKind },
}

struct ConnectionSubscription {
    rx: broadcast::Receiver<BroadcastEnvelope>,
    workspace_filter: Option<WorkspaceId>,
    last_sent_seq: EventSeq,
    /// Last bus sequence superseded by the latest non-event projection snapshot.
    min_projection_bus_seq: u64,
}

impl ConnectionSubscription {
    async fn deliver(
        &mut self,
        envelope: BroadcastEnvelope,
        transport: &mut impl RpcFrameTransport,
    ) -> bool {
        if !envelope
            .message
            .matches_workspace(self.workspace_filter.as_ref())
        {
            return true;
        }
        if let BroadcastMessage::EventAppended(ev) = envelope.message.as_ref() {
            if ev.seq <= self.last_sent_seq {
                return true;
            }
            self.last_sent_seq = ev.seq;
        } else if envelope.bus_seq <= self.min_projection_bus_seq {
            return true;
        }
        send_broadcast_message(transport, &envelope.message).await
    }

    async fn drain_ready(
        &mut self,
        transport: &mut impl RpcFrameTransport,
        runtime: &DaemonRuntime,
    ) -> bool {
        use broadcast::error::TryRecvError;

        // Include every publication made by the handler, without chasing later traffic.
        for _ in 0..self.rx.len() {
            match self.rx.try_recv() {
                Ok(envelope) => {
                    if !self.deliver(envelope, transport).await {
                        return false;
                    }
                }
                Err(TryRecvError::Lagged(skipped)) => {
                    return recover_lagged_subscriber(skipped, self, transport, runtime).await;
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        true
    }
}

enum FrameAction {
    Continue,
    Respond(RpcResponse),
    RespondAndClose(RpcResponse),
    Spawn(RpcRequest),
    Subscribe {
        response: RpcResponse,
        rx: broadcast::Receiver<BroadcastEnvelope>,
        after_seq: EventSeq,
        workspace_filter: Option<WorkspaceId>,
    },
}

enum ConnLoopEvent {
    Frame(Result<IncomingFrame, FrameReadError>),
    Broadcast(Result<BroadcastEnvelope, broadcast::error::RecvError>),
    TaskDone(Result<RpcResponse, JoinError>),
    Shutdown,
}

/// One incoming item produced by a cancel-safe RPC frame transport.
pub(crate) enum IncomingFrame {
    /// Complete UTF-8 JSON-RPC text frame.
    Text(String),
    /// Transport-level control frame (such as WebSocket Ping/Pong) needing only a flush.
    Control,
    /// Peer-initiated WebSocket Close frame whose queued reply should be flushed before exit.
    PeerClose,
    /// Clean EOF or closed transport.
    Eof,
}

/// Transport-level failure while reading an incoming RPC frame.
pub(crate) enum FrameReadError {
    FrameTooLarge { max: usize },
    InvalidUtf8(String),
    InvalidFrame(String),
    Io(io::Error),
    Protocol(String),
}

/// Cancel-safe RPC frame transport shared by Unix NDJSON sockets and loopback `WebSockets`.
pub(crate) trait RpcFrameTransport: Send {
    /// Reads the next incoming frame. Implementations must be cancel-safe across `tokio::select!`.
    fn next_frame(&mut self) -> impl Future<Output = Result<IncomingFrame, FrameReadError>> + Send;

    /// Encodes and flushes one outgoing JSON-RPC frame.
    fn send_frame(&mut self, frame: &RpcFrame) -> impl Future<Output = io::Result<()>> + Send;

    /// Flushes any pending transport-level control response (such as a queued WebSocket Pong).
    fn flush_control(&mut self) -> impl Future<Output = io::Result<()>> + Send {
        async { Ok(()) }
    }

    /// Boundedly flushes a reciprocal close frame after receiving [`IncomingFrame::PeerClose`].
    fn flush_peer_close(&mut self) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// Gracefully closes the outbound half (or sends a WebSocket Close frame).
    fn close(&mut self) -> impl Future<Output = ()> + Send;
}

/// Bounded cancel-safe NDJSON transport over any async byte reader/writer pair.
struct NdjsonTransport<R, W> {
    reader: BoundedLineReader<BufReader<R>>,
    writer: W,
}

impl<R, W> NdjsonTransport<R, W>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BoundedLineReader::new(BufReader::new(reader), MAX_FRAME_BYTES),
            writer,
        }
    }
}

impl<R, W> RpcFrameTransport for NdjsonTransport<R, W>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    async fn next_frame(&mut self) -> Result<IncomingFrame, FrameReadError> {
        match self.reader.next_line().await {
            Ok(Some(line)) => Ok(IncomingFrame::Text(line)),
            Ok(None) => Ok(IncomingFrame::Eof),
            Err(FramingError::FrameTooLarge { max }) => Err(FrameReadError::FrameTooLarge { max }),
            Err(FramingError::InvalidUtf8(err)) => {
                Err(FrameReadError::InvalidUtf8(err.to_string()))
            }
            Err(FramingError::Io(err)) => Err(FrameReadError::Io(err)),
            Err(other) => Err(FrameReadError::Io(io::Error::other(other.to_string()))),
        }
    }

    async fn send_frame(&mut self, frame: &RpcFrame) -> io::Result<()> {
        write_rpc_frame(&mut self.writer, frame).await
    }

    async fn close(&mut self) {
        let _ = self.writer.shutdown().await;
    }
}

/// Serves one Unix socket client connection over cancel-safe bounded NDJSON until EOF, close, or
/// shutdown.
pub(crate) async fn serve_connection<R, W>(
    reader: R,
    writer: W,
    runtime: Arc<DaemonRuntime>,
    shutdown_rx: watch::Receiver<bool>,
) where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let transport = NdjsonTransport::new(reader, writer);
    serve_transport(transport, runtime, shutdown_rx).await;
}

/// Serves one client connection over any cancel-safe [`RpcFrameTransport`] until EOF, close, or
/// daemon shutdown, dispatching post-handshake JSON-RPC requests concurrently without head-of-line
/// blocking while serializing all outbound frames on the connection loop.
pub(crate) async fn serve_transport<T>(
    mut transport: T,
    runtime: Arc<DaemonRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    T: RpcFrameTransport,
{
    let mut phase = ConnectionPhase::AwaitingHello;
    let mut subscription: Option<ConnectionSubscription> = None;
    let mut tasks: JoinSet<RpcResponse> = JoinSet::new();

    loop {
        if *shutdown_rx.borrow() {
            transport.close().await;
            break;
        }

        let loop_event = tokio::select! {
            res = transport.next_frame(), if tasks.len() < MAX_IN_FLIGHT_REQUESTS_PER_CONN => {
                ConnLoopEvent::Frame(res)
            }
            Some(res) = tasks.join_next(), if !tasks.is_empty() => ConnLoopEvent::TaskDone(res),
            msg = recv_optional_broadcast(subscription.as_mut()) => ConnLoopEvent::Broadcast(msg),
            _ = shutdown_rx.changed() => ConnLoopEvent::Shutdown,
        };

        match loop_event {
            ConnLoopEvent::Shutdown => {
                transport.close().await;
                break;
            }
            ConnLoopEvent::TaskDone(Ok(resp)) => {
                if !send_response(resp, subscription.as_mut(), &mut transport, &runtime).await {
                    break;
                }
            }
            ConnLoopEvent::TaskDone(Err(err)) => {
                if !err.is_cancelled() {
                    tracing::error!(error = %err, "per-connection rpc handler task panicked");
                    // Close the connection so any pending client requests fail promptly instead
                    // of waiting forever for a lost response frame.
                    transport.close().await;
                    break;
                }
            }
            ConnLoopEvent::Broadcast(res) => {
                if !handle_broadcast_event(res, &mut subscription, &mut transport, &runtime).await {
                    break;
                }
            }
            ConnLoopEvent::Frame(frame_result) => {
                if !handle_incoming_frame(
                    frame_result,
                    &mut phase,
                    &mut subscription,
                    &mut transport,
                    &runtime,
                    &mut tasks,
                )
                .await
                {
                    break;
                }
            }
        }
    }

    // Abort and join all connection-local waiters; runtime-owned side effects (`run_owned`) and
    // singleflight probes live on `DaemonRuntime` and continue safely across disconnects.
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
}

async fn send_response(
    response: RpcResponse,
    subscription: Option<&mut ConnectionSubscription>,
    transport: &mut impl RpcFrameTransport,
    runtime: &DaemonRuntime,
) -> bool {
    if let Some(sub) = subscription
        && !sub.drain_ready(transport, runtime).await
    {
        return false;
    }
    if let Err(io_err) = transport.send_frame(&RpcFrame::Response(response)).await {
        log_connection_io_error("write", &io_err);
        return false;
    }
    true
}

async fn recv_optional_broadcast(
    subscription: Option<&mut ConnectionSubscription>,
) -> Result<BroadcastEnvelope, broadcast::error::RecvError> {
    match subscription {
        Some(sub) => sub.rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Processes a single broadcast notification or lag recovery; returns `false` if the connection
/// must close.
async fn handle_broadcast_event<T>(
    res: Result<BroadcastEnvelope, broadcast::error::RecvError>,
    subscription: &mut Option<ConnectionSubscription>,
    transport: &mut T,
    runtime: &DaemonRuntime,
) -> bool
where
    T: RpcFrameTransport,
{
    match res {
        Ok(envelope) => {
            let Some(sub) = subscription.as_mut() else {
                return true;
            };
            sub.deliver(envelope, transport).await
        }
        Err(broadcast::error::RecvError::Lagged(skipped)) => {
            let Some(sub) = subscription.as_mut() else {
                return true;
            };
            recover_lagged_subscriber(skipped, sub, transport, runtime).await
        }
        Err(broadcast::error::RecvError::Closed) => {
            *subscription = None;
            true
        }
    }
}

async fn send_broadcast_message<T>(transport: &mut T, msg: &BroadcastMessage) -> bool
where
    T: RpcFrameTransport,
{
    match msg.to_notification() {
        Ok(notif) => {
            if let Err(io_err) = transport.send_frame(&RpcFrame::Notification(notif)).await {
                log_connection_io_error("write", &io_err);
                return false;
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to serialize broadcast notification");
        }
    }
    true
}

/// Recovers a lagged subscriber by re-subscribing to drop stale pre-lag projections, replaying
/// missed canonical events from the store, and pushing a coherent projection snapshot paired with
/// its atomic `bus_seq` cut so queued pre-snapshot projections cannot regress client state.
async fn recover_lagged_subscriber<T>(
    skipped: u64,
    sub: &mut ConnectionSubscription,
    transport: &mut T,
    runtime: &DaemonRuntime,
) -> bool
where
    T: RpcFrameTransport,
{
    tracing::debug!(
        skipped,
        last_sent_seq = %sub.last_sent_seq,
        "subscriber lagged broadcast ring; replaying missed events and resyncing projections"
    );
    // Subscribe fresh BEFORE replaying/snapshotting so no live updates committed during recovery
    // are lost, and stale pre-lag projection frames are discarded.
    sub.rx = runtime.subscribe_broadcast();

    sync_events_and_projections(sub, transport, runtime).await
}

/// Replays missed canonical events after `sub.last_sent_seq`, captures a barrier-synchronized
/// snapshot of current non-event projections, sends them, and advances `sub.min_projection_bus_seq`
/// so older queued projections in `sub.rx` are skipped without regressing client state.
async fn sync_events_and_projections<T>(
    sub: &mut ConnectionSubscription,
    transport: &mut T,
    runtime: &DaemonRuntime,
) -> bool
where
    T: RpcFrameTransport,
{
    match replay_events_after(
        transport,
        runtime.store(),
        sub.last_sent_seq,
        sub.workspace_filter.as_ref(),
    )
    .await
    {
        Ok(latest_replayed) => {
            if latest_replayed > sub.last_sent_seq {
                sub.last_sent_seq = latest_replayed;
            }
        }
        Err(ReplayError::Io(io_err)) => {
            log_connection_io_error("write", &io_err);
            return false;
        }
        Err(ReplayError::Store(err)) => {
            tracing::warn!(error = %err, "failed to replay canonical events for subscriber");
            return false;
        }
    }

    let (cut_bus_seq, projections) = match runtime
        .snapshot_projections_at_boundary(sub.workspace_filter.as_ref())
        .await
    {
        Ok(snapshot) => snapshot,
        Err(err) => {
            tracing::warn!(error = %err, "failed to build projection resync snapshot");
            return false;
        }
    };

    for msg in projections {
        if !send_broadcast_message(transport, &msg).await {
            return false;
        }
    }
    if cut_bus_seq > sub.min_projection_bus_seq {
        sub.min_projection_bus_seq = cut_bus_seq;
    }

    true
}

/// Processes a single incoming transport frame; returns `false` if the connection must close.
async fn handle_incoming_frame<T>(
    frame_result: Result<IncomingFrame, FrameReadError>,
    phase: &mut ConnectionPhase,
    subscription: &mut Option<ConnectionSubscription>,
    transport: &mut T,
    runtime: &Arc<DaemonRuntime>,
    tasks: &mut JoinSet<RpcResponse>,
) -> bool
where
    T: RpcFrameTransport,
{
    let line = match frame_result {
        Ok(IncomingFrame::Text(line)) => line,
        Ok(IncomingFrame::Control) => {
            if let Err(io_err) = transport.flush_control().await {
                log_connection_io_error("write", &io_err);
                return false;
            }
            return true;
        }
        Ok(IncomingFrame::PeerClose) => {
            transport.flush_peer_close().await;
            return false;
        }
        Ok(IncomingFrame::Eof) => return false,
        Err(FrameReadError::FrameTooLarge { max }) => {
            let err = RpcErrorObject::invalid_request(format!(
                "rpc frame exceeds maximum size of {max} bytes"
            ));
            let _ = transport
                .send_frame(&RpcFrame::Response(RpcResponse::err(None, err)))
                .await;
            transport.close().await;
            return false;
        }
        Err(FrameReadError::InvalidUtf8(utf8_err)) => {
            let err = RpcErrorObject::parse_error(format!(
                "incoming frame is not valid utf-8: {utf8_err}"
            ));
            let _ = transport
                .send_frame(&RpcFrame::Response(RpcResponse::err(None, err)))
                .await;
            if matches!(phase, ConnectionPhase::AwaitingHello) {
                transport.close().await;
                return false;
            }
            return true;
        }
        Err(FrameReadError::InvalidFrame(detail)) => {
            let err = RpcErrorObject::invalid_request(detail);
            let _ = transport
                .send_frame(&RpcFrame::Response(RpcResponse::err(None, err)))
                .await;
            if matches!(phase, ConnectionPhase::AwaitingHello) {
                transport.close().await;
                return false;
            }
            return true;
        }
        Err(FrameReadError::Io(io_err)) => {
            log_connection_io_error("read", &io_err);
            return false;
        }
        Err(FrameReadError::Protocol(detail)) => {
            tracing::debug!(error = %detail, "closing client connection after transport protocol error");
            return false;
        }
    };

    let action = match decode_frame(&line) {
        Ok(frame) => dispatch_frame(frame, phase, runtime).await,
        Err(proto_err) => {
            let resp = RpcResponse::err(None, map_protocol_error(&proto_err));
            if matches!(phase, ConnectionPhase::AwaitingHello) {
                FrameAction::RespondAndClose(resp)
            } else {
                FrameAction::Respond(resp)
            }
        }
    };

    match action {
        FrameAction::Continue => true,
        FrameAction::Respond(resp) => {
            send_response(resp, subscription.as_mut(), transport, runtime).await
        }
        FrameAction::RespondAndClose(resp) => {
            if let Err(io_err) = transport.send_frame(&RpcFrame::Response(resp)).await {
                log_connection_io_error("write", &io_err);
            }
            transport.close().await;
            false
        }
        FrameAction::Spawn(request) => {
            let task_runtime = Arc::clone(runtime);
            tasks.spawn(async move { execute_request(request, &task_runtime).await });
            true
        }
        FrameAction::Subscribe {
            response,
            rx,
            after_seq,
            workspace_filter,
        } => {
            let mut sub = ConnectionSubscription {
                rx,
                workspace_filter,
                last_sent_seq: after_seq,
                min_projection_bus_seq: 0,
            };
            // Deliver initial replay and the complete projection burst (`catalog.snapshot`,
            // thread/focus/quota projections) before `RpcResponse` so callers observe a
            // fully hydrated, consistent state as soon as `system.subscribe_events` resolves.
            if !sync_events_and_projections(&mut sub, transport, runtime).await {
                return false;
            }
            if let Err(io_err) = transport.send_frame(&RpcFrame::Response(response)).await {
                log_connection_io_error("write", &io_err);
                return false;
            }
            *subscription = Some(sub);
            true
        }
    }
}

enum ReplayError {
    Io(io::Error),
    Store(String),
}

async fn replay_events_after<T>(
    transport: &mut T,
    store: &dyn Store,
    after_seq: EventSeq,
    workspace_filter: Option<&WorkspaceId>,
) -> Result<EventSeq, ReplayError>
where
    T: RpcFrameTransport,
{
    let mut cursor = after_seq;

    loop {
        let batch = store
            .list_workspace_events_after(cursor, workspace_filter, REPLAY_BATCH_SIZE)
            .await
            .map_err(|err| ReplayError::Store(err.to_string()))?;

        let count = batch.len();
        for item in batch {
            let seq = item.event.seq;
            let dto = stored_event_to_dto(item.event);
            let notif_payload = EventAppendedNotification {
                seq: dto.seq,
                thread_id: dto.thread_id,
                workspace_id: item.workspace_id,
                turn_id: dto.turn_id,
                payload: dto.payload,
                created_at_ms: dto.created_at_ms,
            };
            let params = serde_json::to_value(notif_payload)
                .map_err(|err| ReplayError::Store(err.to_string()))?;
            let notif = RpcNotification::new(NOTIF_EVENT_APPENDED, Some(params));
            transport
                .send_frame(&RpcFrame::Notification(notif))
                .await
                .map_err(ReplayError::Io)?;
            cursor = seq;
        }

        if count < REPLAY_BATCH_SIZE {
            break;
        }
    }

    Ok(cursor)
}

async fn dispatch_frame(
    frame: RpcFrame,
    phase: &mut ConnectionPhase,
    runtime: &Arc<DaemonRuntime>,
) -> FrameAction {
    match *phase {
        ConnectionPhase::AwaitingHello => {
            handle_handshake_frame(frame, phase, runtime.store()).await
        }
        ConnectionPhase::Ready { client_kind } => {
            handle_ready_frame(frame, client_kind, runtime).await
        }
    }
}

async fn handle_handshake_frame(
    frame: RpcFrame,
    phase: &mut ConnectionPhase,
    store: &dyn Store,
) -> FrameAction {
    let RpcFrame::Request(req) = frame else {
        return FrameAction::RespondAndClose(RpcResponse::err(
            None,
            RpcErrorObject::invalid_request("first frame must be a system.hello request"),
        ));
    };

    if req.method != METHOD_SYSTEM_HELLO {
        return FrameAction::RespondAndClose(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_request(format!(
                "handshake required: first request must be {METHOD_SYSTEM_HELLO}"
            )),
        ));
    }

    let Some(params_val) = req.params else {
        return FrameAction::RespondAndClose(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("missing system.hello params"),
        ));
    };

    let params: SystemHelloParams = match serde_json::from_value(params_val) {
        Ok(params) => params,
        Err(err) => {
            return FrameAction::RespondAndClose(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::invalid_params(format!("invalid system.hello params: {err}")),
            ));
        }
    };

    if params.protocol_version != PROTOCOL_VERSION {
        let mut error = RpcErrorObject::invalid_params(format!(
            "unsupported protocol_version {}: server requires {PROTOCOL_VERSION}",
            params.protocol_version
        ));
        error.data = Some(RpcErrorData::Raw(json!({
            "expected_protocol_version": PROTOCOL_VERSION,
            "actual_protocol_version": params.protocol_version,
        })));
        return FrameAction::RespondAndClose(RpcResponse::err(Some(req.id), error));
    }

    let latest_event_seq = match store.latest_event_seq().await {
        Ok(seq) => seq,
        Err(err) => {
            return FrameAction::RespondAndClose(RpcResponse::err(
                Some(req.id),
                map_store_error(&err),
            ));
        }
    };

    let result = SystemHelloResult {
        harnd_version: env!("CARGO_PKG_VERSION").to_owned(),
        host_arch: std::env::consts::ARCH.to_owned(),
        host_os: std::env::consts::OS.to_owned(),
        latest_event_seq,
    };

    let payload = match serde_json::to_value(result) {
        Ok(value) => value,
        Err(err) => {
            return FrameAction::RespondAndClose(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::internal_error(format!(
                    "failed to serialize system.hello result: {err}"
                )),
            ));
        }
    };

    *phase = ConnectionPhase::Ready {
        client_kind: params.client_kind,
    };
    tracing::debug!(client_kind = ?params.client_kind, "completed system.hello handshake");
    FrameAction::Respond(RpcResponse::ok(req.id, payload))
}

async fn handle_ready_frame(
    frame: RpcFrame,
    _client_kind: ClientKind,
    runtime: &Arc<DaemonRuntime>,
) -> FrameAction {
    match frame {
        RpcFrame::Request(req) => handle_request(req, runtime).await,
        RpcFrame::Notification(notif) => {
            tracing::debug!(method = %notif.method, "ignoring unsupported client notification");
            FrameAction::Continue
        }
        RpcFrame::Response(_) => FrameAction::Respond(RpcResponse::err(
            None,
            RpcErrorObject::invalid_request("unexpected response frame from client"),
        )),
    }
}

async fn handle_request(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> FrameAction {
    if req.method == METHOD_SYSTEM_SUBSCRIBE_EVENTS {
        return handle_system_subscribe_events(req, runtime).await;
    }

    if req.method == METHOD_SYSTEM_HELLO {
        return FrameAction::Respond(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_request("system.hello handshake already completed"),
        ));
    }

    FrameAction::Spawn(req)
}

async fn execute_request(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> RpcResponse {
    match req.method.as_str() {
        METHOD_SYSTEM_STATUS => handle_system_status(req, runtime).await,
        METHOD_FS_LIST_DIR => {
            dispatch_optional_params(req, |params: FsListDirParams| runtime.fs_list_dir(params))
                .await
        }
        METHOD_PROJECT_LIST => {
            dispatch_optional_params(req, |params: ProjectListParams| {
                runtime.project_list(params)
            })
            .await
        }
        METHOD_PROJECT_ADD => {
            dispatch_required_params(req, |params: ProjectAddParams| runtime.project_add(params))
                .await
        }
        METHOD_PROJECT_REMOVE => {
            dispatch_required_params(req, |params: ProjectRemoveParams| {
                runtime.project_remove(params)
            })
            .await
        }
        METHOD_WORKSPACE_LIST => {
            dispatch_optional_params(req, |params: WorkspaceListParams| {
                runtime.workspace_list(params)
            })
            .await
        }
        METHOD_WORKSPACE_CREATE => {
            dispatch_required_params(req, |params: WorkspaceCreateParams| {
                runtime.workspace_create(params)
            })
            .await
        }
        METHOD_WORKSPACE_REMOVE => {
            dispatch_required_params(req, |params: WorkspaceRemoveParams| {
                runtime.workspace_remove(params)
            })
            .await
        }
        METHOD_WORKSPACE_REGISTER_LOCAL => {
            dispatch_required_params(req, |params: WorkspaceRegisterLocalParams| {
                runtime.workspace_register_local(params)
            })
            .await
        }
        METHOD_WORKSPACE_DIFF => {
            dispatch_required_params(req, |params: WorkspaceDiffParams| {
                runtime.workspace_diff(params)
            })
            .await
        }
        METHOD_ANNOTATION_LIST
        | METHOD_ANNOTATION_CREATE
        | METHOD_ANNOTATION_UPDATE
        | METHOD_ANNOTATION_DELETE
        | METHOD_ANNOTATION_SEND_BATCH => handle_annotation_request(req, runtime).await,
        METHOD_PROVIDER_LIST_INSTANCES => handle_provider_list_instances(req, runtime).await,
        METHOD_PROVIDER_ADD_INSTANCE => {
            dispatch_required_params(req, |params: ProviderAddInstanceParams| {
                runtime.provider_add_instance(params)
            })
            .await
        }
        METHOD_PROVIDER_SET_SYSTEM_PROMPT => {
            dispatch_required_params(req, |params: ProviderSetSystemPromptParams| {
                runtime.provider_set_system_prompt(params)
            })
            .await
        }
        METHOD_PROVIDER_PROBE_HEALTH => {
            dispatch_optional_params(req, |params: ProviderProbeHealthParams| {
                runtime.provider_probe_health(params)
            })
            .await
        }
        METHOD_PROVIDER_REFRESH_QUOTA => {
            dispatch_optional_params(req, |params: ProviderRefreshQuotaParams| {
                runtime.provider_refresh_quota(params)
            })
            .await
        }
        METHOD_THREAD_LIST
        | METHOD_THREAD_CREATE
        | METHOD_THREAD_QUEUE
        | METHOD_THREAD_SEND_MESSAGE
        | METHOD_THREAD_CANCEL_TURN
        | METHOD_THREAD_MARK_READ
        | METHOD_THREAD_RESOLVE_APPROVAL
        | METHOD_THREAD_ANSWER_QUESTION
        | METHOD_THREAD_EVENTS => handle_thread_request(req, runtime).await,
        _ => {
            let method = truncate_for_error(&req.method, MAX_ECHOED_METHOD_BYTES);
            RpcResponse::err(Some(req.id), RpcErrorObject::method_not_found(&method))
        }
    }
}

async fn handle_annotation_request(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> RpcResponse {
    match req.method.as_str() {
        METHOD_ANNOTATION_LIST => {
            dispatch_required_params(req, |params: AnnotationListParams| {
                runtime.annotation_list(params)
            })
            .await
        }
        METHOD_ANNOTATION_CREATE => {
            dispatch_required_params(req, |params: AnnotationCreateParams| {
                runtime.annotation_create(params)
            })
            .await
        }
        METHOD_ANNOTATION_UPDATE => {
            dispatch_required_params(req, |params: AnnotationUpdateParams| {
                runtime.annotation_update(params)
            })
            .await
        }
        METHOD_ANNOTATION_DELETE => {
            dispatch_required_params(req, |params: AnnotationDeleteParams| {
                runtime.annotation_delete(params)
            })
            .await
        }
        METHOD_ANNOTATION_SEND_BATCH => {
            dispatch_required_params(req, |params: AnnotationSendBatchParams| {
                runtime.annotation_send_batch(params)
            })
            .await
        }
        _ => unreachable!("handle_annotation_request called with non-annotation method"),
    }
}

async fn handle_thread_request(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> RpcResponse {
    match req.method.as_str() {
        METHOD_THREAD_LIST => {
            dispatch_optional_params(req, |params: ThreadListParams| runtime.thread_list(params))
                .await
        }
        METHOD_THREAD_CREATE => {
            dispatch_required_params(req, |params: ThreadCreateParams| {
                runtime.thread_create(params)
            })
            .await
        }
        METHOD_THREAD_QUEUE => {
            dispatch_required_params(req, |params: ThreadQueueParams| {
                runtime.thread_queue(params)
            })
            .await
        }
        METHOD_THREAD_SEND_MESSAGE => {
            dispatch_required_params(req, |params: ThreadSendMessageParams| {
                runtime.thread_send_message(params)
            })
            .await
        }
        METHOD_THREAD_CANCEL_TURN => {
            dispatch_required_params(req, |params: ThreadCancelTurnParams| {
                runtime.thread_cancel_turn(params)
            })
            .await
        }
        METHOD_THREAD_MARK_READ => {
            dispatch_required_params(req, |params: ThreadMarkReadParams| {
                runtime.thread_mark_read(params)
            })
            .await
        }
        METHOD_THREAD_RESOLVE_APPROVAL => {
            dispatch_required_params(req, |params: ThreadResolveApprovalParams| {
                runtime.thread_resolve_approval(params)
            })
            .await
        }
        METHOD_THREAD_ANSWER_QUESTION => {
            dispatch_required_params(req, |params: ThreadAnswerQuestionParams| {
                runtime.thread_answer_question(params)
            })
            .await
        }
        METHOD_THREAD_EVENTS => {
            dispatch_required_params(req, |params: ThreadEventsParams| {
                runtime.thread_events(params)
            })
            .await
        }
        _ => {
            let method = truncate_for_error(&req.method, MAX_ECHOED_METHOD_BYTES);
            RpcResponse::err(Some(req.id), RpcErrorObject::method_not_found(&method))
        }
    }
}

async fn handle_system_status(req: RpcRequest, runtime: &DaemonRuntime) -> RpcResponse {
    if !is_empty_params(req.params.as_ref()) {
        return RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("system.status does not accept parameters"),
        );
    }

    let focus_counts = match runtime.store().focus_counts().await {
        Ok(counts) => counts,
        Err(err) => return RpcResponse::err(Some(req.id), map_store_error(&err)),
    };

    let status = SystemStatusResult {
        focus_counts,
        active_turns: runtime.active_turn_count(),
        memory_rss_bytes: system_probe::read_memory_rss_bytes(),
        cgroup_available: runtime.cgroup_available(),
    };

    encode_result(req.id, METHOD_SYSTEM_STATUS, status)
}

async fn handle_provider_list_instances(req: RpcRequest, runtime: &DaemonRuntime) -> RpcResponse {
    if !is_empty_params(req.params.as_ref()) {
        return RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("provider.list_instances does not accept parameters"),
        );
    }

    match runtime.provider_list_instances().await {
        Ok(result) => encode_result(req.id, METHOD_PROVIDER_LIST_INSTANCES, result),
        Err(err) => RpcResponse::err(Some(req.id), err),
    }
}

async fn handle_system_subscribe_events(req: RpcRequest, runtime: &DaemonRuntime) -> FrameAction {
    let params: SystemSubscribeEventsParams = match parse_optional_params(req.params, &req.method) {
        Ok(params) => params,
        Err(err) => return FrameAction::Respond(RpcResponse::err(Some(req.id), err)),
    };

    // Subscribe to the live broadcast channel BEFORE querying or replaying persisted history so
    // no live events committed during replay can slip through a gap.
    let rx = runtime.subscribe_broadcast();
    let latest_event_seq = match runtime.store().latest_event_seq().await {
        Ok(seq) => seq,
        Err(err) => {
            return FrameAction::Respond(RpcResponse::err(Some(req.id), map_store_error(&err)));
        }
    };

    let response = encode_result(
        req.id,
        METHOD_SYSTEM_SUBSCRIBE_EVENTS,
        SystemSubscribeEventsResult {
            subscribed: true,
            latest_event_seq,
        },
    );

    FrameAction::Subscribe {
        response,
        rx,
        after_seq: params.after_seq,
        workspace_filter: params.workspace_id,
    }
}

async fn dispatch_required_params<P, R, F, Fut>(req: RpcRequest, handler: F) -> RpcResponse
where
    P: DeserializeOwned,
    R: Serialize,
    F: FnOnce(P) -> Fut,
    Fut: std::future::Future<Output = Result<R, RpcErrorObject>>,
{
    let Some(raw) = req.params else {
        return RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params(format!("missing {} params", req.method)),
        );
    };
    let params: P = match serde_json::from_value(raw) {
        Ok(params) => params,
        Err(err) => {
            return RpcResponse::err(
                Some(req.id),
                RpcErrorObject::invalid_params(format!("invalid {} params: {err}", req.method)),
            );
        }
    };
    match handler(params).await {
        Ok(result) => encode_result(req.id, &req.method, result),
        Err(err) => RpcResponse::err(Some(req.id), err),
    }
}

async fn dispatch_optional_params<P, R, F, Fut>(req: RpcRequest, handler: F) -> RpcResponse
where
    P: DeserializeOwned + Default,
    R: Serialize,
    F: FnOnce(P) -> Fut,
    Fut: std::future::Future<Output = Result<R, RpcErrorObject>>,
{
    let params: P = match parse_optional_params(req.params, &req.method) {
        Ok(params) => params,
        Err(err) => return RpcResponse::err(Some(req.id), err),
    };
    match handler(params).await {
        Ok(result) => encode_result(req.id, &req.method, result),
        Err(err) => RpcResponse::err(Some(req.id), err),
    }
}

fn parse_optional_params<P>(raw: Option<Value>, method: &str) -> Result<P, RpcErrorObject>
where
    P: DeserializeOwned + Default,
{
    match raw {
        None => Ok(P::default()),
        Some(Value::Object(map)) if map.is_empty() => Ok(P::default()),
        Some(value) => serde_json::from_value(value).map_err(|err| {
            RpcErrorObject::invalid_params(format!("invalid {method} params: {err}"))
        }),
    }
}

fn encode_result<R: Serialize>(
    id: harn_protocol::RequestId,
    method: &str,
    result: R,
) -> RpcResponse {
    match serde_json::to_value(result) {
        Ok(payload) => RpcResponse::ok(id, payload),
        Err(err) => RpcResponse::err(
            Some(id),
            RpcErrorObject::internal_error(format!("failed to serialize {method} result: {err}")),
        ),
    }
}

fn truncate_for_error(value: &str, max_bytes: usize) -> std::borrow::Cow<'_, str> {
    if value.len() <= max_bytes {
        return std::borrow::Cow::Borrowed(value);
    }
    let end = value.floor_char_boundary(max_bytes);
    std::borrow::Cow::Owned(format!("{}...", &value[..end]))
}

fn is_empty_params(params: Option<&Value>) -> bool {
    match params {
        None => true,
        Some(Value::Object(map)) => map.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(_) => false,
    }
}

fn log_connection_io_error(direction: &'static str, err: &io::Error) {
    match err.kind() {
        io::ErrorKind::BrokenPipe
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::UnexpectedEof => {
            tracing::debug!(direction, error = %err, "client disconnected");
        }
        _ => {
            tracing::warn!(direction, error = %err, "client connection i/o error");
        }
    }
}

#[cfg(test)]
mod tests {
    use harn_agent::DriverError;
    use harn_protocol::{
        DriverKind, RPC_CODE_DRIVER_UNAVAILABLE, RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS,
        RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_NOT_FOUND, RPC_CODE_RATE_LIMITED, RpcErrorKind,
        ThreadId,
    };
    use harn_store::StoreError;

    use super::*;
    use crate::runtime::map_driver_error;

    #[test]
    fn maps_store_errors_to_structured_rpc_codes() {
        let not_found = StoreError::NotFound {
            entity: "thread",
            id: "thr_missing".to_owned(),
        };
        let mapped_not_found = map_store_error(&not_found);
        assert_eq!(mapped_not_found.code, RPC_CODE_NOT_FOUND);
        assert_eq!(mapped_not_found.kind(), Some(&RpcErrorKind::NotFound));

        let invalid_transition = StoreError::InvalidStateTransition {
            entity: "thread",
            id: "thr_1".to_owned(),
            reason: "already running".to_owned(),
        };
        let mapped_transition = map_store_error(&invalid_transition);
        assert_eq!(mapped_transition.code, RPC_CODE_INVALID_STATE_TRANSITION);
        assert_eq!(
            mapped_transition.kind(),
            Some(&RpcErrorKind::InvalidStateTransition)
        );

        let closed = StoreError::Closed;
        let mapped_closed = map_store_error(&closed);
        assert_eq!(mapped_closed.code, RPC_CODE_INTERNAL_ERROR);
        assert_eq!(mapped_closed.kind(), None);

        let constraint = StoreError::ConstraintViolation {
            message: "UNIQUE failed".to_owned(),
        };
        assert_eq!(map_store_error(&constraint).code, RPC_CODE_INTERNAL_ERROR);
    }

    #[test]
    fn maps_driver_errors_to_section_4_4_rpc_codes() {
        let missing = DriverError::CliNotInstalled {
            driver: DriverKind::Codex,
            detail: "not on PATH".to_owned(),
            install_hint: Some("npm i -g @openai/codex".to_owned()),
        };
        let mapped_missing = map_driver_error(&missing);
        assert_eq!(mapped_missing.code, RPC_CODE_DRIVER_UNAVAILABLE);
        assert_eq!(
            mapped_missing.kind(),
            Some(&RpcErrorKind::DriverUnavailable {
                install_hint: Some("npm i -g @openai/codex".to_owned()),
            })
        );

        let rate_limited = DriverError::RateLimited {
            message: "slow down".to_owned(),
            reset_at_ms: Some(1_800_000_000_000),
        };
        let mapped_rl = map_driver_error(&rate_limited);
        assert_eq!(mapped_rl.code, RPC_CODE_RATE_LIMITED);
        assert_eq!(
            mapped_rl.kind(),
            Some(&RpcErrorKind::RateLimited {
                reset_at_ms: Some(1_800_000_000_000),
            })
        );

        let bad_mode = DriverError::UnsupportedPermissionMode {
            mode: "yolo".to_owned(),
            reason: "unknown".to_owned(),
        };
        assert_eq!(map_driver_error(&bad_mode).code, RPC_CODE_INVALID_PARAMS);

        let bad_approval = DriverError::InvalidApproval {
            approval_id: "apr_1".to_owned(),
            reason: "expired".to_owned(),
        };
        assert_eq!(
            map_driver_error(&bad_approval).code,
            RPC_CODE_INVALID_STATE_TRANSITION
        );
    }

    #[test]
    fn truncates_overlong_method_names_on_utf8_boundaries() {
        assert_eq!(truncate_for_error("system.status", 128), "system.status");
        assert_eq!(truncate_for_error("中文测试", 5), "中...");
    }

    #[tokio::test]
    async fn projection_cut_skips_stale_queued_projections_and_delivers_newer_ones() {
        use crate::events::EventBus;
        use harn_protocol::{
            ApprovalId, EventPayload, FocusCounts, NOTIF_THREAD_STATUS_CHANGED, ThreadStatus,
            ThreadStatusChangedNotification, TurnCompletedEvent, TurnId,
        };

        let bus = EventBus::new();
        let rx = bus.subscribe();
        let ws = WorkspaceId::try_new("ws_cut_1").unwrap();
        let thr = ThreadId::try_new("thr_cut_1").unwrap();
        let turn = TurnId::try_new("trn_cut_1").unwrap();

        // Simulate projections emitted while a subscriber's replay was running.
        bus.publish_thread_status(ThreadStatusChangedNotification {
            thread_id: thr.clone(),
            workspace_id: ws.clone(),
            status: ThreadStatus::Running {
                turn_id: turn.clone(),
            },
        });
        bus.publish_thread_status(ThreadStatusChangedNotification {
            thread_id: thr.clone(),
            workspace_id: ws.clone(),
            status: ThreadStatus::NeedsDecision {
                turn_id: turn.clone(),
                approval_id: ApprovalId::try_new("apr_old").unwrap(),
            },
        });
        bus.publish_focus_counts(FocusCounts {
            needs_decision: 1,
            ready: 0,
            error: 0,
        });
        bus.publish_catalog_changed(
            harn_protocol::CatalogChangedNotification::WorkspacesRemoved {
                removed_workspace_ids: vec![WorkspaceId::try_new("ws_old").unwrap()],
                detached_child_ids: vec![],
            },
        );
        let cut_bus_seq = bus.current_seq();

        // Emit a post-snapshot canonical event and a newer status.
        bus.publish_event(EventAppendedNotification {
            seq: EventSeq::new(10),
            thread_id: thr.clone(),
            workspace_id: ws.clone(),
            turn_id: Some(turn.clone()),
            payload: EventPayload::TurnCompleted(TurnCompletedEvent {
                turn_id: turn,
                duration_ms: None,
            }),
            created_at_ms: 1_000,
        });
        bus.publish_thread_status(ThreadStatusChangedNotification {
            thread_id: thr.clone(),
            workspace_id: ws.clone(),
            status: ThreadStatus::Idle,
        });

        let mut transport = NdjsonTransport::new(tokio::io::empty(), Vec::<u8>::new());
        let mut sub = ConnectionSubscription {
            rx,
            workspace_filter: None,
            last_sent_seq: EventSeq::new(9),
            min_projection_bus_seq: cut_bus_seq,
        };

        while let Ok(env) = sub.rx.try_recv() {
            assert!(sub.deliver(env, &mut transport).await);
        }

        let output = String::from_utf8(transport.writer).unwrap();
        let frames: Vec<RpcNotification> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        // Only the canonical event and post-cut Idle status remain.
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].method, NOTIF_EVENT_APPENDED);
        assert_eq!(frames[1].method, NOTIF_THREAD_STATUS_CHANGED);
        let status_notif: ThreadStatusChangedNotification =
            serde_json::from_value(frames[1].params.clone().unwrap()).unwrap();
        assert_eq!(status_notif.status, ThreadStatus::Idle);
    }
}
