//! Provider health cache singleflight, concurrency, and ACP permission-mode resolution tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_agent::acp::{AcpAgent, AcpDriver};
use harn_agent::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverError, DriverHealth,
    DriverInstanceProfile, DriverProbeSpec, SessionStartSpec,
};
use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    CatalogChangedNotification, DriverKind, EventSeq, HomeIsolation, METHOD_PROJECT_ADD,
    METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH,
    METHOD_PROVIDER_REFRESH_QUOTA, METHOD_PROVIDER_REMOVE_INSTANCE, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    METHOD_THREAD_CREATE, METHOD_THREAD_DELETE, NOTIF_CATALOG_CHANGED, NOTIF_FOCUS_COUNTS_CHANGED,
    NOTIF_QUOTA_UPDATED, PermissionModeOption, ProbeFreshness, ProjectAddParams, ProjectAddResult,
    ProviderAddInstanceParams, ProviderHealthStatus, ProviderProbeHealthParams,
    ProviderRefreshQuotaParams, ProviderRemoveInstanceParams, ProviderRemoveInstanceResult,
    QuotaBucket, QuotaSnapshot, QuotaWindow, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_NOT_FOUND, SystemSubscribeEventsParams,
    SystemSubscribeEventsResult, ThreadCreateParams, ThreadCreateResult, ThreadDeleteParams,
    ThreadDeleteResult,
};
use tokio::sync::Notify;
use tokio::time;

use crate::common::{RpcClient, ShortTempDir};

struct BarrierProbeDriver {
    kind: DriverKind,
    probe_calls: Arc<AtomicUsize>,
    probe_version: Arc<Mutex<String>>,
    probe_quota_percent: Arc<Mutex<u32>>,
    probe_entered: Arc<Notify>,
    probe_gate: Arc<Mutex<Option<Arc<Notify>>>>,
    concurrency_barrier: Arc<Mutex<Option<Arc<tokio::sync::Barrier>>>>,
}

impl BarrierProbeDriver {
    fn new(kind: DriverKind, initial_version: &str) -> Self {
        Self {
            kind,
            probe_calls: Arc::new(AtomicUsize::new(0)),
            probe_version: Arc::new(Mutex::new(initial_version.to_owned())),
            probe_quota_percent: Arc::new(Mutex::new(15)),
            probe_entered: Arc::new(Notify::new()),
            probe_gate: Arc::new(Mutex::new(None)),
            concurrency_barrier: Arc::new(Mutex::new(None)),
        }
    }
}

impl AgentDriver for BarrierProbeDriver {
    fn executable(&self) -> std::path::PathBuf {
        match self.kind {
            DriverKind::Codex => "/bin/echo",
            _ => "/missing/harn-test/agy",
        }
        .into()
    }

    fn kind(&self) -> DriverKind {
        self.kind
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        if self.kind == DriverKind::Agy {
            AcpDriver::new(AcpAgent::Agy).instance_profile()
        } else {
            harn_agent::codex::CodexDriver::new().instance_profile()
        }
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        let kind = self.kind;
        let probe_calls = Arc::clone(&self.probe_calls);
        let probe_version = Arc::clone(&self.probe_version);
        let probe_quota_percent = Arc::clone(&self.probe_quota_percent);
        let probe_entered = Arc::clone(&self.probe_entered);
        let gate = self
            .probe_gate
            .lock()
            .expect("probe_gate mutex poisoned")
            .clone();
        let barrier = self
            .concurrency_barrier
            .lock()
            .expect("concurrency_barrier mutex poisoned")
            .clone();
        Box::pin(async move {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            probe_entered.notify_waiters();
            if let Some(b) = barrier {
                b.wait().await;
            }
            if let Some(g) = gate {
                g.notified().await;
            }
            let version = probe_version
                .lock()
                .expect("probe_version mutex poisoned")
                .clone();
            let used_percent = *probe_quota_percent
                .lock()
                .expect("probe_quota_percent mutex poisoned");
            Ok(DriverHealth {
                supports_system_prompt_append: None,
                quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                tier: None,
                kind,
                agent_name: Some(format!("{kind:?}")),
                cli_version: Some(version),
                auth: AuthStatus::Authenticated {
                    auth_mode: "token".to_owned(),
                    plan_type: None,
                },
                models: Vec::new(),
                allowed_permission_modes: Vec::new(),
                default_permission_mode: (kind == DriverKind::Codex).then(|| "auto".to_owned()),
                quota: Some(QuotaSnapshot {
                    model_groups: Vec::new(),
                    plan_type: Some("pro".to_owned()),
                    ordinary_usage_allowed: Some(true),
                    buckets: vec![QuotaBucket {
                        limit_id: "primary".to_owned(),
                        limit_name: Some("Primary".to_owned()),
                        primary: Some(QuotaWindow {
                            used_percent,
                            window_duration_mins: Some(300),
                            resets_at_ms: None,
                        }),
                        secondary: None,
                        credits: None,
                        spend_control_reached: Some(false),
                        plan_type: Some("pro".to_owned()),
                        rate_limit_reached_type: None,
                    }],
                }),
            })
        })
    }

