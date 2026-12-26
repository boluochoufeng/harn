//! Integration tests for `harn-daemon` and the `harnd` binary.

mod history;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::os::unix::net::{UnixListener as StdUnixListener, UnixStream as StdUnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use harn_daemon::{
    DaemonConfig, DaemonError, DaemonServer, FramingError, LogBridge, read_ndjson_line_bounded,
};
use harn_protocol::{
    ApprovalId, ClientKind, DaemonLogging, DriverKind, EnvironmentId, EventPayload, EventSeq,
    FocusCounts, FsListDirParams, FsListDirResult, LaunchOrigin, MAX_FRAME_BYTES,
    METHOD_FS_LIST_DIR, METHOD_SYSTEM_HELLO, METHOD_SYSTEM_STATUS, PROTOCOL_VERSION, ProjectId,
    ProviderInstanceId, RPC_CODE_INVALID_PARAMS, RPC_CODE_INVALID_REQUEST,
    RPC_CODE_METHOD_NOT_FOUND, RPC_CODE_PARSE_ERROR, RequestId, RpcFrame, RpcNotification,
    RpcRequest, RpcResponse, SystemHelloParams, SystemHelloResult, SystemStatusResult, ThreadId,
    ThreadStatus, TurnId, UserMessageEvent, WorkspaceId, decode_frame, encode_ndjson_line,
};
use harn_store::{
    NewEvent, NewProject, NewProviderInstance, NewThread, NewWorkspace, Store, TursoStore, VcsKind,
};
use serde_json::json;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time;

use crate::common::ShortTempDir;

struct TestClient {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl TestClient {
    async fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path)
            .await
            .expect("test client should connect to harnd socket");
        let (read_half, write_half) = stream.into_split();
        Self {
            reader: BufReader::new(read_half),
            writer: write_half,
        }
    }

    async fn write_frame(&mut self, frame: &RpcFrame) -> io::Result<()> {
        let encoded = encode_ndjson_line(frame).expect("test frame should encode");
        self.writer.write_all(encoded.as_bytes()).await?;
        self.writer.flush().await
    }

    async fn send_frame(&mut self, frame: &RpcFrame) {
        self.write_frame(frame)
            .await
            .expect("test frame write should succeed");
    }

    async fn try_send_frame(&mut self, frame: &RpcFrame) {
        if let Err(err) = self.write_frame(frame).await
            && !matches!(
                err.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
            )
        {
            panic!("unexpected shutdown write failure: {err}");
        }
    }

    async fn send_raw(&mut self, bytes: &[u8]) {
        self.writer
            .write_all(bytes)
            .await
            .expect("raw write should succeed");
        self.writer.flush().await.expect("flush should succeed");
    }

    async fn read_frame(&mut self) -> Result<Option<RpcFrame>, FramingError> {
        let line = time::timeout(
            Duration::from_secs(5),
            read_ndjson_line_bounded(&mut self.reader, MAX_FRAME_BYTES),
        )
        .await
        .expect("reading response should not time out")?;
        Ok(line.map(|line| decode_frame(&line).expect("server response should be valid json-rpc")))
    }

    async fn recv_frame(&mut self) -> Option<RpcFrame> {
        self.read_frame()
            .await
            .expect("response line should be valid bounded utf-8")
    }

    async fn recv_frame_or_closed(&mut self) -> Option<RpcFrame> {
        match self.read_frame().await {
            Ok(frame) => frame,
            Err(FramingError::Io(err))
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof
                ) =>
            {
                None
            }
            Err(err) => panic!("unexpected shutdown read failure: {err}"),
        }
    }

    async fn assert_closed(&mut self) {
        let next = time::timeout(
            Duration::from_secs(5),
            read_ndjson_line_bounded(&mut self.reader, MAX_FRAME_BYTES),
        )
        .await
        .expect("waiting for server close should not time out")
        .expect("EOF check should not error");
        assert!(next.is_none(), "expected server to close connection");
    }

    async fn assert_closed_or_reset(&mut self) {
        let next = time::timeout(
            Duration::from_secs(5),
            read_ndjson_line_bounded(&mut self.reader, MAX_FRAME_BYTES),
        )
        .await
        .expect("waiting for server close should not time out");
        match next {
            Ok(None) => {}
            Err(FramingError::Io(err)) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected server to close or reset connection, got {other:?}"),
        }
    }

    async fn hello(&mut self, id: i64, client_kind: ClientKind) -> SystemHelloResult {
        let params = serde_json::to_value(SystemHelloParams {
            protocol_version: PROTOCOL_VERSION,
            client_kind,
        })
        .expect("hello params should serialize");
        self.send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(id),
            METHOD_SYSTEM_HELLO,
            Some(params),
        )))
        .await;

        match self.recv_frame().await {
            Some(RpcFrame::Response(RpcResponse::Ok {
                id: resp_id,
                result,
            })) => {
                assert_eq!(resp_id, RequestId::Int(id));
                serde_json::from_value(result).expect("hello result should deserialize")
            }
            other => panic!("expected ok system.hello response, got {other:?}"),
        }
    }

    async fn status(&mut self, id: i64) -> SystemStatusResult {
        self.send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(id),
            METHOD_SYSTEM_STATUS,
            None,
        )))
        .await;

        match self.recv_frame().await {
            Some(RpcFrame::Response(RpcResponse::Ok {
                id: resp_id,
                result,
            })) => {
                assert_eq!(resp_id, RequestId::Int(id));
                serde_json::from_value(result).expect("status result should deserialize")
            }
            other => panic!("expected ok system.status response, got {other:?}"),
        }
    }
}

