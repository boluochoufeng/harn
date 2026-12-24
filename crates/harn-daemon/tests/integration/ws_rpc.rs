//! Integration tests for the loopback-only `harnd` WebSocket JSON-RPC bridge.

use std::collections::VecDeque;
use std::fs;
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, SessionStartSpec,
};
use harn_daemon::{DaemonConfig, DaemonError, DaemonServer, DriverRegistry};
use harn_protocol::{
    ClientKind, DriverKind, EnvironmentId, EventAppendedNotification, EventPayload, EventSeq,
    METHOD_PROJECT_ADD, METHOD_PROJECT_LIST, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_PROVIDER_PROBE_HEALTH, METHOD_SYSTEM_HELLO, METHOD_SYSTEM_STATUS,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_CREATE, METHOD_THREAD_LIST,
    METHOD_THREAD_MARK_READ, NOTIF_EVENT_APPENDED, NOTIF_FOCUS_COUNTS_CHANGED,
    NOTIF_THREAD_STATUS_CHANGED, PROTOCOL_VERSION, ProbeFreshness, ProjectAddParams,
    ProjectAddResult, ProjectId, ProjectListParams, ProjectListResult, ProviderAddInstanceParams,
    ProviderInstanceId, ProviderProbeHealthParams, RPC_CODE_INVALID_REQUEST, RequestId, RpcFrame,
    RpcNotification, RpcRequest, RpcResponse, SystemHelloParams, SystemHelloResult,
    SystemStatusResult, SystemSubscribeEventsParams, SystemSubscribeEventsResult,
    ThreadCreateParams, ThreadCreateResult, ThreadId, ThreadListResult, ThreadMarkReadParams,
    ThreadStatus, TurnId, UserMessageEvent, WorkspaceId, decode_frame, encode_frame,
};
use harn_store::{NewEvent, NewProject, NewProviderInstance, NewThread, Store, TursoStore};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::error::Error as WsError;
use tokio_tungstenite::tungstenite::http::{StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::common::ShortTempDir;

struct WsTestClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    buffered_notifications: VecDeque<RpcNotification>,
}

impl WsTestClient {
    async fn connect(addr: SocketAddr, origin: Option<&str>) -> Result<Self, WsError> {
        let url = format!("ws://{addr}/ws");
        let mut req = url
            .into_client_request()
            .expect("loopback ws url should build valid handshake request");
        if let Some(origin) = origin {
            req.headers_mut().insert(
                header::ORIGIN,
                origin
                    .parse()
                    .expect("test origin should be valid header value"),
            );
        }
        let (ws, _resp) = connect_async(req).await?;
        Ok(Self {
            ws,
            buffered_notifications: VecDeque::new(),
        })
    }

    async fn send_frame(&mut self, frame: &RpcFrame) {
        let encoded = encode_frame(frame).expect("test frame should encode");
        self.ws
            .send(Message::Text(encoded.into()))
            .await
            .expect("websocket frame send should succeed");
    }

