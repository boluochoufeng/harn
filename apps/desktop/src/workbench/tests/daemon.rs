//! Cross-platform headless GPUI tests for daemon status rendering, focus, and bridge teardown.

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc as std_mpsc};
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, EntityInputHandler as _, Focusable as _, Keystroke,
    TestAppContext, VisualTestContext, px, size,
};
use harn_client::{ClientConfig, ClientErrorCategory, DaemonClient};
use harn_protocol::{
    BoundedLineReader, ClientKind, EventSeq, FocusCounts, MAX_FRAME_BYTES, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_STATUS, PROTOCOL_VERSION, RPC_CODE_INVALID_PARAMS, RpcErrorData, RpcErrorObject,
    RpcFrame, RpcRequest, RpcResponse, SystemHelloResult, SystemStatusResult, decode_frame,
    encode_ndjson_line,
};
use serde_json::json;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::runtime::Builder as RuntimeBuilder;
use tokio::sync::oneshot;

use super::super::bindings::configure_app_bindings;
use super::super::layout::{PaneId, PanelVisibility};
use super::super::{StageView, WorkbenchView};
use crate::daemon::{
    ConnectedSyncState, DaemonBootstrap, DaemonConnectionState, ProtocolVersionMismatchInfo,
};
use crate::ui::{HarnAppearance, apply_harn_theme};

#[cfg(target_os = "macos")]
const PRIMARY_B: &str = "cmd-b";
#[cfg(not(target_os = "macos"))]
const PRIMARY_B: &str = "ctrl-b";

#[cfg(target_os = "macos")]
const PRIMARY_L: &str = "cmd-l";
#[cfg(not(target_os = "macos"))]
const PRIMARY_L: &str = "ctrl-l";

#[cfg(target_os = "macos")]
const PRIMARY_COMMA: &str = "cmd-,";
#[cfg(not(target_os = "macos"))]
const PRIMARY_COMMA: &str = "ctrl-,";

static TEST_SOCKET_SEQ: AtomicU64 = AtomicU64::new(0);
const WAIT_TIMEOUT: Duration = Duration::from_secs(3);

struct TempSocket {
    path: PathBuf,
}

