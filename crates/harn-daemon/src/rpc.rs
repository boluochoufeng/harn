//! Per-connection JSON-RPC 2.0 transport loop, backpressure, event replay, and live push.

mod dispatch;
mod ws;

use std::fmt;
use std::future::Future;
use std::io;
use std::sync::Arc;

use harn_protocol::{
    EventAppendedNotification, EventSeq, MAX_FRAME_BYTES, NOTIF_EVENT_APPENDED, RpcErrorObject,
    RpcFrame, RpcNotification, RpcRequest, RpcResponse, ThreadStreamSnapshotNotification,
    WorkspaceId, decode_frame,
};
use harn_store::Store;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::{broadcast, watch};
use tokio::task::{JoinError, JoinSet};

use crate::framing::{BoundedLineReader, FramingError, map_protocol_error, write_rpc_frame};
use crate::runtime::{
    BridgeIdentity, BroadcastEnvelope, BroadcastMessage, DaemonRuntime, ShutdownCommit,
    StreamEnvelope, StreamMessage, stored_event_to_dto,
};
use dispatch::{dispatch_frame, execute_request, execute_worker_bridge_request};
pub(crate) use ws::serve_ws_connection;

/// Page size used when replaying historical events after `after_seq` or broadcast lag.
const REPLAY_BATCH_SIZE: usize = 256;

/// Maximum concurrent in-flight JSON-RPC requests accepted on a single client connection before
/// pausing frame reads for backpressure.
const MAX_IN_FLIGHT_REQUESTS_PER_CONN: usize = 64;

/// Internal first-frame handshake method spoken only by `harnd mcp-worker-bridge` over Unix sockets.
pub(crate) const METHOD_WORKER_BRIDGE_HELLO: &str = "internal.worker_bridge_hello";

/// Parameters for [`METHOD_WORKER_BRIDGE_HELLO`]; redacts the bearer token in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkerBridgeHelloParams {
    /// Wire protocol version spoken by the bridge (must match [`harn_protocol::PROTOCOL_VERSION`]).
    pub(crate) protocol_version: u32,
    /// One-shot session launch credential redeemed during handshake.
    pub(crate) bootstrap_token: String,
}

impl fmt::Debug for WorkerBridgeHelloParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerBridgeHelloParams")
            .field("protocol_version", &self.protocol_version)
            .field("bootstrap_token", &"[REDACTED]")
            .finish()
    }
}

/// Limits bridge authentication to the local daemon socket.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TransportKind {
    /// Allows local bridges to redeem a launch token.
    Unix,
    /// Serves ordinary clients through the loopback listener.
    WebSocket,
}

enum ConnectionPhase {
    AwaitingHello(TransportKind),
    Ready(TransportKind),
    WorkerBridge(BridgeIdentity),
}

struct ConnectionSubscription {
    rx: broadcast::Receiver<BroadcastEnvelope>,
    stream_rx: broadcast::Receiver<StreamEnvelope>,
    workspace_filter: Option<WorkspaceId>,
    last_sent_seq: EventSeq,
    /// Last bus sequence superseded by the latest non-event projection snapshot.
    min_projection_bus_seq: u64,
    /// Last live update included in the most recent stream snapshot.
    min_stream_seq: u64,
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
        send_notification(transport, envelope.message.to_notification()).await
    }

    async fn handle_stream(
        &mut self,
        result: Result<StreamEnvelope, broadcast::error::RecvError>,
        transport: &mut impl RpcFrameTransport,
        runtime: &DaemonRuntime,
    ) -> bool {
        match result {
            Ok(env) => {
                if env.stream_seq <= self.min_stream_seq
                    || !env
                        .message
                        .matches_workspace(self.workspace_filter.as_ref())
                {
                    return true;
                }
                send_notification(transport, env.message.to_notification()).await
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                self.stream_rx = runtime.subscribe_streams();
                let (cut, snapshots) = runtime.snapshot_streams(self.workspace_filter.as_ref());
                self.send_stream_snapshots(transport, cut, snapshots).await
            }
            Err(broadcast::error::RecvError::Closed) => false,
        }
    }

    async fn send_stream_snapshots(
        &mut self,
        transport: &mut impl RpcFrameTransport,
        cut: u64,
        snapshots: Vec<ThreadStreamSnapshotNotification>,
    ) -> bool {
        for snapshot in snapshots {
            if !send_notification(
                transport,
                StreamMessage::Snapshot(snapshot).to_notification(),
            )
            .await
            {
                return false;
            }
        }
        self.min_stream_seq = cut;
        true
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
    RespondThenShutdown {
        response: RpcResponse,
        commit: ShutdownCommit,
    },
    Spawn(RpcRequest, Option<BridgeIdentity>),
    Subscribe {
        response: RpcResponse,
        rx: broadcast::Receiver<BroadcastEnvelope>,
        stream_rx: broadcast::Receiver<StreamEnvelope>,
        after_seq: EventSeq,
        workspace_filter: Option<WorkspaceId>,
    },
}

