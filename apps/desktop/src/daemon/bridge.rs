//! Dedicated single-threaded Tokio runtime owning `DaemonClient` outside GPUI's UI thread.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::mpsc as std_mpsc;
use std::thread;
use std::time::Duration;

use harn_client::{
    ClientConfig, ClientError, ClientHandle, DaemonClient, NotificationReceiver, ServerNotification,
};
use harn_protocol::SystemSubscribeEventsParams;
use tokio::runtime::Builder as RuntimeBuilder;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time;

use super::state::{DaemonErrorReport, DaemonEvent, DaemonSnapshot, Event, SessionGen};
use crate::catalog::{DaemonOpId, Projection, Update};

/// OS thread name assigned to the background Unix socket I/O runtime.
const DAEMON_IO_THREAD_NAME: &str = "harn-daemon-io";

/// Maximum wait for outbound Unix socket shutdown, fitting inside GPUI's 200ms quit budget.
const GRACEFUL_CLOSE_TIMEOUT: Duration = Duration::from_millis(150);

/// Error returned when spawning the background daemon I/O thread or Tokio runtime fails.
#[derive(Debug, thiserror::Error)]
pub(super) enum DaemonBridgeError {
    /// Building the single-threaded Tokio runtime failed inside the background thread.
    #[error("failed to initialize daemon i/o runtime: {0}")]
    RuntimeInit(#[source] io::Error),
    /// Spawning the background OS thread failed.
    #[error("failed to spawn daemon i/o thread: {0}")]
    ThreadSpawn(#[source] io::Error),
}

/// Bounds queued UI changes independently of the client's wire queue.
const EVENT_CAPACITY: usize = 256;

type RpcTask = Pin<Box<dyn Future<Output = Result<Completion, ClientError>> + Send>>;
type Rpc = Box<dyn FnOnce(ClientHandle) -> RpcTask + Send>;

enum DaemonCommand {
    Connect(SessionGen, DaemonOpId, ClientConfig),
    Request(SessionGen, Rpc),
    Disconnect(SessionGen),
    Shutdown,
}

/// Determines whether a dropped result receiver cancels a pending call.
pub(super) enum Lifetime {
    /// Stops a read-only lookup once the caller stops listening.
    Receiver,
    /// Preserves writes until the server replies or the session ends.
    Session,
}

enum Completion {
    Cancelled,
    Subscribed,
    Ready(Event),
}

fn status(id: DaemonOpId) -> Rpc {
    Box::new(move |handle| {
        Box::pin(async move {
            let result = match handle.status().await {
                Err(e @ (ClientError::Connection(_) | ClientError::Closed)) => return Err(e),
                other => other.map_err(|e| DaemonErrorReport::from_client_error(&e)),
            };
            Ok(Completion::Ready(Event::Status(id, result)))
        })
    })
}

/// Non-blocking handle controlling the background single-threaded Tokio `DaemonClient` worker.
///
/// Dropping the handle initiates shutdown without blocking or joining the OS thread. Call
/// [`Self::initiate_shutdown`] and [`Self::wait_stopped`] in async contexts when waiting for full
/// runtime teardown is desired.
#[derive(Debug)]
pub(super) struct DaemonBridge {
    cmd_tx: Option<mpsc::UnboundedSender<DaemonCommand>>,
    stopped_rx: watch::Receiver<bool>,
}

struct StoppedGuard(watch::Sender<bool>);

impl Drop for StoppedGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

impl DaemonBridge {
    /// Spawns the named background OS thread hosting a `current_thread` Tokio runtime and returns
    /// the command handle alongside the UI-side event receiver.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonBridgeError::ThreadSpawn`] if OS thread creation fails, or
    /// [`DaemonBridgeError::RuntimeInit`] if Tokio runtime initialization fails on that thread.
    pub(super) fn spawn() -> Result<(Self, mpsc::Receiver<DaemonEvent>), DaemonBridgeError> {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::channel(EVENT_CAPACITY);
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<(), io::Error>>(1);

        thread::Builder::new()
            .name(DAEMON_IO_THREAD_NAME.to_owned())
            .spawn(move || {
                // Keep the guard outermost so `stopped_rx` only observes `true` after `rt` drops.
                let _stopped_guard = StoppedGuard(stopped_tx);
                let rt = match RuntimeBuilder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                if ready_tx.send(Ok(())).is_err() {
                    return;
                }
                rt.block_on(run_bridge_loop(cmd_rx, event_tx));
                drop(rt);
            })
            .map_err(DaemonBridgeError::ThreadSpawn)?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok((
                Self {
                    cmd_tx: Some(cmd_tx),
                    stopped_rx,
                },
                event_rx,
            )),
            Ok(Err(err)) => Err(DaemonBridgeError::RuntimeInit(err)),
            Err(_) => Err(DaemonBridgeError::RuntimeInit(io::Error::other(
                "daemon i/o thread exited before runtime initialization",
            ))),
        }
    }

    /// Starts a new subscription and an independent status query.
    pub(super) fn connect(&self, session: SessionGen, op: DaemonOpId, config: ClientConfig) {
        self.send(DaemonCommand::Connect(session, op, config));
    }

    /// Refreshes diagnostics in place.
    pub(super) fn refresh(&self, session: SessionGen, op: DaemonOpId) {
        self.send(DaemonCommand::Request(session, status(op)));
    }

    /// Defers delivery of the typed result until the UI has applied all preceding pushes.
    pub(super) fn request<T, F>(
        &self,
        session: SessionGen,
        op: DaemonOpId,
        lifetime: Lifetime,
        call: impl FnOnce(ClientHandle) -> F + Send + 'static,
    ) -> tokio::sync::oneshot::Receiver<Result<T, ClientError>>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, ClientError>> + Send + 'static,
    {
        let (mut tx, rx) = tokio::sync::oneshot::channel();
        self.send(DaemonCommand::Request(
            session,
            Box::new(move |handle| {
                Box::pin(async move {
                    let result = tokio::select! {
                        biased;
                        _ = tx.closed(), if matches!(lifetime, Lifetime::Receiver) => return Ok(Completion::Cancelled),
                        result = call(handle) => result,
                    };
                    if let Err(e @ (ClientError::Connection(_) | ClientError::Closed)) = result {
                        return Err(e);
                    }
                    Ok(Completion::Ready(Event::RpcCompleted(
                        op,
                        Box::new(move || {
                            let _ = tx.send(result);
                        }),
                    )))
                })
            }),
        ));
        rx
    }

    /// Cancels the active session and acknowledges socket close.
    pub(super) fn disconnect(&self, session: SessionGen) {
        self.send(DaemonCommand::Disconnect(session));
    }

    /// Idempotently signals the background worker to cancel in-flight RPCs, close any open socket,
    /// and exit without blocking the caller.
    pub(super) fn initiate_shutdown(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(DaemonCommand::Shutdown);
        }
    }