async fn seed_base_entities(store: &dyn Store) -> (WorkspaceId, ProviderInstanceId) {
    let project_id = ProjectId::try_new("prj_1").expect("fixture project id is valid");
    let workspace_id = WorkspaceId::try_new("ws_1").expect("fixture workspace id is valid");
    let provider_id = ProviderInstanceId::try_new("prv_1").expect("fixture provider id is valid");

    store
        .create_project_with_root_workspace(
            NewProject {
                id: project_id.clone(),
                environment_id: EnvironmentId::local(),
                name: "harn".to_owned(),
                root_path: "/repos/harn".to_owned(),
                default_base_ref: "master".to_owned(),
                shared_config_json: "{}".to_owned(),
                created_at_ms: 1_000,
            },
            harn_store::NewRootWorkspace {
                id: WorkspaceId::try_new("ws_root").expect("static root workspace id is valid"),
                kind: harn_store::RootWorkspaceKind::GitRepository,
                branch_or_change: "main".into(),
            },
        )
        .await
        .expect("fixture project should insert");

    store
        .create_workspace(NewWorkspace {
            id: workspace_id.clone(),
            project_id,
            parent_workspace_id: None,
            name: "main".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/repos/harn/wt/main".to_owned(),
            branch_or_change: "feat/daemon".to_owned(),
            base_ref: "master".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 0,
            created_at_ms: 1_100,
        })
        .await
        .expect("fixture workspace should insert");

    store
        .create_provider_instance(NewProviderInstance {
            id: provider_id.clone(),
            driver_kind: DriverKind::Codex,
            label: "Codex".to_owned(),
            isolation: harn_protocol::HomeIsolation::HostDefault,
            worker_access: Default::default(),
            system_prompt: None,
            created_at_ms: 1_200,
        })
        .await
        .expect("fixture provider should insert");

    (workspace_id, provider_id)
}

async fn transition_via_running(
    store: &dyn Store,
    thread_id: &ThreadId,
    turn_id: &TurnId,
    final_status: ThreadStatus,
) {
    let running = ThreadStatus::Running {
        turn_id: turn_id.clone(),
    };
    store
        .transition_thread_status(None, thread_id, &ThreadStatus::Idle, running.clone())
        .await
        .expect("idle -> running transition should succeed");
    store
        .transition_thread_status(None, thread_id, &running, final_status)
        .await
        .expect("running -> target transition should succeed");
}

async fn seed_threads_and_events(store: &dyn Store) {
    let (workspace_id, provider_id) = seed_base_entities(store).await;

    let make_thread = |id: &str| NewThread {
        role: harn_protocol::ThreadRole::User,
        id: ThreadId::try_new(id).expect("fixture thread id is valid"),
        workspace_id: workspace_id.clone(),
        parent_thread_id: None,
        provider_instance_id: provider_id.clone(),
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("auto".to_owned()),
        provider_session_id: None,
        title: format!("Thread {id}"),
        created_at_ms: 1_300,
    };

    let t_idle = store
        .create_thread(None, make_thread("thr_idle"))
        .await
        .expect("idle thread should insert");
    let t_dec = store
        .create_thread(None, make_thread("thr_dec"))
        .await
        .expect("needs_decision thread should insert");
    let t_ready = store
        .create_thread(None, make_thread("thr_ready"))
        .await
        .expect("ready thread should insert");
    let t_err = store
        .create_thread(None, make_thread("thr_err"))
        .await
        .expect("error thread should insert");

    let turn_1 = TurnId::try_new("trn_1").expect("fixture turn id is valid");
    let turn_2 = TurnId::try_new("trn_2").expect("fixture turn id is valid");
    let turn_3 = TurnId::try_new("trn_3").expect("fixture turn id is valid");
    let appr_1 = ApprovalId::try_new("apr_1").expect("fixture approval id is valid");

    transition_via_running(
        store,
        &t_dec.id,
        &turn_1,
        ThreadStatus::NeedsDecision {
            turn_id: turn_1.clone(),
            approval_id: appr_1,
        },
    )
    .await;
    transition_via_running(store, &t_ready.id, &turn_2, ThreadStatus::Ready).await;
    transition_via_running(
        store,
        &t_err.id,
        &turn_3,
        ThreadStatus::Error {
            code: "rate_limited".to_owned(),
            message: "quota exceeded".to_owned(),
        },
    )
    .await;

    for idx in 1..=2 {
        store
            .append_event(NewEvent {
                thread_id: t_idle.id.clone(),
                turn_id: None,
                payload: EventPayload::UserMessage(UserMessageEvent {
                    client_request_id: None,
                    text: format!("msg {idx}"),
                    context: None,
                }),
                created_at_ms: 1_400 + idx,
            })
            .await
            .expect("fixture event should append");
    }
}