enum ConnLoopEvent {
    Frame(Result<IncomingFrame, FrameReadError>),
    Broadcast(Result<BroadcastEnvelope, broadcast::error::RecvError>),
    Stream(Result<StreamEnvelope, broadcast::error::RecvError>),
    TaskDone(Result<RpcResponse, JoinError>),
    Shutdown,
}

/// One incoming item produced by a cancel-safe RPC frame transport.
enum IncomingFrame {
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
enum FrameReadError {
    FrameTooLarge { max: usize },
    InvalidUtf8(String),
    InvalidFrame(String),
    Io(io::Error),
    Protocol(String),
}

/// Cancel-safe RPC frame transport shared by Unix NDJSON sockets and loopback `WebSockets`.
trait RpcFrameTransport: Send {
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
    serve_transport(transport, TransportKind::Unix, runtime, shutdown_rx).await;
}

/// Serves one client connection over any cancel-safe [`RpcFrameTransport`] until EOF, close, or
/// daemon shutdown, dispatching post-handshake JSON-RPC requests concurrently without head-of-line
/// blocking while serializing all outbound frames on the connection loop.
async fn serve_transport<T>(
    mut transport: T,
    kind: TransportKind,
    runtime: Arc<DaemonRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    T: RpcFrameTransport,
{
    let mut phase = ConnectionPhase::AwaitingHello(kind);
    let mut subscription: Option<ConnectionSubscription> = None;
    let mut tasks: JoinSet<RpcResponse> = JoinSet::new();

    loop {
        if *shutdown_rx.borrow() {
            transport.close().await;
            break;
        }

        let (rx, stream_rx) = match subscription.as_mut() {
            Some(sub) => (Some(&mut sub.rx), Some(&mut sub.stream_rx)),
            None => (None, None),
        };
        let loop_event = tokio::select! {
            res = transport.next_frame(), if tasks.len() < MAX_IN_FLIGHT_REQUESTS_PER_CONN => {
                ConnLoopEvent::Frame(res)
            }
            Some(res) = tasks.join_next(), if !tasks.is_empty() => ConnLoopEvent::TaskDone(res),
            msg = recv_optional(rx) => ConnLoopEvent::Broadcast(msg),
            msg = recv_optional(stream_rx) => ConnLoopEvent::Stream(msg),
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
            ConnLoopEvent::Stream(res) => {
                let sub = subscription
                    .as_mut()
                    .expect("only a subscribed stream can receive updates");
                if !sub.handle_stream(res, &mut transport, &runtime).await {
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

/// Waits for the next broadcast when a receiver exists.
///
/// # Cancel safety
/// Dropping this future leaves an unread message in the broadcast ring.
async fn recv_optional<T: Clone>(
    receiver: Option<&mut broadcast::Receiver<T>>,
) -> Result<T, broadcast::error::RecvError> {
    match receiver {
        Some(rx) => rx.recv().await,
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

async fn send_notification<T>(
    transport: &mut T,
    notification: Result<RpcNotification, serde_json::Error>,
) -> bool
where
    T: RpcFrameTransport,
{
    match notification {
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
    sub.stream_rx = runtime.subscribe_streams();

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

    let (cut_bus_seq, cut_stream_seq, projections, stream_snapshots) = match runtime
        .snapshot_projections_at_boundary(sub.workspace_filter.as_ref())
        .await
    {
        Ok(snapshot) => snapshot,
        Err(err) => {
            tracing::warn!(error = %err, "failed to build projection resync snapshot");
            return false;
        }
    };

    let (end, frames) = projections
        .split_last()
        .expect("every snapshot ends with a projection boundary");
    for msg in frames {
        if !send_notification(transport, msg.to_notification()).await {
            return false;
        }
    }
    if cut_bus_seq > sub.min_projection_bus_seq {
        sub.min_projection_bus_seq = cut_bus_seq;
    }

    sub.send_stream_snapshots(transport, cut_stream_seq, stream_snapshots)
        .await
        && send_notification(transport, end.to_notification()).await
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
            if matches!(phase, ConnectionPhase::AwaitingHello(_)) {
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
            if matches!(phase, ConnectionPhase::AwaitingHello(_)) {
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
            if matches!(phase, ConnectionPhase::AwaitingHello(_)) {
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
        FrameAction::RespondThenShutdown { response, commit } => {
            if let Err(io_err) = transport.send_frame(&RpcFrame::Response(response)).await {
                log_connection_io_error("write", &io_err);
            }
            transport.close().await;
            commit.trigger();
            false
        }
        FrameAction::Spawn(request, bridge) => {
            let task_runtime = Arc::clone(runtime);
            tasks.spawn(async move {
                match bridge {
                    Some(identity) => {
                        execute_worker_bridge_request(request, identity, &task_runtime).await
                    }
                    None => execute_request(request, &task_runtime).await,
                }
            });
            true
        }
        FrameAction::Subscribe {
            response,
            rx,
            stream_rx,
            after_seq,
            workspace_filter,
        } => {
            let mut sub = ConnectionSubscription {
                rx,
                stream_rx,
                min_stream_seq: 0,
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
    use super::*;
    use harn_protocol::ThreadId;

    #[tokio::test]
    async fn stream_lag_recovers_in_memory_without_consuming_pending_decisions() {
        use crate::drivers::DriverRegistry;
        use crate::runtime::EventBus;
        use futures_util::FutureExt;
        use harn_protocol::{
            ApprovalAction, ApprovalId, ApprovalRequestedEvent, EventPayload,
            NOTIF_THREAD_STATUS_CHANGED, NOTIF_THREAD_STREAM_SNAPSHOT, StreamDelta,
            StreamSnapshotItem, ThreadStatus, ThreadStatusChangedNotification,
            ThreadStreamDeltaNotification, TurnId,
        };

        let store = Arc::new(harn_store::TursoStore::open(":memory:").await.unwrap());
        store.migrate().await.unwrap();
        let runtime = DaemonRuntime::initialize(
            store.clone(),
            DriverRegistry::empty(),
            Arc::new(harn_vcs::GitVcs::new()),
            harn_ledger::AccountHomes::new(std::env::temp_dir()),
            std::env::temp_dir(),
            watch::channel(false).0,
            crate::server::test_identity(),
            None,
        )
        .await
        .unwrap();
        let ws = WorkspaceId::try_new("ws_lag").unwrap();
        let thread = ThreadId::try_new("thr_lag").unwrap();
        let turn = TurnId::try_new("trn_lag").unwrap();
        let approval = ApprovalId::try_new("apr_lag").unwrap();
        let bus = EventBus::new();
        let mut sub = ConnectionSubscription {
            rx: bus.subscribe(),
            stream_rx: runtime.subscribe_streams(),
            workspace_filter: Some(ws.clone()),
            last_sent_seq: EventSeq::ZERO,
            min_projection_bus_seq: 0,
            min_stream_seq: 0,
        };
        bus.publish_thread_status(ThreadStatusChangedNotification {
            thread_id: thread.clone(),
            workspace_id: ws.clone(),
            status: ThreadStatus::NeedsDecision {
                turn_id: turn.clone(),
                approval_id: approval.clone(),
            },
        });
        bus.publish_event(EventAppendedNotification {
            seq: EventSeq::new(1),
            thread_id: thread.clone(),
            workspace_id: ws.clone(),
            turn_id: Some(turn.clone()),
            created_at_ms: 1,
            payload: EventPayload::ApprovalRequested(ApprovalRequestedEvent {
                approval_id: approval,
                tool_call_id: None,
                auto_review: None,
                action: ApprovalAction::CommandExecution {
                    command: "cargo test".into(),
                    cwd: None,
                    reason: None,
                },
                options: Vec::new(),
            }),
        });
        let chunk = ThreadStreamDeltaNotification {
            thread_id: thread,
            workspace_id: ws,
            turn_id: turn,
            created_at_ms: 2,
            delta: StreamDelta::ToolOutput {
                tool_call_id: "tool".into(),
                delta: "x".into(),
            },
        };
        let count = crate::runtime::STREAM_BUS_CAPACITY + 1;
        for _ in 0..count {
            runtime.streams.push_delta(chunk.clone());
        }
        let lag = sub.stream_rx.recv().await;
        assert!(matches!(lag, Err(broadcast::error::RecvError::Lagged(_))));
        let stale = sub.stream_rx.try_recv().unwrap();
        let mut transport = NdjsonTransport::new(tokio::io::empty(), Vec::<u8>::new());
        // A projection resync would block behind this guard. In-memory recovery needs no yield.
        let catalog = runtime.lock_catalog_mutation().await;
        assert_eq!(
            sub.handle_stream(lag, &mut transport, &runtime)
                .now_or_never(),
            Some(true)
        );
        drop(catalog);
        assert_eq!(sub.min_stream_seq, count as u64);
        assert!(sub.handle_stream(Ok(stale), &mut transport, &runtime).await);
        assert_eq!(sub.last_sent_seq, EventSeq::ZERO);
        assert!(sub.drain_ready(&mut transport, &runtime).await);
        runtime.streams.push_delta(chunk);
        let next = sub.stream_rx.try_recv().unwrap();
        assert_eq!(next.stream_seq, sub.min_stream_seq + 1);
        assert!(sub.handle_stream(Ok(next), &mut transport, &runtime).await);
        let frames: Vec<RpcNotification> = String::from_utf8(transport.writer)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            frames.iter().map(|f| f.method.as_str()).collect::<Vec<_>>(),
            [
                NOTIF_THREAD_STREAM_SNAPSHOT,
                NOTIF_THREAD_STATUS_CHANGED,
                NOTIF_EVENT_APPENDED,
                harn_protocol::NOTIF_THREAD_STREAM_DELTA,
            ]
        );
        let snapshot: ThreadStreamSnapshotNotification =
            serde_json::from_value(frames[0].params.clone().unwrap()).unwrap();
        assert!(
            matches!(snapshot.items.as_slice(), [StreamSnapshotItem::ToolOutput {output,..}] if output == &"x".repeat(count))
        );
        runtime.shutdown().await.unwrap();
        drop(runtime);
        Arc::try_unwrap(store).unwrap().close().await.unwrap();
    }

    #[tokio::test]
    async fn projection_cut_skips_stale_queued_projections_and_delivers_newer_ones() {
        use crate::runtime::EventBus;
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
            stream_rx: broadcast::channel(1).1,
            min_stream_seq: 0,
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
