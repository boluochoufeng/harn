//! Dedicated single-threaded Tokio runtime owning `DaemonClient` outside GPUI's UI thread.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;

use super::coalesce::Buffer;
use crate::env::{LaunchEnvCache, LaunchEnvMode};

use harn_client::{
    ClientConfig, ClientError, ClientHandle, ConnectionPolicy, DaemonClient, LaunchOptions,
    NotificationReceiver, ServerNotification,
};
use harn_protocol::{
    CatalogChangedNotification, DaemonInstanceId, EventAppendedNotification, LaunchOrigin,
    SystemSubscribeEventsParams, ThreadStreamSnapshotNotification,
};
use tokio::runtime::Builder as RuntimeBuilder;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time;

use super::state::{DaemonErrorReport, DaemonEvent, DaemonSnapshot, Event, SessionGen};
use crate::catalog::{DaemonOpId, Projection, Update};

/// Bounds endpoint release after the server accepts shutdown.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Supplies environment discovery and identity checks for a single local launch.
pub(super) struct LocalLaunch {
    /// Shares the last GUI probe with reopened windows.
    pub(super) cache: LaunchEnvCache,
    /// Selects the shell discovery strategy.
    pub(super) mode: LaunchEnvMode,
    /// Forces a fresh environment and a different daemon after restart.
    pub(super) previous: Option<DaemonInstanceId>,
}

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

/// Limits ordinary stream delivery to roughly thirty updates per second.
const DELTA_FLUSH_INTERVAL: Duration = Duration::from_millis(33);

type RpcTask = Pin<Box<dyn Future<Output = Result<Completion, ClientError>> + Send>>;
type Rpc = Box<dyn FnOnce(ClientHandle) -> RpcTask + Send>;

enum DaemonCommand {
    Connect(SessionGen, DaemonOpId, ClientConfig, Option<LocalLaunch>),
    Stop(SessionGen),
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
        self.send(DaemonCommand::Connect(session, op, config, None));
    }

    /// Starts a local connection with optional replacement identity verification.
    pub(super) fn ensure_local(
        &self,
        session: SessionGen,
        op: DaemonOpId,
        config: ClientConfig,
        launch: LocalLaunch,
    ) {
        self.send(DaemonCommand::Connect(session, op, config, Some(launch)));
    }

    /// Requests idle shutdown on the active subscription socket.
    pub(super) fn stop_local_daemon(&self, session: SessionGen) {
        self.send(DaemonCommand::Stop(session));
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
            DaemonCommand::Request(..) | DaemonCommand::Stop(..) => {
                next = commands.recv().await;
                continue;
            }
            DaemonCommand::Disconnect(session) => (session, Event::Disconnected),
            DaemonCommand::Connect(session, op, config, launch) => {
                let launch = launch.filter(|_| config.target().home().is_some());
                let previous = launch.as_ref().and_then(|l| l.previous.as_ref());
                let connect = async {
                    let policy = if let Some(launch) = &launch {
                        let env = launch.cache.resolve(launch.mode, previous.is_some()).await;
                        events
                            .send(DaemonEvent(session, Event::LaunchEnv(env.source)))
                            .await
                            .map_err(|_| ClientError::Closed)?;
                        ConnectionPolicy::EnsureRunning(
                            LaunchOptions::new(LaunchOrigin::Desktop).with_env_overrides(env.vars),
                        )
                    } else {
                        ConnectionPolicy::ConnectOnly
                    };
                    DaemonClient::connect_with_policy(&config, &policy).await
                };
                tokio::pin!(connect);
                let result = loop {
                    tokio::select! {
                        biased;
                        command = commands.recv() => match command {
                            Some(DaemonCommand::Request(..) | DaemonCommand::Stop(..)) => continue,
                            other => {
                                next = other;
                                continue 'bridge;
                            }
                        },
                        result = &mut connect => break result,
                    }
                };
                let terminal = match result {
                    Err(e) => Event::Failed(DaemonErrorReport::from_client_error(&e)),
                    Ok(client) if previous == Some(&client.hello().daemon.instance_id) => {
                        close_bounded(client).await;
                        Event::Failed(DaemonErrorReport::configuration(
                            "Restart failed",
                            "Connected to the same daemon instance after shutdown.",
                        ))
                    }
                    Ok(mut client) => {
                        let mut notifications = client
                            .take_notifications()
                            .expect("a fresh client owns its notification stream");
                        let active = ActiveSession {
                            session,
                            events: &events,
                            projection: Projection::default(),
                            client: &mut client,
                            commands: &mut commands,
                            tasks: JoinSet::new(),
                            buffer: Buffer::default(),
                            milestones: Vec::new(),
                            streams: Vec::new(),
                        };
                        let result = active.run(op, &mut notifications).await;
                        close_bounded(client).await;
                        // Dropping the sole receiver on an open client is a fatal transport error.
                        drop(notifications);
                        match result {
                            Ok(DaemonCommand::Stop(_)) => Event::Stopped,
                            Ok(command) => {
                                next = Some(command);
                                continue;
                            }
                            Err(error) => Event::Failed(error),
                        }
                    }
                };
                (session, terminal)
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
                    Some(DaemonCommand::Request(..) | DaemonCommand::Stop(..)) => continue,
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
    report.disposition = super::state::ErrorDisposition::ConnectionLost;
    report
}

struct ActiveSession<'a> {
    session: SessionGen,
    events: &'a mpsc::Sender<DaemonEvent>,
    projection: Projection,
    buffer: Buffer,
    milestones: Vec<EventAppendedNotification>,
    streams: Vec<ThreadStreamSnapshotNotification>,
    client: &'a mut DaemonClient,
    commands: &'a mut mpsc::UnboundedReceiver<DaemonCommand>,
    tasks: JoinSet<Result<Completion, ClientError>>,
}

