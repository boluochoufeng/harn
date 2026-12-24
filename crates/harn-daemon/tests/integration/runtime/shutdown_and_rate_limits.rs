//! Shutdown drain, stale-session retry abort, and rate-limit/auth invalidation tests.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverEvent, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, EventStream, SessionStartSpec, TurnFailure,
    TurnFailureKind, TurnRequest,
};
use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_ledger::QuotaDisplayState;
use harn_protocol::{
    ApprovalDecision, ApprovalId, DriverKind, HomeIsolation, METHOD_PROJECT_ADD,
    METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA,
    METHOD_THREAD_CREATE, METHOD_THREAD_LIST, METHOD_THREAD_SEND_MESSAGE, ProbeFreshness,
    ProjectAddParams, ProjectAddResult, ProviderAddInstanceParams, ProviderHealthStatus,
    ProviderProbeHealthParams, ProviderRefreshQuotaParams, QuotaBucket, QuotaSnapshot, QuotaWindow,
    ThreadCreateParams, ThreadCreateResult, ThreadListParams, ThreadListResult,
    ThreadSendMessageParams, ThreadSendMessageResult, ThreadStatus, TurnId,
};
use tokio::sync::{Notify, mpsc};
use tokio::time;

use crate::common::{MpscEventStream, RpcClient, ShortTempDir};

/// Session scriptable to block on the Nth `send_turn`, return `SessionClosed` on the Nth send,
/// or emit a terminal `TurnFailed` event for shutdown/rate-limit/auth regression tests.
struct ScriptedShutdownDriver {
    start_calls: Arc<AtomicUsize>,
    send_calls: Arc<AtomicUsize>,
    second_start_entered: Arc<Notify>,
    second_start_gate: Arc<Mutex<Option<Arc<Notify>>>>,
    second_send_entered: Arc<Notify>,
    second_send_block: Arc<Mutex<Option<Arc<Notify>>>>,
    second_send_returns_closed: Arc<Mutex<bool>>,
    first_turn_release: Arc<Mutex<Option<Arc<Notify>>>>,
    first_turn_failure: Arc<Mutex<Option<TurnFailure>>>,
    probe_calls: Arc<AtomicUsize>,
    probe_version: Arc<Mutex<String>>,
    refresh_entered: Arc<Notify>,
    refresh_gate: Arc<Mutex<Option<Arc<Notify>>>>,
}

impl ScriptedShutdownDriver {
    fn new() -> Self {
        Self {
            start_calls: Arc::new(AtomicUsize::new(0)),
            send_calls: Arc::new(AtomicUsize::new(0)),
            second_start_entered: Arc::new(Notify::new()),
            second_start_gate: Arc::new(Mutex::new(None)),
            second_send_entered: Arc::new(Notify::new()),
            second_send_block: Arc::new(Mutex::new(None)),
            second_send_returns_closed: Arc::new(Mutex::new(false)),
            first_turn_release: Arc::new(Mutex::new(None)),
            first_turn_failure: Arc::new(Mutex::new(None)),
            probe_calls: Arc::new(AtomicUsize::new(0)),
            probe_version: Arc::new(Mutex::new("v1".to_owned())),
            refresh_entered: Arc::new(Notify::new()),
            refresh_gate: Arc::new(Mutex::new(None)),
        }
    }
}

struct ScriptedShutdownSession {
    sid: String,
    send_calls: Arc<AtomicUsize>,
    second_send_entered: Arc<Notify>,
    second_send_block: Arc<Mutex<Option<Arc<Notify>>>>,
    second_send_returns_closed: Arc<Mutex<bool>>,
    first_turn_release: Arc<Mutex<Option<Arc<Notify>>>>,
    first_turn_failure: Arc<Mutex<Option<TurnFailure>>>,
}