#[tokio::test]
async fn handshake_status_focus_counts_and_unix_permissions() {
    let temp = ShortTempDir::new("ok");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();

    // Verify Unix permissions: 0700 on data_dir and run dir, 0600 on socket and state.db.
    let data_mode = fs::metadata(config.data_dir())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let run_mode = fs::metadata(config.socket_path().parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let sock_mode = fs::symlink_metadata(config.socket_path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let db_mode = fs::metadata(config.db_path()).unwrap().permissions().mode() & 0o777;

    assert_eq!(data_mode, 0o700, "data_dir must be 0700");
    assert_eq!(run_mode, 0o700, "run dir must be 0700");
    assert_eq!(sock_mode, 0o600, "harnd.sock must be 0600");
    assert_eq!(db_mode, 0o600, "state.db must be 0600");

    let mut client = TestClient::connect(server.socket_path()).await;
    let hello = client.hello(1, ClientKind::Cli).await;
    assert_eq!(hello.daemon.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(hello.daemon.host_os, std::env::consts::OS);
    assert_eq!(hello.daemon.host_arch, std::env::consts::ARCH);
    assert_eq!(hello.latest_event_seq, EventSeq::ZERO);

    let initial_status = client.status(2).await;
    assert_eq!(initial_status.focus_counts, FocusCounts::default());
    assert_eq!(initial_status.active_turns, 0);
    assert_eq!(initial_status.cgroup_available, server.cgroup_available());
    #[cfg(target_os = "linux")]
    assert!(
        initial_status
            .memory_rss_bytes
            .is_some_and(|bytes| bytes > 0)
    );

    // Seed threads and events on the live daemon store.
    seed_threads_and_events(server.store()).await;

    let updated_status = client.status(3).await;
    assert_eq!(
        updated_status.focus_counts,
        FocusCounts {
            needs_decision: 1,
            ready: 1,
            error: 1,
        }
    );
    assert_eq!(updated_status.active_turns, 0);

    // A duplicate system.hello after handshake is rejected with -32600 without dropping the session.
    let dup_params = serde_json::to_value(SystemHelloParams {
        protocol_version: PROTOCOL_VERSION,
        client_kind: ClientKind::Cli,
    })
    .unwrap();
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(4),
            METHOD_SYSTEM_HELLO,
            Some(dup_params),
        )))
        .await;
    match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(4)));
            assert_eq!(error.code, RPC_CODE_INVALID_REQUEST);
        }
        other => panic!("expected invalid_request on duplicate hello, got {other:?}"),
    }

    // Connection stays usable after duplicate hello error.
    let after_dup = client.status(5).await;
    assert_eq!(after_dup.focus_counts, updated_status.focus_counts);

    // A newly connected client sees the updated latest_event_seq in system.hello.
    let mut second_client = TestClient::connect(server.socket_path()).await;
    let second_hello = second_client.hello(1, ClientKind::Desktop).await;
    assert_eq!(second_hello.latest_event_seq, EventSeq::new(2));

    drop(client);
    drop(second_client);

    server.shutdown().await.unwrap();
    assert!(!config.socket_path().exists(), "socket should be unlinked");
}

#[tokio::test]
async fn rejects_non_hello_first_frame_and_protocol_version_mismatch() {
    let temp = ShortTempDir::new("hs");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();

    // 1. First frame is system.status instead of system.hello -> -32600 + close.
    let mut c1 = TestClient::connect(server.socket_path()).await;
    c1.send_frame(&RpcFrame::Request(RpcRequest::new(
        RequestId::Int(1),
        METHOD_SYSTEM_STATUS,
        None,
    )))
    .await;
    match c1.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(1)));
            assert_eq!(error.code, RPC_CODE_INVALID_REQUEST);
        }
        other => panic!("expected invalid_request before hello, got {other:?}"),
    }
    c1.assert_closed().await;

    // 2. First frame is a notification -> -32600 + close.
    let mut c2 = TestClient::connect(server.socket_path()).await;
    c2.send_frame(&RpcFrame::Notification(RpcNotification::new(
        METHOD_SYSTEM_HELLO,
        None,
    )))
    .await;
    match c2.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, None);
            assert_eq!(error.code, RPC_CODE_INVALID_REQUEST);
        }
        other => panic!("expected invalid_request for notification first frame, got {other:?}"),
    }
    c2.assert_closed().await;

    // 3. system.hello with malformed params -> -32602 + close.
    let mut c3 = TestClient::connect(server.socket_path()).await;
    c3.send_frame(&RpcFrame::Request(RpcRequest::new(
        RequestId::Int(2),
        METHOD_SYSTEM_HELLO,
        Some(json!({"protocol_version": "not-an-int"})),
    )))
    .await;
    match c3.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(2)));
            assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
        }
        other => panic!("expected invalid_params on bad hello params, got {other:?}"),
    }
    c3.assert_closed().await;

    // 4. system.hello with unsupported protocol_version -> error + close.
    let mut c4 = TestClient::connect(server.socket_path()).await;
    c4.send_frame(&RpcFrame::Request(RpcRequest::new(
        RequestId::Int(3),
        METHOD_SYSTEM_HELLO,
        Some(json!({
            "protocol_version": 999,
            "client_kind": "cli"
        })),
    )))
    .await;
    match c4.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(3)));
            assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
            assert!(error.message.contains("999"));
        }
        other => panic!("expected version mismatch error, got {other:?}"),
    }
    c4.assert_closed().await;

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_parse_errors_unknown_methods_and_oversized_frames() {
    let temp = ShortTempDir::new("err");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();

    let mut client = TestClient::connect(server.socket_path()).await;
    let _ = client.hello(1, ClientKind::Cli).await;

    // 1. Invalid JSON -> -32700 parse error; connection stays alive.
    client.send_raw(b"{not valid json\n").await;
    match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, None);
            assert_eq!(error.code, RPC_CODE_PARSE_ERROR);
        }
        other => panic!("expected parse error, got {other:?}"),
    }

    // 2. Unknown method -> -32601 method not found.
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::String("req-unknown".to_owned()),
            "workspace.does_not_exist",
            None,
        )))
        .await;
    match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::String("req-unknown".to_owned())));
            assert_eq!(error.code, RPC_CODE_METHOD_NOT_FOUND);
        }
        other => panic!("expected method_not_found, got {other:?}"),
    }

    // 3. system.status with unexpected params -> -32602 invalid params.
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(9),
            METHOD_SYSTEM_STATUS,
            Some(json!({"unexpected": true})),
        )))
        .await;
    match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(9)));
            assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
        }
        other => panic!("expected invalid_params on system.status, got {other:?}"),
    }

    // 4. Oversized line (> 16 MiB) -> -32600 and server closes connection without OOM.
    let chunk = vec![b'a'; 64 * 1024];
    let chunks_needed = (MAX_FRAME_BYTES / chunk.len()) + 2;
    let mut write_failed = false;
    for _ in 0..chunks_needed {
        if client.writer.write_all(&chunk).await.is_err() {
            write_failed = true;
            break;
        }
    }
    if !write_failed {
        let _ = client.writer.write_all(b"\n").await;
        let _ = client.writer.flush().await;
    }

    match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, None);
            assert_eq!(error.code, RPC_CODE_INVALID_REQUEST);
        }
        other => panic!("expected invalid_request on oversized frame, got {other:?}"),
    }
    client.assert_closed_or_reset().await;

    // Server remains healthy for other clients.
    let mut healthy = TestClient::connect(server.socket_path()).await;
    let _ = healthy.hello(1, ClientKind::Cli).await;
    let status = healthy.status(2).await;
    assert_eq!(status.active_turns, 0);

    drop(healthy);
    server.shutdown().await.unwrap();
}