    async fn recv_frame(&mut self) -> Option<RpcFrame> {
        loop {
            let item = time::timeout(Duration::from_secs(5), self.ws.next())
                .await
                .expect("reading websocket frame should not time out")?;
            match item.expect("websocket read should not error") {
                Message::Text(text) => {
                    return Some(decode_frame(&text).expect("server frame should be valid rpc"));
                }
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) => return None,
                other => panic!("unexpected websocket message from server: {other:?}"),
            }
        }
    }

    async fn call_ok<P, R>(&mut self, id: i64, method: &str, params: Option<P>) -> R
    where
        P: serde::Serialize,
        R: serde::de::DeserializeOwned,
    {
        let raw_params =
            params.map(|p| serde_json::to_value(p).expect("request params should serialize"));
        self.send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(id),
            method,
            raw_params,
        )))
        .await;

        loop {
            match self.recv_frame().await {
                Some(RpcFrame::Notification(notif)) => {
                    self.buffered_notifications.push_back(notif);
                }
                Some(RpcFrame::Response(RpcResponse::Ok {
                    id: resp_id,
                    result,
                })) => {
                    assert_eq!(resp_id, RequestId::Int(id));
                    return serde_json::from_value(result)
                        .expect("response result should deserialize");
                }
                other => panic!("expected ok response for {method}, got {other:?}"),
            }
        }
    }

    async fn hello(&mut self, id: i64) -> SystemHelloResult {
        self.call_ok(
            id,
            METHOD_SYSTEM_HELLO,
            Some(SystemHelloParams {
                protocol_version: PROTOCOL_VERSION,
                client_kind: ClientKind::Web,
            }),
        )
        .await
    }

    async fn recv_notification(&mut self) -> RpcNotification {
        if let Some(notif) = self.buffered_notifications.pop_front() {
            return notif;
        }
        match self.recv_frame().await {
            Some(RpcFrame::Notification(notif)) => notif,
            other => panic!("expected server notification, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn shutdown_requires_unix_regardless_of_announced_client_kind() {
    let temp = ShortTempDir::new("wsstop");
    let config = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_ws_listen("127.0.0.1:0".parse().unwrap())
        .unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    for client_kind in [ClientKind::Cli, ClientKind::Desktop] {
        let mut client = WsTestClient::connect(server.ws_local_addr().unwrap(), None)
            .await
            .unwrap();
        let _: SystemHelloResult = client
            .call_ok(
                1,
                METHOD_SYSTEM_HELLO,
                Some(SystemHelloParams {
                    protocol_version: PROTOCOL_VERSION,
                    client_kind,
                }),
            )
            .await;
        client
            .send_frame(&RpcFrame::Request(RpcRequest::new(
                2_i64.into(),
                harn_protocol::METHOD_SYSTEM_SHUTDOWN,
                None,
            )))
            .await;
        assert!(
            matches!(client.recv_frame().await, Some(RpcFrame::Response(RpcResponse::Err {error, ..}))
            if error.code == RPC_CODE_INVALID_REQUEST && error.message.contains("Unix socket"))
        );
        let _: SystemStatusResult = client.call_ok(3, METHOD_SYSTEM_STATUS, None::<()>).await;
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn ws_bridge_disabled_by_default_and_rejects_non_loopback_addrs() {
    let temp = ShortTempDir::new("default");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    assert_eq!(server.ws_local_addr(), None);
    server.shutdown().await.unwrap();

    for non_loopback in ["0.0.0.0:4869", "[::]:4869", "10.0.0.1:4869"] {
        let addr: SocketAddr = non_loopback.parse().unwrap();
        let err = DaemonConfig::from_data_dir(temp.data_dir())
            .unwrap()
            .with_ws_listen(addr)
            .unwrap_err();
        assert!(matches!(err, DaemonError::NonLoopbackWsListenAddr { .. }));
    }

    let output = Command::new(env!("CARGO_BIN_EXE_harnd"))
        .arg("--data-dir")
        .arg(temp.data_dir())
        .arg("--ws-listen")
        .arg("0.0.0.0:4869")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("harnd binary should execute");
    assert!(
        !output.status.success(),
        "harnd must reject non-loopback --ws-listen"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("loopback"),
        "expected loopback error on stderr, got: {stderr}"
    );
}

#[tokio::test]
async fn ws_handshake_origin_validation_and_mandatory_system_hello() {
    let temp = ShortTempDir::new("origin");
    let config = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_ws_listen("127.0.0.1:0".parse().unwrap())
        .unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    let ws_addr = server
        .ws_local_addr()
        .expect("ws listener should expose bound address");
    assert!(ws_addr.ip().is_loopback());

    // Disallowed Origins must be rejected with HTTP 403 before WebSocket upgrade.
    for bad_origin in [
        "https://evil.example",
        "http://localhost.evil.example:5173",
        "null",
    ] {
        let err = WsTestClient::connect(ws_addr, Some(bad_origin))
            .await
            .err()
            .expect("disallowed Origin must fail handshake");
        match err {
            WsError::Http(resp) => assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for Origin {bad_origin}"
            ),
            other => panic!("expected HTTP 403 for Origin {bad_origin}, got {other:?}"),
        }
    }

    // Multiple Origin headers must also be rejected with HTTP 403.
    let mut multi_origin_req = format!("ws://{ws_addr}/ws").into_client_request().unwrap();
    multi_origin_req
        .headers_mut()
        .append(header::ORIGIN, "http://localhost:5173".parse().unwrap());
    multi_origin_req
        .headers_mut()
        .append(header::ORIGIN, "http://127.0.0.1:5173".parse().unwrap());
    match connect_async(multi_origin_req).await {
        Err(WsError::Http(resp)) => assert_eq!(resp.status(), StatusCode::FORBIDDEN),
        other => panic!("expected HTTP 403 for multiple Origin headers, got {other:?}"),
    }

    // Allowed browser Origins and absent Origin must succeed.
    for good_origin in [
        None,
        Some("http://localhost:5173"),
        Some("http://127.0.0.1:5173"),
        Some("http://[::1]:5173"),
    ] {
        let mut client = WsTestClient::connect(ws_addr, good_origin)
            .await
            .expect("loopback Origin should succeed");
        let hello = client.hello(1).await;
        assert_eq!(hello.daemon.version, env!("CARGO_PKG_VERSION"));
        let status: SystemStatusResult =
            client.call_ok::<(), _>(2, METHOD_SYSTEM_STATUS, None).await;
        assert_eq!(status.active_turns, 0);
    }

    // Ping receives a matching Pong and peer-initiated Close receives a reciprocal Close reply.
    let mut ctrl_client = WsTestClient::connect(ws_addr, Some("http://localhost:5173"))
        .await
        .unwrap();
    let _ = ctrl_client.hello(1).await;
    ctrl_client
        .ws
        .send(Message::Ping(b"hb".to_vec().into()))
        .await
        .unwrap();
    match time::timeout(Duration::from_secs(2), ctrl_client.ws.next())
        .await
        .expect("pong should arrive promptly")
    {
        Some(Ok(Message::Pong(payload))) => assert_eq!(payload.as_ref(), b"hb"),
        other => panic!("expected matching Pong frame, got {other:?}"),
    }
    ctrl_client.ws.send(Message::Close(None)).await.unwrap();
    match time::timeout(Duration::from_secs(2), ctrl_client.ws.next())
        .await
        .expect("reciprocal close frame should arrive promptly")
    {
        Some(Ok(Message::Close(_))) => {}
        other => panic!("expected reciprocal Close frame on peer close, got {other:?}"),
    }

    // Sending a non-hello RPC frame first must return invalid_request and close the socket.
    let mut bad_first = WsTestClient::connect(ws_addr, Some("http://localhost:5173"))
        .await
        .unwrap();
    bad_first
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(1),
            METHOD_SYSTEM_STATUS,
            None,
        )))
        .await;
    match bad_first.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, Some(RequestId::Int(1)));
            assert_eq!(error.code, RPC_CODE_INVALID_REQUEST);
        }
        other => panic!("expected invalid_request before hello, got {other:?}"),
    }
    assert!(
        bad_first.recv_frame().await.is_none(),
        "connection must close after handshake violation"
    );

    // Binary frames are rejected cleanly with invalid_request.
    let mut bin_client = WsTestClient::connect(ws_addr, None).await.unwrap();
    let _ = bin_client.hello(1).await;
    bin_client
        .ws
        .send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    match bin_client.recv_frame().await {
        Some(RpcFrame::Response(RpcResponse::Err { id, error })) => {
            assert_eq!(id, None);
            assert_eq!(error.code, RPC_CODE_INVALID_REQUEST);
        }
        other => panic!("expected invalid_request for binary frame, got {other:?}"),
    }

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn ws_rpc_roundtrip_live_event_push_and_graceful_shutdown() {
    let temp = ShortTempDir::new("live");
    let config = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_ws_listen("127.0.0.1:0".parse().unwrap())
        .unwrap();

    // Seed one Ready thread with a persisted event so we verify both historical replay and live
    // broadcast notifications (`thread.status_changed` + `focus.counts_changed`) over WebSocket.
    fs::create_dir_all(config.data_dir()).unwrap();
    let store = TursoStore::open(config.db_path()).await.unwrap();
    store.migrate().await.unwrap();

    let project_id = ProjectId::try_new("prj_seed").unwrap();
    let workspace_id = WorkspaceId::try_new("ws_seed").unwrap();
    let provider_id = ProviderInstanceId::try_new("prv_seed").unwrap();
    let thread_id = ThreadId::try_new("thr_ready_seed").unwrap();
    let turn_id = TurnId::try_new("trn_seed").unwrap();

    store
        .create_project_with_root_workspace(
            NewProject {
                id: project_id.clone(),
                environment_id: EnvironmentId::local(),
                name: "seeded".to_owned(),
                root_path: temp.repo_dir().to_string_lossy().into_owned(),
                default_base_ref: "main".to_owned(),
                shared_config_json: "{}".to_owned(),
                created_at_ms: 1_000,
            },
            harn_store::NewRootWorkspace {
                id: workspace_id.clone(),
                branch_or_change: "main".into(),
            },
        )
        .await
        .unwrap();
    store
        .create_provider_instance(NewProviderInstance {
            id: provider_id.clone(),
            driver_kind: DriverKind::Codex,
            label: "Codex Seed".to_owned(),
            isolation: harn_protocol::HomeIsolation::HostDefault,
            worker_access: Default::default(),
            system_prompt: None,
            created_at_ms: 1_200,
        })
        .await
        .unwrap();
    store
        .create_thread(
            None,
            NewThread {
                role: harn_protocol::ThreadRole::User,
                id: thread_id.clone(),
                workspace_id: workspace_id.clone(),
                parent_thread_id: None,
                provider_instance_id: provider_id.clone(),
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: Some("auto".to_owned()),
                provider_session_id: None,
                title: "Seeded Ready Thread".to_owned(),
                created_at_ms: 1_300,
            },
        )
        .await
        .unwrap();
    let running = ThreadStatus::Running {
        turn_id: turn_id.clone(),
    };
    store
        .transition_thread_status(None, &thread_id, &ThreadStatus::Idle, running.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(None, &thread_id, &running, ThreadStatus::Ready)
        .await
        .unwrap();
    store
        .append_event(NewEvent {
            thread_id: thread_id.clone(),
            turn_id: Some(turn_id),
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: "hello from store".to_owned(),
                context: None,
            }),
            created_at_ms: 1_400,
        })
        .await
        .unwrap();

    let server = DaemonServer::start_with_store(&config, store)
        .await
        .unwrap();
    let ws_addr = server.ws_local_addr().unwrap();

    // Client A subscribes from seq 0 and verifies replay + initial projection snapshot.
    let mut subscriber = WsTestClient::connect(ws_addr, Some("http://localhost:5173"))
        .await
        .unwrap();
    let hello = subscriber.hello(1).await;
    assert_eq!(hello.latest_event_seq, EventSeq::new(1));

    let sub_res: SystemSubscribeEventsResult = subscriber
        .call_ok(
            2,
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::new(0),
                workspace_id: None,
            }),
        )
        .await;
    assert_eq!(sub_res.latest_event_seq, hello.latest_event_seq);
    // Replay + full initial projection burst must arrive on the wire BEFORE `subscribe_events` resolves.
    assert_eq!(
        subscriber
            .buffered_notifications
            .iter()
            .map(|notif| notif.method.as_str())
            .collect::<Vec<_>>(),
        vec![
            NOTIF_EVENT_APPENDED,
            harn_protocol::NOTIF_CATALOG_SNAPSHOT,
            NOTIF_THREAD_STATUS_CHANGED,
            NOTIF_FOCUS_COUNTS_CHANGED,
            harn_protocol::NOTIF_QUOTA_UPDATED,
            harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END,
        ]
    );

    let replayed_event = subscriber.recv_notification().await;
    assert_eq!(replayed_event.method, NOTIF_EVENT_APPENDED);
    let replayed_payload: EventAppendedNotification =
        serde_json::from_value(replayed_event.params.expect("event.appended params")).unwrap();
    assert_eq!(replayed_payload.seq, EventSeq::new(1));
    assert_eq!(replayed_payload.thread_id, thread_id);
    assert_eq!(
        replayed_payload.payload,
        EventPayload::UserMessage(UserMessageEvent {
            client_request_id: None,
            text: "hello from store".to_owned(),
            context: None,
        })
    );
    let catalog = subscriber.recv_notification().await;
    assert_eq!(catalog.method, harn_protocol::NOTIF_CATALOG_SNAPSHOT);
    let snapshot: harn_protocol::CatalogSnapshotNotification =
        serde_json::from_value(catalog.params.unwrap()).unwrap();
    assert_eq!(snapshot.projects[0].id, project_id);
    assert_eq!(snapshot.workspaces[0].id, workspace_id);
    assert_eq!(snapshot.threads[0].id, thread_id);
    assert_eq!(snapshot.threads[0].status, ThreadStatus::Ready);
    assert_eq!(snapshot.provider_instances[0].id, provider_id);
    let initial_status = subscriber.recv_notification().await;
    assert_eq!(initial_status.method, NOTIF_THREAD_STATUS_CHANGED);
    let initial_focus = subscriber.recv_notification().await;
    assert_eq!(initial_focus.method, NOTIF_FOCUS_COUNTS_CHANGED);
    assert_eq!(
        subscriber.recv_notification().await.method,
        harn_protocol::NOTIF_QUOTA_UPDATED
    );
    assert_eq!(
        subscriber.recv_notification().await.method,
        harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END
    );

    // Client B executes Gate 1 CRUD + mark_read over WebSocket, triggering live broadcasts to A.
    let mut actor = WsTestClient::connect(ws_addr, Some("http://localhost:5173"))
        .await
        .unwrap();
    let _ = actor.hello(1).await;

    let _: serde_json::Value = actor
        .call_ok(
            2,
            METHOD_THREAD_MARK_READ,
            Some(ThreadMarkReadParams {
                mode: harn_protocol::MarkReadMode::Explicit,
                thread_id: thread_id.clone(),
            }),
        )
        .await;

    let live_status = subscriber.recv_notification().await;
    assert_eq!(live_status.method, NOTIF_THREAD_STATUS_CHANGED);
    let live_focus = subscriber.recv_notification().await;
    assert_eq!(live_focus.method, NOTIF_FOCUS_COUNTS_CHANGED);

    // Verify full empty-DB style creation chain over WebSocket: project -> workspace -> provider -> thread.
    let extra_repo = temp.root.join("extra-repo");
    fs::create_dir_all(&extra_repo).unwrap();
    let proj: ProjectAddResult = actor
        .call_ok(
            3,
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: extra_repo.to_string_lossy().into_owned(),
                name: Some("extra-repo".to_owned()),
                default_base_ref: Some("main".to_owned()),
            }),
        )
        .await;
    let provider: harn_protocol::ProviderInstance = actor
        .call_ok(
            5,
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Codex · Live Test".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: harn_protocol::HomeIsolation::Managed,
            }),
        )
        .await;
    let created: ThreadCreateResult = actor
        .call_ok(
            6,
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: proj.workspace.id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: Some("auto".to_owned()),
                title: Some("WS Thread".to_owned()),
            }),
        )
        .await;
    assert_eq!(created.thread.title, "WS Thread");
    for kind in [
        "project_upserted",
        "workspace_upserted",
        "provider_instance_upserted",
        "thread_upserted",
    ] {
        let change = subscriber.recv_notification().await;
        assert_eq!(change.method, harn_protocol::NOTIF_CATALOG_CHANGED);
        assert_eq!(change.params.unwrap()["kind"], kind);
        if kind == "provider_instance_upserted" {
            assert_eq!(
                subscriber.recv_notification().await.method,
                harn_protocol::NOTIF_QUOTA_UPDATED
            );
        }
    }

    let listed: ThreadListResult = actor
        .call_ok::<serde_json::Value, _>(
            7,
            METHOD_THREAD_LIST,
            Some(serde_json::json!({ "workspace_id": proj.workspace.id })),
        )
        .await;
    assert_eq!(listed.threads.len(), 1);

    // Park a raw TCP peer mid-upgrade (partial HTTP request, never finished) to ensure shutdown
    // cancels the 5-second handshake promptly rather than waiting out the handshake timeout.
    let mut stalled_tcp = TcpStream::connect(ws_addr).await.unwrap();
    stalled_tcp
        .write_all(b"GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();
    stalled_tcp.flush().await.unwrap();

    time::timeout(Duration::from_secs(2), server.shutdown())
        .await
        .expect("daemon shutdown with active ws clients and stalled handshake must finish < 2s")
        .unwrap();

    // Active WebSocket subscribers must observe a clean server Close frame after daemon shutdown.
    let after_shutdown = time::timeout(Duration::from_secs(2), subscriber.ws.next()).await;
    match after_shutdown {
        Ok(Some(Ok(Message::Close(_)))) => {}
        other => panic!("expected graceful Close frame after daemon shutdown, got {other:?}"),
    }
}