    /// Returns a watch receiver that flips to `true` once the Tokio runtime has finished dropping.
    pub(super) fn stopped_watcher(&self) -> watch::Receiver<bool> {
        self.stopped_rx.clone()
    }

    /// Awaits completion of background runtime teardown via `stopped_rx`.
    ///
    /// # Cancel safety
    ///
    /// Cancelling the returned future does not prevent shutdown from completing.
    pub(super) async fn wait_stopped(mut stopped_rx: watch::Receiver<bool>) {
        loop {
            if *stopped_rx.borrow_and_update() {
                return;
            }
            if stopped_rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Initiates shutdown and awaits full background runtime teardown.
    ///
    /// # Cancel safety
    ///
    /// Shutdown has already been initiated before the first `.await`, so cancelling the returned
    /// future still lets the background thread exit cleanly.
    #[cfg(test)]
    pub(super) async fn close(mut self) {
        self.initiate_shutdown();
        let stopped_rx = self.stopped_rx.clone();
        Self::wait_stopped(stopped_rx).await;
    }

    fn send(&self, cmd: DaemonCommand) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }
}

impl Drop for DaemonBridge {
    fn drop(&mut self) {
        self.initiate_shutdown();
    }
}

async fn run_bridge_loop(
    mut commands: mpsc::UnboundedReceiver<DaemonCommand>,
    events: mpsc::Sender<DaemonEvent>,
) {
    let mut next = commands.recv().await;
    'bridge: while let Some(command) = next.take() {
        let (session, terminal) = match command {
            DaemonCommand::Shutdown => break,
            DaemonCommand::Request(..) => {
                next = commands.recv().await;
                continue;
            }
            DaemonCommand::Disconnect(session) => (session, Event::Disconnected),
            DaemonCommand::Connect(session, op, config) => {
                let connect = DaemonClient::connect(&config);
                tokio::pin!(connect);
                let result = loop {
                    tokio::select! {
                        command = commands.recv() => match command {
                            Some(DaemonCommand::Request(..)) => continue,
                            other => {
                                next = other;
                                continue 'bridge;
                            }
                        },
                        result = &mut connect => break result,
                    }
                };
                let error = match result {
                    Err(e) => DaemonErrorReport::from_client_error(&e),
                    Ok(mut client) => {
                        let mut notifications = client
                            .take_notifications()
                            .expect("a fresh client owns its notification stream");
                        let active = ActiveSession {
                            session,
                            events: &events,
                            projection: Projection::default(),
                            client: &client,
                            commands: &mut commands,
                            tasks: JoinSet::new(),
                        };
                        let result = active.run(op, &mut notifications).await;
                        close_bounded(client).await;
                        // Dropping the sole receiver on an open client is a fatal transport error.
                        drop(notifications);
                        match result {
                            Ok(command) => {
                                next = Some(command);
                                continue;
                            }
                            Err(error) => error,
                        }
                    }
                };
                (session, Event::Failed(error))
            }
        };
        // A full UI queue must not prevent shutdown or a superseding connection.
        loop {
            tokio::select! {
                permit = events.reserve() => {
                    let Ok(permit) = permit else { return };
                    permit.send(DaemonEvent(session, terminal));
                    next = commands.recv().await;
                    break;
                }
                command = commands.recv() => match command {
                    Some(DaemonCommand::Request(..)) => continue,
                    other => {
                        next = other;
                        break;
                    }
                }
            }
        }
    }
}

