//! Cross-platform headless GPUI tests for daemon status rendering, focus, and bridge teardown.
mod lifecycle;
mod settings;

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
    AnyWindowHandle, AppContext as _, Entity, Keystroke, TestAppContext, VisualTestContext, px,
    size,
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

use super::super::WorkbenchView;
use super::super::bindings::configure_app_bindings;
use super::super::layout::{PaneId, PanelVisibility};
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
        daemon: crate::daemon::test_identity("0.1.0-test"),
        latest_event_seq: EventSeq::new(42),
    }
}

fn sample_status(active_turns: u32, focus_counts: FocusCounts) -> SystemStatusResult {
    SystemStatusResult {
        focus_counts,
        active_turns,
        memory_rss_bytes: Some(12 * 1024 * 1024 + 512 * 1024),
        cgroup_available: Some(false),
    }
}

async fn read_request(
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
        Err(err) => panic!("mock server should read frame: {err:?}"),
    };
    match decode_frame(&line).expect("client frame should decode") {
        RpcFrame::Request(req) => Some(req),
        other => panic!("expected rpc request, got {other:?}"),
    }
}

fn empty_history(req: RpcRequest) -> RpcResponse {
    let params = req.params.unwrap();
    assert_eq!(params["cursor"], json!({"kind":"latest"}));
    assert_eq!(params["limit"], 100);
    RpcResponse::ok(req.id, json!({"events":[], "has_more": false}))
}

fn discovery_response(req: &RpcRequest) -> Option<RpcResponse> {
    if req.method == "provider.discover_drivers" {
        return Some(RpcResponse::ok(req.id.clone(), json!([])));
    }
    let params = req.params.as_ref()?;
    let result = match req.method.as_str() {
        "provider.probe_health" => {
            json!({"instance_id":params["instance_id"],"health":{"state":"healthy","auth":{"state":"authenticated","auth_mode":"test"},"models":[],"allowed_permission_modes":[]}})
        }
        "annotation.list" => {
            assert!(matches!(
                params["reconcile"].as_str(),
                Some("live" | "skip")
            ));
            json!({"annotations":[],"pending_batches":[]})
        }
        "workspace.diff" => {
            assert!(matches!(
                params["detail"].as_str(),
                Some("summary" | "full")
            ));
            json!({"workspace_id":params["workspace_id"],"detail":params["detail"],"scope":params["scope"],"base_ref":"main","files":[],"total_additions":0,"total_deletions":0,"is_truncated":false})
        }
        _ => return None,
    };
    Some(RpcResponse::ok(req.id.clone(), result))
}

async fn read_non_history(
    reader: &mut BoundedLineReader<BufReader<tokio::net::unix::ReadHalf<'_>>>,
    writer: &mut tokio::net::unix::WriteHalf<'_>,
) -> Option<RpcRequest> {
    loop {
        let req = read_request(reader).await?;
        if let Some(response) = discovery_response(&req) {
            write_response(writer, response).await;
            continue;
        }
        if req.method != harn_protocol::METHOD_THREAD_EVENTS {
            return Some(req);
        }
        write_response(writer, empty_history(req)).await;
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
    accept_hello(listener, sample_hello()).await
}

async fn accept_hello(listener: &UnixListener, hello: SystemHelloResult) -> UnixStream {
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
            serde_json::to_value(hello).expect("hello serializes"),
        ),
    )
    .await;
    stream
}

async fn push(
    writer: &mut tokio::net::unix::WriteHalf<'_>,
    method: &str,
    params: serde_json::Value,
) {
    let frame = RpcFrame::Notification(harn_protocol::RpcNotification::new(method, Some(params)));
    writer
        .write_all(encode_ndjson_line(&frame).unwrap().as_bytes())
        .await
        .unwrap();
}

async fn subscribe(
    reader: &mut BoundedLineReader<BufReader<tokio::net::unix::ReadHalf<'_>>>,
    writer: &mut tokio::net::unix::WriteHalf<'_>,
) -> RpcRequest {
    subscribe_catalog(
        reader,
        writer,
        json!({"projects":[],"workspaces":[],"threads":[],"provider_instances":[]}),
    )
    .await
}