impl TempSocket {
    fn new(tag: &str) -> Self {
        let seq = TEST_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        // Keep paths short so they stay well under macOS's 104-byte SUN_LEN limit.
        let path = std::env::temp_dir().join(format!("hd-{tag}-{pid}-{seq}.sock"));
        let _ = fs::remove_file(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct MockServerHandle {
    shutdown_tx: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MockServerHandle {
    fn spawn<F, Fut>(socket_path: PathBuf, handler: F) -> Self
    where
        F: FnOnce(UnixListener) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("harn-mock-daemon".to_owned())
            .spawn(move || {
                let rt = RuntimeBuilder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
                    .expect("mock daemon runtime should initialize");
                rt.block_on(async move {
                    let listener =
                        UnixListener::bind(&socket_path).expect("mock daemon socket should bind");
                    let _ = ready_tx.send(());
                    let mut server_fut = pin!(handler(listener));
                    let mut shutdown_fut = pin!(shutdown_rx);
                    std::future::poll_fn(|cx| {
                        if Pin::as_mut(&mut shutdown_fut).poll(cx).is_ready() {
                            return Poll::Ready(());
                        }
                        server_fut.as_mut().poll(cx)
                    })
                    .await;
                });
            })
            .expect("mock daemon thread should spawn");
        ready_rx
            .recv_timeout(WAIT_TIMEOUT)
            .expect("mock daemon listener should bind before client connects");
        Self {
            shutdown_tx: Some(shutdown_tx),
            thread: Some(thread),
        }
    }

    fn join(mut self) {
        if let Some(handle) = self.thread.take() {
            handle.join().expect("mock daemon thread should not panic");
        }
    }
}

impl Drop for MockServerHandle {
    fn drop(&mut self) {
        // Cancel any pending `accept()` before joining so unwinding panics never hang tests.
        self.shutdown_tx.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn sample_hello() -> SystemHelloResult {
    SystemHelloResult {
        harnd_version: "0.1.0-test".to_owned(),
        host_arch: "aarch64".to_owned(),
        host_os: "macos".to_owned(),
        latest_event_seq: EventSeq::new(42),
    }
}

fn sample_status(active_turns: u32, focus_counts: FocusCounts) -> SystemStatusResult {
    SystemStatusResult {
        focus_counts,
        active_turns,
        memory_rss_bytes: 12 * 1024 * 1024 + 512 * 1024,
        cgroup_available: false,
    }
}

async fn read_request(
    reader: &mut BoundedLineReader<BufReader<tokio::net::unix::ReadHalf<'_>>>,
) -> Option<RpcRequest> {
    let line = reader
        .next_line()
        .await
        .expect("mock server should read frame")?;
    match decode_frame(&line).expect("client frame should decode") {
        RpcFrame::Request(req) => Some(req),
        other => panic!("expected rpc request, got {other:?}"),
    }
}

async fn write_response(writer: &mut tokio::net::unix::WriteHalf<'_>, response: RpcResponse) {
    let line = encode_ndjson_line(&RpcFrame::Response(response))
        .expect("mock server response should encode");
    writer
        .write_all(line.as_bytes())
        .await
        .expect("mock server write should succeed");
    writer
        .flush()
        .await
        .expect("mock server flush should succeed");
}

async fn accept_and_verify_desktop_hello(listener: &UnixListener) -> UnixStream {
    let (mut stream, _) = listener
        .accept()
        .await
        .expect("mock server should accept connection");
    let (rh, mut wh) = stream.split();
    let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
    let req = read_request(&mut reader)
        .await
        .expect("client must send system.hello");
    assert_eq!(req.method, METHOD_SYSTEM_HELLO);
    let params = req.params.expect("system.hello must carry params");
    assert_eq!(params["protocol_version"], json!(PROTOCOL_VERSION));
    assert_eq!(params["client_kind"], json!("desktop"));
    assert!(
        params.get("bootstrap_token").is_none(),
        "desktop handshake must not send bootstrap_token"
    );
    write_response(
        &mut wh,
        RpcResponse::ok(
            req.id,
            serde_json::to_value(sample_hello()).expect("hello serializes"),
        ),
    )
    .await;
    stream
}

fn open_daemon_workbench(
    daemon: DaemonBootstrap,
    cx: &mut TestAppContext,
) -> (Entity<WorkbenchView>, VisualTestContext, AnyWindowHandle) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_harn_theme(HarnAppearance::Dark, cx);
        configure_app_bindings(cx);
    });

    let mut content = None;
    let window = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let view = cx.new(|cx| WorkbenchView::new_with_daemon(daemon, window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = content.expect("window builder should create WorkbenchView");
    let mut visual_cx = VisualTestContext::from_window(window.into(), cx);
    visual_cx.update(|window, _| {
        window.activate_window();
    });
    draw_frame(&mut visual_cx);
    (view, visual_cx, window.into())
}

fn draw_frame(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
}

fn wait_until(
    cx: &mut VisualTestContext,
    timeout: Duration,
    description: &str,
    mut predicate: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        draw_frame(cx);
        if predicate(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for: {description}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn element_label(cx: &mut VisualTestContext, id: &'static str) -> String {
    cx.update(|window, _| window.find(id).label().unwrap_or_default().to_owned())
}

fn dispatch_key(cx: &mut VisualTestContext, spec: &'static str) {
    let keystroke = Keystroke::parse(spec).expect("valid keystroke spec");
    cx.update(|window, cx| {
        let _ = window.dispatch_keystroke(keystroke, cx);
    });
    draw_frame(cx);
}

#[gpui_kit::test]
fn connects_with_desktop_kind_renders_snapshot_and_reuses_socket_on_refresh(
    cx: &mut TestAppContext,
) {
    let sock = TempSocket::new("ok");
    let sock_path = sock.path().to_path_buf();
    let accept_count = Arc::new(AtomicUsize::new(0));
    let accept_count_srv = Arc::clone(&accept_count);
    let (done_tx, done_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        accept_count_srv.fetch_add(1, Ordering::SeqCst);
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);

        let st1 = read_request(&mut reader).await.expect("initial status");
        assert_eq!(st1.method, METHOD_SYSTEM_STATUS);
        write_response(
            &mut wh,
            RpcResponse::ok(
                st1.id,
                serde_json::to_value(sample_status(
                    2,
                    FocusCounts {
                        needs_decision: 1,
                        ready: 2,
                        error: 3,
                    },
                ))
                .expect("status serializes"),
            ),
        )
        .await;

        let st2 = read_request(&mut reader).await.expect("refresh status");
        assert_eq!(st2.method, METHOD_SYSTEM_STATUS);
        write_response(
            &mut wh,
            RpcResponse::ok(
                st2.id,
                serde_json::to_value(sample_status(
                    5,
                    FocusCounts {
                        needs_decision: 0,
                        ready: 4,
                        error: 1,
                    },
                ))
                .expect("status serializes"),
            ),
        )
        .await;

        let _ = done_rx.await;
    });

    let cfg = ClientConfig::new(&sock_path, ClientKind::Desktop);
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::AutoConnect(Ok(cfg)), cx);

    wait_until(&mut visual_cx, WAIT_TIMEOUT, "connected state", |vcx| {
        vcx.update(|_, cx| {
            matches!(
                view.read(cx).daemon_state().connection(),
                DaemonConnectionState::Connected {
                    sync: ConnectedSyncState::Idle,
                    ..
                }
            )
        })
    });

    assert_eq!(
        element_label(&mut visual_cx, "sidebar-daemon-card"),
        "harnd v0.1.0-test: macos/aarch64 · 2 active"
    );
    assert_eq!(
        element_label(&mut visual_cx, "sidebar-daemon-summary"),
        "macos/aarch64 · 2 active"
    );

    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-card", cx);
    });
    draw_frame(&mut visual_cx);
    assert_eq!(
        visual_cx.update(|_, cx| view.read(cx).stage_view()),
        StageView::DaemonStatus
    );

    assert_eq!(
        element_label(&mut visual_cx, "daemon-status-badge"),
        "Connected"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-socket"),
        sock_path.display().to_string()
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-version"),
        "harnd v0.1.0-test"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-host"),
        "macos / aarch64"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-event-seq"),
        "seq 42"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-active-turns"),
        "2"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-focus-counts"),
        "needs_decision=1 ready=2 error=3"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-memory-rss"),
        "12.5 MiB"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-cgroup"),
        "Unavailable"
    );

    visual_cx.update(|window, cx| {
        window.click("daemon-refresh-btn", cx);
    });
    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "refreshed active turns",
        |vcx| {
            vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
                DaemonConnectionState::Connected { snapshot, sync } => {
                    *sync == ConnectedSyncState::Idle && snapshot.status.active_turns == 5
                }
                _ => false,
            })
        },
    );

    assert_eq!(accept_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-active-turns"),
        "5"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-focus-counts"),
        "needs_decision=0 ready=4 error=1"
    );
    assert_eq!(
        element_label(&mut visual_cx, "sidebar-daemon-summary"),
        "macos/aarch64 · 5 active"
    );

    let _ = done_tx.send(());
    server.join();
}

