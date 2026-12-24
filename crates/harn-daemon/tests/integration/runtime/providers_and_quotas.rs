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
    ProviderAddInstanceParams, ProviderAddInstanceResult, ProviderHealthStatus,
    ProviderListInstancesResult, ProviderProbeHealthParams, ProviderProbeHealthResult,
    ProviderRefreshQuotaParams, ProviderRefreshQuotaResult, ProviderRemoveInstanceParams,
    ProviderRemoveInstanceResult, QuotaBucket, QuotaSnapshot, QuotaUpdatedNotification,
    QuotaWindow, RPC_CODE_INVALID_PARAMS, RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_NOT_FOUND,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult, ThreadCreateParams,
    ThreadCreateResult, ThreadDeleteParams, ThreadDeleteResult,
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

    let codex_inst: ProviderAddInstanceResult = c1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Codex A".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let acp_inst: ProviderAddInstanceResult = c1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                label: "ACP B".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    // 1. Multi-instance concurrent probing: a 2-party barrier deadlocks unless Codex and ACP
    //    are probed concurrently.
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    *codex_driver.concurrency_barrier.lock().unwrap() = Some(Arc::clone(&barrier));
    *acp_driver.concurrency_barrier.lock().unwrap() = Some(Arc::clone(&barrier));

    let all_health: ProviderProbeHealthResult = time::timeout(
        Duration::from_secs(2),
        c1.call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: None,
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        ),
    )
    .await
    .expect("multi-instance health probes must execute concurrently without serial deadlock");
    assert_eq!(all_health.instances.len(), 2);
    assert_eq!(all_health.instances[0].instance_id, codex_inst.instance.id);
    assert_eq!(all_health.instances[1].instance_id, acp_inst.instance.id);
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(acp_driver.probe_calls.load(Ordering::SeqCst), 1);

    let refreshed: ProviderRefreshQuotaResult = time::timeout(
        Duration::from_secs(2),
        c1.call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams { instance_id: None }),
        ),
    )
    .await
    .expect("both quota refreshes must reach the two-party barrier concurrently");
    assert_eq!(refreshed.quotas.len(), 2);
    assert_eq!(refreshed.quotas[0].instance_id, codex_inst.instance.id);
    assert_eq!(refreshed.quotas[1].instance_id, acp_inst.instance.id);

    *codex_driver.concurrency_barrier.lock().unwrap() = None;
    *acp_driver.concurrency_barrier.lock().unwrap() = None;

    // 2. Cache hit: a second `CachedOrProbe` call does NOT invoke either driver again.
    *codex_driver.probe_version.lock().unwrap() = "codex-2.0".to_owned();
    let cached: ProviderProbeHealthResult = c2
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(codex_inst.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    match &cached.instances[0].health {
        ProviderHealthStatus::Healthy { cli_version, .. } => {
            assert_eq!(cli_version.as_deref(), Some("codex-1.0"));
        }
        other => panic!("expected cached Healthy status, got {other:?}"),
    }

    // 3. `provider.refresh_quota` updates canonical persisted quota in `provider.list_instances`
    //    without re-probing health (health response omits duplicated quota).
    *codex_driver.probe_quota_percent.lock().unwrap() = 77;
    let refreshed_quota: ProviderRefreshQuotaResult = c1
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: Some(codex_inst.instance.id.clone()),
            }),
        )
        .await;
    assert_eq!(
        refreshed_quota.quotas[0]
            .quota_snapshot
            .as_ref()
            .and_then(|q| q.buckets.first())
            .and_then(|b| b.primary.as_ref())
            .map(|w| w.used_percent),
        Some(77)
    );
    let listed: ProviderListInstancesResult =
        c1.call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>).await;
    let codex_listed = listed
        .instances
        .iter()
        .find(|inst| inst.id == codex_inst.instance.id)
        .expect("codex instance must be listed");
    assert_eq!(
        codex_listed
            .quota_snapshot
            .as_ref()
            .and_then(|q| q.buckets.first())
            .and_then(|b| b.primary.as_ref())
            .map(|w| w.used_percent),
        Some(77)
    );
    let after_quota: ProviderProbeHealthResult = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(codex_inst.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        after_quota.instances[0].health,
        ProviderHealthStatus::Healthy { .. }
    ));

    // 4. `ForceRefresh` bypasses cache and updates the cached snapshot to `codex-2.0`.
    let forced: ProviderProbeHealthResult = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(codex_inst.instance.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    assert_eq!(codex_driver.probe_calls.load(Ordering::SeqCst), 2);
    match &forced.instances[0].health {
        ProviderHealthStatus::Healthy { cli_version, .. } => {
            assert_eq!(cli_version.as_deref(), Some("codex-2.0"));
        }
        other => panic!("expected forced Healthy status, got {other:?}"),
    }

    // 5. Singleflight coalescing: `ForceRefresh` on c1 + concurrent `CachedOrProbe` (for an uncached
    //    model_id on ACP) from c1 and c2 triggers only 1 underlying driver probe.
    let gate = Arc::new(Notify::new());
    *acp_driver.probe_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let acp_id = acp_inst.instance.id.clone();

    let fut1 = c1.call::<_, ProviderProbeHealthResult>(
        METHOD_PROVIDER_PROBE_HEALTH,
        Some(ProviderProbeHealthParams {
            instance_id: Some(acp_id.clone()),
            model_id: Some("claude-opus".to_owned()),
            freshness: ProbeFreshness::CachedOrProbe,
        }),
    );
    let fut2 = c2.call::<_, ProviderProbeHealthResult>(
        METHOD_PROVIDER_PROBE_HEALTH,
        Some(ProviderProbeHealthParams {
            instance_id: Some(acp_id),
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
    assert_eq!(r1.instances[0].health, r2.instances[0].health);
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
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Codex Race".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await
        .instance;

    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_CATALOG_CHANGED
    );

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
                .call::<_, ProviderProbeHealthResult>(
                    METHOD_PROVIDER_PROBE_HEALTH,
                    Some(ProviderProbeHealthParams {
                        instance_id: Some(inst_id),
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
    let forced: ProviderProbeHealthResult = c2
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(inst.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::ForceRefresh,
            }),
        )
        .await;
    assert!(matches!(
        &forced.instances[0].health,
        ProviderHealthStatus::Healthy { cli_version, .. } if cli_version.as_deref() == Some("codex-new")
    ));

    // Drain the 77% `quota.updated` notification from the forced refresh.
    let notif = time::timeout(Duration::from_secs(2), sub.next_notification())
        .await
        .expect("expected quota.updated from forced refresh");
    assert_eq!(notif.method, NOTIF_QUOTA_UPDATED);
    let q_notif: QuotaUpdatedNotification = serde_json::from_value(notif.params.unwrap()).unwrap();
    assert_eq!(
        q_notif.quota_snapshot.unwrap().buckets[0]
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

    let listed: ProviderListInstancesResult =
        c1.call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>).await;
    assert_eq!(
        listed.instances[0].quota_snapshot.as_ref().unwrap().buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        77,
        "persisted quota must remain at 77% after superseded slow probe finishes"
    );

    let cached: ProviderProbeHealthResult = c1
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(inst.id.clone()),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    assert!(matches!(
        &cached.instances[0].health,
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
                .call::<_, ProviderProbeHealthResult>(
                    METHOD_PROVIDER_PROBE_HEALTH,
                    Some(ProviderProbeHealthParams {
                        instance_id: Some(inst_id),
                        model_id: None,
                        freshness: ProbeFreshness::ForceRefresh,
                    }),
                )
                .await
        }
    });
    entered2.notified().await;

    *driver.probe_quota_percent.lock().unwrap() = 88;
    let refreshed: ProviderRefreshQuotaResult = c2
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: Some(inst.id.clone()),
            }),
        )
        .await;
    assert_eq!(
        refreshed.quotas[0].quota_snapshot.as_ref().unwrap().buckets[0]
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

    let listed_after: ProviderListInstancesResult =
        c1.call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>).await;
    assert_eq!(
        listed_after.instances[0]
            .quota_snapshot
            .as_ref()
            .unwrap()
            .buckets[0]
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        88,
        "quota ticket ordering must block older health probe from rolling back newer refresh_quota"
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
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                label: "Cursor ACP".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await
        .instance;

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
            c.call::<_, ProviderProbeHealthResult>(
                METHOD_PROVIDER_PROBE_HEALTH,
                Some(ProviderProbeHealthParams {
                    instance_id: Some(pid),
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
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                label: "AutoOnly ACP".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await
        .instance;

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
    let _: ProviderProbeHealthResult = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: Some(unsafe_provider.id.clone()),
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
            login_hint: Some("Run login first".to_owned()),
        };
        h.allowed_permission_modes = Vec::new();
        h.default_permission_mode = None;
    }
    let unauth_provider = client
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Cursor,
                label: "Unauth ACP".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await
        .instance;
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
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Primary".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await
        .instance;

    // Second host default for the same driver is rejected.
    let dup_default = client
        .call_err(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Backup".to_owned(),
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
                label: "  primary ".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    assert_eq!(dup_label.code, RPC_CODE_INVALID_PARAMS);
    assert!(!temp.data_dir().join("accounts").exists());

    // Distinct managed Codex account and same-label host_default Agy account are allowed.
    let isolated_codex = client
        .call::<_, ProviderAddInstanceResult>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Work".to_owned(),
                isolation: HomeIsolation::Managed,
            }),
        )
        .await
        .instance;
    let isolated_path = std::path::PathBuf::from(
        isolated_codex
            .isolated_home_dir
            .as_deref()
            .expect("managed provider must allocate an isolated home"),
    );
    assert!(isolated_path.is_dir());

    let _: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                label: "Primary".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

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
    let in_use_err = client
        .call_err(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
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
    let _: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: "Primary".to_owned(),
                isolation: HomeIsolation::HostDefault,
            }),
        )
        .await;

    // Removing the managed instance deletes its isolated home directory on disk.
    let removed_iso: ProviderRemoveInstanceResult = client
        .call(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                instance_id: isolated_codex.id.clone(),
            }),
        )
        .await;
    assert_eq!(removed_iso.instance_id, isolated_codex.id);
    assert!(!isolated_path.exists());

    // Removing an already-deleted instance returns NotFound.
    let missing = client
        .call_err(
            METHOD_PROVIDER_REMOVE_INSTANCE,
            Some(ProviderRemoveInstanceParams {
                instance_id: isolated_codex.id,
            }),
        )
        .await;
    assert_eq!(missing.code, RPC_CODE_NOT_FOUND);

    let listed: ProviderListInstancesResult = client
        .call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(listed.instances.len(), 2);

    drop(sub);
    drop(client);
    server.shutdown().await.unwrap();
}