async fn subscribe_catalog(
    reader: &mut BoundedLineReader<BufReader<tokio::net::unix::ReadHalf<'_>>>,
    writer: &mut tokio::net::unix::WriteHalf<'_>,
    snapshot: serde_json::Value,
) -> RpcRequest {
    let a = read_request(reader).await.unwrap();
    let b = read_request(reader).await.unwrap();
    let (status, sub) = if a.method == METHOD_SYSTEM_STATUS {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(status.method, METHOD_SYSTEM_STATUS);
    assert_eq!(sub.method, harn_protocol::METHOD_SYSTEM_SUBSCRIBE_EVENTS);
    assert_eq!(sub.params.unwrap()["after_seq"], json!(42));
    push(writer, "catalog.snapshot", snapshot).await;
    push(writer, "projection.snapshot_end", json!({})).await;
    write_response(
        writer,
        RpcResponse::ok(sub.id, json!({"latest_event_seq":42})),
    )
    .await;
    status
}

fn neutral(wb: &WorkbenchView) -> &gpui_kit::FocusHandle {
    let super::super::WorkbenchContent::Live {
        neutral_stage_focus,
        ..
    } = &wb.content
    else {
        panic!("daemon workbench must be live")
    };
    neutral_stage_focus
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
    let (publish, changed) = oneshot::channel();
    let (resync, replace) = oneshot::channel();
    let (done_tx, done_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        accept_count_srv.fetch_add(1, Ordering::SeqCst);
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);

        let st1 = subscribe(&mut reader, &mut wh).await;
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

        if changed.await.is_err() {
            return;
        }
        push(
            &mut wh,
            "focus.counts_changed",
            json!({"needs_decision":3,"ready":5,"error":1}),
        )
        .await;
        let st2 = read_non_history(&mut reader, &mut wh)
            .await
            .expect("refresh status");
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

        if replace.await.is_err() {
            return;
        }
        push(&mut wh, "catalog.snapshot", live_snapshot()).await;
        let _ = done_rx.await;
    });

    let cfg = ClientConfig::resolve(Some(&sock_path), ClientKind::Desktop).unwrap();
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);

    wait_until(&mut visual_cx, WAIT_TIMEOUT, "connected state", |vcx| {
        vcx.update(|_, cx| {
            view.read(cx).daemon_state().synced
                && matches!(
                    view.read(cx).daemon_state().connection(),
                    DaemonConnectionState::Connected {
                        sync: ConnectedSyncState::Idle,
                        ..
                    }
                )
        })
    });

    visual_cx.update(|window, _| {
        assert!(window.find_all("sidebar-daemon-status").is_empty());
    });
    assert_eq!(
        element_label(&mut visual_cx, "quota-hud-card"),
        "Providers · 0"
    );

    visual_cx.update(|window, cx| {
        window.click("quota-settings-btn", cx);
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|w, cx| w.click("settings-tab-daemon", cx));
    draw_frame(&mut visual_cx);
    assert!(visual_cx.update(|_, cx| view.read(cx).settings_open()));

    assert_eq!(
        element_label(&mut visual_cx, "daemon-status-badge"),
        "Connected"
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-socket"),
        sample_hello().daemon.socket_path
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-version"),
        "harnd v0.1.0-test"
    );
    for (row, value) in [
        ("daemon-row-instance", "dmon_test"),
        ("daemon-row-pid", "123"),
        ("daemon-row-data-dir", "/tmp/harn"),
        ("daemon-row-logging", "stderr"),
    ] {
        assert_eq!(element_label(&mut visual_cx, row), value);
    }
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
        "needs_decision=0 ready=0 error=0"
    );
    publish.send(()).unwrap();
    wait_until(&mut visual_cx, WAIT_TIMEOUT, "live focus counts", |vcx| {
        element_label(vcx, "daemon-row-focus-counts") == "needs_decision=3 ready=5 error=1"
    });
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
                    *sync == ConnectedSyncState::Idle
                        && snapshot
                            .status
                            .as_ref()
                            .is_some_and(|s| s.active_turns == 5)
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
        "needs_decision=3 ready=5 error=1"
    );
    resync.send(()).unwrap();
    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "status fallback during resync",
        |vcx| vcx.update(|_, cx| !view.read(cx).daemon_state().synced),
    );
    assert_eq!(
        element_label(&mut visual_cx, "daemon-row-focus-counts"),
        "needs_decision=0 ready=4 error=1"
    );
    visual_cx.update(|window, _| {
        assert!(window.find_all("sidebar-daemon-status").is_empty());
    });

    let _ = done_tx.send(());
    server.join();
}