fn projection_error(detail: impl Into<String>) -> DaemonErrorReport {
    let mut report = DaemonErrorReport::configuration(
        "Projection lost. Reconnect to refresh the snapshot",
        detail,
    );
    report.category = harn_client::ClientErrorCategory::Protocol;
    report
}

struct ActiveSession<'a> {
    session: SessionGen,
    events: &'a mpsc::Sender<DaemonEvent>,
    projection: Projection,
    client: &'a DaemonClient,
    commands: &'a mut mpsc::UnboundedReceiver<DaemonCommand>,
    tasks: JoinSet<Result<Completion, ClientError>>,
}

impl ActiveSession<'_> {
    // Requests can arrive while the UI queue is full. Only lifecycle commands end the session.
    fn dispatch(&mut self, command: Option<DaemonCommand>) -> Option<DaemonCommand> {
        match command.unwrap_or(DaemonCommand::Shutdown) {
            DaemonCommand::Request(session, call) => {
                if session == self.session {
                    self.tasks.spawn(call(self.client.handle()));
                }
                None
            }
            control => Some(control),
        }
    }

    async fn emit(&mut self, event: Event) -> Result<Option<DaemonCommand>, DaemonErrorReport> {
        loop {
            tokio::select! {
                permit = self.events.reserve() => {
                    let permit = permit.map_err(|_| projection_error("UI receiver closed"))?;
                    permit.send(DaemonEvent(self.session, event));
                    return Ok(None);
                }
                command = self.commands.recv() => {
                    if let Some(control) = self.dispatch(command) {
                        return Ok(Some(control));
                    }
                }
            }
        }
    }

    async fn run(
        mut self,
        op: DaemonOpId,
        notifications: &mut NotificationReceiver,
    ) -> Result<DaemonCommand, DaemonErrorReport> {
        let mut pending = Some(Event::Connected(DaemonSnapshot {
            socket_path: self.client.socket_path().to_path_buf(),
            hello: self.client.hello().clone(),
            status: None,
        }));
        self.tasks.spawn(status(op)(self.client.handle()));
        let handle = self.client.handle();
        let params = SystemSubscribeEventsParams {
            after_seq: self.client.hello().latest_event_seq,
            workspace_id: None,
        };
        self.tasks.spawn(async move {
            handle.subscribe_events(&params).await?;
            Ok(Completion::Subscribed)
        });
        loop {
            if let Some(event) = pending.take() {
                if matches!(event, Event::RpcCompleted(..)) {
                    // The reader enqueues earlier pushes before resolving the reply.
                    // Freeze the prefix so continuous traffic cannot starve completion.
                    for _ in 0..notifications.queued_len() {
                        if let Some(push) = self.push(notifications.recv().await)?
                            && let Some(control) = self.emit(push).await?
                        {
                            return Ok(control);
                        }
                    }
                }
                if let Some(control) = self.emit(event).await? {
                    return Ok(control);
                }
            }
            pending = tokio::select! {
                command = self.commands.recv() => {
                    if let Some(control) = self.dispatch(command) {
                        return Ok(control);
                    }
                    None
                }
                push = notifications.recv() => self.push(push)?,
                Some(done) = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    let completion = done
                        .map_err(|error| projection_error(error.to_string()))?
                        .map_err(|error| DaemonErrorReport::from_client_error(&error))?;
                    match completion {
                        Completion::Cancelled => None,
                        Completion::Subscribed => self.projection.acknowledge().map(Event::Snapshot),
                        Completion::Ready(event) => Some(event),
                    }
                }
            };
        }
    }

    fn push(
        &mut self,
        push: Result<Option<ServerNotification>, ClientError>,
    ) -> Result<Option<Event>, DaemonErrorReport> {
        use ServerNotification as N;
        let update = match push
            .map_err(|e| DaemonErrorReport::from_client_error(&e))?
            .ok_or_else(|| projection_error("Notification stream ended"))?
        {
            N::CatalogSnapshot(n) => {
                return Ok(self
                    .projection
                    .start(n)
                    .map_err(projection_error)?
                    .then_some(Event::Resyncing));
            }
            N::ProjectionSnapshotEnd(_) => {
                return Ok(self
                    .projection
                    .end()
                    .map_err(projection_error)?
                    .map(Event::Snapshot));
            }
            N::CatalogChanged(n) => Update::Catalog(n),
            N::ThreadModelChanged(n) => Update::Model(n),
            N::ThreadStatusChanged(n) => Update::Status(n),
            N::ThreadQueueChanged(n) => Update::Queue(n),
            N::WorkerBatchChanged(n) => Update::Batch(n),
            N::FocusCountsChanged(n) => Update::Focus(n.into()),
            N::QuotaUpdated(n) => Update::Quota(n),
            _ => return Ok(None),
        };
        Ok(self
            .projection
            .update(update)
            .map_err(projection_error)?
            .map(Event::Update))
    }
}