#[gpui_kit::test]
fn surfaces_missing_socket_error_and_keeps_ui_responsive(cx: &mut TestAppContext) {
    let sock = TempSocket::new("miss");
    let missing_path = sock.path().to_path_buf();
    let cfg = ClientConfig::new(&missing_path, ClientKind::Desktop);
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::AutoConnect(Ok(cfg)), cx);

    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "missing socket error",
        |vcx| {
            vcx.update(|_, cx| {
                matches!(
                    view.read(cx).daemon_state().connection(),
                    DaemonConnectionState::Error(report)
                        if report.category == ClientErrorCategory::Connection
                )
            })
        },
    );

    assert_eq!(
        element_label(&mut visual_cx, "sidebar-daemon-summary"),
        "Daemon socket not found"
    );

    // Confirm UI remains responsive while displaying the error.
    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-card", cx);
    });
    draw_frame(&mut visual_cx);
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-category"),
        "Connection"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-headline"),
        "Daemon socket not found"
    );
    assert!(
        element_label(&mut visual_cx, "daemon-error-detail")
            .contains(&missing_path.display().to_string())
    );

    visual_cx.update(|window, cx| {
        window.click("daemon-back-btn", cx);
    });
    draw_frame(&mut visual_cx);
    assert_eq!(
        visual_cx.update(|_, cx| view.read(cx).stage_view()),
        StageView::Conversation
    );

    visual_cx.update(|window, cx| {
        let composer = view.read(cx).conversation.composer().clone();
        composer.update(cx, |state, cx| {
            state.replace_text_in_range(None, "still responsive", window, cx);
        });
        view.update(cx, |wb, cx| {
            wb.toggle_diff(window, cx);
            wb.toggle_theme(cx);
        });
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(
            wb.conversation.composer().read(cx).value().as_ref(),
            "still responsive"
        );
        assert_eq!(wb.layout.diff(), PanelVisibility::Collapsed);
        assert_eq!(wb.appearance, HarnAppearance::Light);
    });
}