#[gpui_kit::test]
fn surfaces_missing_socket_error_and_keeps_ui_responsive(cx: &mut TestAppContext) {
    let sock = TempSocket::new("miss");
    let missing_path = sock.path().to_path_buf();
    let cfg = ClientConfig::resolve(Some(&missing_path), ClientKind::Desktop).unwrap();
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);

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

    assert!(
        element_label(&mut visual_cx, "sidebar-daemon-status").contains("Daemon socket not found")
    );

    let check_actions = |vcx: &mut VisualTestContext| {
        assert_eq!(element_label(vcx, "live-diagnostics"), "Daemon Status");
        assert_eq!(element_label(vcx, "live-reconnect"), "Reconnect");
        vcx.update(|window, _| {
            let diagnostics = window.find("live-diagnostics").bounds();
            let reconnect = window.find("live-reconnect").bounds();
            assert_eq!(diagnostics.size.height, px(26.));
            assert_eq!(reconnect.size.height, diagnostics.size.height);
            assert!(diagnostics.right() < reconnect.left());
        });
    };
    check_actions(&mut visual_cx);
    visual_cx.update(|window, cx| {
        window.click("live-diagnostics", cx);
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
        window.click("settings-close-btn", cx);
    });
    draw_frame(&mut visual_cx);
    assert!(!visual_cx.update(|_, cx| view.read(cx).settings_open()));

    visual_cx.update(|window, cx| {
        assert!(neutral(view.read(cx)).is_focused(window));
        view.update(cx, |wb, cx| {
            wb.toggle_diff(window, cx);
            wb.toggle_theme(cx);
        });
    });
    draw_frame(&mut visual_cx);
    check_actions(&mut visual_cx);
    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.layout.diff(), PanelVisibility::Visible);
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

    let cfg = ClientConfig::resolve(Some(&sock_path), ClientKind::Desktop).unwrap();
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);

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
        window.click("sidebar-daemon-status", cx);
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
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let st_req = subscribe(&mut reader, &mut wh).await;
        assert_eq!(st_req.method, METHOD_SYSTEM_STATUS);
        let _ = in_flight_tx.send(());
        let _ = release_rx.await;
    });

    let cfg = ClientConfig::resolve(Some(&sock_path), ClientKind::Desktop)
        .unwrap()
        .with_connect_timeout(Duration::from_secs(2))
        .with_rpc_timeout(Duration::from_millis(500));
    let (view, mut visual_cx, _window) = open_daemon_workbench(DaemonBootstrap::Manual(cfg), cx);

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

    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "catalog independent of status",
        |vcx| vcx.update(|_, cx| view.read(cx).daemon_state().synced),
    );
    // Exercise UI interactions while the status RPC is hung on the background Tokio thread.
    visual_cx.update(|window, cx| {
        assert!(neutral(view.read(cx)).is_focused(window));
        view.update(cx, |wb, cx| {
            wb.toggle_diff(window, cx);
            wb.toggle_theme(cx);
        });
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.layout.diff(), PanelVisibility::Visible);
        assert_eq!(wb.appearance, HarnAppearance::Light);
    });

    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "request timeout error",
        |vcx| {
            vcx.update(|_, cx| {
                matches!(
                    view.read(cx).daemon_state().status_error.as_ref(),
                    Some(report)
                        if report.category == ClientErrorCategory::Timeout
                )
            })
        },
    );

    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-status", cx);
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

            let st1 = subscribe(&mut reader, &mut wh).await;
            write_response(
                &mut wh,
                RpcResponse::ok(
                    st1.id,
                    serde_json::to_value(sample_status(1, FocusCounts::default()))
                        .expect("status serializes"),
                ),
            )
            .await;

            let _st2 = read_non_history(&mut reader, &mut wh)
                .await
                .expect("refresh status");
            drop(stream);
        }

        // Second connection: recover cleanly on reconnect.
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let st_retry = subscribe(&mut reader, &mut wh).await;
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

    let cfg = ClientConfig::resolve(Some(&sock_path), ClientKind::Desktop).unwrap();
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);

    wait_until(&mut visual_cx, WAIT_TIMEOUT, "initial connect", |vcx| {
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

    visual_cx.update(|window, cx| {
        window.click("quota-settings-btn", cx);
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|window, cx| {
        window.click("settings-tab-daemon", cx);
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
            DaemonConnectionState::Connected { snapshot, .. } => snapshot
                .status
                .as_ref()
                .is_some_and(|s| s.active_turns == 7),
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
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        accept_count_srv.fetch_add(1, Ordering::SeqCst);
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let st1 = subscribe(&mut reader, &mut wh).await;
        write_response(
            &mut wh,
            RpcResponse::err(
                Some(st1.id),
                RpcErrorObject::internal_error("store temporarily unavailable"),
            ),
        )
        .await;
        let st2 = read_non_history(&mut reader, &mut wh)
            .await
            .expect("recovery status");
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

    let cfg = ClientConfig::resolve(Some(&sock_path), ClientKind::Desktop).unwrap();
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);

    wait_until(&mut visual_cx, WAIT_TIMEOUT, "server RPC error", |vcx| {
        vcx.update(
            |_, cx| match view.read(cx).daemon_state().status_error.as_ref() {
                Some(report) => {
                    report.category == ClientErrorCategory::Server
                        && report.rpc_code == Some(-32603)
                }
                _ => false,
            },
        )
    });

    visual_cx.update(|window, cx| {
        window.click("sidebar-daemon-status", cx);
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
            !window.find_all("daemon-disconnect-btn").is_empty(),
            "a diagnostic failure leaves the subscription connected"
        );
    });

    visual_cx.update(|window, cx| {
        window.click("daemon-refresh-btn", cx);
    });
    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "recovered connected state after server RPC error",
        |vcx| {
            vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
                DaemonConnectionState::Connected { snapshot, sync } => {
                    *sync == ConnectedSyncState::Idle
                        && snapshot
                            .status
                            .as_ref()
                            .is_some_and(|s| s.active_turns == 3)
                }
                _ => false,
            })
        },
    );
    assert_eq!(accept_count.load(Ordering::SeqCst), 1);
    visual_cx.update(|window, _| {
        assert!(window.find_all("sidebar-daemon-status").is_empty());
    });

    let _ = done_tx.send(());
    server.join();
}

