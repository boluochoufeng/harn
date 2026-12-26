//! Exercises home-only daemon controls against real subscription sockets.

use super::*;
use crate::DesktopLifecycle;
use harn_paths::{DaemonTarget, HarnHome};
use harn_protocol::{LaunchOrigin, METHOD_SYSTEM_SHUTDOWN, RpcErrorKind};

struct TestHome(HarnHome);

impl TestHome {
    fn new() -> Self {
        let home = HarnHome::try_new(format!("/tmp/hd-{}", uuid::Uuid::new_v4())).unwrap();
        fs::create_dir_all(home.run_dir()).unwrap();
        Self(home)
    }
    fn config(&self) -> ClientConfig {
        ClientConfig::from_target(DaemonTarget::Home(self.0.clone()), ClientKind::Desktop).unwrap()
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0.data_dir());
    }
}

fn open_local(
    cx: &mut TestAppContext,
    home: &TestHome,
) -> (Entity<WorkbenchView>, VisualTestContext) {
    let bootstrap = DesktopLifecycle::default().bootstrap(Ok(home.config()));
    let (view, mut cx, _) = open_daemon_workbench(bootstrap, cx);
    wait_until(&mut cx, WAIT_TIMEOUT, "synchronized local daemon", |cx| {
        cx.update(|_, cx| {
            let status = view.read(cx).daemon_state();
            status.synced && !status.is_busy()
        })
    });
    click(&mut cx, "quota-settings-btn");
    click(&mut cx, "settings-tab-daemon");
    assert_eq!(
        element_label(&mut cx, "daemon-row-environment"),
        "Inherited"
    );
    (view, cx)
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    cx.update(|w, cx| w.click(id, cx));
    draw_frame(cx);
}

async fn ready(stream: &mut UnixStream) {
    let (rh, mut wh) = stream.split();
    let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
    let status = subscribe(&mut reader, &mut wh).await;
    write_response(
        &mut wh,
        RpcResponse::ok(status.id, json!(sample_status(0, FocusCounts::default()))),
    )
    .await;
}

fn shutdown_result(req: RpcRequest) -> RpcResponse {
    assert_eq!(req.method, METHOD_SYSTEM_SHUTDOWN);
    RpcResponse::ok(req.id, json!({"instance_id":"dmon_test","pid":123}))
}