impl AgentSession for ScriptedShutdownSession {
    fn provider_session_id(&self) -> Option<&str> {
        Some(&self.sid)
    }

    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>> {
        let n = self.send_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let second_send_entered = Arc::clone(&self.second_send_entered);
        let second_send_block = Arc::clone(&self.second_send_block);
        let second_send_returns_closed = Arc::clone(&self.second_send_returns_closed);
        let first_turn_release = Arc::clone(&self.first_turn_release);
        let first_turn_failure = Arc::clone(&self.first_turn_failure);
        Box::pin(async move {
            if n == 2 {
                if *second_send_returns_closed
                    .lock()
                    .expect("second_send_returns_closed mutex poisoned")
                {
                    return Err(DriverError::SessionClosed);
                }
                let gate = second_send_block
                    .lock()
                    .expect("second_send_block mutex poisoned")
                    .clone();
                if let Some(g) = gate {
                    second_send_entered.notify_one();
                    g.notified().await;
                }
            }
            let (tx, rx) = mpsc::unbounded_channel();
            let release_gate = if n == 1 {
                first_turn_release
                    .lock()
                    .expect("first_turn_release mutex poisoned")
                    .take()
            } else {
                None
            };
            let failure = if n == 1 {
                first_turn_failure
                    .lock()
                    .expect("first_turn_failure mutex poisoned")
                    .take()
            } else {
                None
            };
            let terminal = match failure {
                Some(failure) => DriverEvent::TurnFailed {
                    turn_id: request.turn_id,
                    failure,
                    duration_ms: Some(1),
                },
                None => DriverEvent::TurnCompleted {
                    turn_id: request.turn_id,
                    duration_ms: Some(1),
                },
            };
            if let Some(gate) = release_gate {
                tokio::spawn(async move {
                    gate.notified().await;
                    let _ = tx.send(Ok(terminal));
                });
            } else {
                let _ = tx.send(Ok(terminal));
            }
            let stream: EventStream = Box::pin(MpscEventStream { rx });
            Ok(stream)
        })
    }