#[gpui_kit::test]
fn daemon_status_keyboard_focus_sidebar_refresh_and_disconnect_behave_cleanly(
    cx: &mut TestAppContext,
) {
    // 1. Clicking a disabled `sidebar-daemon-reconnect` must neither toggle the page nor steal focus.
    {
        let (view, mut visual_cx, _window) = open_daemon_workbench(DaemonBootstrap::Disabled, cx);
        visual_cx.update(|window, cx| {
            assert!(neutral(view.read(cx)).is_focused(window));
            window.click("sidebar-daemon-reconnect", cx);
        });
        draw_frame(&mut visual_cx);
        visual_cx.update(|window, cx| {
            let wb = view.read(cx);
            assert!(!wb.settings_open());
            assert!(neutral(wb).is_focused(window));
        });
    }

    // 2. Live connection: sidebar refresh keeps stage focus; Mod+,/Mod+B/Mod+L/Escape/Disconnect
    // preserve valid center-pane focus at every step.
    let sock = TempSocket::new("kbd");
    let sock_path = sock.path().to_path_buf();
    let (done_tx, done_rx) = oneshot::channel();

    let server = MockServerHandle::spawn(sock_path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);

        let st1 = subscribe(&mut reader, &mut wh).await;
        write_response(
            &mut wh,
            RpcResponse::ok(
                st1.id,
                serde_json::to_value(sample_status(1, FocusCounts::default()))
                    .expect("status serializes"),
            ),
        )
        .await;

        let st2 = read_non_history(&mut reader, &mut wh)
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

    let cfg = ClientConfig::resolve(Some(&sock_path), ClientKind::Desktop).unwrap();
    let (view, mut visual_cx, _window) =
        open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);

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

    // Triggering an in-place status refresh keeps stage focus and leaves Conversation visible.
    visual_cx.update(|window, cx| {
        assert!(neutral(view.read(cx)).is_focused(window));
        view.update(cx, |wb, cx| wb.refresh_daemon_status(cx));
    });
    wait_until(
        &mut visual_cx,
        WAIT_TIMEOUT,
        "sidebar refresh result",
        |vcx| {
            vcx.update(|_, cx| match view.read(cx).daemon_state().connection() {
                DaemonConnectionState::Connected { snapshot, sync } => {
                    *sync == ConnectedSyncState::Idle
                        && snapshot
                            .status
                            .as_ref()
                            .is_some_and(|s| s.active_turns == 4)
                }
                _ => false,
            })
        },
    );
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(!wb.settings_open());
        assert!(neutral(wb).is_focused(window));
    });

    dispatch_key(&mut visual_cx, PRIMARY_COMMA);
    dispatch_key(&mut visual_cx, PRIMARY_B);
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(wb.settings_open());
        assert_eq!(wb.layout.sidebar(), PanelVisibility::Visible);
        assert!(wb.settings.focus.is_focused(window));
    });
    dispatch_key(&mut visual_cx, "escape");
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(!wb.settings_open());
        assert!(neutral(wb).is_focused(window));
    });

    // Composer shortcuts cannot steal modal focus.
    dispatch_key(&mut visual_cx, PRIMARY_COMMA);
    assert!(visual_cx.update(|_, cx| view.read(cx).settings_open()));
    dispatch_key(&mut visual_cx, PRIMARY_L);
    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(wb.settings_open());
        assert!(wb.settings.focus.is_focused(window));
    });
    visual_cx.update(|w, cx| w.click("settings-tab-daemon", cx));
    draw_frame(&mut visual_cx);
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
    dispatch_key(&mut visual_cx, "escape");
    assert_eq!(
        element_label(&mut visual_cx, "sidebar-daemon-status"),
        "Daemon · Disconnected"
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
            let (rh, mut wh) = stream.split();
            let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
            let st_req = subscribe(&mut reader, &mut wh).await;
            assert_eq!(st_req.method, METHOD_SYSTEM_STATUS);
            let _ = in_flight_tx.send(());
            let closed = match reader.next_line().await {
                Ok(None) => true,
                Err(harn_protocol::LineReadError::Io(err))
                    if err.kind() == std::io::ErrorKind::ConnectionReset =>
                {
                    true
                }
                Ok(Some(_)) => false,
                Err(err) => panic!("eof read should succeed: {err:?}"),
            };
            let _ = eof_tx.send(closed);
        }

        // Listener remains healthy and accepts a subsequent client handshake.
        let mut second_stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, _wh) = second_stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let _ = reader.next_line().await;
    });

    let cfg = ClientConfig::resolve(Some(&sock_path), ClientKind::Desktop)
        .unwrap()
        .with_connect_timeout(Duration::from_secs(10))
        .with_rpc_timeout(Duration::from_secs(10));
    let (view, mut visual_cx, window_handle) =
        open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg.clone()), cx);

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