/// Binds and drops a Unix socket and waits until the kernel reports `ConnectionRefused`,
/// ensuring parallel `Command::spawn()` calls in sibling tests have completed `exec` and closed
/// any transiently inherited `CLOEXEC` file descriptors.
fn create_stale_socket(path: &Path) {
    let stale = StdUnixListener::bind(path).expect("stale socket fixture should bind");
    drop(stale);
    for _ in 0..100 {
        match StdUnixStream::connect(path) {
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => return,
            _ => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    panic!(
        "stale socket fixture never reached ConnectionRefused: {}",
        path.display()
    );
}

#[tokio::test]
async fn recovers_stale_socket_and_rejects_live_duplicate() {
    let temp = ShortTempDir::new("sock");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let run_dir = config.socket_path().parent().unwrap();
    fs::create_dir_all(run_dir).unwrap();

    // Create a stale Unix socket file with no active listener.
    create_stale_socket(config.socket_path());
    assert!(config.socket_path().exists());

    // Starting harnd should clean up the stale socket and serve normally.
    let server = DaemonServer::start(&config).await.unwrap();

    // Starting a second daemon on the same socket must fail with SocketInUse without harming the live one.
    let dup_err = DaemonServer::start(&config).await.unwrap_err();
    assert!(
        matches!(dup_err, DaemonError::SocketInUse { .. }),
        "expected SocketInUse, got {dup_err:?}"
    );

    // Live server is unaffected and still responds cleanly.
    let mut client = TestClient::connect(server.socket_path()).await;
    let _ = client.hello(1, ClientKind::Cli).await;
    let _ = client.status(2).await;
    drop(client);

    server.shutdown().await.unwrap();
    assert!(!config.socket_path().exists());
}

#[tokio::test]
async fn occupied_path_is_untouched_and_leaves_no_socket_lock() {
    let temp = ShortTempDir::new("occupied");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    fs::create_dir_all(config.home().run_dir()).unwrap();
    fs::write(config.socket_path(), b"do-not-delete").unwrap();
    let occupied_err = DaemonServer::start(&config).await.unwrap_err();
    assert!(
        matches!(occupied_err, DaemonError::SocketPathOccupied { .. }),
        "expected SocketPathOccupied, got {occupied_err:?}"
    );
    assert_eq!(fs::read(config.socket_path()).unwrap(), b"do-not-delete");
    assert!(!config.home().run_dir().join("harnd.sock.lock").exists());
}

async fn incompatible_home(temp: &ShortTempDir) -> DaemonConfig {
    let config = DaemonConfig::from_data_dir(temp.make_dir("h"))
        .expect("the short test home supports a Unix socket");
    let db = turso::Builder::new_local(config.db_path().to_str().expect("the test path is UTF-8"))
        .build()
        .await
        .expect("the fixture database is new and writable");
    db.connect()
        .expect("the fixture database is open")
        .execute(
            "CREATE TABLE provider_instances (id TEXT PRIMARY KEY, driver_kind TEXT, label TEXT)",
            (),
        )
        .await
        .expect("the fixture has no provider table yet");
    let log = config.home().log_file_path();
    config
        .with_log_file(log)
        .expect("the log path belongs to the test home")
}

#[tokio::test]
async fn migration_failure_never_exposes_a_listener_and_logs_without_a_bridge() {
    let temp = ShortTempDir::new("bad");
    let config = incompatible_home(&temp).await;
    let mut startup = std::pin::pin!(DaemonServer::start(&config));
    let err = std::future::poll_fn(|cx| {
        let result = startup.as_mut().poll(cx);
        assert!(!config.socket_path().exists());
        result
    })
    .await
    .unwrap_err();
    assert!(matches!(err, DaemonError::Store(_)));
    assert!(err.to_string().contains("isolation"), "{err}");
    let log = fs::read_to_string(config.home().log_file_path()).unwrap();
    assert!(log.contains(&err.to_string()), "{log}");
}

#[tokio::test]
async fn harnd_reports_migration_failure_to_stderr_and_flushes_the_log() {
    for filter in ["harn_daemon=info", "off"] {
        let temp = ShortTempDir::new("fail");
        let config = incompatible_home(&temp).await;
        let output = time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new(env!("CARGO_BIN_EXE_harnd"))
                .arg("--data-dir")
                .arg(config.data_dir())
                .arg("--log-file")
                .arg(config.home().log_file_path())
                .env_remove("HARN_SOCKET")
                .env_remove("HARN_WS_LISTEN")
                .env("RUST_LOG", filter)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!output.status.success());
        assert!(!config.socket_path().exists());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("failed to start harnd"), "{stderr}");
        assert!(stderr.contains("isolation"), "{stderr}");
        let log = fs::read_to_string(config.home().log_file_path()).unwrap();
        assert_eq!(log.matches("harnd startup failed").count(), 1, "{log}");
        assert!(log.contains("isolation"), "{log}");
    }
}