#[gpui_kit::test]
fn surfaces_protocol_version_mismatch_details(cx: &mut TestAppContext) {
    let sock = TempSocket::new("ver");
    let sock_path = sock.path().to_path_buf();

    let server = MockServerHandle::spawn(sock_path.clone(), |listener| async move {
        let (mut stream, _) = listener.accept().await.expect("accept should succeed");
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let req = read_request(&mut reader).await.expect("hello expected");
        assert_eq!(req.method, METHOD_SYSTEM_HELLO);

        let mut error =
            RpcErrorObject::new(RPC_CODE_INVALID_PARAMS, "unsupported protocol_version 1");
        error.data = Some(RpcErrorData::Raw(json!({
            "expected_protocol_version": 99,
            "actual_protocol_version": 1,
        })));
        write_response(&mut wh, RpcResponse::err(Some(req.id), error)).await;
    });

    let cfg = ClientConfig::new(&sock_path, ClientKind::Desktop);
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::AutoConnect(Ok(cfg)), cx);

    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "version mismatch error",
        |vcx| {
            vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
                DaemonConnectionState::Error(report) => {
                    report.category == ClientErrorCategory::Protocol
                        && report.version_mismatch
                            == Some(ProtocolVersionMismatchInfo {
                                client_version: 1,
                                server_version: 99,
                            })
                }
                _ => false,
            })
        },
    );

    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-card", cx);
    });
    draw_frame(&mut visual_cx);
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-category"),
        "Protocol"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-headline"),
        "Protocol version mismatch"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-version-mismatch"),
        "Client v1 · Server v99"
    );
    assert!(element_label(&mut visual_cx, "daemon-error-detail").contains("v99"));

    server.join();
}