fn live_snapshot() -> serde_json::Value {
    let workspace = |id: &str, parent: Option<&str>| {
        json!({
            "id":id,"project_id":"repo","name":id,"parent_workspace_id":parent,
            "branch_or_change":id,"path":format!("/repo/{id}"),"base_ref":"main",
            "vcs_kind":if parent.is_none(){"project_folder"}else{"git_worktree"},
            "sort_order":0,"created_at_ms":1,"updated_at_ms":1
        })
    };
    let thread = |id: &str, parent: Option<&str>| {
        json!({
            "id":id,"workspace_id":"main","parent_thread_id":parent,"title":id,
            "provider_instance_id":"account","hold_auto_wake":false,
            "role":if parent.is_some(){json!({"kind":"worker","dispatch_depth":1})}else{json!({"kind":"user"})},
            "status":{"state":"ready"},"total_input_tokens":0,"total_output_tokens":0,
            "created_at_ms":1,"updated_at_ms":1
        })
    };
    json!({"projects":[{"id":"repo","environment_id":"local","name":"Live repo","root_path":"/repo",
        "root_workspace_id":"main","default_base_ref":"main","created_at_ms":1,"updated_at_ms":1}],
        "workspaces":[workspace("main",None),workspace("child",Some("main"))],
        "threads":[thread("Build",None),thread("Review",Some("Build"))],
        "provider_instances":[{"id":"account","settings":{"label":"Codex","worker_access":"enabled"},"driver_kind":"codex",
            "revision":1,"isolation":{"mode":"host_default"},"created_at_ms":1,"updated_at_ms":1}]})
}