impl ActiveSession<'_> {
    // Requests can arrive while the UI queue is full. Only lifecycle commands end the session.
    async fn dispatch(
        &mut self,
        command: Option<DaemonCommand>,
    ) -> Result<Option<DaemonCommand>, DaemonErrorReport> {
        Ok(match command.unwrap_or(DaemonCommand::Shutdown) {
            DaemonCommand::Stop(session) => {
                if session != self.session {
                    return Ok(None);
                }
                let handle = self.client.handle();
                // Only lifecycle commands preempt teardown. The expected EOF must not race the reply.
                let stop = async {
                    match self.client.try_shutdown_and_wait(STOP_TIMEOUT).await {
                        Ok(_) => Ok(Some(DaemonCommand::Stop(session))),
                        Err(e) => {
                            let report = DaemonErrorReport::from_client_error(&e);
                            if !self.client.is_open() {
                                return Err(report);
                            }
                            self.events
                                .send(DaemonEvent(session, Event::StopRejected(report)))
                                .await
                                .map_err(|_| projection_error("UI receiver closed"))?;
                            Ok(None)
                        }
                    }
                };
                tokio::pin!(stop);
                loop {
                    tokio::select! {
                        command = self.commands.recv() => match command.unwrap_or(DaemonCommand::Shutdown) {
                            DaemonCommand::Request(id, call) if id == session => {
                                self.tasks.spawn(call(handle.clone()));
                            }
                            DaemonCommand::Request(..) | DaemonCommand::Stop(..) => {}
                            control => return Ok(Some(control)),
                        },
                        result = &mut stop => return result,
                    }
                }
            }
            DaemonCommand::Request(session, call) => {
                if session == self.session {
                    self.tasks.spawn(call(self.client.handle()));
                }
                None
            }
            control => Some(control),
        })
    }

    async fn emit(&mut self, event: Event) -> Result<Option<DaemonCommand>, DaemonErrorReport> {
        let event = if !self.buffer.is_empty()
            && (self.projection.live() || matches!(event, Event::Resyncing))
            && matches!(
                event,
                Event::Appended(_)
                    | Event::StreamSnapshot(_)
                    | Event::Update(Update::Catalog(_) | Update::Status(_))
                    | Event::Resyncing
                    | Event::RpcCompleted(..)
            ) {
            let mut chunks = self.buffer.take();
            chunks.retain(|chunk| {
                let n = &chunk.notification;
                match &event {
                    Event::StreamSnapshot(snapshot) => {
                        n.thread_id != snapshot.thread_id || n.turn_id != snapshot.turn_id
                    }
                    Event::Update(Update::Catalog(change)) => match &**change {
                        CatalogChangedNotification::ThreadRemoved { thread_id, .. } => {
                            thread_id != &n.thread_id
                        }
                        CatalogChangedNotification::WorkspacesRemoved {
                            removed_workspace_ids,
                            ..
                        }
                        | CatalogChangedNotification::ProjectRemoved {
                            removed_workspace_ids,
                            ..
                        } => !removed_workspace_ids.contains(&n.workspace_id),
                        _ => true,
                    },
                    _ => true,
                }
            });
            if chunks.is_empty() {
                event
            } else {
                Event::Ordered(chunks, Box::new(event))
            }
        } else {
            event
        };
        loop {
            tokio::select! {
                permit = self.events.reserve() => {
                    let permit = permit.map_err(|_| projection_error("UI receiver closed"))?;
                    permit.send(DaemonEvent(self.session, event));
                    return Ok(None);
                }
                command = self.commands.recv() => {
                    if let Some(control) = self.dispatch(command).await? {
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
        let permit = Arc::new(Semaphore::new(1));
        let mut tick = time::interval(DELTA_FLUSH_INTERVAL);
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        tick.tick().await;
        let mut pending = Some(Event::Connected(DaemonSnapshot {
            hello: Box::new(self.client.hello().clone()),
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
                    if let Some(control) = self.dispatch(command).await? {
                        return Ok(control);
                    }
                    None
                }
                push = notifications.recv() => self.push(push)?,
                _ = tick.tick() => {
                    if self.projection.live() && !self.buffer.is_empty() {
                        permit.clone().try_acquire_owned().ok()
                            .map(|token| Event::StreamDeltaBatch(self.buffer.take(), token))
                    } else {
                        None
                    }
                }
                Ok(token) = permit.clone().acquire_owned(), if self.projection.live() && self.buffer.urgent() => {
                    Some(Event::StreamDeltaBatch(self.buffer.take(), token))
                }
                Some(done) = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    let completion = done
                        .map_err(|error| projection_error(error.to_string()))?
                        .map_err(|error| DaemonErrorReport::from_client_error(&error))?;
                    match completion {
                        Completion::Cancelled => None,
                        Completion::Subscribed => self.projection.acknowledge().map(|catalog| self.commit(catalog)),
                        Completion::Ready(event) => Some(event),
                    }
                }
            };
        }
    }

    fn commit(&mut self, catalog: Box<crate::catalog::CatalogState>) -> Event {
        Event::Snapshot {
            catalog,
            events: std::mem::take(&mut self.milestones),
            streams: std::mem::take(&mut self.streams),
            tail: self.buffer.take(),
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
            N::ThreadStreamDelta(n) => {
                self.buffer.push(n).map_err(projection_error)?;
                return Ok(None);
            }
            N::EventAppended(n) => {
                if self.projection.live() {
                    return Ok(Some(Event::Appended(n)));
                }
                self.milestones.push(*n);
                return Ok(None);
            }
            N::ThreadStreamSnapshot(n) => {
                if self.projection.live() {
                    return Ok(Some(Event::StreamSnapshot(n)));
                }
                self.buffer.discard_turn(&n.thread_id, &n.turn_id);
                self.streams.push(n);
                return Ok(None);
            }
            N::CatalogSnapshot(n) => {
                self.streams.clear();
                if !self.projection.live() {
                    self.buffer = Buffer::default();
                }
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
                    .map(|catalog| self.commit(catalog)));
            }
            N::CatalogChanged(n) => Update::Catalog(n),
            N::ThreadModelChanged(n) => Update::Model(n),
            N::ThreadStatusChanged(n) => Update::Status(n),
            N::ThreadQueueChanged(n) => Update::Queue(n),
            N::WorkerBatchChanged(n) => Update::Batch(n),
            N::FocusCountsChanged(n) => Update::Focus(n),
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
            daemon: crate::daemon::test_identity("0.1.0-bridge"),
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
            memory_rss_bytes: Some(20 * 1024 * 1024),
            cgroup_available: Some(false),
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

    fn delta(text: &str) -> String {
        push(
            "thread.stream_delta",
            json!({"thread_id":"a","turn_id":"turn","workspace_id":"ws","created_at_ms":3,
            "delta":{"kind":"assistant_message","item_id":"m","delta":text}}),
        )
    }

    fn turn_snapshot(thread: &str) -> String {
        push(
            "thread.stream_snapshot",
            json!({"thread_id":thread,"workspace_id":"ws","turn_id":"turn","items":[],"updated_at_ms":3}),
        )
    }

    #[test]
    fn subscription_stages_replay_and_barriers_bypass_the_occupied_tick() {
        build_test_rt().block_on(async {
            time::timeout(Duration::from_secs(5), exercise_live_stream())
                .await
                .unwrap();
        });
    }

    #[test]
    fn stress_parallel_streams_share_one_tick_and_reduce_without_foreground_repaints() {
        build_test_rt().block_on(async {
            time::timeout(Duration::from_secs(10), parallel_streams())
                .await
                .unwrap();
        });
    }

    #[test]
    fn projection_loss_is_recoverable_with_a_fresh_snapshot() {
        let report = projection_error("stream buffer exhausted");
        assert_eq!(
            report.disposition,
            super::super::state::ErrorDisposition::ConnectionLost
        );
        assert_eq!(report.category, harn_client::ClientErrorCategory::Protocol);
    }

    async fn parallel_streams() {
        use crate::timeline::LiveContent;
        let socket = TempSocket::new();
        let listener = socket.bind();
        let (bridge, mut events) = DaemonBridge::spawn().unwrap();
        let mut model =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, op) = model.begin_connect();
        bridge.connect(
            session,
            op,
            ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
        );
        let (mut stream, _) = listener.accept().await.unwrap();
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let (status, sub) = handshake(&mut reader, &mut wh).await;
        let threads=(0..=32).map(|i| json!({
            "id":format!("t{i}"),"workspace_id":"ws","title":"stream","provider_instance_id":"account",
            "hold_auto_wake":false,"role":{"kind":"user"},
            "status":{"state":"running","turn_id":"turn"},"total_input_tokens":0,
            "total_output_tokens":0,"created_at_ms":1,"updated_at_ms":1
        })).collect::<Vec<_>>();
        let start = push(
            "catalog.snapshot",
            json!({"projects":[],"threads":threads,"workspaces":[],"provider_instances":[]}),
        );
        wh.write_all((start + &push("projection.snapshot_end", json!({}))).as_bytes())
            .await
            .unwrap();
        send_ok(&mut wh, status.id, json!(sample_status(32))).await;
        send_ok(&mut wh, sub.id, json!({"latest_event_seq":10})).await;
        for _ in 0..3 {
            assert!(model.apply_event(events.recv().await.unwrap()));
        }
        model
            .navigation
            .select_thread(&model.catalog.as_ref().unwrap().threads[0]);
        let fragment = |i: usize, text: &str| {
            push(
                "thread.stream_delta",
                json!({
                    "thread_id":format!("t{i}"),"workspace_id":"ws","turn_id":"turn","created_at_ms":3,
                    "delta":{"kind":"assistant_message","item_id":"m","delta":text}
                }),
            )
        };
        wh.write_all(fragment(1, "first").as_bytes()).await.unwrap();
        let held = events.recv().await.unwrap();
        assert!(matches!(held.1, Event::StreamDeltaBatch(..)));
        let mut round = String::new();
        for i in 1..=32 {
            round.push_str(&fragment(i, &"x".repeat(64)));
        }
        for _ in 0..256 {
            wh.write_all(round.as_bytes()).await.unwrap();
        }
        let barrier = push(
            "event.appended",
            json!({"thread_id":"t1","turn_id":"turn","workspace_id":"ws","created_at_ms":4,"seq":11,"kind":"user_message","payload":{"text":"prompt"}}),
        );
        wh.write_all(barrier.as_bytes()).await.unwrap();
        let batch = events.recv().await.unwrap();
        let Event::Ordered(chunks, _) = &batch.1 else {
            panic!("expected one coalesced barrier")
        };
        assert_eq!(chunks.len(), 32);
        assert!(events.is_empty());
        assert!(!model.apply_event(held));
        let start = std::time::Instant::now();
        assert!(!model.apply_event(batch));
        let reduction = start.elapsed();
        assert!(reduction < Duration::from_secs(1));
        let mut bytes = 0;
        for t in &model.catalog.as_ref().unwrap().threads[1..] {
            let stream = model
                .timeline
                .get(&t.id)
                .unwrap()
                .active(&t.status)
                .unwrap()
                .stream
                .unwrap();
            assert_eq!(stream.items().len(), 1);
            let LiveContent::Assistant { text, .. } = &stream.items()[0].content else {
                unreachable!()
            };
            let prefix = if t.id.as_str() == "t1" { "first" } else { "" };
            assert_eq!(text, &format!("{prefix}{}", "x".repeat(64 * 256)));
            bytes += text.len();
        }
        assert_eq!(bytes, 524293);
        eprintln!(
            "32 background streams, 8192 deltas -> 32 runs, retained {bytes} text bytes, zero foreground notifications, barrier reduction {reduction:?}"
        );
    }

    async fn exercise_live_stream() {
        let socket = TempSocket::new();
        let listener = socket.bind();
        let (bridge, mut events) = DaemonBridge::spawn().unwrap();
        let mut model =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, op) = model.begin_connect();
        bridge.connect(
            session,
            op,
            ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
        );
        let (mut stream, _) = listener.accept().await.unwrap();
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let (status, sub) = handshake(&mut reader, &mut wh).await;
        let replay = push(
            "event.appended",
            json!({"thread_id":"a","turn_id":"turn","workspace_id":"ws","created_at_ms":2,"seq":10,"kind":"user_message","payload":{"text":"prompt"}}),
        );
        let start = push(
            "catalog.snapshot",
            json!({"projects":[],"threads":[],"workspaces":[],"provider_instances":[]}),
        );
        let end = push("projection.snapshot_end", json!({}));
        wh.write_all(format!("{replay}{start}{}{end}", turn_snapshot("a")).as_bytes())
            .await
            .unwrap();
        send_ok(&mut wh, status.id, json!(sample_status(1))).await;
        for _ in 0..2 {
            assert!(model.apply_event(events.recv().await.unwrap()));
        }
        assert!(!model.synced);
        send_ok(&mut wh, sub.id, json!({"latest_event_seq":10})).await;
        let initial = events.recv().await.unwrap();
        assert!(
            matches!(&initial.1,Event::Snapshot{events,streams,..} if events.len()==1 && streams.len()==1)
        );
        assert!(model.apply_event(initial));
        wh.write_all(delta("first").as_bytes()).await.unwrap();
        let held = events.recv().await.unwrap();
        assert!(matches!(&held.1,Event::StreamDeltaBatch(chunks,_) if chunks.len()==1));
        wh.write_all(delta(&"a".repeat(256 * 1024)).as_bytes())
            .await
            .unwrap();
        assert!(
            time::timeout(DELTA_FLUSH_INTERVAL * 3, events.recv())
                .await
                .is_err()
        );
        wh.write_all(format!("{}{replay}", delta("last")).as_bytes())
            .await
            .unwrap();
        let Event::Ordered(chunks, barrier) = events.recv().await.unwrap().1 else {
            panic!("expected one barrier")
        };
        assert!(matches!(*barrier, Event::Appended(_)));
        assert_eq!(chunks.len(), 1);
        assert!(
            matches!(&chunks[0].notification.delta,harn_protocol::StreamDelta::AssistantMessage{delta,..} if delta.ends_with("last") && delta.len()==256*1024+4)
        );
        for removal in [
            json!({"kind":"workspaces_removed","removed_workspace_ids":["ws"],"detached_child_ids":[]}),
            json!({"kind":"project_removed","project_id":"p","removed_workspace_ids":["ws"]}),
        ] {
            let surviving = push(
                "thread.stream_delta",
                json!({"thread_id":"b","turn_id":"turn","workspace_id":"other","created_at_ms":3,
                "delta":{"kind":"assistant_message","item_id":"m","delta":"kept"}}),
            );
            wh.write_all(
                (delta("removed") + &surviving + &push("catalog.changed", removal)).as_bytes(),
            )
            .await
            .unwrap();
            let Event::Ordered(chunks, barrier) = events.recv().await.unwrap().1 else {
                panic!("missing removal barrier")
            };
            assert!(matches!(*barrier, Event::Update(Update::Catalog(_))));
            assert_eq!(chunks.len(), 1);
            assert_eq!(chunks[0].notification.workspace_id.as_str(), "other");
        }
        wh.write_all(format!("{}{}", delta("superseded"), turn_snapshot("a")).as_bytes())
            .await
            .unwrap();
        assert!(matches!(
            events.recv().await.unwrap().1,
            Event::StreamSnapshot(_)
        ));
        wh.write_all(
            format!(
                "{}{start}{}{}",
                delta("old"),
                turn_snapshot("a"),
                turn_snapshot("b")
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let resync = events.recv().await.unwrap();
        assert!(
            matches!(&resync.1,Event::Ordered(chunks,b) if chunks.len()==1 && matches!(**b,Event::Resyncing))
        );
        assert!(model.apply_event(resync));
        assert!(!model.synced);
        wh.write_all(end.as_bytes()).await.unwrap();
        let next = events.recv().await.unwrap();
        assert!(
            matches!(&next.1,Event::Snapshot{streams,events,..} if streams.len()==2 && events.is_empty())
        );
        assert!(model.apply_event(next));
        wh.write_all(delta("resume").as_bytes()).await.unwrap();
        drop(held);
        let tick = events.recv().await.unwrap();
        assert!(matches!(tick.1, Event::StreamDeltaBatch(..)));
        wh.write_all(delta("pending").as_bytes()).await.unwrap();
        bridge.disconnect(model.begin_disconnect());
        assert!(model.apply_event(events.recv().await.unwrap()));
        assert!(read_req(&mut reader).await.is_none());
        bridge.close().await;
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
            ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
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
        send_ok(&mut wh, sub.id, json!({"latest_event_seq":9})).await;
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
        frames += &delta("before reply");
        frames += &encode_ndjson_line(&RpcFrame::Response(response)).unwrap();
        wh.write_all(frames.as_bytes()).await.unwrap();
        assert!(matches!(
            events.recv().await.unwrap().1,
            Event::StreamSnapshot(_)
        ));
        for _ in 0..32 {
            let event = events.recv().await.unwrap();
            assert!(matches!(event.1, Event::Update(Update::Catalog(_))));
            assert!(model.apply_event(event));
        }
        assert!(matches!(
            reply.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        let event = events.recv().await.unwrap();
        let completion = match &event.1 {
            Event::StreamDeltaBatch(chunks, _) => {
                assert_eq!(chunks.len(), 1);
                events.recv().await.unwrap()
            }
            Event::Ordered(chunks, barrier) if matches!(**barrier, Event::RpcCompleted(..)) => {
                assert_eq!(chunks.len(), 1);
                event
            }
            _ => panic!("reply overtook the notification prefix"),
        };
        assert!(model.apply_event(completion));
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
    fn bridge_shutdown_preempts_wait_for_socket_release() {
        build_test_rt().block_on(async {
            time::timeout(Duration::from_secs(3), async {
                let socket = TempSocket::new();
                let listener = socket.bind();
                let (bridge, _events) = DaemonBridge::spawn().unwrap();
                let mut model =
                    DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
                let (session, op) = model.begin_connect();
                bridge.connect(
                    session,
                    op,
                    ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
                );
                let (mut stream, _) = listener.accept().await.unwrap();
                let (rh, mut wh) = stream.split();
                let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
                handshake(&mut reader, &mut wh).await;
                bridge.stop_local_daemon(session);
                let req = read_req(&mut reader).await.unwrap();
                assert_eq!(req.method, harn_protocol::METHOD_SYSTEM_SHUTDOWN);
                let daemon = sample_hello().daemon;
                send_ok(
                    &mut wh,
                    req.id,
                    json!({"instance_id":daemon.instance_id,"pid":daemon.pid}),
                )
                .await;
                assert!(read_req(&mut reader).await.is_none());
                // Keep the endpoint bound until the client has probed it for release.
                let _probe = listener.accept().await.unwrap();
                time::timeout(Duration::from_millis(200), bridge.close())
                    .await
                    .unwrap();
            })
            .await
            .unwrap();
        });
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
                    ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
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
                    ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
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
                send_ok(&mut wh, sub.id, json!({"latest_event_seq":9})).await;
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
            ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
        );
        let (mut stream, _) = listener.accept().await.unwrap();
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let (status, sub) = handshake(&mut reader, &mut wh).await;
        wh.write_all(snapshot().as_bytes()).await.unwrap();
        send_ok(&mut wh, sub.id, json!({"latest_event_seq":9})).await;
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
            ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap(),
        );
        let (mut stream, _) = listener.accept().await.unwrap();
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let (_, sub) = handshake(&mut reader, &mut wh).await;
        wh.write_all(snapshot().as_bytes()).await.unwrap();
        send_ok(&mut wh, sub.id, json!({"latest_event_seq":9})).await;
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