#[gpui_kit::test]
fn local_reconnect_retries_launch_until_the_user_stops_the_daemon(cx: &mut TestAppContext) {
    use crate::env::{LaunchEnvCache, LaunchEnvMode, LaunchEnvSource, LaunchEnvironment};
    use std::os::unix::fs::PermissionsExt as _;

    let home = TestHome::new();
    let fake = home.0.data_dir().join("harnd");
    fs::write(
        &fake,
        "#!/bin/sh\necho 'incompatible schema' >&2\nexit 42\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    cx.update(|cx| {
        cx.default_global::<DesktopLifecycle>().launch_env =
            LaunchEnvCache::seeded(LaunchEnvironment {
                vars: [(
                    harn_paths::ENV_HARN_DAEMON_BIN.into(),
                    fake.display().to_string(),
                )]
                .into(),
                source: LaunchEnvSource::Inherited,
            });
    });
    let bootstrap = DaemonBootstrap::EnsureLocal {
        config: home.config(),
        launch_env: LaunchEnvMode::ProbeLoginShell,
    };
    let (view, mut vcx, _) = open_daemon_workbench(bootstrap, cx);
    let wait_for_error = |vcx: &mut VisualTestContext, headline: &str| {
        wait_until(vcx, WAIT_TIMEOUT, headline, |cx| {
            cx.update(|_, cx| {
                matches!(
                    view.read(cx).daemon_state().connection(),
                    DaemonConnectionState::Error(_)
                )
            })
        });
        vcx.update(|_, cx| {
            let DaemonConnectionState::Error(report) = view.read(cx).daemon_state().connection()
            else {
                panic!("expected a connection error");
            };
            assert_eq!(report.headline, headline);
            if headline == "Daemon launch failed" {
                assert!(report.detail.contains("incompatible schema"), "{report:?}");
            }
        });
    };
    wait_for_error(&mut vcx, "Daemon launch failed");
    for id in [
        "live-reconnect",
        "sidebar-daemon-reconnect",
        "daemon-connect-btn",
    ] {
        if id == "daemon-connect-btn" {
            click(&mut vcx, "sidebar-daemon-status");
        }
        let session = vcx.update(|_, cx| view.read(cx).daemon.scope().0);
        click(&mut vcx, id);
        vcx.update(|_, cx| assert_ne!(view.read(cx).daemon.scope().0, session, "{id}"));
        wait_for_error(&mut vcx, "Daemon launch failed");
    }

    let path = home.0.socket_path();
    let server = MockServerHandle::spawn(path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        ready(&mut stream).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let req = read_non_history(&mut reader, &mut wh).await.unwrap();
        write_response(&mut wh, shutdown_result(req)).await;
        fs::remove_file(path).unwrap();
    });
    click(&mut vcx, "daemon-connect-btn");
    wait_until(&mut vcx, WAIT_TIMEOUT, "local reconnect", |cx| {
        cx.update(|_, cx| view.read(cx).daemon.can_refresh())
    });
    click(&mut vcx, "daemon-stop-btn");
    wait_until(&mut vcx, WAIT_TIMEOUT, "explicit stop", |cx| {
        cx.update(|_, cx| view.read(cx).daemon.stopped_by_user(cx))
    });
    server.join();
    click(&mut vcx, "daemon-connect-btn");
    wait_for_error(&mut vcx, "Daemon socket not found");
    vcx.update(|_, cx| assert!(cx.global::<DesktopLifecycle>().daemon_stopped_by_user));
    dispatch_key(&mut vcx, "escape");
    assert_eq!(
        element_label(&mut vcx, "sidebar-daemon-reconnect"),
        "Start Local Daemon"
    );
    click(&mut vcx, "sidebar-daemon-reconnect");
    wait_for_error(&mut vcx, "Daemon launch failed");
    vcx.update(|_, cx| assert!(!cx.global::<DesktopLifecycle>().daemon_stopped_by_user));
}

#[gpui_kit::test]
fn busy_stop_retains_subscription_then_idle_stop_suppresses_reopen(cx: &mut TestAppContext) {
    let home = TestHome::new();
    let path = home.0.socket_path();
    let server = MockServerHandle::spawn(path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        ready(&mut stream).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let req = read_non_history(&mut reader, &mut wh).await.unwrap();
        assert_eq!(req.method, METHOD_SYSTEM_SHUTDOWN);
        let error = RpcErrorObject::from_kind(
            RpcErrorKind::DaemonBusy {
                active_turns: 2,
                active_operations: 3,
            },
            "busy",
        );
        write_response(&mut wh, RpcResponse::err(Some(req.id), error)).await;
        let req = read_non_history(&mut reader, &mut wh).await.unwrap();
        write_response(&mut wh, shutdown_result(req)).await;
        fs::remove_file(path).unwrap();
    });
    let (view, mut vcx) = open_local(cx, &home);
    click(&mut vcx, "daemon-stop-btn");
    wait_until(&mut vcx, WAIT_TIMEOUT, "busy diagnostic", |cx| {
        cx.update(|w, _| w.try_find("daemon-error-banner").is_some())
    });
    let detail = element_label(&mut vcx, "daemon-error-detail");
    assert!(detail.contains("active_turns=2") && detail.contains("active_operations=3"));
    vcx.update(|_, cx| {
        assert!(view.read(cx).daemon_state().synced);
        assert!(!cx.global::<DesktopLifecycle>().daemon_stopped_by_user);
    });
    click(&mut vcx, "daemon-stop-btn");
    wait_until(&mut vcx, WAIT_TIMEOUT, "idle shutdown", |cx| {
        cx.update(|w, _| w.try_find("daemon-start-btn").is_some())
    });
    assert_eq!(
        element_label(&mut vcx, "daemon-status-badge"),
        "Stopped by user"
    );
    vcx.update(|_, cx| {
        let app = cx.global::<DesktopLifecycle>();
        assert!(app.daemon_stopped_by_user);
        assert!(matches!(
            app.bootstrap(Ok(home.config())),
            DaemonBootstrap::Manual(_)
        ));
        let status = view.read(cx).daemon_state();
        assert_eq!(status.connection(), &DaemonConnectionState::Disconnected);
        assert!(status.retry_label().is_none());
    });
    vcx.update(|w, _| assert!(w.try_find("live-start").is_some()));
    dispatch_key(&mut vcx, PRIMARY_COMMA);
    vcx.update(|w, _| assert!(w.try_find("settings-modal").is_none()));
    dispatch_key(&mut vcx, PRIMARY_COMMA);
    vcx.update(|w, _| assert!(w.try_find("daemon-start-btn").is_some()));
    server.join();
    let server = MockServerHandle::spawn(home.0.socket_path(), |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        ready(&mut stream).await;
        std::future::pending::<()>().await;
    });
    click(&mut vcx, "daemon-start-btn");
    wait_until(&mut vcx, WAIT_TIMEOUT, "manual start", |cx| {
        cx.update(|_, cx| view.read(cx).daemon.status().synced)
    });
    vcx.update(|_, cx| assert!(!cx.global::<DesktopLifecycle>().daemon_stopped_by_user));
    drop(server);
}