    fn resolve_approval(
        &self,
        _approval_id: &ApprovalId,
        _decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn answer_question(
        &self,
        _approval_id: &ApprovalId,
        _answers: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn cancel_turn(&self, _turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>> {
        Box::pin(async { Ok(()) })
    }
}

impl AgentDriver for ScriptedShutdownDriver {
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
        let probe_calls = Arc::clone(&self.probe_calls);
        let probe_version = Arc::clone(&self.probe_version);
        Box::pin(async move {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            let ver = probe_version
                .lock()
                .expect("probe_version mutex poisoned")
                .clone();
            Ok(DriverHealth {
                kind: DriverKind::Codex,
                agent_name: Some("Codex".to_owned()),
                cli_version: Some(ver),
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                auth: AuthStatus::Authenticated {
                    auth_mode: "chatgpt".to_owned(),
                    plan_type: None,
                },
                models: Vec::new(),
                allowed_permission_modes: Vec::new(),
                default_permission_mode: Some("auto".to_owned()),
                quota: None,
            })
        })
    }

    fn refresh_quota(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<Option<QuotaSnapshot>, DriverError>> {
        let entered = Arc::clone(&self.refresh_entered);
        let gate = self
            .refresh_gate
            .lock()
            .expect("refresh_gate mutex poisoned")
            .clone();
        Box::pin(async move {
            entered.notify_waiters();
            if let Some(g) = gate {
                g.notified().await;
            }
            Ok(Some(QuotaSnapshot {
                model_groups: Vec::new(),
                plan_type: Some("pro".to_owned()),
                ordinary_usage_allowed: Some(true),
                buckets: vec![QuotaBucket {
                    limit_id: "codex".to_owned(),
                    limit_name: Some("Codex".to_owned()),
                    primary: Some(QuotaWindow {
                        used_percent: 10,
                        window_duration_mins: Some(300),
                        resets_at_ms: None,
                    }),
                    secondary: None,
                    credits: None,
                    spend_control_reached: Some(false),
                    plan_type: Some("pro".to_owned()),
                    rate_limit_reached_type: None,
                }],
            }))
        })
    }

    fn start_session(
        &self,
        _spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        let n = self.start_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let second_start_entered = Arc::clone(&self.second_start_entered);
        let second_start_gate = Arc::clone(&self.second_start_gate);
        let send_calls = Arc::clone(&self.send_calls);
        let second_send_entered = Arc::clone(&self.second_send_entered);
        let second_send_block = Arc::clone(&self.second_send_block);
        let second_send_returns_closed = Arc::clone(&self.second_send_returns_closed);
        let first_turn_release = Arc::clone(&self.first_turn_release);
        let first_turn_failure = Arc::clone(&self.first_turn_failure);
        Box::pin(async move {
            if n == 2 {
                let gate = second_start_gate
                    .lock()
                    .expect("second_start_gate mutex poisoned")
                    .clone();
                if let Some(g) = gate {
                    second_start_entered.notify_waiters();
                    g.notified().await;
                }
            }
            Ok(Box::new(ScriptedShutdownSession {
                sid: format!("scripted-sid-{n}"),
                send_calls,
                second_send_entered,
                second_send_block,
                second_send_returns_closed,
                first_turn_release,
                first_turn_failure,
            }) as Box<dyn AgentSession>)
        })
    }
}

#[tokio::test]
async fn shutdown_unblocks_stalled_queued_send_and_aborts_stale_session_retry() {
    // Part 1: Auto-queued successor blocked inside `session.send_turn` must release the session
    // slot immediately on shutdown instead of deadlocking `DaemonRuntime::shutdown()`.
    {
        let temp = ShortTempDir::new("qshut");
        let repo = temp.make_dir("repo");
        let driver = Arc::new(ScriptedShutdownDriver::new());
        let release_turn1 = Arc::new(Notify::new());
        let stall_gate = Arc::new(Notify::new());
        *driver.first_turn_release.lock().unwrap() = Some(Arc::clone(&release_turn1));
        *driver.second_send_block.lock().unwrap() = Some(Arc::clone(&stall_gate));

        let mut registry = DriverRegistry::empty();
        registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
        let server = DaemonServer::start_with_drivers(
            &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
            registry,
        )
        .await
        .unwrap();

        let mut client = RpcClient::connect(server.socket_path()).await;
        let project: ProjectAddResult = client
            .call(
                METHOD_PROJECT_ADD,
                Some(ProjectAddParams {
                    root_path: repo.display().to_string(),
                    name: Some("QShut".to_owned()),
                    default_base_ref: None,
                }),
            )
            .await;
        let provider: harn_protocol::ProviderInstance = client
            .call(
                METHOD_PROVIDER_ADD_INSTANCE,
                Some(ProviderAddInstanceParams {
                    driver_kind: DriverKind::Codex,
                    settings: harn_protocol::ProviderSettings {
                        label: "Codex".to_owned(),
                        system_prompt: None,
                        worker_access: Default::default(),
                    },
                    isolation: HomeIsolation::HostDefault,
                }),
            )
            .await;
        let thread: ThreadCreateResult = client
            .call(
                METHOD_THREAD_CREATE,
                Some(ThreadCreateParams {
                    client_request_id: None,
                    workspace_id: project.workspace.id,
                    provider_instance_id: provider.id,
                    model_id: None,
                    permission_mode: Some("auto".to_owned()),
                    title: None,
                }),
            )
            .await;

        // Start turn 1 (held open by `release_turn1`), enqueue turn 2 while turn 1 is running,
        // then release turn 1 so the stream consumer's automatic queue dispatch enters the stalled
        // `session.send_turn` in a background launch.
        let turn1: ThreadSendMessageResult = client
            .call(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    client_request_id: None,
                    thread_id: thread.thread.id.clone(),
                    text: "turn 1".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;

        let _: harn_protocol::ThreadQueue = client
            .call(
                harn_protocol::METHOD_THREAD_QUEUE,
                Some(harn_protocol::ThreadQueueParams {
                    thread_id: thread.thread.id.clone(),
                    revision: 0,
                    action: harn_protocol::QueueAction::Enqueue {
                        client_request_id: None,
                        turn_id: turn1.turn_id,
                        message: harn_protocol::QueuedMessage {
                            text: "turn 2 auto-queued stalled".to_owned(),
                            context: None,
                            reasoning_effort: None,
                        },
                    },
                }),
            )
            .await;

        let second_entered = Arc::clone(&driver.second_send_entered);
        let busy = client
            .call_err(harn_protocol::METHOD_SYSTEM_SHUTDOWN, None::<()>)
            .await;
        assert!(matches!(
            busy.kind(),
            Some(harn_protocol::RpcErrorKind::DaemonBusy {
                active_turns: 1,
                ..
            })
        ));
        release_turn1.notify_one();
        time::timeout(Duration::from_secs(2), second_entered.notified())
            .await
            .expect("auto-queued turn 2 should enter stalled session.send_turn");
        let busy = client
            .call_err(harn_protocol::METHOD_SYSTEM_SHUTDOWN, None::<()>)
            .await;
        assert!(matches!(
            busy.kind(),
            Some(harn_protocol::RpcErrorKind::DaemonBusy {
                active_turns: 1,
                active_operations: 1..
            })
        ));
        drop(client);

        time::timeout(Duration::from_secs(2), server.shutdown())
            .await
            .expect("shutdown must not hang while auto-queued send_turn holds slot write guard")
            .expect("shutdown should complete cleanly");
    }

    // Part 2: Stale-session replacement (`driver.start_session` retry) must abort on shutdown
    // instead of blocking teardown or submitting a prompt after shutdown begins.
    {
        let temp = ShortTempDir::new("rshut");
        let repo = temp.make_dir("repo");
        let driver = Arc::new(ScriptedShutdownDriver::new());
        let retry_gate = Arc::new(Notify::new());
        *driver.second_send_returns_closed.lock().unwrap() = true;
        *driver.second_start_gate.lock().unwrap() = Some(Arc::clone(&retry_gate));

        let mut registry = DriverRegistry::empty();
        registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
        let server = DaemonServer::start_with_drivers(
            &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
            registry,
        )
        .await
        .unwrap();

        let mut client = RpcClient::connect(server.socket_path()).await;
        let project: ProjectAddResult = client
            .call(
                METHOD_PROJECT_ADD,
                Some(ProjectAddParams {
                    root_path: repo.display().to_string(),
                    name: Some("RShut".to_owned()),
                    default_base_ref: None,
                }),
            )
            .await;
        let provider: harn_protocol::ProviderInstance = client
            .call(
                METHOD_PROVIDER_ADD_INSTANCE,
                Some(ProviderAddInstanceParams {
                    driver_kind: DriverKind::Codex,
                    settings: harn_protocol::ProviderSettings {
                        label: "Codex".to_owned(),
                        system_prompt: None,
                        worker_access: Default::default(),
                    },
                    isolation: HomeIsolation::HostDefault,
                }),
            )
            .await;
        let thread: ThreadCreateResult = client
            .call(
                METHOD_THREAD_CREATE,
                Some(ThreadCreateParams {
                    client_request_id: None,
                    workspace_id: project.workspace.id,
                    provider_instance_id: provider.id,
                    model_id: None,
                    permission_mode: Some("auto".to_owned()),
                    title: None,
                }),
            )
            .await;

        let _: ThreadSendMessageResult = client
            .call(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    client_request_id: None,
                    thread_id: thread.thread.id.clone(),
                    text: "turn 1".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        let deadline = time::Instant::now() + Duration::from_secs(2);
        loop {
            let list: ThreadListResult = client
                .call(METHOD_THREAD_LIST, Some(ThreadListParams::default()))
                .await;
            if list.threads[0].status == ThreadStatus::Ready {
                break;
            }
            assert!(time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(10)).await;
        }

        let retry_entered = Arc::clone(&driver.second_start_entered);
        let sock = server.socket_path().to_path_buf();
        let tid = thread.thread.id.clone();
        let _sender = tokio::spawn(async move {
            let mut c = RpcClient::connect(&sock).await;
            let _ = c
                .call_raw(
                    METHOD_THREAD_SEND_MESSAGE,
                    Some(ThreadSendMessageParams {
                        client_request_id: None,
                        thread_id: tid,
                        text: "turn 2 triggers stale retry".to_owned(),
                        context: None,
                        reasoning_effort: None,
                    }),
                )
                .await;
        });
        retry_entered.notified().await;
        drop(client);

        time::timeout(Duration::from_secs(2), server.shutdown())
            .await
            .expect("shutdown must abort paused stale-session replacement promptly")
            .expect("shutdown should succeed cleanly");
        assert_eq!(
            driver.send_calls.load(Ordering::SeqCst),
            2,
            "shutdown must prevent submitting a third prompt onto a replacement session"
        );
    }
}

#[tokio::test]
async fn older_quota_request_cannot_clear_rate_limit_mark_and_unauthorized_invalidates_health() {
    let temp = ShortTempDir::new("rlmark");
    let repo = temp.make_dir("repo");
    let driver = Arc::new(ScriptedShutdownDriver::new());

    let mut registry = DriverRegistry::empty();
    registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        registry,
    )
    .await
    .unwrap();

    let mut client = RpcClient::connect(server.socket_path()).await;
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.display().to_string(),
                name: Some("RLMark".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let provider = client
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Codex".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;
    let thread = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: project.workspace.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: None,
                permission_mode: Some("auto".to_owned()),
                title: None,
            }),
        )
        .await
        .thread;

    // 1. Start slow `provider.refresh_quota` (ticket 1), pause before driver returns.
    let refresh_gate = Arc::new(Notify::new());
    *driver.refresh_gate.lock().unwrap() = Some(Arc::clone(&refresh_gate));
    let refresh_entered = Arc::clone(&driver.refresh_entered);
    let sock = server.socket_path().to_path_buf();
    let pid = provider.id.clone();
    let slow_refresh = tokio::spawn(async move {
        let mut c = RpcClient::connect(&sock).await;
        c.call::<_, harn_protocol::ProviderQuota>(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams { instance_id: pid }),
        )
        .await
    });
    refresh_entered.notified().await;

    // 2. While refresh is in flight, a turn fails with `RateLimited` -> advances ticket and marks
    //    the account rate-limited in QuotaTracker.
    let future_reset_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
        + 600_000;
    *driver.first_turn_failure.lock().unwrap() = Some(TurnFailure {
        kind: TurnFailureKind::RateLimited {
            reset_at_ms: Some(future_reset_ms),
        },
        message: "usage limit exceeded".to_owned(),
        additional_details: None,
    });
    let _: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thread.id.clone(),
                text: "hit rate limit".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    let deadline = time::Instant::now() + Duration::from_secs(2);
    loop {
        if matches!(
            server.quota_state(&provider.id),
            QuotaDisplayState::RateLimited { .. }
        ) {
            break;
        }
        assert!(time::Instant::now() < deadline);
        time::sleep(Duration::from_millis(10)).await;
    }

    // 3. Release older `refresh_quota` (10% available): it must NOT clear RateLimited and must
    //    NOT fabricate a fresh snapshot when no prior snapshot existed.
    refresh_gate.notify_waiters();
    let refresh_res = slow_refresh.await.unwrap();
    assert!(
        refresh_res.snapshot.is_none(),
        "rejected refresh with no prior snapshot must not fabricate fresh quota"
    );
    assert!(
        matches!(
            server.quota_state(&provider.id),
            QuotaDisplayState::RateLimited { .. }
        ),
        "older quota refresh must not clear newer rate-limit mark"
    );

    // 4. Terminal `TurnFailureKind::Unauthorized` invalidates cached health so the next
    //    `CachedOrProbe` re-probes instead of serving stale cached health for 5 minutes.
    let h1: harn_protocol::ProviderInstanceHealth = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: provider.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(driver.probe_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        &h1.health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("v1")
    ));