#[gpui_kit::test]
fn live_tabs_limit_hints_and_show_only_known_mixed_provider_labels(cx: &mut TestAppContext) {
    let socket = TempSocket::new("tabs");
    let server = MockServerHandle::spawn(socket.path().to_path_buf(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let status = subscribe(&mut reader, &mut wh).await;
        write_response(
            &mut wh,
            RpcResponse::ok(status.id, json!(sample_status(0, FocusCounts::default()))),
        )
        .await;

        let mut snapshot = live_snapshot();
        let mut other = snapshot["provider_instances"][0].clone();
        other["id"] = json!("other");
        other["settings"]["label"] = json!("Work");
        snapshot["provider_instances"]
            .as_array_mut()
            .unwrap()
            .push(other);
        let threads = snapshot["threads"].as_array_mut().unwrap();
        let mut template = threads.remove(0);
        threads.clear();
        for idx in 0..10 {
            template["id"] = json!(idx.to_string());
            template["title"] = json!(idx.to_string());
            template["provider_instance_id"] = json!(match idx {
                0 => "account",
                1 => "other",
                _ => "missing",
            });
            threads.push(template.clone());
        }
        push(&mut wh, "catalog.snapshot", snapshot).await;
        push(&mut wh, "projection.snapshot_end", json!({})).await;
        assert!(read_non_history(&mut reader, &mut wh).await.is_none());
    });
    let cfg = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (view, mut vcx, _) = open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);
    wait_until(&mut vcx, WAIT_TIMEOUT, "mixed provider tabs", |vcx| {
        vcx.update(|window, _| !window.find_all("tab-0").is_empty())
    });
    assert_eq!(element_label(&mut vcx, "tab-provider-0"), "Codex");
    assert_eq!(element_label(&mut vcx, "tab-provider-1"), "Work");
    assert_eq!(element_label(&mut vcx, "tab-shortcut-8"), "9");
    vcx.update(|window, cx| {
        assert!(window.find_all("tab-provider-2").is_empty());
        assert_eq!(window.find_all("tab-9").len(), 1);
        assert!(window.find_all("tab-shortcut-9").is_empty());
        view.update(cx, |wb, cx| wb.disconnect_daemon(cx));
    });
    server.join();
}