#[gpui_kit::test]
fn stays_responsive_while_rpc_is_pending_and_surfaces_timeout(cx: &mut TestAppContext) {
    let sock = TempSocket::new("tmo");
    let sock_path = sock.path().to_path_buf();
    let (in_flight_tx, in_flight_rx) = std_mpsc::sync_channel::<()>(1);
    let (release_tx, release_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, _wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let st_req = read_request(&mut reader).await.expect("status expected");
        assert_eq!(st_req.method, METHOD_SYSTEM_STATUS);
        let _ = in_flight_tx.send(());
        let _ = release_rx.await;
    });

    let cfg = ClientConfig::new(&sock_path, ClientKind::Desktop)
        .with_connect_timeout(Duration::from_secs(2))
        .with_rpc_timeout(Duration::from_millis(500));
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::Manual(Ok(cfg)), cx);

    visual_cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).daemon_state().connection(),
            &DaemonConnectionState::Disconnected
        );
        view.update(cx, |wb, cx| wb.connect_daemon(cx));
    });
    draw_frame(&mut visual_cx);

    in_flight_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("server should observe in-flight system.status");

    // Exercise UI interactions while the status RPC is hung on the background Tokio thread.
    visual_cx.update(|window, cx| {
        assert_eq!(
            view.read(cx).daemon_state().connection(),
            &DaemonConnectionState::Connecting
        );
        let composer = view.read(cx).conversation.composer().clone();
        let focus_handle = composer.focus_handle(cx);
        window.focus(&focus_handle, cx);
        composer.update(cx, |state, cx| {
            state.replace_text_in_range(None, "responsive during timeout", window, cx);
        });
        view.update(cx, |wb, cx| {
            wb.toggle_diff(window, cx);
            wb.toggle_theme(cx);
        });
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(
            wb.conversation.composer().read(cx).value().as_ref(),
            "responsive during timeout"
        );
        assert_eq!(wb.layout.diff(), PanelVisibility::Collapsed);
        assert_eq!(wb.appearance, HarnAppearance::Light);
    });

    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "request timeout error",
        |vcx| {
            vcx.update(|_, cx| {
                matches!(
                    view.read(cx).daemon_state().connection(),
                    DaemonConnectionState::Error(report)
                        if report.category == ClientErrorCategory::Timeout
                )
            })
        },
    );

    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-card", cx);
    });
    draw_frame(&mut visual_cx);
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-category"),
        "Timeout"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-headline"),
        "Daemon request timed out"
    );

    let _ = release_tx.send(());
    server.join();
}

#[gpui_kit::test]
fn surfaces_unexpected_eof_on_refresh_and_recovers_on_reconnect(cx: &mut TestAppContext) {
    let sock = TempSocket::new("eof");
    let sock_path = sock.path().to_path_buf();
    let (done_tx, done_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        // First connection: succeed on initial status, then drop abruptly on refresh.
        {
            let mut stream = accept_and_verify_desktop_hello(&listener).await;
            let (rh, mut wh) = stream.split();
            let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);

            let st1 = read_request(&mut reader).await.expect("initial status");
            write_response(
                &mut wh,
                RpcResponse::ok(
                    st1.id,
                    serde_json::to_value(sample_status(1, FocusCounts::default()))
                        .expect("status serializes"),
                ),
            )
            .await;

            let _st2 = read_request(&mut reader).await.expect("refresh status");
            drop(stream);
        }

        // Second connection: recover cleanly on reconnect.
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let st_retry = read_request(&mut reader).await.expect("retry status");
        write_response(
            &mut wh,
            RpcResponse::ok(
                st_retry.id,
                serde_json::to_value(sample_status(
                    7,
                    FocusCounts {
                        needs_decision: 2,
                        ready: 1,
                        error: 0,
                    },
                ))
                .expect("status serializes"),
            ),
        )
        .await;
        let _ = done_rx.await;
    });

    let cfg = ClientConfig::new(&sock_path, ClientKind::Desktop);
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::AutoConnect(Ok(cfg)), cx);

    wait_until(&mut visual_cx, WAIT_TIMEOUT, "initial connect", |vcx| {
        vcx.update(|_, cx| {
            matches!(
                view.read(cx).daemon_state().connection(),
                DaemonConnectionState::Connected { .. }
            )
        })
    });

    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-card", cx);
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|window, cx| {
        window.click("daemon-refresh-btn", cx);
    });

    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "unexpected EOF error",
        |vcx| {
            vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
                DaemonConnectionState::Error(report) => {
                    report.category == ClientErrorCategory::Connection
                        && report.headline.contains("EOF")
                }
                _ => false,
            })
        },
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-headline"),
        "Daemon closed connection unexpectedly (EOF)"
    );

    visual_cx.update(|window, cx| {
        window.click("daemon-connect-btn", cx);
    });
    wait_until(&mut visual_cx, WAIT_TIMEOUT, "reconnected state", |vcx| {
        vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
            DaemonConnectionState::Connected { snapshot, .. } => snapshot.status.active_turns == 7,
            _ => false,
        })
    });
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-active-turns"),
        "7"
    );

    let _ = done_tx.send(());
    server.join();
}