    fn refresh_quota(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<Option<QuotaSnapshot>, DriverError>> {
        let used_percent = *self
            .probe_quota_percent
            .lock()
            .expect("probe_quota_percent mutex poisoned");
        let barrier = self
            .concurrency_barrier
            .lock()
            .expect("concurrency_barrier mutex poisoned")
            .clone();
        Box::pin(async move {
            if let Some(barrier) = barrier {
                barrier.wait().await;
            }
            Ok(Some(QuotaSnapshot {
                model_groups: Vec::new(),
                plan_type: Some("pro".to_owned()),
                ordinary_usage_allowed: Some(true),
                buckets: vec![QuotaBucket {
                    limit_id: "primary".to_owned(),
                    limit_name: Some("Primary".to_owned()),
                    primary: Some(QuotaWindow {
                        used_percent,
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
        let kind = self.kind;
        Box::pin(async move {
            Err(DriverError::CliNotInstalled {
                driver: kind,
                detail: "not used in probe test".to_owned(),
                install_hint: None,
            })
        })
    }
}

#[tokio::test]
async fn provider_probe_health_caches_deduplicates_singleflight_and_probes_instances_concurrently()
{
    let temp = ShortTempDir::new("hcache");
    let codex_driver = Arc::new(BarrierProbeDriver::new(DriverKind::Codex, "codex-1.0"));
    let acp_driver = Arc::new(BarrierProbeDriver::new(DriverKind::Agy, "acp-1.0"));

    let mut registry = DriverRegistry::empty();
    registry.register(Arc::clone(&codex_driver) as Arc<dyn AgentDriver>);
    registry.register(Arc::clone(&acp_driver) as Arc<dyn AgentDriver>);

    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        registry,
    )
    .await
    .unwrap();

    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;

    let codex_inst: harn_protocol::ProviderInstance = c1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Codex A".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let acp_inst: harn_protocol::ProviderInstance = c1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                settings: harn_protocol::ProviderSettings {
                    label: "ACP B".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    // 1. Multi-instance concurrent probing: a 2-party barrier deadlocks unless Codex and ACP
    //    are probed concurrently.
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    *codex_driver.concurrency_barrier.lock().unwrap() = Some(Arc::clone(&barrier));
    *acp_driver.concurrency_barrier.lock().unwrap() = Some(Arc::clone(&barrier));

    let params = |id| ProviderProbeHealthParams {
        instance_id: id,
        model_id: None,
        freshness: ProbeFreshness::CachedOrProbe,
    };
    let (a, b): (
        harn_protocol::ProviderInstanceHealth,
        harn_protocol::ProviderInstanceHealth,
    ) = time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            c1.call(
                METHOD_PROVIDER_PROBE_HEALTH,
                Some(params(codex_inst.id.clone()))
            ),
            c2.call(
                METHOD_PROVIDER_PROBE_HEALTH,
                Some(params(acp_inst.id.clone()))
            )
        )
    })
    .await
    .unwrap();
    assert_eq!(a.instance_id, codex_inst.id);
    assert_eq!(b.instance_id, acp_inst.id);
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(acp_driver.probe_calls.load(Ordering::SeqCst), 1);

    let params = |id| ProviderRefreshQuotaParams { instance_id: id };
    let (a, b): (harn_protocol::ProviderQuota, harn_protocol::ProviderQuota) =
        time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                c1.call(
                    METHOD_PROVIDER_REFRESH_QUOTA,
                    Some(params(codex_inst.id.clone()))
                ),
                c2.call(
                    METHOD_PROVIDER_REFRESH_QUOTA,
                    Some(params(acp_inst.id.clone()))
                )
            )
        })
        .await
        .unwrap();
    assert_eq!(a.instance_id, codex_inst.id);
    assert_eq!(b.instance_id, acp_inst.id);
    *codex_driver.concurrency_barrier.lock().unwrap() = None;
    *acp_driver.concurrency_barrier.lock().unwrap() = None;

    // 2. Cache hit: a second `CachedOrProbe` call does NOT invoke either driver again.
    *codex_driver.probe_version.lock().unwrap() = "codex-2.0".to_owned();
    let cached: harn_protocol::ProviderInstanceHealth = c2
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: codex_inst.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    match &cached.health {
        ProviderHealthStatus::Healthy { cli_version, .. } => {
            assert_eq!(cli_version.as_deref(), Some("codex-1.0"));
        }
        other => panic!("expected cached Healthy status, got {other:?}"),
    }

    // 3. `provider.refresh_quota` leaves account configuration untouched
    //    without re-probing health (health response omits duplicated quota).
    *codex_driver.probe_quota_percent.lock().unwrap() = 77;
    let refreshed_quota: harn_protocol::ProviderQuota = c1
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: codex_inst.id.clone(),
            }),
        )
        .await;
    assert_eq!(
        refreshed_quota
            .snapshot
            .as_ref()
            .and_then(|q| q.buckets.first())
            .and_then(|b| b.primary.as_ref())
            .map(|w| w.used_percent),
        Some(77)
    );
    let listed: Vec<harn_protocol::ProviderInstance> =
        c1.call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>).await;
    assert_eq!(listed[0], codex_inst);
    let after_quota: harn_protocol::ProviderInstanceHealth = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: codex_inst.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        after_quota.health,
        ProviderHealthStatus::Healthy { .. }
    ));

    // 4. `ForceRefresh` bypasses cache and updates the cached snapshot to `codex-2.0`.
    let forced: harn_protocol::ProviderInstanceHealth = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: codex_inst.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 2);
    match &forced.health {
        ProviderHealthStatus::Healthy { cli_version, .. } => {
            assert_eq!(cli_version.as_deref(), Some("codex-2.0"));
        }
        other => panic!("expected forced Healthy status, got {other:?}"),
    }

    // 5. Singleflight coalescing: `ForceRefresh` on c1 + concurrent `CachedOrProbe` (for an uncached
    //    model_id on ACP) from c1 and c2 triggers only 1 underlying driver probe.
    let gate = Arc::new(Notify::new());
    *acp_driver.probe_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let acp_id = acp_inst.id.clone();

    let fut1 = c1.call::<_, harn_protocol::ProviderInstanceHealth>(
        METHOD_PROVIDER_PROBE_HEALTH,
        Some(ProviderProbeHealthParams {
            instance_id: acp_id.clone(),
            model_id: Some("claude-opus".to_owned()),
            freshness: ProbeFreshness::CachedOrProbe,
        }),
    );
    let fut2 = c2.call::<_, harn_protocol::ProviderInstanceHealth>(
        METHOD_PROVIDER_PROBE_HEALTH,
        Some(ProviderProbeHealthParams {
            instance_id: acp_id,
            model_id: Some("claude-opus".to_owned()),
            freshness: ProbeFreshness::CachedOrProbe,
        }),
    );

    let entered = Arc::clone(&acp_driver.probe_entered);
    let release_task = tokio::spawn(async move {
        entered.notified().await;
        // Let both clients attach to the in-flight probe before releasing.
        time::sleep(Duration::from_millis(40)).await;
        gate.notify_waiters();
    });

    let (r1, r2) = tokio::join!(fut1, fut2);
    release_task.await.unwrap();
    assert_eq!(r1.health, r2.health);
    assert_eq!(
        acp_driver.probe_calls.load(Ordering::SeqCst),
        2,
        "concurrent singleflight callers must coalesce onto a single driver probe"
    );

    drop(c1);
    drop(c2);
    server.shutdown().await.unwrap();
}