#[gpui_kit::test]
fn live_catalog_clicks_resync_and_offline_retention(cx: &mut TestAppContext) {
    let socket = TempSocket::new("live");
    let (start, show) = oneshot::channel();
    let (commit, finish) = oneshot::channel();
    let (disconnect, close) = oneshot::channel();
    let server = MockServerHandle::spawn(socket.path().to_path_buf(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let status = subscribe(&mut reader, &mut wh).await;
        write_response(
            &mut wh,
            RpcResponse::ok(status.id, json!(sample_status(0, FocusCounts::default()))),
        )
        .await;
        if show.await.is_err() {
            return;
        }
        push(&mut wh, "catalog.snapshot", live_snapshot()).await;
        if finish.await.is_err() {
            return;
        }
        push(&mut wh, "projection.snapshot_end", json!({})).await;
        tokio::select! {
            result = close => if result.is_err() { return; },
            req = read_non_history(&mut reader, &mut wh) => {
                assert!(req.is_none());
                return;
            }
        }
        let mut replacement = live_snapshot();
        replacement["threads"] = json!([]);
        push(&mut wh, "catalog.snapshot", replacement).await;
        drop(stream);

        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let status = subscribe(&mut reader, &mut wh).await;
        write_response(
            &mut wh,
            RpcResponse::ok(status.id, json!(sample_status(0, FocusCounts::default()))),
        )
        .await;
        assert!(read_non_history(&mut reader, &mut wh).await.is_none());
    });
    let cfg = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (view, mut vcx, _) = open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);
    wait_until(&mut vcx, WAIT_TIMEOUT, "empty catalog", |vcx| {
        vcx.update(|_, cx| view.read(cx).daemon_state().synced)
    });
    vcx.update(|window, cx| {
        assert!(neutral(view.read(cx)).is_focused(window));
        assert_eq!(view.read(cx).layout.diff(), PanelVisibility::Collapsed);
        assert_eq!(window.find_all("live-onboarding").len(), 1);
        assert_eq!(window.find_all("quota-hud-card").len(), 1);
        assert_eq!(window.find("quota-hud-card").label(), Some("Providers · 0"));
        for id in [
            "composer-send-circle",
            "sidebar-connect-ssh",
            "project-row-harn",
            "harn-diff-panel",
        ] {
            assert!(window.find_all(id).is_empty());
        }
        window.click("stage-toggle-diff", cx);
    });
    draw_frame(&mut vcx);
    vcx.update(|window, cx| {
        assert_eq!(window.find_all("harn-diff-panel").len(), 1);
        window.click("diff-collapse-btn", cx);
    });
    start.send(()).unwrap();
    wait_until(&mut vcx, WAIT_TIMEOUT, "resync in progress", |vcx| {
        vcx.update(|_, cx| !view.read(cx).daemon_state().synced)
    });
    vcx.update(|window, _| {
        assert!(window.find_all("live-onboarding").is_empty());
        assert!(window.find_all("project-row-repo").is_empty());
    });
    commit.send(()).unwrap();
    wait_until(&mut vcx, WAIT_TIMEOUT, "atomic replacement", |vcx| {
        vcx.update(|_, cx| view.read(cx).daemon_state().synced)
    });
    assert_eq!(element_label(&mut vcx, "project-row-repo"), "Live repo");
    assert!(element_label(&mut vcx, "tab-Review").contains("Worker"));
    assert_eq!(
        element_label(&mut vcx, "ws-row-main"),
        "main · root · 2 threads · Ready"
    );
    assert_eq!(element_label(&mut vcx, "ws-row-child"), "child · Idle");
    vcx.update(|window, _| {
        assert!(window.find_all("sidebar-daemon-status").is_empty());
        assert!(window.find_all("sidebar-thread-Build").is_empty());
        assert!(window.find_all("sidebar-thread-Review").is_empty());
        assert!(window.find_all("ws-connector-main").is_empty());
        assert_eq!(window.find_all("ws-connector-child").len(), 1);
        assert!(window.find_all("tab-provider-0").is_empty());
        assert!(window.find_all("stage-breadcrumb").is_empty());
    });
    dispatch_key(&mut vcx, PRIMARY_B);
    assert_eq!(
        element_label(&mut vcx, "stage-breadcrumb"),
        "Live repo / main"
    );
    dispatch_key(&mut vcx, PRIMARY_B);
    let active_thread_summary = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let state = view.read(cx).daemon_state();
            let id = state.navigation.active_thread().unwrap();
            let t = state.catalog.as_ref().unwrap().thread(id).unwrap();
            format!("{} · {}", t.title, t.status.as_str())
        })
    };
    let active_workspace_path = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let state = view.read(cx).daemon_state();
            let id = state.navigation.active_workspace.as_ref().unwrap();
            state
                .catalog
                .as_ref()
                .unwrap()
                .workspace(id)
                .unwrap()
                .path
                .clone()
        })
    };
    wait_until(&mut vcx, WAIT_TIMEOUT, "active account health", |vcx| {
        element_label(vcx, "quota-hud-card") == "Codex · Healthy"
    });
    vcx.update(|window, cx| window.click("tab-Review", cx));
    draw_frame(&mut vcx);
    assert_eq!(active_thread_summary(&mut vcx), "Review · ready");
    vcx.update(|window, cx| window.click("ws-row-child", cx));
    draw_frame(&mut vcx);
    assert!(active_workspace_path(&mut vcx).contains("/repo/child"));
    vcx.update(|window, cx| {
        assert_eq!(window.find_all("live-empty-workspace").len(), 1);
        window.click("ws-row-main", cx);
    });
    draw_frame(&mut vcx);
    assert_eq!(active_thread_summary(&mut vcx), "Review · ready");
    vcx.update(|window, cx| window.click("project-row-repo", cx));
    draw_frame(&mut vcx);
    vcx.update(|window, cx| {
        assert!(window.find_all("ws-row-main").is_empty());
        window.click("project-row-repo", cx);
    });
    disconnect.send(()).unwrap();
    wait_until(&mut vcx, WAIT_TIMEOUT, "offline catalog", |vcx| {
        vcx.update(|_, cx| {
            matches!(
                view.read(cx).daemon_state().connection(),
                DaemonConnectionState::Error(_)
            )
        })
    });
    assert!(element_label(&mut vcx, "live-connection").contains("read-only"));
    assert_eq!(active_thread_summary(&mut vcx), "Review · ready");
    vcx.update(|window, cx| window.click("live-reconnect", cx));
    wait_until(&mut vcx, WAIT_TIMEOUT, "reconnected", |vcx| {
        vcx.update(|_, cx| view.read(cx).daemon_state().synced)
    });
    vcx.update(|window, cx| {
        assert!(window.find_all("tab-Review").is_empty());
        assert_eq!(window.find_all("live-onboarding").len(), 1);
        view.update(cx, |wb, cx| wb.disconnect_daemon(cx));
    });
    server.join();
}