#[gpui_kit::test]
fn server_rpc_error_recovers_cleanly_on_sidebar_refresh(cx: &mut TestAppContext) {
    let sock = TempSocket::new("rpc");
    let sock_path = sock.path().to_path_buf();
    let accept_count = Arc::new(AtomicUsize::new(0));
    let accept_count_srv = Arc::clone(&accept_count);
    let (done_tx, done_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        // First connection returns a frame-aligned server JSON-RPC error on `system.status`.
        {
            let mut stream = accept_and_verify_desktop_hello(&listener).await;
            accept_count_srv.fetch_add(1, Ordering::SeqCst);
            let (rh, mut wh) = stream.split();
            let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
            let st1 = read_request(&mut reader).await.expect("initial status");
            write_response(
                &mut wh,
                RpcResponse::err(
                    Some(st1.id),
                    RpcErrorObject::internal_error("store temporarily unavailable"),
                ),
            )
            .await;
            let _ = reader.next_line().await;
        }

        // Second connection succeeds when the user triggers sidebar refresh from Error state.
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        accept_count_srv.fetch_add(1, Ordering::SeqCst);
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let st2 = read_request(&mut reader).await.expect("recovery status");
        write_response(
            &mut wh,
            RpcResponse::ok(
                st2.id,
                serde_json::to_value(sample_status(
                    3,
                    FocusCounts {
                        needs_decision: 1,
                        ready: 1,
                        error: 0,
                    },
                ))
                .expect("status serializes"),
            ),
        )
        .await;
        let _ = done_rx.await;
    });

    let cfg = ClientConfig::new(&sock_path, ClientKind::Desktop);
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::AutoConnect(Ok(cfg)), cx);

    wait_until(&mut visual_cx, WAIT_TIMEOUT, "server RPC error", |vcx| {
        vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
            DaemonConnectionState::Error(report) => {
                report.category == ClientErrorCategory::Server && report.rpc_code == Some(-32603)
            }
            _ => false,
        })
    });

    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-card", cx);
    });
    draw_frame(&mut visual_cx);
    assert_eq!(
        element_label(&mut visual_cx, "daemon-error-category"),
        "Server"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-rpc-code"),
        "RPC code -32603"
    );
    visual_cx.update(|window, _| {
        assert!(
            window.find_all("daemon-disconnect-btn").is_empty(),
            "failed connect must close any open socket and hide Disconnect"
        );
    });

    // Clicking sidebar refresh from Error state must recover into Connected (not wedge in Connecting).
    visual_cx.update(|window, cx| {
        window.click("daemon-back-btn", cx);
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-refresh", cx);
    });
    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "recovered connected state after server RPC error",
        |vcx| {
            vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
                DaemonConnectionState::Connected { snapshot, sync } => {
                    *sync == ConnectedSyncState::Idle && snapshot.status.active_turns == 3
                }
                _ => false,
            })
        },
    );
    assert_eq!(accept_count.load(Ordering::SeqCst), 2);
    assert_eq!(
        element_label(&mut visual_cx, "sidebar-daemon-summary"),
        "macos/aarch64 · 3 active"
    );

    let _ = done_tx.send(());
    server.join();
}

