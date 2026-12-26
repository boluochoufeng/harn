//! Exercises launch eligibility, refusal diagnostics and concurrent socket ownership.

use super::*;
use harn_client::{ConnectionPolicy, LaunchOptions};
use harn_paths::{DaemonTarget, HarnHome};
use harn_protocol::LaunchOrigin;
use std::os::unix::fs::PermissionsExt;

struct Home(HarnHome);
impl Home {
    fn new() -> Self {
        let seq = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
        let home = HarnHome::try_new(format!("/tmp/hcb-{}-{seq}", std::process::id())).unwrap();
        fs::create_dir_all(home.run_dir()).unwrap();
        Self(home)
    }
    fn config(&self) -> ClientConfig {
        ClientConfig::from_target(DaemonTarget::Home(self.0.clone()), ClientKind::Desktop).unwrap()
    }
    fn policy(&self) -> ConnectionPolicy {
        ConnectionPolicy::EnsureRunning(self.launch_options("exit 42"))
    }
    fn launch_options(&self, script: &str) -> LaunchOptions {
        let path = self.0.data_dir().join("fake");
        fs::write(
            &path,
            format!("#!/bin/sh\necho started >> \"$2/attempts\"\n{script}\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        LaunchOptions::new(LaunchOrigin::Desktop).with_executable(path)
    }
    fn attempts(&self) -> PathBuf {
        self.0.data_dir().join("attempts")
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0.data_dir());
    }
}

#[tokio::test]
async fn only_missing_home_can_launch_and_exit_is_reported_promptly() {
    let home = Home::new();
    let policy = home.policy();
    let explicit = ClientConfig::from_target(
        DaemonTarget::ExplicitSocket(home.0.socket_path()),
        ClientKind::Cli,
    )
    .unwrap();
    for (config, policy) in [
        (&home.config(), &ConnectionPolicy::ConnectOnly),
        (&explicit, &policy),
    ] {
        assert!(matches!(
            DaemonClient::connect_with_policy(config, policy).await,
            Err(ClientError::SocketNotFound { .. })
        ));
    }
    assert!(!home.attempts().exists());
    drop(UnixListener::bind(home.0.socket_path()).unwrap());
    // A concurrent fork can retain the listener until exec closes its descriptors.
    time::timeout(Duration::from_secs(1), async {
        loop {
            match UnixStream::connect(home.0.socket_path()).await {
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => break,
                Err(err) => panic!("unexpected stale socket error: {err}"),
                Ok(_) => time::sleep(Duration::from_millis(2)).await,
            }
        }
    })
    .await
    .unwrap();
    let error = time::timeout(
        Duration::from_secs(4),
        DaemonClient::connect_with_policy(&home.config(), &policy),
    )
    .await
    .unwrap()
    .unwrap_err();
    let ClientError::DaemonLaunch {
        exit_status,
        log_path,
        detail,
        ..
    } = error
    else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(exit_status, Some(42));
    assert_eq!(log_path, home.0.log_file_path());
    assert_eq!(detail, "daemon exited early (exit status: 42)");
    assert_eq!(fs::read_to_string(home.attempts()).unwrap(), "started\n");
}

#[tokio::test]
async fn launch_stderr_is_sanitized_bounded_and_unlinked() {
    let home = Home::new();
    // Isolate TMPDIR without mutating the environment of concurrent tests.
    if std::env::var_os("HARN_TEST_PRIVATE_TMPDIR").is_none() {
        let dir = home.0.data_dir().join("tmp");
        fs::create_dir(&dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(std::thread::current().name().unwrap())
            .env("HARN_TEST_PRIVATE_TMPDIR", "1")
            .env("TMPDIR", &dir)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
        return;
    }

    let script = format!(
        "printf '  bad schema\\r\\n \\n\\007missing\\tcolumn: {}' >&2\nexit 42",
        "列".repeat(1000)
    );
    let policy = ConnectionPolicy::EnsureRunning(home.launch_options(&script));
    let error = DaemonClient::connect_with_policy(&home.config(), &policy)
        .await
        .unwrap_err();
    let ClientError::DaemonLaunch { detail, .. } = error else {
        panic!("unexpected error: {error}");
    };
    let diagnostic = detail
        .strip_prefix("daemon exited early (exit status: 42): ")
        .unwrap();
    assert!(diagnostic.starts_with("bad schema\nmissing\tcolumn: 列"));
    assert!(diagnostic.ends_with("列…"));
    assert!((1000..=1024).contains(&diagnostic.len()));
}

#[tokio::test]
async fn startup_timeout_includes_stderr_while_the_child_is_running() {
    let home = Home::new();
    let options = home
        .launch_options("echo 'waiting for storage' >&2\nexec sleep 2")
        .with_startup_timeout(Duration::from_secs(1));
    let error = DaemonClient::connect_with_policy(
        &home.config(),
        &ConnectionPolicy::EnsureRunning(options),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, ClientError::DaemonLaunch { exit_status: None, detail, .. }
        if detail == "startup timed out after 1s: waiting for storage")
    );
}

#[tokio::test]
async fn concurrent_launchers_connect_to_the_same_late_winner() {
    let home = Home::new();
    let policy = home.policy();
    let cfg = home.config();
    let winner = async {
        time::timeout(Duration::from_secs(1), async {
            while fs::read_to_string(home.attempts())
                .unwrap_or_default()
                .lines()
                .count()
                != 2
            {
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        time::sleep(Duration::from_millis(100)).await;
        let listener = UnixListener::bind(cfg.socket_path()).unwrap();
        let first = accept_and_handshake(&listener, ClientKind::Desktop).await;
        let second = accept_and_handshake(&listener, ClientKind::Desktop).await;
        (first, second)
    };
    let (a, b, _peers) = tokio::join!(
        DaemonClient::connect_with_policy(&cfg, &policy),
        DaemonClient::connect_with_policy(&cfg, &policy),
        winner
    );
    assert_eq!(
        a.unwrap().hello().daemon.instance_id,
        b.unwrap().hello().daemon.instance_id
    );
}

#[tokio::test]
async fn handshake_failures_and_denied_access_never_launch() {
    let home = Home::new();
    let policy = home.policy();
    let cfg = home
        .config()
        .with_connect_timeout(Duration::from_millis(200));
    let listener = UnixListener::bind(cfg.socket_path()).unwrap();
    let mismatch = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let (r, mut w) = stream.split();
        let req = read_request(&mut BoundedLineReader::new(
            BufReader::new(r),
            MAX_FRAME_BYTES,
        ))
        .await
        .unwrap();
        let mut err = RpcErrorObject::invalid_params("unsupported");
        err.data = Some(RpcErrorData::Raw(
            json!({"expected_protocol_version":2,"actual_protocol_version":1}),
        ));
        write_frame(
            &mut w,
            &RpcFrame::Response(RpcResponse::err(Some(req.id), err)),
        )
        .await;
    };
    let dial = || DaemonClient::connect_with_policy(&cfg, &policy);
    let (result, ()) = tokio::join!(dial(), mismatch);
    assert!(matches!(
        result,
        Err(ClientError::ProtocolVersionMismatch { .. })
    ));
    let (result, ()) = tokio::join!(dial(), async {
        drop(listener.accept().await.unwrap());
    });
    assert!(result.is_err());
    assert!(matches!(dial().await, Err(ClientError::Timeout { .. })));
    fs::set_permissions(home.0.run_dir(), fs::Permissions::from_mode(0o000)).unwrap();
    let result = dial().await;
    fs::set_permissions(home.0.run_dir(), fs::Permissions::from_mode(0o700)).unwrap();
    // Privileged test runners can traverse mode 000 directories.
    assert!(matches!(
        result,
        Err(ClientError::Connect { .. } | ClientError::Timeout { .. })
    ));
    assert!(!home.attempts().exists());
}

#[tokio::test]
async fn accepted_shutdown_times_out_only_while_the_original_listener_remains() {
    let socket = TempSocket::new();
    let listener = socket.bind();
    let config = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (client, mut peer) = tokio::join!(DaemonClient::connect(&config), Peer::accept(&listener));
    let timeout = Duration::from_millis(160);
    let server = async {
        let request = peer.request().await;
        assert_eq!(request.method, harn_protocol::METHOD_SYSTEM_SHUTDOWN);
        peer.ok(request.id, json!({"instance_id":"dmon_test","pid":123}))
            .await;
        use tokio::io::AsyncBufReadExt as _;
        assert!(peer.reader.fill_buf().await.unwrap().is_empty());
    };
    let (result, ()) = tokio::join!(client.unwrap().shutdown_and_wait(timeout), server);
    let error = result.unwrap_err();
    assert_eq!(error.category(), ClientErrorCategory::Timeout);
    assert!(
        matches!(error,ClientError::ShutdownTimeout{path,timeout:budget} if path==socket.path() && budget==timeout)
    );
}

#[tokio::test]
async fn launch_passes_env_overrides_and_scrubs_endpoint_vars() {
    let home = Home::new();
    let script = concat!(
        "printf 'custom=%s|home=%s|sock=%s|ws=%s\\n' ",
        "\"${HARN_TEST_CUSTOM:-unset}\" ",
        "\"${HARN_HOME:-unset}\" ",
        "\"${HARN_SOCKET:-unset}\" ",
        "\"${HARN_WS_LISTEN:-unset}\" >&2\n",
        "exit 42"
    );
    let env = std::collections::BTreeMap::from([
        ("HARN_TEST_CUSTOM".into(), "a & b < c > d".into()),
        ("HARN_HOME".into(), "/should/not/leak".into()),
        ("HARN_SOCKET".into(), "/should/not/leak.sock".into()),
        ("HARN_WS_LISTEN".into(), "127.0.0.1:9999".into()),
    ]);
    let options = home.launch_options(script).with_env_overrides(env);
    let error = DaemonClient::connect_with_policy(
        &home.config(),
        &ConnectionPolicy::EnsureRunning(options),
    )
    .await
    .unwrap_err();
    let ClientError::DaemonLaunch {
        exit_status,
        detail,
        ..
    } = error
    else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(exit_status, Some(42));
    assert_eq!(
        detail,
        "daemon exited early (exit status: 42): custom=a & b < c > d|home=unset|sock=unset|ws=unset"
    );
}

#[tokio::test]
async fn signal_termination_during_startup_is_reported() {
    let home = Home::new();
    let options = home.launch_options("kill -9 $$");
    let error = DaemonClient::connect_with_policy(
        &home.config(),
        &ConnectionPolicy::EnsureRunning(options),
    )
    .await
    .unwrap_err();
    let ClientError::DaemonLaunch {
        exit_status,
        detail,
        ..
    } = error
    else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(exit_status, None);
    assert!(
        detail.contains("daemon exited early (signal: 9"),
        "{detail}"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_launch_detaches_daemon_and_leaves_no_launchd_jobs() {
    use std::os::unix::fs::MetadataExt as _;

    struct ChildGuard(Option<String>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(pid) = self.0.take() {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-TERM", &pid])
                    .status();
            }
        }
    }

    let home = Home::new();
    let uid = fs::metadata(home.0.data_dir()).unwrap().uid();
    let has_gui_domain = std::process::Command::new("/bin/launchctl")
        .args(["print", &format!("gui/{uid}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !has_gui_domain {
        return;
    }

    let pid_file = home.0.data_dir().join("child.pid");
    // Isolate into a child process so sibling parallel tests do not share the launcher PID prefix.
    if std::env::var_os("HARN_TEST_LAUNCHD_PID_FILE").is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(std::thread::current().name().unwrap())
            .env("HARN_TEST_LAUNCHD_PID_FILE", &pid_file)
            .spawn()
            .unwrap();
        let launcher_pid = child.id();
        let status = child.wait().unwrap();
        assert!(status.success());

        let child_pid = fs::read_to_string(&pid_file).unwrap().trim().to_owned();
        let _guard = ChildGuard(Some(child_pid.clone()));
        assert!(
            std::process::Command::new("/bin/kill")
                .args(["-0", &child_pid])
                .status()
                .unwrap()
                .success(),
            "detached daemon {child_pid} should outlive the launcher process"
        );
        let ppid = std::process::Command::new("/bin/ps")
            .args(["-o", "ppid=", "-p", &child_pid])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&ppid.stdout).trim(),
            "1",
            "detached daemon should be reparented to launchd"
        );
        let list = std::process::Command::new("/bin/launchctl")
            .arg("list")
            .output()
            .unwrap();
        let prefix = format!("dev.harn.launch.{launcher_pid}.");
        let leaked: Vec<_> = String::from_utf8_lossy(&list.stdout)
            .lines()
            .filter(|line| line.contains(&prefix))
            .map(str::to_owned)
            .collect();
        assert!(
            leaked.is_empty(),
            "leaked transient launchd jobs: {leaked:?}"
        );
        return;
    }

    let out_pid_file = PathBuf::from(std::env::var_os("HARN_TEST_LAUNCHD_PID_FILE").unwrap());
    let script = format!(
        "echo $$ > \"{}\"\nexec /bin/sleep 20",
        out_pid_file.display()
    );
    let options = home
        .launch_options(&script)
        .with_startup_timeout(Duration::from_secs(3));
    let cfg = home.config();
    let policy = ConnectionPolicy::EnsureRunning(options);

    let fake_daemon = async {
        time::timeout(Duration::from_secs(2), async {
            while !out_pid_file.exists() {
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let listener = UnixListener::bind(cfg.socket_path()).unwrap();
        accept_and_handshake(&listener, ClientKind::Desktop).await
    };
    let (client, _peer) = tokio::join!(
        DaemonClient::connect_with_policy(&cfg, &policy),
        fake_daemon
    );
    let _client = client.unwrap();
}