struct BlockingProbeDriver {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl AgentDriver for BlockingProbeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Codex
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        harn_agent::codex::CodexDriver::new().instance_profile()
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        Box::pin(async move {
            entered.notify_waiters();
            release.notified().await;
            Ok(DriverHealth {
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                kind: DriverKind::Codex,
                agent_name: Some("Codex".to_owned()),
                cli_version: Some("1.0".to_owned()),
                auth: AuthStatus::Unknown,
                models: Vec::new(),
                allowed_permission_modes: Vec::new(),
                default_permission_mode: Some("auto".to_owned()),
                quota: None,
            })
        })
    }

    fn start_session(
        &self,
        _spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        Box::pin(async {
            Err(DriverError::CliNotInstalled {
                driver: DriverKind::Codex,
                detail: "unused".to_owned(),
                install_hint: None,
            })
        })
    }
}

#[tokio::test]
async fn ws_concurrent_rpc_dispatch_unblocks_fast_queries_and_shuts_down_cleanly() {
    let temp = ShortTempDir::new("wsconc");
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut drivers = DriverRegistry::empty();
    drivers.register(Arc::new(BlockingProbeDriver {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    }));

    let config = DaemonConfig::from_data_dir(temp.data_dir())
        .unwrap()
        .with_ws_listen("127.0.0.1:0".parse().unwrap())
        .unwrap();
    let server = DaemonServer::start_with_drivers(&config, drivers)
        .await
        .expect("daemon with ws and blocking probe driver should start");
    let ws_addr = server.ws_local_addr().expect("ws addr should be bound");

    let mut client = WsTestClient::connect(ws_addr, None).await.unwrap();
    let _ = client.hello(1).await;

    let prov: harn_protocol::ProviderInstance = client
        .call_ok(
            2,
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Slow Codex".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: harn_protocol::HomeIsolation::Managed,
            }),
        )
        .await;

    // 1. Send slow `provider.probe_health` (id 10) WITHOUT waiting for its response, then
    //    immediately send fast `system.status` (id 11) and `project.list` (id 12) on the SAME WS.
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(10),
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(
                serde_json::to_value(ProviderProbeHealthParams {
                    instance_id: prov.id,
                    model_id: None,
                    freshness: ProbeFreshness::ForceRefresh,
                })
                .unwrap(),
            ),
        )))
        .await;

    // Wait until the slow probe is genuinely blocked inside the driver.
    time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("blocking driver probe should start");

    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(11),
            METHOD_SYSTEM_STATUS,
            None,
        )))
        .await;
    client
        .send_frame(&RpcFrame::Request(RpcRequest::new(
            RequestId::Int(12),
            METHOD_PROJECT_LIST,
            Some(serde_json::to_value(ProjectListParams::default()).unwrap()),
        )))
        .await;

    // Both fast responses MUST arrive promptly out-of-order while id 10 is still blocked.
    let mut received_ids = Vec::new();
    for _ in 0..2 {
        let frame = time::timeout(Duration::from_secs(2), client.recv_frame())
            .await
            .expect("fast RPC must not be head-of-line blocked by slow provider.probe_health");
        match frame {
            Some(RpcFrame::Response(RpcResponse::Ok { id, result })) => {
                if id == RequestId::Int(11) {
                    let _: SystemStatusResult = serde_json::from_value(result).unwrap();
                } else if id == RequestId::Int(12) {
                    let projects: ProjectListResult = serde_json::from_value(result).unwrap();
                    assert!(projects.projects.is_empty());
                } else {
                    panic!("unexpected response id while probe still blocked: {id:?}");
                }
                received_ids.push(id);
            }
            other => panic!("expected fast ok response, got {other:?}"),
        }
    }
    assert!(received_ids.contains(&RequestId::Int(11)));
    assert!(received_ids.contains(&RequestId::Int(12)));

    // 2. Shut down the daemon WHILE id 10 is STILL blocked inside the driver!
    //    Must abort both connection cancelable task and health_cache singleflight task cleanly
    //    with zero `StoreShutdownPending` ref leaks.
    time::timeout(Duration::from_secs(2), server.shutdown())
        .await
        .expect("shutdown while slow probe is in flight must complete < 2s")
        .expect("shutdown must reclaim unique Arc<TursoStore> without leaking refs");
}
