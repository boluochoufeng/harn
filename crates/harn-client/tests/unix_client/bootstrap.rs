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
        let path = self.0.data_dir().join("fake");
        fs::write(
            &path,
            "#!/bin/sh\necho started >> \"$2/attempts\"\nexit 42\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        ConnectionPolicy::EnsureRunning(
            LaunchOptions::new(LaunchOrigin::Desktop).with_executable(path),
        )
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
    let error = time::timeout(
        Duration::from_secs(4),
        DaemonClient::connect_with_policy(&home.config(), &policy),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(
        matches!(error, ClientError::DaemonLaunch{exit_status:Some(42),log_path,..} if log_path == home.0.log_file_path())
    );
    assert_eq!(fs::read_to_string(home.attempts()).unwrap(), "started\n");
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