#[gpui_kit::test]
fn removal_lock_survives_dropped_caller_and_resync_until_rpc_completion(cx: &mut TestAppContext) {
    use crate::catalog::RemovalTarget;
    use crate::daemon::Operation;

    let socket = TempSocket::new("lock");
    let (start, show) = oneshot::channel();
    let (release, reply) = oneshot::channel();
    let server = MockServerHandle::spawn(socket.path().to_path_buf(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let status = subscribe(&mut reader, &mut wh).await;
        write_response(
            &mut wh,
            RpcResponse::ok(status.id, json!(sample_status(0, FocusCounts::default()))),
        )
        .await;
        if show.await.is_err() {
            return;
        }
        push(&mut wh, "catalog.snapshot", live_snapshot()).await;
        push(&mut wh, "projection.snapshot_end", json!({})).await;
        let delete = read_non_history(&mut reader, &mut wh).await.unwrap();
        assert_eq!(delete.method, harn_protocol::METHOD_THREAD_DELETE);
        let mut next = live_snapshot();
        next["threads"][0]["title"] = json!("Replaced");
        push(&mut wh, "catalog.snapshot", next).await;
        push(&mut wh, "projection.snapshot_end", json!({})).await;
        if reply.await.is_err() {
            return;
        }
        write_response(
            &mut wh,
            RpcResponse::err(Some(delete.id), RpcErrorObject::internal_error("busy")),
        )
        .await;
        push(
            &mut wh,
            "thread.status_changed",
            json!({"thread_id":"Build","workspace_id":"main","status":{"state":"idle"}}),
        )
        .await;
        let retry = read_non_history(&mut reader, &mut wh).await.unwrap();
        assert_eq!(retry.method, harn_protocol::METHOD_THREAD_DELETE);
        push(&mut wh,"catalog.changed",json!({"kind":"thread_removed","thread_id":"Build","workspace_id":"main","detached_child_ids":["Review"]})).await;
        write_response(
            &mut wh,
            RpcResponse::ok(
                retry.id,
                json!({"thread_id":"Build","workspace_id":"main","detached_child_ids":["Review"]}),
            ),
        )
        .await;
        assert!(read_non_history(&mut reader, &mut wh).await.is_none());
    });
    let cfg = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (view, mut vcx, _) = open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);
    wait_until(&mut vcx, WAIT_TIMEOUT, "initial projection", |vcx| {
        vcx.update(|_, cx| view.read(cx).daemon_state().synced)
    });
    start.send(()).unwrap();
    wait_until(&mut vcx, WAIT_TIMEOUT, "thread loaded", |vcx| {
        vcx.update(|window, _| !window.find_all("tab-Build").is_empty())
    });
    let delete = |wb: &mut WorkbenchView| {
        let id: harn_protocol::ThreadId = "Build".parse().unwrap();
        let scope = wb
            .daemon_state()
            .catalog
            .as_ref()
            .unwrap()
            .scope(RemovalTarget::Thread(id.clone()))
            .unwrap();
        wb.daemon
            .request(Operation::Remove(scope), move |handle| async move {
                handle
                    .thread_delete(&harn_protocol::ThreadDeleteParams { thread_id: id })
                    .await
            })
    };
    let active_thread_summary = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let state = view.read(cx).daemon_state();
            let id = state.navigation.active_thread()?;
            let t = state.catalog.as_ref()?.thread(id)?;
            Some(format!("{} · {}", t.title, t.status.as_str()))
        })
    };
    vcx.update(|_, cx| view.update(cx, |wb, _| drop(delete(wb).unwrap())));
    wait_until(&mut vcx, WAIT_TIMEOUT, "replacement while locked", |vcx| {
        active_thread_summary(vcx).is_some_and(|s| s.starts_with("Replaced"))
    });
    vcx.update(|_, cx| view.update(cx, |wb, _| assert!(delete(wb).is_none())));
    release.send(()).unwrap();
    wait_until(&mut vcx, WAIT_TIMEOUT, "post-error update", |vcx| {
        active_thread_summary(vcx).is_some_and(|s| s.ends_with("idle"))
    });
    let (_, mut result) = vcx.update(|_, cx| view.update(cx, |wb, _| delete(wb).unwrap()));
    wait_until(&mut vcx, WAIT_TIMEOUT, "ordered completion", |_| {
        result.try_recv().is_ok_and(|reply| reply.is_ok())
    });
    draw_frame(&mut vcx);
    assert_eq!(
        active_thread_summary(&mut vcx).as_deref(),
        Some("Review · ready")
    );
    assert!(!element_label(&mut vcx, "tab-Review").contains("Worker"));
    vcx.update(|_, cx| view.update(cx, |wb, cx| wb.disconnect_daemon(cx)));
    server.join();
}