#[tokio::test]
async fn failed_log_setup_releases_the_socket_and_preopened_store() {
    let temp = ShortTempDir::new("logerr");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let store = TursoStore::open(config.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    seed_threads_and_events(&store).await;
    let bad = config
        .clone()
        .with_log_file(temp.make_dir("directory"))
        .unwrap();
    assert!(matches!(
        DaemonServer::start_with_store(&bad, store).await,
        Err(DaemonError::Io { .. })
    ));
    assert!(!config.socket_path().exists());
    let reopened = TursoStore::open(config.db_path()).await.unwrap();
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(2));
    let server = DaemonServer::start_with_store(&config, reopened)
        .await
        .unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn hello_identity_is_stable_until_restart_and_reports_bound_port() {
    let temp = ShortTempDir::new("boot");
    let config = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_ws_listen("127.0.0.1:0".parse().unwrap())
        .unwrap()
        .with_launch_origin(LaunchOrigin::Desktop);
    let server = DaemonServer::start(&config).await.unwrap();
    let first = TestClient::connect(server.socket_path())
        .await
        .hello(1, ClientKind::Desktop)
        .await
        .daemon;
    let second = TestClient::connect(server.socket_path())
        .await
        .hello(1, ClientKind::Cli)
        .await
        .daemon;
    assert_eq!(first, second);
    let id = first.instance_id.as_str().strip_prefix("dmon_").unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(first.pid, std::process::id());
    assert_eq!(first.launch_origin, LaunchOrigin::Desktop);
    assert_eq!(first.logging, DaemonLogging::Stderr);
    assert_eq!(
        Path::new(&first.executable_path),
        std::env::current_exe().unwrap()
    );
    assert_eq!(Path::new(&first.data_dir), config.data_dir());
    assert_eq!(Path::new(&first.socket_path), config.socket_path());
    let addr = server.ws_local_addr().unwrap();
    assert_ne!(addr.port(), 0);
    assert_eq!(first.ws_listen, Some(addr.to_string()));
    server.shutdown().await.unwrap();
    let restarted = DaemonServer::start(&config).await.unwrap();
    let next = TestClient::connect(restarted.socket_path())
        .await
        .hello(1, ClientKind::Cli)
        .await;
    assert_ne!(next.daemon.instance_id, first.instance_id);
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn same_home_excludes_other_sockets_before_opening_or_rotating_logs() {
    let temp = ShortTempDir::new("lock");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let path = config.home().log_file_path();
    let config = config.with_log_file(&path).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    let daemon = TestClient::connect(server.socket_path())
        .await
        .hello(1, ClientKind::Cli)
        .await
        .daemon;
    assert_eq!(
        daemon.logging,
        DaemonLogging::RollingFile {
            path: path.display().to_string(),
            max_bytes: 5 * 1024 * 1024,
            retained_files: 3
        }
    );
    assert_eq!(
        fs::metadata(config.home().data_dir_lock_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(config.home().logs_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let contents = vec![b'x'; 5 * 1024 * 1024];
    fs::write(&path, &contents).unwrap();
    assert!(matches!(
        DaemonServer::start(&config).await,
        Err(DaemonError::SocketInUse { .. })
    ));
    let other = config
        .clone()
        .with_socket_path(temp.path("second.sock"))
        .unwrap();
    assert!(matches!(
        DaemonServer::start_with_log_bridge(&other, LogBridge::default()).await,
        Err(DaemonError::DataDirInUse { path }) if path == config.data_dir()
    ));
    assert_eq!(fs::read(&path).unwrap(), contents);
    assert!(!path.with_extension("log.1").exists());
    assert!(!other.socket_path().exists());
    let untouched = temp.path("new/harnd.log");
    let loser = other.clone().with_log_file(&untouched).unwrap();
    assert!(matches!(
        DaemonServer::start_with_log_bridge(&loser, LogBridge::default()).await,
        Err(DaemonError::DataDirInUse { .. })
    ));
    assert!(!untouched.parent().unwrap().exists());
    server.shutdown().await.unwrap();
    let next = DaemonServer::start(&other).await.unwrap();
    assert_eq!(fs::read(path.with_extension("log.1")).unwrap(), contents);
    next.shutdown().await.unwrap();
}

#[tokio::test]
async fn graceful_shutdown_drains_idle_client_closes_store_and_preserves_data() {
    let temp = ShortTempDir::new("shut");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();

    seed_threads_and_events(server.store()).await;

    // Keep an idle handshaked client connected across shutdown.
    let mut idle_client = TestClient::connect(server.socket_path()).await;
    let _ = idle_client.hello(1, ClientKind::Desktop).await;

    time::timeout(Duration::from_secs(5), server.shutdown())
        .await
        .expect("graceful shutdown should complete promptly")
        .unwrap();

    idle_client.assert_closed().await;
    assert!(!config.socket_path().exists(), "socket must be cleaned up");

    // Reopen database independently to confirm clean WAL flush and full durability.
    let reopened = TursoStore::open(config.db_path()).await.unwrap();
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(2));
    assert_eq!(
        reopened.focus_counts().await.unwrap(),
        FocusCounts {
            needs_decision: 1,
            ready: 1,
            error: 1,
        }
    );
    reopened.close().await.unwrap();
}

async fn seed_interrupted_boot(config: &DaemonConfig) {
    let store = TursoStore::open(config.db_path())
        .await
        .expect("fixture home is writable");
    store
        .migrate()
        .await
        .expect("fixture database starts empty");
    seed_threads_and_events(&store).await;
    store
        .close()
        .await
        .expect("fixture owns the only store handle");
}

#[tokio::test]
async fn harnd_binary_handles_sigterm_gracefully_and_cleans_socket() {
    let temp = ShortTempDir::new("bin");
    let data_dir = temp.data_dir();
    let config = DaemonConfig::from_data_dir(&data_dir).unwrap();
    let harnd_bin = env!("CARGO_BIN_EXE_harnd");

    // Verify --help and --version first.
    let help = Command::new(harnd_bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: harnd"));

    let version = Command::new(harnd_bin).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(
        String::from_utf8_lossy(&version.stdout)
            .contains(&format!("harnd {}", env!("CARGO_PKG_VERSION")))
    );

    seed_interrupted_boot(&config).await;
    fs::create_dir_all(config.home().run_dir()).unwrap();
    create_stale_socket(config.socket_path());

    let mut child = Command::new(harnd_bin)
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--log-file")
        .arg(config.home().log_file_path())
        .arg("--launch-origin=cli")
        .env("RUST_LOG", "info")
        .env_remove("HARN_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("harnd binary should spawn");

    // Wait until harnd binds and accepts connections.
    let mut connected = None;
    for _ in 0..100 {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("harnd exited prematurely with {status}");
        }
        if let Ok(stream) = UnixStream::connect(config.socket_path()).await {
            connected = Some(stream);
            break;
        }
        time::sleep(Duration::from_millis(50)).await;
    }

    let stream = connected.expect("harnd should start listening within 5 seconds");
    let (read_half, write_half) = stream.into_split();
    let mut client = TestClient {
        reader: BufReader::new(read_half),
        writer: write_half,
    };

    let hello = client.hello(1, ClientKind::Cli).await;
    assert_eq!(hello.daemon.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(hello.daemon.launch_origin, LaunchOrigin::Cli);
    assert_eq!(hello.daemon.pid, child.id());
    let status = client.status(2).await;
    assert_eq!(status.active_turns, 0);
    #[cfg(target_os = "linux")]
    assert!(status.memory_rss_bytes.is_some_and(|bytes| bytes > 0));
    drop(client);

    // Send SIGTERM to harnd and verify exit code 0 + socket cleanup + clean DB reopen.
    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill command should invoke");
    assert!(kill_status.success(), "kill -TERM should succeed");

    let exit_status = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        exit_status.status.success(),
        "harnd should exit 0 on SIGTERM; stderr: {}",
        String::from_utf8_lossy(&exit_status.stderr)
    );
    assert!(
        !config.socket_path().exists(),
        "harnd must unlink its socket on SIGTERM"
    );

    let reopened = TursoStore::open(config.db_path()).await.unwrap();
    let log = fs::read_to_string(config.home().log_file_path()).unwrap();
    let (boot, _) = log.split_once("harnd listening").unwrap();
    assert!(boot.contains("removed stale daemon socket"));
    assert!(boot.contains("reconciled interrupted threads to error state on boot"));
    assert!(log.contains("received SIGTERM"));
    let envs = reopened.list_environments().await.unwrap();
    assert_eq!(envs.len(), 1);
    assert_eq!(envs[0].id, EnvironmentId::local());
    reopened.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn competing_starts_on_stale_socket_elect_single_reachable_winner() {
    const COMPETITORS: usize = 8;

    let temp = ShortTempDir::new("race");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let run_dir = config.socket_path().parent().unwrap();
    fs::create_dir_all(run_dir).unwrap();

    create_stale_socket(config.socket_path());

    let barrier = Arc::new(tokio::sync::Barrier::new(COMPETITORS));
    let mut handles = Vec::with_capacity(COMPETITORS);

    for _ in 0..COMPETITORS {
        let cfg = config.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            DaemonServer::start(&cfg).await
        }));
    }

    let mut winners = Vec::new();
    let mut in_use_errors = 0usize;
    for handle in handles {
        match handle.await.unwrap() {
            Ok(server) => winners.push(server),
            Err(DaemonError::SocketInUse { .. }) => in_use_errors += 1,
            Err(other) => panic!("expected SocketInUse for competing start, got {other:?}"),
        }
    }

    assert_eq!(winners.len(), 1, "exactly one competing daemon must win");
    assert_eq!(in_use_errors, COMPETITORS - 1);

    let winner = winners.pop().unwrap();
    let mut client = TestClient::connect(winner.socket_path()).await;
    let hello = client.hello(1, ClientKind::Cli).await;
    assert_eq!(hello.daemon.version, env!("CARGO_PKG_VERSION"));
    let status = client.status(2).await;
    assert_eq!(status.active_turns, 0);
    drop(client);

    winner.shutdown().await.unwrap();
    assert!(!config.socket_path().exists());
}

#[tokio::test]
async fn external_sibling_and_symlinked_socket_parents_keep_existing_permissions() {
    let temp = ShortTempDir::new("ext");
    let shared_dir = temp.root.join("shared");
    fs::create_dir_all(&shared_dir).unwrap();
    fs::set_permissions(&shared_dir, fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Lexical descendant via `..` (`<data_dir>/../shared/h.sock`) must not chmod `shared`.
    let sibling_socket = temp.data_dir().join("../shared/h.sock");
    let cfg_sibling = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_socket_path(sibling_socket)
        .unwrap();
    let server = DaemonServer::start(&cfg_sibling).await.unwrap();

    let shared_mode = fs::metadata(&shared_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(shared_mode, 0o755, "external sibling dir must stay 0755");
    let data_mode = fs::metadata(cfg_sibling.data_dir())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(data_mode, 0o700, "data_dir must be 0700");
    let sock_mode = fs::symlink_metadata(cfg_sibling.socket_path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "socket must be 0600");
    server.shutdown().await.unwrap();

    // 2. Symlink inside `data_dir` pointing to external `shared` must not chmod `shared`.
    let link_dir = temp.data_dir().join("ext_link");
    symlink(&shared_dir, &link_dir).unwrap();
    let symlink_socket = link_dir.join("h2.sock");
    let cfg_symlink = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_socket_path(symlink_socket)
        .unwrap();
    let server2 = DaemonServer::start(&cfg_symlink).await.unwrap();

    let shared_mode_after = fs::metadata(&shared_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        shared_mode_after, 0o755,
        "symlink target outside data_dir must stay 0755"
    );
    server2.shutdown().await.unwrap();

    // 3. Path with a missing intermediate component traversing outside `data_dir` must not chmod `shared`.
    let traverse_socket = temp.data_dir().join("missing/../../shared/h3.sock");
    let cfg_traverse = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_socket_path(traverse_socket)
        .unwrap();
    let server3 = DaemonServer::start(&cfg_traverse).await.unwrap();

    let shared_mode_traverse = fs::metadata(&shared_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        shared_mode_traverse, 0o755,
        "external dir reached via missing intermediate must stay 0755"
    );
    server3.shutdown().await.unwrap();
}

#[tokio::test]
async fn max_size_unknown_method_request_returns_method_not_found() {
    let temp = ShortTempDir::new("maxm");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();

    let mut client = TestClient::connect(server.socket_path()).await;
    let _ = client.hello(1, ClientKind::Cli).await;

    let prefix = r#"{"jsonrpc":"2.0","id":7,"method":""#;
    let suffix = r#""}"#;
    let method_len = MAX_FRAME_BYTES - prefix.len() - suffix.len();
    let mut raw = Vec::with_capacity(MAX_FRAME_BYTES + 1);
    raw.extend_from_slice(prefix.as_bytes());
    raw.resize(prefix.len() + method_len, b'm');
    raw.extend_from_slice(suffix.as_bytes());
    assert_eq!(raw.len(), MAX_FRAME_BYTES);
    raw.push(b'\n');

    client.send_raw(&raw).await;
    match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(7)));
            assert_eq!(error.code, RPC_CODE_METHOD_NOT_FOUND);
            assert!(
                error.message.len() < 256,
                "echoed method in error message should be bounded, got {} bytes",
                error.message.len()
            );
        }
        other => panic!("expected method_not_found for max-size request, got {other:?}"),
    }

    // Connection remains usable after bounded error response.
    let status = client.status(8).await;
    assert_eq!(status.active_turns, 0);

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn harnd_binary_handles_early_sigterm_when_socket_appears() {
    let temp = ShortTempDir::new("early");
    let data_dir = temp.data_dir();
    let config = DaemonConfig::from_data_dir(&data_dir).unwrap();
    let harnd_bin = env!("CARGO_BIN_EXE_harnd");

    seed_interrupted_boot(&config).await;
    let mut child = Command::new(harnd_bin)
        .arg("--data-dir")
        .arg(&data_dir)
        .env("RUST_LOG", "harn_daemon=info,harnd=info")
        .env_remove("HARN_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("harnd binary should spawn");

    // Fire SIGTERM the instant the socket pathname appears (before waiting for handshake).
    let mut appeared = false;
    for _ in 0..5_000 {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("harnd exited prematurely with {status}");
        }
        if config.socket_path().exists() {
            appeared = true;
            break;
        }
        time::sleep(Duration::from_millis(1)).await;
    }
    assert!(appeared, "harnd socket did not appear within 5 seconds");

    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill command should invoke");
    assert!(kill_status.success(), "kill -TERM should succeed");

    let output = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "harnd must exit 0 on early SIGTERM; status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let (boot, _) = stderr.split_once("harnd listening").unwrap();
    assert!(boot.contains("reconciled interrupted threads to error state on boot"));
    assert!(
        !config.socket_path().exists(),
        "harnd must unlink its socket after early SIGTERM"
    );
}

#[tokio::test]
async fn fs_list_dir_rpc_browses_directories_detects_git_repos_and_rejects_files() {
    let temp = ShortTempDir::new("fslist");
    let browse_root = temp.root.join("browse");
    let repo_dir = browse_root.join("demo-repo");
    let plain_dir = browse_root.join("notes");
    let hidden_dir = browse_root.join(".secret");
    let plain_file = browse_root.join("file.txt");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();
    fs::create_dir_all(&plain_dir).unwrap();
    fs::create_dir_all(&hidden_dir).unwrap();
    fs::write(&plain_file, "hello").unwrap();

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = TestClient::connect(server.socket_path()).await;
    client.hello(1, ClientKind::Desktop).await;

    // 1. Default omitted params succeeds and returns a canonical directory
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(2),
            METHOD_FS_LIST_DIR,
            None,
        )))
        .await;
    let default_res: FsListDirResult = match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Ok { id, result })) => {
            assert_eq!(id, RequestId::Int(2));
            serde_json::from_value(result).unwrap()
        }
        other => panic!("expected ok fs.list_dir response, got {other:?}"),
    };
    assert!(Path::new(&default_res.current_path).is_absolute());

    // 2. Explicit directory lists sorted subdirectories with git detection and hidden filtering
    let browse_root_str = fs::canonicalize(&browse_root)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(3),
            METHOD_FS_LIST_DIR,
            Some(
                serde_json::to_value(FsListDirParams {
                    path: Some(browse_root_str.clone()),
                    show_hidden: false,
                })
                .unwrap(),
            ),
        )))
        .await;
    let listed: FsListDirResult = match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Ok { id, result })) => {
            assert_eq!(id, RequestId::Int(3));
            serde_json::from_value(result).unwrap()
        }
        other => panic!("expected ok fs.list_dir response, got {other:?}"),
    };
    assert_eq!(listed.current_path, browse_root_str);
    assert!(!listed.is_git_repo);
    assert!(!listed.truncated);
    assert_eq!(
        listed
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.is_git_repo))
            .collect::<Vec<_>>(),
        vec![("demo-repo", true), ("notes", false)]
    );

    // 3. show_hidden: true includes dot-prefixed directories
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(4),
            METHOD_FS_LIST_DIR,
            Some(
                serde_json::to_value(FsListDirParams {
                    path: Some(browse_root_str),
                    show_hidden: true,
                })
                .unwrap(),
            ),
        )))
        .await;
    let with_hidden: FsListDirResult = match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Ok { id, result })) => {
            assert_eq!(id, RequestId::Int(4));
            serde_json::from_value(result).unwrap()
        }
        other => panic!("expected ok fs.list_dir response, got {other:?}"),
    };
    assert!(with_hidden.entries.iter().any(|e| e.name == ".secret"));

    // 4. Passing a regular file path is rejected with invalid_params
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(5),
            METHOD_FS_LIST_DIR,
            Some(
                serde_json::to_value(FsListDirParams {
                    path: Some(plain_file.to_str().unwrap().to_owned()),
                    show_hidden: false,
                })
                .unwrap(),
            ),
        )))
        .await;
    match client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(5)));
            assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
        }
        other => panic!("expected invalid_params for file path, got {other:?}"),
    }

    drop(client);
    server.shutdown().await.unwrap();
}