    // Create a second thread whose first turn fails with Unauthorized.
    driver.send_calls.store(0, Ordering::SeqCst);
    *driver.first_turn_failure.lock().unwrap() = Some(TurnFailure {
        kind: TurnFailureKind::Unauthorized {
            guidance: harn_agent::build_auth_guidance(harn_protocol::DriverKind::Codex, None, None),
        },
        message: "token expired".to_owned(),
        additional_details: None,
    });
    *driver.probe_version.lock().unwrap() = "v2-after-unauth".to_owned();
    let thread2 = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: project.workspace.id,
                provider_instance_id: provider.id.clone(),
                model_id: None,
                permission_mode: Some("auto".to_owned()),
                title: None,
            }),
        )
        .await
        .thread;
    let _: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thread2.id.clone(),
                text: "trigger unauthorized".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    let deadline = time::Instant::now() + Duration::from_secs(2);
    loop {
        let list: ThreadListResult = client
            .call(METHOD_THREAD_LIST, Some(ThreadListParams::default()))
            .await;
        if list
            .threads
            .iter()
            .any(|t| t.id == thread2.id && matches!(t.status, ThreadStatus::Error { .. }))
        {
            break;
        }
        assert!(time::Instant::now() < deadline);
        time::sleep(Duration::from_millis(10)).await;
    }

    let h2: harn_protocol::ProviderInstanceHealth = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: provider.id,
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(
        driver.probe_calls.load(Ordering::SeqCst),
        2,
        "terminal Unauthorized turn failure must invalidate cached health"
    );
    assert!(matches!(
        &h2.health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("v2-after-unauth")
    ));

    drop(client);
    server.shutdown().await.unwrap();
}