async fn close_bounded(client: DaemonClient) {
    match time::timeout(GRACEFUL_CLOSE_TIMEOUT, client.close()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::debug!(error = %err, "daemon client close returned error");
        }
        Err(_) => {
            tracing::debug!(
                timeout_ms = u64::try_from(GRACEFUL_CLOSE_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
                "daemon client close timed out; dropping socket"
            );
        }
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DaemonBridge>();
    assert_send_sync::<DaemonBridgeError>();
};

#[cfg(test)]
mod tests {
    //! Drives a real client with a controllable Unix socket peer.

    use serde_json::json;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::super::state::{DaemonConnectionState, DaemonStatusModel};
    use harn_protocol::{
        BoundedLineReader, ClientKind, EventSeq, FocusCounts, MAX_FRAME_BYTES, METHOD_SYSTEM_HELLO,
        METHOD_SYSTEM_STATUS, RpcFrame, RpcRequest, RpcResponse, SystemHelloResult,
        SystemStatusResult, decode_frame, encode_ndjson_line,
    };
    use tokio::io::{AsyncWriteExt as _, BufReader};
    use tokio::net::UnixListener;

    use super::*;

    static BRIDGE_SOCKET_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempSocket {
        path: PathBuf,
    }

    impl TempSocket {
        fn new() -> Self {
            let seq = BRIDGE_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            // Keep temp socket paths short to stay under macOS's 104-byte SUN_LEN limit.
            let path = std::env::temp_dir().join(format!("hdb-{pid}-{seq}.sock"));
            let _ = fs::remove_file(&path);
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn bind(&self) -> UnixListener {
            UnixListener::bind(&self.path).expect("temp bridge socket should bind")
        }
    }

    impl Drop for TempSocket {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn build_test_rt() -> tokio::runtime::Runtime {
        RuntimeBuilder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test tokio runtime should build")
    }

    fn sample_hello() -> SystemHelloResult {
        SystemHelloResult {
            harnd_version: "0.1.0-bridge".to_owned(),
            host_arch: "aarch64".to_owned(),
            host_os: "macos".to_owned(),
            latest_event_seq: EventSeq::new(9),
        }
    }

    fn sample_status(active_turns: u32) -> SystemStatusResult {
        SystemStatusResult {
            focus_counts: FocusCounts {
                needs_decision: 1,
                ready: 2,
                error: 0,
            },
            active_turns,
            memory_rss_bytes: 20 * 1024 * 1024,
            cgroup_available: false,
        }
    }

    async fn read_req(
        reader: &mut BoundedLineReader<BufReader<tokio::net::unix::ReadHalf<'_>>>,
    ) -> Option<RpcRequest> {
        // Linux AF_UNIX returns ECONNRESET when the peer closes with unread receive-buffer bytes.
        let line = match reader.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => return None,
            Err(harn_protocol::LineReadError::Io(err))
                if err.kind() == std::io::ErrorKind::ConnectionReset =>
            {
                return None;
            }
            Err(err) => panic!("mock read should succeed: {err:?}"),
        };
        match decode_frame(&line).expect("client frame should decode") {
            RpcFrame::Request(req) => Some(req),
            other => panic!("expected request frame, got {other:?}"),
        }
    }

    async fn send_ok(
        writer: &mut tokio::net::unix::WriteHalf<'_>,
        id: harn_protocol::RequestId,
        val: serde_json::Value,
    ) {
        let line = encode_ndjson_line(&RpcFrame::Response(RpcResponse::ok(id, val)))
            .expect("mock response should encode");
        writer
            .write_all(line.as_bytes())
            .await
            .expect("mock write should succeed");
        writer.flush().await.expect("mock flush should succeed");
    }

    async fn handshake(
        reader: &mut BoundedLineReader<BufReader<tokio::net::unix::ReadHalf<'_>>>,
        writer: &mut tokio::net::unix::WriteHalf<'_>,
    ) -> (RpcRequest, RpcRequest) {
        let hello = read_req(reader).await.unwrap();
        assert_eq!(hello.method, METHOD_SYSTEM_HELLO);
        send_ok(writer, hello.id, json!(sample_hello())).await;
        let a = read_req(reader).await.unwrap();
        let b = read_req(reader).await.unwrap();
        let (status, sub) = if a.method == METHOD_SYSTEM_STATUS {
            (a, b)
        } else {
            (b, a)
        };
        assert_eq!(status.method, METHOD_SYSTEM_STATUS);
        assert_eq!(sub.method, harn_protocol::METHOD_SYSTEM_SUBSCRIBE_EVENTS);
        let params: harn_protocol::SystemSubscribeEventsParams =
            serde_json::from_value(sub.params.clone().unwrap()).unwrap();
        assert_eq!(params.after_seq, sample_hello().latest_event_seq);
        assert!(params.workspace_id.is_none());
        (status, sub)
    }

    fn push(method: &str, params: serde_json::Value) -> String {
        encode_ndjson_line(&RpcFrame::Notification(
            harn_protocol::RpcNotification::new(method, Some(params)),
        ))
        .unwrap()
    }

    fn snapshot() -> String {
        push(
            "catalog.snapshot",
            json!({"projects":[],"threads":[],"workspaces":[],"provider_instances":[]}),
        ) + &push("projection.snapshot_end", json!({}))
    }

    #[test]
    fn serializes_projection_before_completion_and_keeps_rpc_errors_local() {
        build_test_rt().block_on(async {
            time::timeout(Duration::from_secs(4), exercise_ordered_session())
                .await
                .unwrap();
        });
    }

    async fn exercise_ordered_session() {
        let socket = TempSocket::new();
        let listener = socket.bind();
        let (bridge, mut events) = DaemonBridge::spawn().unwrap();
        let mut model =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, op) = model.begin_connect();
        bridge.connect(
            session,
            op,
            ClientConfig::new(socket.path(), ClientKind::Desktop),
        );
        let (mut stream, _) = listener.accept().await.unwrap();
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let (status, sub) = handshake(&mut reader, &mut wh).await;
        wh.write_all(snapshot().as_bytes()).await.unwrap();
        send_ok(&mut wh, status.id, json!(sample_status(1))).await;
        for _ in 0..2 {
            assert!(model.apply_event(events.recv().await.unwrap()));
        }
        assert!(model.catalog.is_none());
        send_ok(
            &mut wh,
            sub.id,
            json!({"subscribed":true,"latest_event_seq":9}),
        )
        .await;
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert!(model.synced);

        let mut reply = bridge.request(
            session,
            model.ops.next(),
            Lifetime::Session,
            |handle| async move {
                handle
                    .thread_delete(&harn_protocol::ThreadDeleteParams {
                        thread_id: "gone".parse().unwrap(),
                    })
                    .await
            },
        );
        let delete = read_req(&mut reader).await.unwrap();
        assert_eq!(delete.method, harn_protocol::METHOD_THREAD_DELETE);
        bridge.refresh(session, model.begin_refresh().unwrap());
        let refresh = read_req(&mut reader).await.unwrap();
        assert_eq!(refresh.method, METHOD_SYSTEM_STATUS);
        send_ok(&mut wh, refresh.id, json!(sample_status(4))).await;
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert!(!model.is_busy());
        let changed = json!({"kind":"thread_removed","thread_id":"gone","workspace_id":"ws","detached_child_ids":[]});
        let response = RpcResponse::ok(
            delete.id,
            json!({"thread_id":"gone","workspace_id":"ws","detached_child_ids":[]}),
        );
        let mut frames = push(
            "thread.stream_snapshot",
            json!({"thread_id":"gone","workspace_id":"ws","turn_id":"turn","items":[],"updated_at_ms":1}),
        );
        for _ in 0..32 {
            frames += &push("catalog.changed", changed.clone());
        }
        frames += &encode_ndjson_line(&RpcFrame::Response(response)).unwrap();
        wh.write_all(frames.as_bytes()).await.unwrap();
        for _ in 0..32 {
            let event = events.recv().await.unwrap();
            assert!(matches!(event.1, Event::Update(Update::Catalog(_))));
            assert!(model.apply_event(event));
        }
        assert!(matches!(
            reply.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert_eq!(reply.await.unwrap().unwrap().thread_id.as_str(), "gone");

        let reply = bridge.request(
            session,
            model.ops.next(),
            Lifetime::Session,
            |handle| async move {
                handle
                    .workspace_create(&harn_protocol::WorkspaceCreateParams {
                        name: None,
                        project_id: "p".parse().unwrap(),
                        mode: harn_protocol::WorkspaceCreateMode::ExistingBranchWorktree {
                            branch_name: "main".into(),
                            base_ref: None,
                        },
                    })
                    .await
            },
        );
        let create = read_req(&mut reader).await.unwrap();
        let error = harn_protocol::RpcErrorObject::from_kind(
            harn_protocol::RpcErrorKind::BranchInUse {
                conflict_path: "/tmp/path ".into(),
            },
            "in use",
        );
        let response = RpcResponse::err(Some(create.id), error.clone());
        wh.write_all(
            encode_ndjson_line(&RpcFrame::Response(response))
                .unwrap()
                .as_bytes(),
        )
        .await
        .unwrap();
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert_eq!(reply.await.unwrap().unwrap_err().rpc_error(), Some(&error));
        wh.write_all(snapshot().as_bytes()).await.unwrap();
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert!(!model.synced && model.catalog.is_some());
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert!(model.synced);
        bridge.disconnect(model.begin_disconnect());
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert!(!model.is_busy());
        assert!(read_req(&mut reader).await.is_none());
        bridge.close().await;
    }

    #[test]
    fn disconnect_and_shutdown_preempt_hung_subscription_and_status() {
        build_test_rt().block_on(async {
            time::timeout(Duration::from_secs(3), async {
                let socket = TempSocket::new();
                let listener = socket.bind();
                let (bridge, mut events) = DaemonBridge::spawn().unwrap();
                let stopped = bridge.stopped_watcher();
                let mut model =
                    DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
                let (session, op) = model.begin_connect();
                bridge.connect(
                    session,
                    op,
                    ClientConfig::new(socket.path(), ClientKind::Desktop),
                );
                let (mut stream, _) = listener.accept().await.unwrap();
                let (rh, mut wh) = stream.split();
                let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
                handshake(&mut reader, &mut wh).await;
                assert!(model.apply_event(events.recv().await.unwrap()));
                bridge.disconnect(model.begin_disconnect());
                assert!(model.apply_event(events.recv().await.unwrap()));
                assert!(read_req(&mut reader).await.is_none());
                bridge.close().await;
                assert!(*stopped.borrow());
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn stale_request_during_handshake_keeps_the_same_connect_attempt() {
        build_test_rt().block_on(async {
            time::timeout(Duration::from_secs(3), async {
                let socket = TempSocket::new();
                let listener = socket.bind();
                let (bridge, mut events) = DaemonBridge::spawn().unwrap();
                let mut model =
                    DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
                let (old, stale) = model.begin_connect();
                let (session, op) = model.begin_connect();
                bridge.connect(
                    session,
                    op,
                    ClientConfig::new(socket.path(), ClientKind::Desktop),
                );
                let (mut stream, _) = listener.accept().await.unwrap();
                // Withhold hello until the loop has consumed and discarded the stale call.
                let reply = bridge.request(old, stale, Lifetime::Session, |handle| async move {
                    handle.status().await
                });
                assert!(reply.await.is_err());
                let (rh, mut wh) = stream.split();
                let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
                let (_, sub) = handshake(&mut reader, &mut wh).await;
                wh.write_all(snapshot().as_bytes()).await.unwrap();
                send_ok(
                    &mut wh,
                    sub.id,
                    json!({"subscribed":true,"latest_event_seq":9}),
                )
                .await;
                for _ in 0..2 {
                    assert!(model.apply_event(events.recv().await.unwrap()));
                }
                assert!(model.synced);
                bridge.close().await;
            })
            .await
            .unwrap();
        });
    }

    #[derive(Clone, Copy)]
    enum ParkedReceiver {
        Resume,
        Disconnect,
        Shutdown,
    }

    #[test]
    fn live_burst_waits_for_capacity_and_preserves_fifo() {
        build_test_rt().block_on(async {
            time::timeout(
                Duration::from_secs(5),
                park_receiver(ParkedReceiver::Resume),
            )
            .await
            .unwrap();
        });
    }

    #[test]
    fn disconnect_and_shutdown_preempt_a_parked_live_receiver() {
        build_test_rt().block_on(async {
            for action in [ParkedReceiver::Disconnect, ParkedReceiver::Shutdown] {
                time::timeout(Duration::from_secs(3), park_receiver(action))
                    .await
                    .unwrap();
            }
        });
    }

    async fn park_receiver(action: ParkedReceiver) {
        let socket = TempSocket::new();
        let listener = socket.bind();
        let (bridge, mut events) = DaemonBridge::spawn().unwrap();
        let mut model =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, op) = model.begin_connect();
        bridge.connect(
            session,
            op,
            ClientConfig::new(socket.path(), ClientKind::Desktop),
        );
        let (mut stream, _) = listener.accept().await.unwrap();
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let (status, sub) = handshake(&mut reader, &mut wh).await;
        wh.write_all(snapshot().as_bytes()).await.unwrap();
        send_ok(
            &mut wh,
            sub.id,
            json!({"subscribed":true,"latest_event_seq":9}),
        )
        .await;
        send_ok(&mut wh, status.id, json!(sample_status(1))).await;
        for _ in 0..3 {
            assert!(model.apply_event(events.recv().await.unwrap()));
        }
        assert!(model.synced);

        let count = EVENT_CAPACITY * 2;
        let burst: String = (0..count)
            .map(|ready| {
                push(
                    harn_protocol::NOTIF_FOCUS_COUNTS_CHANGED,
                    json!({"needs_decision":0,"ready":ready,"error":0}),
                )
            })
            .collect();
        wh.write_all(burst.as_bytes()).await.unwrap();
        while events.len() < EVENT_CAPACITY {
            tokio::task::yield_now().await;
        }
        // A request must still reach this socket while event delivery is blocked.
        bridge.refresh(session, model.begin_refresh().unwrap());
        let refresh = read_req(&mut reader).await.unwrap();
        assert_eq!(refresh.method, METHOD_SYSTEM_STATUS);
        match action {
            ParkedReceiver::Resume => {
                for index in 0..count {
                    let DaemonEvent(generation, Event::Update(Update::Focus(counts))) =
                        events.recv().await.unwrap()
                    else {
                        panic!("expected ordered focus update")
                    };
                    assert_eq!(generation, session);
                    assert_eq!(counts.ready as usize, index);
                }
                send_ok(&mut wh, refresh.id, json!(sample_status(3))).await;
                assert!(model.apply_event(events.recv().await.unwrap()));
                assert!(model.synced && !model.is_busy());
                bridge.close().await;
            }
            ParkedReceiver::Disconnect => {
                bridge.disconnect(model.begin_disconnect());
                assert!(read_req(&mut reader).await.is_none());
                for _ in 0..EVENT_CAPACITY {
                    assert!(!model.apply_event(events.recv().await.unwrap()));
                }
                assert!(model.apply_event(events.recv().await.unwrap()));
                assert!(!model.is_busy());
                bridge.close().await;
            }
            ParkedReceiver::Shutdown => {
                bridge.close().await;
                assert!(read_req(&mut reader).await.is_none());
            }
        }
    }

    #[test]
    fn invalid_push_or_uncorrelated_error_terminates_the_session() {
        build_test_rt().block_on(async {
            let uncorrelated =
                RpcResponse::err(None, harn_protocol::RpcErrorObject::internal_error("fatal"));
            for frame in [
                push("catalog.changed", json!({})),
                encode_ndjson_line(&RpcFrame::Response(uncorrelated)).unwrap(),
            ] {
                time::timeout(Duration::from_secs(3), check_fatal_frame(frame))
                    .await
                    .unwrap();
            }
        });
    }

    async fn check_fatal_frame(frame: String) {
        let socket = TempSocket::new();
        let listener = socket.bind();
        let (bridge, mut events) = DaemonBridge::spawn().unwrap();
        let mut model =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, op) = model.begin_connect();
        bridge.connect(
            session,
            op,
            ClientConfig::new(socket.path(), ClientKind::Desktop),
        );
        let (mut stream, _) = listener.accept().await.unwrap();
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let (_, sub) = handshake(&mut reader, &mut wh).await;
        wh.write_all(snapshot().as_bytes()).await.unwrap();
        send_ok(
            &mut wh,
            sub.id,
            json!({"subscribed":true,"latest_event_seq":9}),
        )
        .await;
        for _ in 0..2 {
            assert!(model.apply_event(events.recv().await.unwrap()));
        }
        assert!(model.synced);
        wh.write_all(frame.as_bytes()).await.unwrap();
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert!(matches!(
            model.connection(),
            DaemonConnectionState::Error(_)
        ));
        assert!(!model.synced && model.catalog.is_some());
        assert!(read_req(&mut reader).await.is_none());
        bridge.close().await;
    }
}