/// Configurable ACP probe driver used to test `thread.create` default permission mode resolution
/// and singleflight reuse across normal, unsafe-only, and unauthenticated agents.
struct ConfigurableAcpProbeDriver {
    probe_calls: Arc<AtomicUsize>,
    probe_entered: Arc<Notify>,
    probe_gate: Arc<Mutex<Option<Arc<Notify>>>>,
    health: Arc<Mutex<DriverHealth>>,
}

impl ConfigurableAcpProbeDriver {
    fn new(health: DriverHealth) -> Self {
        Self {
            probe_calls: Arc::new(AtomicUsize::new(0)),
            probe_entered: Arc::new(Notify::new()),
            probe_gate: Arc::new(Mutex::new(None)),
            health: Arc::new(Mutex::new(health)),
        }
    }
}

impl AgentDriver for ConfigurableAcpProbeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Cursor
    }

    fn instance_profile(&self) -> DriverInstanceProfile {
        AcpDriver::new(AcpAgent::Cursor).instance_profile()
    }

    fn probe_health(
        &self,
        _spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>> {
        let probe_calls = Arc::clone(&self.probe_calls);
        let probe_entered = Arc::clone(&self.probe_entered);
        let gate = self
            .probe_gate
            .lock()
            .expect("probe_gate mutex poisoned")
            .clone();
        let health = Arc::clone(&self.health);
        Box::pin(async move {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            probe_entered.notify_waiters();
            if let Some(g) = gate {
                g.notified().await;
            }
            Ok(health.lock().expect("health mutex poisoned").clone())
        })
    }

    fn start_session(
        &self,
        _spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>> {
        Box::pin(async {
            Err(DriverError::CliNotInstalled {
                driver: DriverKind::Cursor,
                detail: "unused in thread_create probe test".to_owned(),
                install_hint: None,
            })
        })
    }
}

#[tokio::test]
async fn stale_slow_probe_cannot_rollback_newer_force_refresh_or_refresh_quota() {
    let temp = ShortTempDir::new("qrace");
    let driver = Arc::new(BarrierProbeDriver::new(DriverKind::Codex, "codex-old"));

    let mut registry = DriverRegistry::empty();
    registry.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);

    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        registry,
    )
    .await
    .unwrap();

    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: None,
            }),
        )
        .await;
    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_CATALOG_SNAPSHOT
    );
    let initial_focus = time::timeout(Duration::from_secs(2), sub.next_notification())
        .await
        .expect("expected initial focus.counts_changed on subscribe");
    assert_eq!(initial_focus.method, NOTIF_FOCUS_COUNTS_CHANGED);
    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END
    );

    let inst = c1
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Codex Race".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_CATALOG_CHANGED
    );

    assert_eq!(sub.next_notification().await.method, NOTIF_QUOTA_UPDATED);
    // 1. Start slow `CachedOrProbe` (captures 15% quota when it finishes).
    let slow_gate = Arc::new(Notify::new());
    *driver.probe_quota_percent.lock().unwrap() = 15;
    *driver.probe_gate.lock().unwrap() = Some(Arc::clone(&slow_gate));

    let entered = Arc::clone(&driver.probe_entered);
    let slow_fut = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let inst_id = inst.id.clone();
        async move {
            let mut client = RpcClient::connect(&sock).await;
            client
                .call::<_, harn_protocol::ProviderInstanceHealth>(
                    METHOD_PROVIDER_PROBE_HEALTH,
                    Some(ProviderProbeHealthParams {
                        instance_id: inst_id,
                        model_id: None,
                        freshness: ProbeFreshness::CachedOrProbe,
                    }),
                )
                .await
        }
    });
    entered.notified().await;

    // 2. While the slow probe is still running, run a fast `ForceRefresh` returning 77% quota.
    *driver.probe_gate.lock().unwrap() = None;
    *driver.probe_version.lock().unwrap() = "codex-new".to_owned();
    *driver.probe_quota_percent.lock().unwrap() = 77;
    let forced: harn_protocol::ProviderInstanceHealth = c2
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: inst.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    assert!(matches!(
        &forced.health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("codex-new")
    ));

    // Drain the 77% `quota.updated` notification from the forced refresh.
    let notif = time::timeout(Duration::from_secs(2), sub.next_notification())
        .await
        .expect("expected quota.updated from forced refresh");
    assert_eq!(notif.method, NOTIF_QUOTA_UPDATED);
    let q_notif: harn_protocol::ProviderQuota =
        serde_json::from_value(notif.params.unwrap()).unwrap();
    assert_eq!(
        q_notif.snapshot.unwrap().buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        77
    );

    // 3. Now release the slow probe (force it to read 15% when returning) and verify it does NOT
    //    roll back the persisted 77% quota, emit a stale 15% broadcast, or overwrite cached health.
    *driver.probe_quota_percent.lock().unwrap() = 15;
    *driver.probe_version.lock().unwrap() = "codex-stale".to_owned();
    slow_gate.notify_waiters();
    let _ = slow_fut.await.unwrap();

    // No stale 15% notification may arrive.
    let extra = time::timeout(Duration::from_millis(80), sub.next_notification()).await;
    assert!(
        extra.is_err(),
        "stale slow probe must not broadcast quota.updated"
    );

    let stored = server.store().list_provider_quotas().await.unwrap();
    let snapshot: harn_protocol::QuotaSnapshot =
        serde_json::from_str(stored[0].snapshot_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        snapshot.buckets[0].primary.as_ref().unwrap().used_percent,
        77
    );
    let cached: harn_protocol::ProviderInstanceHealth = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: inst.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert!(matches!(
        &cached.health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("codex-new")
    ));

    // 4. Slow health probe (started BEFORE `provider.refresh_quota`) must not roll back an 88%
    //    `provider.refresh_quota` snapshot even when no newer health probe supersedes it.
    let slow_gate2 = Arc::new(Notify::new());
    *driver.probe_gate.lock().unwrap() = Some(Arc::clone(&slow_gate2));
    let entered2 = Arc::clone(&driver.probe_entered);
    let slow_fut2 = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let inst_id = inst.id.clone();
        async move {
            let mut client = RpcClient::connect(&sock).await;
            client
                .call::<_, harn_protocol::ProviderInstanceHealth>(
                    METHOD_PROVIDER_PROBE_HEALTH,
                    Some(ProviderProbeHealthParams {
                        instance_id: inst_id,
                        model_id: None,
                        freshness: ProbeFreshness::ForceRefresh,
                    }),
                )
                .await
        }
    });
    entered2.notified().await;

    *driver.probe_quota_percent.lock().unwrap() = 88;
    let refreshed: harn_protocol::ProviderQuota = c2
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: inst.id.clone(),
            }),
        )
        .await;
    assert_eq!(
        refreshed.snapshot.as_ref().unwrap().buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        88
    );

    *driver.probe_quota_percent.lock().unwrap() = 15;
    *driver.probe_version.lock().unwrap() = "codex-v3".to_owned();
    slow_gate2.notify_waiters();
    let _ = slow_fut2.await.unwrap();

    let stored = server.store().list_provider_quotas().await.unwrap();
    let snapshot: harn_protocol::QuotaSnapshot =
        serde_json::from_str(stored[0].snapshot_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        snapshot.buckets[0].primary.as_ref().unwrap().used_percent,
        88
    );
    drop(c1);
    drop(c2);
    drop(sub);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn thread_create_resolves_omitted_acp_permission_mode_via_singleflight_and_guards_unsafe_defaults()
 {
    let temp = ShortTempDir::new("acp2b");
    let repo = temp.make_dir("repo");
    let driver = Arc::new(ConfigurableAcpProbeDriver::new(DriverHealth {
        kind: DriverKind::Cursor,
        agent_name: Some("Cursor".to_owned()),
        cli_version: Some("1.0".to_owned()),
        supports_system_prompt_append: None,
        quota_support: harn_protocol::ProviderQuotaSupport::None,
        tier: None,
        auth: AuthStatus::Unknown,
        models: Vec::new(),
        allowed_permission_modes: vec![
            PermissionModeOption {
                id: "agent".to_owned(),
                label: "Agent".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
            PermissionModeOption {
                id: "plan".to_owned(),
                label: "Plan".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
            PermissionModeOption {
                id: "ask".to_owned(),
                label: "Ask".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
        ],
        default_permission_mode: Some("agent".to_owned()),
        quota: None,
    }));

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
                name: Some("ACP2B".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let provider = client
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                settings: harn_protocol::ProviderSettings {
                    label: "Cursor ACP".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    // 1. Early `thread.create` omitting `permission_mode` joins the in-flight singleflight boot
    //    probe (1 driver call total) and persists the driver's recommended `"agent"` mode.
    let gate = Arc::new(Notify::new());
    *driver.probe_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let entered = Arc::clone(&driver.probe_entered);

    let boot_probe = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let pid = provider.id.clone();
        async move {
            let mut c = RpcClient::connect(&sock).await;
            c.call::<_, harn_protocol::ProviderInstanceHealth>(
                METHOD_PROVIDER_PROBE_HEALTH,
                Some(ProviderProbeHealthParams {
                    instance_id: pid,
                    model_id: None,
                    freshness: ProbeFreshness::CachedOrProbe,
                }),
            )
            .await
        }
    });
    entered.notified().await;

    let early_create = tokio::spawn({
        let sock = server.socket_path().to_path_buf();
        let wid = project.workspace.id.clone();
        let pid = provider.id.clone();
        async move {
            let mut c = RpcClient::connect(&sock).await;
            c.call::<_, ThreadCreateResult>(
                METHOD_THREAD_CREATE,
                Some(ThreadCreateParams {
                    client_request_id: None,
                    workspace_id: wid,
                    provider_instance_id: pid,
                    model_id: None,
                    permission_mode: None,
                    title: Some("Early Cursor Thread".to_owned()),
                }),
            )
            .await
        }
    });

    time::sleep(Duration::from_millis(40)).await;
    gate.notify_waiters();
    let _ = boot_probe.await.unwrap();
    let created = early_create.await.unwrap();
    assert_eq!(created.thread.permission_mode.as_deref(), Some("agent"));
    assert_eq!(
        driver.probe_calls.load(Ordering::SeqCst),
        1,
        "thread.create must coalesce onto the in-flight boot probe"
    );

    // 2. Provider with multiple modes and no safe default (`default_permission_mode: None`)
    //    rejects omitted `permission_mode`, while explicit `permission_mode` skips probing.
    *driver.probe_gate.lock().unwrap() = None;
    {
        let mut h = driver.health.lock().unwrap();
        h.allowed_permission_modes = vec![
            PermissionModeOption {
                id: "auto".to_owned(),
                label: "Auto".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
            PermissionModeOption {
                id: "yolo".to_owned(),
                label: "YOLO".to_owned(),
                description: None,
                is_read_only_hint: None,
            },
        ];
        h.default_permission_mode = None;
    }
    let unsafe_provider = client
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                settings: harn_protocol::ProviderSettings {
                    label: "AutoOnly ACP".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    let err = client
        .call_err(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: project.workspace.id.clone(),
                provider_instance_id: unsafe_provider.id.clone(),
                model_id: None,
                permission_mode: None,
                title: None,
            }),
        )
        .await;
    assert_eq!(err.code, harn_protocol::RPC_CODE_INVALID_PARAMS);

    // Explicit mode succeeds immediately without re-probing.
    let calls_before_explicit = driver.probe_calls.load(Ordering::SeqCst);
    let explicit: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: project.workspace.id.clone(),
                provider_instance_id: unsafe_provider.id.clone(),
                model_id: None,
                permission_mode: Some("yolo".to_owned()),
                title: None,
            }),
        )
        .await;
    assert_eq!(explicit.thread.permission_mode.as_deref(), Some("yolo"));
    assert_eq!(
        driver.probe_calls.load(Ordering::SeqCst),
        calls_before_explicit
    );

    driver
        .health
        .lock()
        .unwrap()
        .allowed_permission_modes
        .clear();
    let _: harn_protocol::ProviderInstanceHealth = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: unsafe_provider.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    let defaults: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: project.workspace.id.clone(),
                provider_instance_id: unsafe_provider.id,
                model_id: Some("  ".to_owned()),
                permission_mode: None,
                title: None,
            }),
        )
        .await;
    assert_eq!(defaults.thread.model_id, None);
    assert_eq!(defaults.thread.permission_mode, None);

    // An unauthenticated agent may advertise no modes until login.
    {
        let mut h = driver.health.lock().unwrap();
        h.auth = AuthStatus::Unauthenticated {
            guidance: harn_agent::build_auth_guidance(
                DriverKind::Cursor,
                None,
                Some("Run login first"),
            ),
        };
        h.allowed_permission_modes = Vec::new();
        h.default_permission_mode = None;
    }
    let unauth_provider = client
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                settings: harn_protocol::ProviderSettings {
                    label: "Unauth ACP".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let unauth_err = client
        .call_err(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: project.workspace.id,
                provider_instance_id: unauth_provider.id,
                model_id: None,
                permission_mode: None,
                title: None,
            }),
        )
        .await;
    assert!(
        unauth_err.message.contains("authentication"),
        "expected unauthenticated error, got: {unauth_err:?}"
    );

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn provider_uniqueness_and_removal_lifecycle() {
    let temp = ShortTempDir::new("prv-uniq-rm");
    let mut registry = DriverRegistry::empty();
    registry.register(Arc::new(BarrierProbeDriver::new(
        DriverKind::Codex,
        "codex-1.0",
    )));
    registry.register(Arc::new(BarrierProbeDriver::new(
        DriverKind::Agy,
        "agy-1.0",
    )));

    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        registry,
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let mut sub = RpcClient::connect(server.socket_path()).await;

    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: None,
            }),
        )
        .await;
    while sub.next_notification().await.method != harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END {}

    let default_codex = client
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Primary".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    // Second host default for the same driver is rejected.
    let dup_default = client
        .call_err(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Backup".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;
    assert_eq!(dup_default.code, RPC_CODE_INVALID_PARAMS);

    // Case-insensitive duplicate label for the same driver is rejected without leaking a home dir.
    let dup_label = client
        .call_err(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "  primary ".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    assert_eq!(dup_label.code, RPC_CODE_INVALID_PARAMS);
    assert!(!temp.data_dir().join("accounts").exists());

    // Distinct managed Codex account and same-label host_default Agy account are allowed.
    let isolated_codex = client
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Work".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let harn_protocol::ProviderIsolation::Managed { home_dir } = &isolated_codex.isolation else {
        panic!("expected managed home")
    };
    let isolated_path = std::path::PathBuf::from(home_dir);
    let credential = isolated_path.join("auth.json");
    std::fs::write(&credential, "credentials").unwrap();
    assert!(isolated_path.is_dir());

    let _: harn_protocol::ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                settings: harn_protocol::ProviderSettings {
                    label: "Primary".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    let duplicate = client
        .call_err(
            harn_protocol::METHOD_PROVIDER_UPDATE_INSTANCE,
            Some(harn_protocol::ProviderUpdateInstanceParams {
                instance_id: isolated_codex.id.clone(),
                expected_revision: 1,
                settings: harn_protocol::ProviderSettings {
                    label: "  PRIMARY  ".into(),
                    ..isolated_codex.settings.clone()
                },
            }),
        )
        .await;
    assert_eq!(duplicate.code, RPC_CODE_INVALID_PARAMS, "{duplicate:?}");

    // Cannot remove a provider still referenced by a thread.
    let project_dir = temp.make_dir("repo");
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: project_dir.to_string_lossy().into_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: project.workspace.id,
                provider_instance_id: default_codex.id.clone(),
                model_id: None,
                permission_mode: Some("auto".to_owned()),
                title: None,
            }),
        )
        .await;
    let other: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: temp.make_dir("second").display().to_string(),
                name: Some("Second".into()),
                default_base_ref: None,
            }),
        )
        .await;
    let second = super::scripted_driver::create_thread(
        &mut client,
        &other.workspace.id,
        &default_codex.id,
        Some("Review"),
    )
    .await;
    let impact: harn_protocol::ProviderRemovalImpact = client
        .call(
            harn_protocol::METHOD_PROVIDER_REMOVAL_IMPACT,
            Some(harn_protocol::ProviderRemovalImpactParams {
                instance_id: default_codex.id.clone(),
            }),
        )
        .await;
    assert_eq!(impact.revision, 1);
    assert!(impact.retained_home.is_none());
    assert_eq!(impact.referencing_threads.len(), 2);
    assert!(
        impact
            .referencing_threads
            .iter()
            .any(|t| t.thread_id == second.id
                && t.project_name == "Second"
                && t.workspace_id == other.workspace.id
                && t.title == "Review")
    );
    assert!(
        impact
            .referencing_threads
            .iter()
            .any(|t| t.thread_id == thread.thread.id && t.project_id == project.project.id)
    );
    let _: ThreadDeleteResult = client
        .call(
            METHOD_THREAD_DELETE,
            Some(ThreadDeleteParams {
                thread_id: second.id,
            }),
        )
        .await;
    let in_use_err = client
        .call_err(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                expected_revision: 1,
                instance_id: default_codex.id.clone(),
            }),
        )
        .await;
    assert_eq!(in_use_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let _: ThreadDeleteResult = client
        .call(
            METHOD_THREAD_DELETE,
            Some(ThreadDeleteParams {
                thread_id: thread.thread.id,
            }),
        )
        .await;

    // Removing the unreferenced host_default emits ProviderInstanceRemoved and frees the slot.
    let removed_default: ProviderRemoveInstanceResult = client
        .call(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                expected_revision: 1,
                instance_id: default_codex.id.clone(),
            }),
        )
        .await;
    assert_eq!(removed_default.instance_id, default_codex.id);

    let mut saw_default_removed = false;
    while !saw_default_removed {
        let notif = time::timeout(Duration::from_secs(2), sub.next_notification())
            .await
            .expect("expected provider_instance_removed notification");
        if notif.method == NOTIF_CATALOG_CHANGED
            && let Some(params) = notif.params
            && let Ok(CatalogChangedNotification::ProviderInstanceRemoved { instance_id }) =
                serde_json::from_value(params)
        {
            saw_default_removed = instance_id == default_codex.id;
        }
    }

    // Re-adding a host_default Codex now succeeds.
    let _: harn_protocol::ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Primary".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    // Removing configuration retains the credential directory.
    let removed_iso: ProviderRemoveInstanceResult = client
        .call(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                expected_revision: 1,
                instance_id: isolated_codex.id.clone(),
            }),
        )
        .await;
    assert_eq!(removed_iso.instance_id, isolated_codex.id);
    assert_eq!(removed_iso.retained_home.as_ref(), Some(home_dir));
    assert_eq!(std::fs::read_to_string(&credential).unwrap(), "credentials");

    // Removing an already-deleted instance returns NotFound.
    let missing = client
        .call_err(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                expected_revision: 1,
                instance_id: isolated_codex.id,
            }),
        )
        .await;
    assert_eq!(missing.code, RPC_CODE_NOT_FOUND);

    let listed: Vec<harn_protocol::ProviderInstance> = client
        .call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(listed.len(), 2);

    drop(sub);
    drop(client);
    server.shutdown().await.unwrap();
    let restarted = DaemonServer::start(&DaemonConfig::from_data_dir(temp.data_dir()).unwrap())
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&credential).unwrap(), "credentials");
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn driver_discovery_and_revision_scoped_health() {
    use harn_protocol::{
        DriverAvailability, DriverDiscovery, METHOD_PROVIDER_DISCOVER_DRIVERS,
        METHOD_PROVIDER_UPDATE_INSTANCE, ProviderInstance, ProviderInstanceHealth,
        ProviderUpdateInstanceParams, RPC_CODE_PROVIDER_CONFLICT, RpcErrorKind, WorkerAccess,
    };
    let temp = ShortTempDir::new("revision");
    let driver = Arc::new(BarrierProbeDriver::new(DriverKind::Codex, "v1"));
    let mut registry = DriverRegistry::empty();
    registry.register(Arc::new(BarrierProbeDriver::new(DriverKind::Agy, "v2")));
    registry.register(driver.clone());
    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        registry,
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let discovered: Vec<DriverDiscovery> = client
        .call(METHOD_PROVIDER_DISCOVER_DRIVERS, None::<()>)
        .await;
    assert_eq!(discovered.len(), 2);
    assert_eq!(discovered[0].driver_kind, DriverKind::Codex);
    assert!(
        matches!(&discovered[0].availability,DriverAvailability::Available{executable_path,version:Some(v)} if executable_path=="/bin/echo" && !v.is_empty())
    );
    assert_eq!(discovered[1].driver_kind, DriverKind::Agy);
    assert_eq!(discovered[1].availability, DriverAvailability::NotInstalled);
    let (_, _, account) = super::scripted_driver::seed_project_ws_provider(
        &mut client,
        &temp.make_dir("repo"),
        HomeIsolation::Managed,
    )
    .await;
    let probe = ProviderProbeHealthParams {
        instance_id: account.id.clone(),
        model_id: None,
        freshness: ProbeFreshness::CachedOrProbe,
    };
    let _: ProviderInstanceHealth = client
        .call(METHOD_PROVIDER_PROBE_HEALTH, Some(probe.clone()))
        .await;
    let mut update = ProviderUpdateInstanceParams {
        instance_id: account.id.clone(),
        expected_revision: 1,
        settings: harn_protocol::ProviderSettings {
            label: "  Team  ".into(),
            system_prompt: None,
            worker_access: WorkerAccess::Disabled,
        },
    };
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    while sub.next_notification().await.method != harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END {}
    let edited: ProviderInstance = client
        .call(METHOD_PROVIDER_UPDATE_INSTANCE, Some(update.clone()))
        .await;
    assert_eq!(edited.revision, 2);
    assert_eq!(edited.settings.label, "Team");
    assert_eq!(edited.settings.worker_access, WorkerAccess::Disabled);
    let echo = sub.next_notification().await;
    assert_eq!(echo.method, NOTIF_CATALOG_CHANGED);
    assert_eq!(
        serde_json::from_value::<CatalogChangedNotification>(echo.params.unwrap()).unwrap(),
        CatalogChangedNotification::ProviderInstanceUpserted {
            instance: edited.clone()
        }
    );
    let stale = client
        .call_err(METHOD_PROVIDER_UPDATE_INSTANCE, Some(update.clone()))
        .await;
    let remove = client
        .call_err(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                instance_id: account.id.clone(),
                expected_revision: 1,
            }),
        )
        .await;
    for err in [stale, remove] {
        assert_eq!(err.code, RPC_CODE_PROVIDER_CONFLICT);
        assert!(
            matches!(err.kind(),Some(RpcErrorKind::ProviderConflict{current}) if **current == edited)
        );
    }
    update.expected_revision = edited.revision;
    let unchanged: ProviderInstance = client
        .call(METHOD_PROVIDER_UPDATE_INSTANCE, Some(update))
        .await;
    assert_eq!(unchanged, edited);
    let _: ProviderInstanceHealth = client.call(METHOD_PROVIDER_PROBE_HEALTH, Some(probe)).await;
    assert_eq!(driver.probe_calls.load(Ordering::SeqCst), 2);
    assert_eq!(sub.next_notification().await.method, NOTIF_QUOTA_UPDATED);
    drop((client, sub));
    server.shutdown().await.unwrap();
}
