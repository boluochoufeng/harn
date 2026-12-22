//! Dedicated single-threaded Tokio runtime owning `DaemonClient` outside GPUI's UI thread.

use std::future::{self, Future};
use std::io;
use std::pin::{Pin, pin};
use std::sync::mpsc as std_mpsc;
use std::task::Poll;
use std::thread;
use std::time::Duration;

use harn_client::{ClientConfig, DaemonClient};
use tokio::runtime::Builder as RuntimeBuilder;
use tokio::sync::{mpsc, watch};
use tokio::time;

use crate::daemon::state::{DaemonErrorReport, DaemonEvent, DaemonOpId, DaemonSnapshot};

/// OS thread name assigned to the background Unix socket I/O runtime.
const DAEMON_IO_THREAD_NAME: &str = "harn-daemon-io";

/// Maximum wait for outbound Unix socket shutdown, fitting inside GPUI's 200ms quit budget.
const GRACEFUL_CLOSE_TIMEOUT: Duration = Duration::from_millis(150);

/// Error returned when spawning the background daemon I/O thread or Tokio runtime fails.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DaemonBridgeError {
    /// Building the single-threaded Tokio runtime failed inside the background thread.
    #[error("failed to initialize daemon i/o runtime: {0}")]
    RuntimeInit(#[source] io::Error),
    /// Spawning the background OS thread failed.
    #[error("failed to spawn daemon i/o thread: {0}")]
    ThreadSpawn(#[source] io::Error),
}

/// Control command sent from the GPUI UI thread to the background daemon I/O loop.
#[derive(Debug)]
pub(crate) enum DaemonCommand {
    /// Closes any existing connection, connects to `harnd`, completes handshake, and fetches status.
    Connect {
        op_id: DaemonOpId,
        config: ClientConfig,
    },
    /// Refreshes `system.status` over the open connection, or reconnects if disconnected/closed.
    Refresh {
        op_id: DaemonOpId,
        config: ClientConfig,
    },
    /// Cancels any in-flight RPC, closes the socket gracefully, and emits disconnection.
    Disconnect { op_id: DaemonOpId },
    /// Cancels any in-flight RPC, closes any open socket, and exits the background runtime.
    Shutdown,
}

/// Non-blocking handle controlling the background single-threaded Tokio `DaemonClient` worker.
///
/// Dropping the handle initiates shutdown without blocking or joining the OS thread. Call
/// [`Self::initiate_shutdown`] and [`Self::wait_stopped`] in async contexts when waiting for full
/// runtime teardown is desired.
#[derive(Debug)]
pub(crate) struct DaemonBridge {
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
    pub(crate) fn spawn() -> Result<(Self, mpsc::UnboundedReceiver<DaemonEvent>), DaemonBridgeError>
    {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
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

    /// Enqueues a connect or reconnect request without blocking the caller.
    pub(crate) fn connect(&self, op_id: DaemonOpId, config: ClientConfig) {
        self.send(DaemonCommand::Connect { op_id, config });
    }

    /// Enqueues a status refresh request without blocking the caller.
    pub(crate) fn refresh(&self, op_id: DaemonOpId, config: ClientConfig) {
        self.send(DaemonCommand::Refresh { op_id, config });
    }

    /// Enqueues a disconnect request that cancels any in-flight RPC and closes the socket.
    pub(crate) fn disconnect(&self, op_id: DaemonOpId) {
        self.send(DaemonCommand::Disconnect { op_id });
    }

    /// Idempotently signals the background worker to cancel in-flight RPCs, close any open socket,
    /// and exit without blocking the caller.
    pub(crate) fn initiate_shutdown(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(DaemonCommand::Shutdown);
        }
    }

    /// Returns a watch receiver that flips to `true` once the Tokio runtime has finished dropping.
    pub(crate) fn stopped_watcher(&self) -> watch::Receiver<bool> {
        self.stopped_rx.clone()
    }

    /// Awaits completion of background runtime teardown via `stopped_rx`.
    ///
    /// # Cancel safety
    ///
    /// Cancelling the returned future does not prevent shutdown from completing.
    pub(crate) async fn wait_stopped(mut stopped_rx: watch::Receiver<bool>) {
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
    pub(crate) async fn close(mut self) {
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
    mut cmd_rx: mpsc::UnboundedReceiver<DaemonCommand>,
    event_tx: mpsc::UnboundedSender<DaemonEvent>,
) {
    let mut client: Option<DaemonClient> = None;
    let mut pending_cmd: Option<DaemonCommand> = None;

    loop {
        let cmd = match pending_cmd.take() {
            Some(cmd) => cmd,
            None => match cmd_rx.recv().await {
                Some(cmd) => cmd,
                None => break,
            },
        };

        match cmd {
            DaemonCommand::Connect { op_id, config } => {
                let op = pin!(execute_connect(client.take(), op_id, config));
                match race_cmd_or_op(&mut cmd_rx, op).await {
                    RaceOutcome::Command(None | Some(DaemonCommand::Shutdown)) => break,
                    RaceOutcome::Command(Some(next_cmd)) => pending_cmd = Some(next_cmd),
                    RaceOutcome::Completed((next_client, event)) => {
                        client = next_client;
                        let _ = event_tx.send(event);
                    }
                }
            }
            DaemonCommand::Refresh { op_id, config } => {
                let op = pin!(execute_refresh(client.take(), op_id, config));
                match race_cmd_or_op(&mut cmd_rx, op).await {
                    RaceOutcome::Command(None | Some(DaemonCommand::Shutdown)) => break,
                    RaceOutcome::Command(Some(next_cmd)) => pending_cmd = Some(next_cmd),
                    RaceOutcome::Completed((next_client, event)) => {
                        client = next_client;
                        let _ = event_tx.send(event);
                    }
                }
            }
            DaemonCommand::Disconnect { op_id } => {
                if let Some(prev) = client.take() {
                    close_bounded(prev).await;
                }
                let _ = event_tx.send(DaemonEvent::Disconnected { op_id });
            }
            DaemonCommand::Shutdown => break,
        }
    }

    if let Some(prev) = client.take() {
        close_bounded(prev).await;
    }
}

enum RaceOutcome<T> {
    Command(Option<DaemonCommand>),
    Completed(T),
}

async fn race_cmd_or_op<F>(
    cmd_rx: &mut mpsc::UnboundedReceiver<DaemonCommand>,
    mut op: Pin<&mut F>,
) -> RaceOutcome<F::Output>
where
    F: Future,
{
    // Poll commands first so Disconnect/Shutdown preempt hung RPCs immediately; returning
    // `RaceOutcome::Command` drops `op` at the caller and closes its socket without waiting.
    future::poll_fn(|cx| {
        if let Poll::Ready(cmd) = cmd_rx.poll_recv(cx) {
            return Poll::Ready(RaceOutcome::Command(cmd));
        }
        if let Poll::Ready(out) = op.as_mut().poll(cx) {
            return Poll::Ready(RaceOutcome::Completed(out));
        }
        Poll::Pending
    })
    .await
}

async fn execute_connect(
    prev_client: Option<DaemonClient>,
    op_id: DaemonOpId,
    config: ClientConfig,
) -> (Option<DaemonClient>, DaemonEvent) {
    if let Some(prev) = prev_client {
        close_bounded(prev).await;
    }

    let mut client = match DaemonClient::connect(&config).await {
        Ok(client) => client,
        Err(err) => {
            return (
                None,
                DaemonEvent::Failed {
                    op_id,
                    error: DaemonErrorReport::from_client_error(&err),
                },
            );
        }
    };

    match client.status().await {
        Ok(status) => {
            let snapshot = DaemonSnapshot {
                socket_path: client.socket_path().to_path_buf(),
                hello: client.hello().clone(),
                status,
            };
            (Some(client), DaemonEvent::Connected { op_id, snapshot })
        }
        Err(err) => {
            if client.is_open() {
                close_bounded(client).await;
            }
            (
                None,
                DaemonEvent::Failed {
                    op_id,
                    error: DaemonErrorReport::from_client_error(&err),
                },
            )
        }
    }
}

async fn execute_refresh(
    prev_client: Option<DaemonClient>,
    op_id: DaemonOpId,
    config: ClientConfig,
) -> (Option<DaemonClient>, DaemonEvent) {
    match prev_client {
        Some(mut client) if client.is_open() => match client.status().await {
            Ok(status) => (Some(client), DaemonEvent::StatusUpdated { op_id, status }),
            Err(err) => {
                if client.is_open() {
                    close_bounded(client).await;
                }
                (
                    None,
                    DaemonEvent::Failed {
                        op_id,
                        error: DaemonErrorReport::from_client_error(&err),
                    },
                )
            }
        },
        other => execute_connect(other, op_id, config).await,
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
    assert_send_sync::<DaemonCommand>();
    assert_send_sync::<DaemonEvent>();
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use harn_protocol::{
        BoundedLineReader, ClientKind, EventSeq, FocusCounts, MAX_FRAME_BYTES, METHOD_SYSTEM_HELLO,
        METHOD_SYSTEM_STATUS, RpcFrame, RpcRequest, RpcResponse, SystemHelloResult,
        SystemStatusResult, decode_frame, encode_ndjson_line,
    };
    use tokio::io::{AsyncWriteExt as _, BufReader};
    use tokio::net::UnixListener;
    use tokio::sync::oneshot;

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
        let line = reader
            .next_line()
            .await
            .expect("mock read should succeed")?;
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

    #[test]
    fn connects_reuses_socket_for_refresh_disconnects_and_closes_cleanly() {
        let rt = build_test_rt();
        rt.block_on(async {
            let sock = TempSocket::new();
            let listener = sock.bind();
            let accept_count = Arc::new(AtomicUsize::new(0));
            let accept_count_srv = Arc::clone(&accept_count);
            let (eof_tx, eof_rx) = oneshot::channel();

            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("accept should succeed");
                accept_count_srv.fetch_add(1, Ordering::SeqCst);
                let (rh, mut wh) = stream.split();
                let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);

                let hello_req = read_req(&mut reader).await.expect("hello expected");
                assert_eq!(hello_req.method, METHOD_SYSTEM_HELLO);
                send_ok(
                    &mut wh,
                    hello_req.id,
                    serde_json::to_value(sample_hello()).expect("hello serializes"),
                )
                .await;

                let st1 = read_req(&mut reader)
                    .await
                    .expect("initial status expected");
                assert_eq!(st1.method, METHOD_SYSTEM_STATUS);
                send_ok(
                    &mut wh,
                    st1.id,
                    serde_json::to_value(sample_status(1)).expect("status serializes"),
                )
                .await;

                let st2 = read_req(&mut reader)
                    .await
                    .expect("refresh status expected");
                assert_eq!(st2.method, METHOD_SYSTEM_STATUS);
                send_ok(
                    &mut wh,
                    st2.id,
                    serde_json::to_value(sample_status(4)).expect("status serializes"),
                )
                .await;

                let eof = reader.next_line().await.expect("eof read should succeed");
                let _ = eof_tx.send(eof.is_none());
            });

            let (bridge, mut events) = DaemonBridge::spawn().expect("bridge should spawn");
            let stopped_rx = bridge.stopped_watcher();
            let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop);

            bridge.connect(DaemonOpId::new(1), cfg.clone());
            match time::timeout(Duration::from_secs(2), events.recv())
                .await
                .expect("connect event timely")
                .expect("event channel open")
            {
                DaemonEvent::Connected { op_id, snapshot } => {
                    assert_eq!(op_id, DaemonOpId::new(1));
                    assert_eq!(snapshot.status.active_turns, 1);
                }
                other => panic!("expected Connected, got {other:?}"),
            }

            bridge.refresh(DaemonOpId::new(2), cfg);
            match time::timeout(Duration::from_secs(2), events.recv())
                .await
                .expect("refresh event timely")
                .expect("event channel open")
            {
                DaemonEvent::StatusUpdated { op_id, status } => {
                    assert_eq!(op_id, DaemonOpId::new(2));
                    assert_eq!(status.active_turns, 4);
                }
                other => panic!("expected StatusUpdated, got {other:?}"),
            }
            assert_eq!(accept_count.load(Ordering::SeqCst), 1);

            bridge.disconnect(DaemonOpId::new(3));
            assert_eq!(
                time::timeout(Duration::from_secs(2), events.recv())
                    .await
                    .expect("disconnect event timely"),
                Some(DaemonEvent::Disconnected {
                    op_id: DaemonOpId::new(3)
                })
            );
            assert!(
                time::timeout(Duration::from_secs(2), eof_rx)
                    .await
                    .expect("eof timely")
                    .expect("eof channel open")
            );

            time::timeout(Duration::from_secs(2), bridge.close())
                .await
                .expect("bridge close should be quick");
            assert!(*stopped_rx.borrow());
            server.await.expect("mock server task should finish");
        });
    }

    #[test]
    fn cancels_hung_rpc_promptly_on_disconnect_and_close() {
        let rt = build_test_rt();
        rt.block_on(async {
            let sock = TempSocket::new();
            let listener = sock.bind();
            let (in_flight_tx, in_flight_rx) = oneshot::channel();
            let (eof_tx, eof_rx) = oneshot::channel();

            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("accept should succeed");
                let (rh, mut wh) = stream.split();
                let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);

                let hello_req = read_req(&mut reader).await.expect("hello expected");
                send_ok(
                    &mut wh,
                    hello_req.id,
                    serde_json::to_value(sample_hello()).expect("hello serializes"),
                )
                .await;

                let st_req = read_req(&mut reader).await.expect("status expected");
                assert_eq!(st_req.method, METHOD_SYSTEM_STATUS);
                let _ = in_flight_tx.send(());

                // Hold the response indefinitely until the client cancels and drops the socket.
                let eof = reader.next_line().await.expect("eof read should succeed");
                let _ = eof_tx.send(eof.is_none());
            });

            let (bridge, mut events) = DaemonBridge::spawn().expect("bridge should spawn");
            let stopped_rx = bridge.stopped_watcher();
            let cfg = ClientConfig::new(sock.path(), ClientKind::Desktop)
                .with_connect_timeout(Duration::from_secs(10))
                .with_rpc_timeout(Duration::from_secs(10));

            bridge.connect(DaemonOpId::new(1), cfg);
            time::timeout(Duration::from_secs(2), in_flight_rx)
                .await
                .expect("status should be in flight")
                .expect("in_flight channel open");

            bridge.disconnect(DaemonOpId::new(2));
            assert_eq!(
                time::timeout(Duration::from_secs(1), events.recv())
                    .await
                    .expect("disconnect must preempt hung rpc within 1s"),
                Some(DaemonEvent::Disconnected {
                    op_id: DaemonOpId::new(2)
                })
            );
            assert!(
                time::timeout(Duration::from_secs(1), eof_rx)
                    .await
                    .expect("eof must arrive promptly")
                    .expect("eof channel open")
            );

            time::timeout(Duration::from_secs(1), bridge.close())
                .await
                .expect("close must finish promptly");
            assert!(*stopped_rx.borrow());
            server.await.expect("mock server should finish");
        });
    }
}