fn shutdown_frame(id: i64) -> RpcFrame {
    RpcFrame::Request(RpcRequest::new(
        id.into(),
        harn_protocol::METHOD_SYSTEM_SHUTDOWN,
        None,
    ))
}

#[tokio::test]
async fn only_one_unix_shutdown_succeeds_and_invalid_params_leave_admission_open() {
    let temp = ShortTempDir::new("dupstop");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    let mut first = TestClient::connect(server.socket_path()).await;
    let mut second = TestClient::connect(server.socket_path()).await;
    let hello = first.hello(1, ClientKind::Desktop).await;
    second.hello(1, ClientKind::Cli).await;
    first
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            2_i64.into(),
            harn_protocol::METHOD_SYSTEM_SHUTDOWN,
            Some(json!({"force":true})),
        )))
        .await;
    assert!(
        matches!(first.recv_frame().await, Some(RpcFrame::Response(RpcResponse::Err { error, .. })) if error.code == RPC_CODE_INVALID_PARAMS)
    );
    let task = tokio::spawn(server.run_until(std::future::pending()));
    let frame = shutdown_frame(3);
    // Linux can reset the losing socket when shutdown closes it with an unread request.
    tokio::join!(first.try_send_frame(&frame), second.try_send_frame(&frame));
    let mut accepted = 0;
    for client in [&mut first, &mut second] {
        match client.recv_frame_or_closed().await {
            Some(RpcFrame::Response(RpcResponse::Ok { result, .. })) => {
                assert_eq!(
                    result,
                    json!({"instance_id": hello.daemon.instance_id, "pid":hello.daemon.pid})
                );
                accepted += 1;
                client.assert_closed_or_reset().await;
            }
            Some(RpcFrame::Response(RpcResponse::Err { error, .. })) => assert_eq!(
                error.kind(),
                Some(&harn_protocol::RpcErrorKind::InvalidStateTransition)
            ),
            None => {}
            other => panic!("unexpected shutdown reply {other:?}"),
        }
    }
    assert_eq!(accepted, 1);
    time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!config.socket_path().exists());
    DaemonServer::start(&config)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn harnd_binary_commits_shutdown_even_when_the_requester_disconnects() {
    for read_reply in [true, false] {
        let temp = ShortTempDir::new("binstop");
        let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_harnd"))
            .arg("--data-dir")
            .arg(config.data_dir())
            .arg("--log-file")
            .arg(config.home().log_file_path())
            .env_remove("HARN_SOCKET")
            .env("RUST_LOG", "info")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stream = time::timeout(Duration::from_secs(5), async {
            loop {
                assert!(child.try_wait().unwrap().is_none());
                if let Ok(stream) = UnixStream::connect(config.socket_path()).await {
                    break stream;
                }
                time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        let (reader, writer) = stream.into_split();
        let mut client = TestClient {
            reader: BufReader::new(reader),
            writer,
        };
        let hello = client.hello(1, ClientKind::Cli).await;
        assert_eq!(Some(hello.daemon.pid), child.id());
        client
            .send_frame(&RpcFrame::Request(RpcRequest::new(
                2_i64.into(),
                harn_protocol::METHOD_PROJECT_ADD,
                Some(json!({"root_path":temp.make_dir("repo"), "default_base_ref":"main"})),
            )))
            .await;
        assert!(matches!(
            client.recv_frame().await,
            Some(RpcFrame::Response(RpcResponse::Ok { .. }))
        ));
        client.send_frame(&shutdown_frame(3)).await;
        if read_reply {
            let Some(RpcFrame::Response(RpcResponse::Ok { result, .. })) =
                client.recv_frame().await
            else {
                panic!("expected shutdown confirmation");
            };
            assert_eq!(
                result,
                json!({"instance_id":hello.daemon.instance_id,"pid":hello.daemon.pid})
            );
            client.assert_closed().await;
        }
        drop(client);
        assert!(
            time::timeout(Duration::from_secs(10), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert!(!config.socket_path().exists());
        assert!(
            fs::read_to_string(config.home().log_file_path())
                .unwrap()
                .contains("harnd stopped serving")
        );
        let store = TursoStore::open(config.db_path()).await.unwrap();
        assert_eq!(store.list_projects(None).await.unwrap().len(), 1);
        store.close().await.unwrap();
    }
}