#[gpui_kit::test]
fn daemon_status_keyboard_focus_sidebar_refresh_and_disconnect_behave_cleanly(
    cx: &mut TestAppContext,
) {
    // 1. Clicking a disabled `sidebar-daemon-refresh` must neither toggle the page nor steal focus.
    {
        let (view, mut visual_cx, _window) = open_daemon_workbench(DaemonBootstrap::Disabled, cx);
        visual_cx.update(|window, cx| {
            assert!(
                view.read(cx)
                    .conversation
                    .composer()
                    .focus_handle(cx)
                    .is_focused(window)
            );
            window.click("sidebar-daemon-refresh", cx);
        });
        draw_frame(&mut visual_cx);
        visual_cx.update(|window, cx| {
            let wb = view.read(cx);
            assert_eq!(wb.stage_view(), StageView::Conversation);
            assert!(
                wb.conversation
                    .composer()
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
    }

    // 2. Live connection: sidebar refresh keeps Composer focus; Mod+,/Mod+B/Mod+L/Escape/Disconnect
    // preserve valid center-pane focus at every step.
    let sock = TempSocket::new("kbd");
    let sock_path = sock.path().to_path_buf();
    let (done_tx, done_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);

        let st1 = read_request(&mut reader).await.expect("initial status");
        write_response(
            &mut wh,
            RpcResponse::ok(
                st1.id,
                serde_json::to_value(sample_status(1, FocusCounts::default()))
                    .expect("status serializes"),
            ),
        )
        .await;

        let st2 = read_request(&mut reader)
            .await
            .expect("sidebar refresh status");
        write_response(
            &mut wh,
            RpcResponse::ok(
                st2.id,
                serde_json::to_value(sample_status(4, FocusCounts::default()))
                    .expect("status serializes"),
            ),
        )
        .await;

        let _ = done_rx.await;
    });

    let cfg = ClientConfig::new(&sock_path, ClientKind::Desktop);
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::AutoConnect(Ok(cfg)), cx);

    wait_until(&mut visual_cx, WAIT_TIMEOUT, "connected state", |vcx| {
        vcx.update(|_, cx| {
            matches!(
                view.read(cx).daemon_state().connection(),
                DaemonConnectionState::Connected {
                    sync: ConnectedSyncState::Idle,
                    ..
                }
            )
        })
    });

    // Clicking enabled `sidebar-daemon-refresh` must refresh without stealing Composer focus or opening DaemonStatus.
    visual_cx.update(|window, cx| {
        assert!(
            view.read(cx)
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
        window.click("sidebar-daemon-refresh", cx);
    });
    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "sidebar refresh result",
        |vcx| {
            vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
                DaemonConnectionState::Connected { snapshot, sync } => {
                    *sync == ConnectedSyncState::Idle && snapshot.status.active_turns == 4
                }
                _ => false,
            })
        },
    );
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.stage_view(), StageView::Conversation);
        assert!(
            wb.conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
    });

    // Open DaemonStatus via Mod+,; move focus to sidebar; collapse sidebar via Mod+B.
    // Focus must return to `daemon_status_focus` (not unmounted Composer) so Escape still works.
    dispatch_key(&mut visual_cx, PRIMARY_COMMA);
    visual_cx.update(|window, cx| {
        let sidebar_focus = {
            let wb = view.read(cx);
            assert_eq!(wb.stage_view(), StageView::DaemonStatus);
            assert!(wb.daemon.focus_handle().is_focused(window));
            wb.sidebar_focus.clone()
        };
        window.focus(&sidebar_focus, cx);
    });
    draw_frame(&mut visual_cx);
    dispatch_key(&mut visual_cx, PRIMARY_B);
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.layout.sidebar(), PanelVisibility::Collapsed);
        assert_eq!(wb.layout.focused_pane(), PaneId::Stage);
        assert!(wb.daemon.focus_handle().is_focused(window));
    });

    // Escape returns from DaemonStatus to Conversation and focuses Composer.
    dispatch_key(&mut visual_cx, "escape");
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.stage_view(), StageView::Conversation);
        assert!(
            wb.conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
    });

    // Re-open DaemonStatus via Mod+,, then press Mod+L to jump back to Conversation + Composer.
    dispatch_key(&mut visual_cx, PRIMARY_COMMA);
    assert_eq!(
        visual_cx.update(|_, cx| view.read(cx).stage_view()),
        StageView::DaemonStatus
    );
    dispatch_key(&mut visual_cx, PRIMARY_L);
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.stage_view(), StageView::Conversation);
        assert!(
            wb.conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
    });

    // Re-open DaemonStatus and click Disconnect.
    dispatch_key(&mut visual_cx, PRIMARY_COMMA);
    visual_cx.update(|window, cx| {
        window.click("daemon-disconnect-btn", cx);
    });
    wait_until(&mut visual_cx, WAIT_TIMEOUT, "disconnected state", |vcx| {
        vcx.update(|_, cx| {
            let wb = view.read(cx);
            wb.daemon_state().connection() == &DaemonConnectionState::Disconnected
                && !wb.daemon_state().is_busy()
        })
    });
    assert_eq!(
        element_label(&mut visual_cx, "daemon-status-badge"),
        "Disconnected"
    );
    dispatch_key(&mut visual_cx, PRIMARY_B);
    assert_eq!(
        element_label(&mut visual_cx, "sidebar-daemon-summary"),
        "Disconnected"
    );

    let _ = done_tx.send(());
    server.join();
}