fn restart(cx: &mut TestAppContext, replacement: &'static str) {
    let home = TestHome::new();
    let path = home.0.socket_path();
    let server = MockServerHandle::spawn(path.clone(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        ready(&mut stream).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        let req = read_non_history(&mut reader, &mut wh).await.unwrap();
        fs::remove_file(&path).unwrap();
        let next = UnixListener::bind(&path).unwrap();
        write_response(&mut wh, shutdown_result(req)).await;
        let mut hello = sample_hello();
        hello.daemon.instance_id = replacement.parse().unwrap();
        hello.daemon.launch_origin = LaunchOrigin::Desktop;
        let mut stream = accept_hello(&next, hello).await;
        if replacement != "dmon_test" {
            ready(&mut stream).await;
            std::future::pending::<()>().await;
        }
    });
    let (view, mut vcx) = open_local(cx, &home);
    click(&mut vcx, "daemon-restart-btn");
    vcx.update(|w, _| assert!(w.try_find("daemon-restart-confirm").is_some()));
    dispatch_key(&mut vcx, "escape");
    vcx.update(|w, cx| {
        assert!(w.try_find("daemon-restart-confirm").is_none());
        assert!(view.read(cx).settings.focus.is_focused(w));
    });
    click(&mut vcx, "daemon-restart-btn");
    click(&mut vcx, "daemon-restart-confirm-btn");
    if replacement == "dmon_test" {
        wait_until(&mut vcx, WAIT_TIMEOUT, "identity rejection", |cx| {
            cx.update(|w, _| w.try_find("daemon-error-headline").is_some())
        });
        assert_eq!(
            element_label(&mut vcx, "daemon-error-headline"),
            "Restart failed"
        );
    } else {
        wait_until(&mut vcx, WAIT_TIMEOUT, "replacement", |cx| {
            cx.update(|w, _| {
                w.try_find("daemon-row-instance")
                    .is_some_and(|e| e.label() == Some(replacement))
            })
        });
        assert_eq!(element_label(&mut vcx, "daemon-row-origin"), "desktop");
        dispatch_key(&mut vcx, "escape");
        vcx.update(|w, cx| assert!(neutral(view.read(cx)).is_focused(w)));
    }
    drop(server);
}

#[gpui_kit::test]
fn manual_restart_requires_consent_and_verifies_replacement(cx: &mut TestAppContext) {
    restart(cx, "dmon_new");
}

#[gpui_kit::test]
fn restart_rejects_unchanged_instance(cx: &mut TestAppContext) {
    restart(cx, "dmon_test");
}