#[gpui_kit::test]
fn window_close_cancels_hung_rpc_stops_bridge_and_leaves_listener_healthy(cx: &mut TestAppContext) {
    let sock = TempSocket::new("cls");
    let sock_path = sock.path().to_path_buf();
    let (in_flight_tx, in_flight_rx) = std_mpsc::sync_channel::<()>(1);
    let (eof_tx, mut eof_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        // First connection hangs on system.status until the desktop window closes and drops it.
        {
            let mut stream = accept_and_verify_desktop_hello(&listener).await;
            let (rh, _wh) = stream.split();
            let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
            let st_req = read_request(&mut reader).await.expect("status expected");
            assert_eq!(st_req.method, METHOD_SYSTEM_STATUS);
            let _ = in_flight_tx.send(());
            let next = reader.next_line().await.expect("eof read should succeed");
            let _ = eof_tx.send(next.is_none());
        }

        // Listener remains healthy and accepts a subsequent client handshake.
        let mut second_stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, _wh) = second_stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let _ = reader.next_line().await;
    });

    let cfg = ClientConfig::new(&sock_path, ClientKind::Desktop)
        .with_connect_timeout(Duration::from_secs(10))
        .with_rpc_timeout(Duration::from_secs(10));
    let (view, mut visual_cx, window_handle) =
        open_daemon_workbench(DaemonBootstrap::AutoConnect(Ok(cfg.clone())), cx);

    in_flight_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("server should observe hung system.status");

    let stopped_rx = visual_cx
        .update(|_, cx| view.read(cx).daemon_stopped_watcher())
        .expect("bridge stopped watcher should exist");

    // Close the window cleanly through GPUI's window removal lifecycle.
    let _ = window_handle.update(cx, |_, window, _| {
        window.remove_window();
    });
    cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut saw_eof = false;
    while Instant::now() < deadline {
        cx.run_until_parked();
        if !saw_eof && eof_rx.try_recv().is_ok() {
            saw_eof = true;
        }
        if saw_eof && *stopped_rx.borrow() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    assert!(
        saw_eof,
        "closing window must send EOF to hung RPC within 1s"
    );
    assert!(
        *stopped_rx.borrow(),
        "background daemon runtime must stop within 1s of window close"
    );
    assert!(
        !view.read_with(cx, |wb, _| wb.has_daemon_event_task()),
        "daemon event task must be dropped when window closes"
    );

    // Ensure the mock listener remained healthy and accepts a fresh DaemonClient.
    let rt = RuntimeBuilder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("probe runtime builds");
    rt.block_on(async {
        let client = DaemonClient::connect(&cfg)
            .await
            .expect("second client should still connect after desktop window closes");
        client.close().await.expect("probe client closes cleanly");
    });

    server.join();
}
