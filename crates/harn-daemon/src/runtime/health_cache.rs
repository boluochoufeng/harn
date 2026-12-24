//! In-memory TTL cache and singleflight coordinator for `provider.probe_health`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harn_protocol::{
    AuthStatus, ProbeFreshness, ProviderHealthStatus, ProviderInstanceId, RpcErrorObject,
};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// Time-to-live for cached healthy, authenticated (or auth-agnostic) provider probe results.
const HEALTHY_PROBE_CACHE_TTL: Duration = Duration::from_secs(300);

/// Shorter time-to-live for cached unavailable or unauthenticated probe results so CLI installs
/// and logins are picked up promptly without hammering drivers on every reconnect.
const UNHEALTHY_PROBE_CACHE_TTL: Duration = Duration::from_secs(15);

/// Cache key scoping a provider health probe by account instance and optional ACP model lookup.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ProbeCacheKey {
    /// Separates results across configuration changes.
    pub(crate) revision: u64,
    pub(crate) instance_id: ProviderInstanceId,
    pub(crate) model_id: Option<String>,
}

struct CachedEntry {
    status: ProviderHealthStatus,
    expires_at: Instant,
}

struct InFlightProbe {
    generation: u64,
    rx: watch::Receiver<Option<ProviderHealthStatus>>,
}

struct CacheInner {
    next_generation: u64,
    shutting_down: bool,
    entries: HashMap<ProbeCacheKey, CachedEntry>,
    in_flight: HashMap<ProbeCacheKey, InFlightProbe>,
    /// Runtime-owned singleflight probe tasks, drained on [`HealthProbeCache::shutdown`] so no
    /// background task retains an `Arc<DaemonRuntime>` past server teardown.
    probe_tasks: JoinSet<()>,
}

impl CacheInner {
    fn new() -> Self {
        Self {
            next_generation: 1,
            shutting_down: false,
            entries: HashMap::new(),
            in_flight: HashMap::new(),
            probe_tasks: JoinSet::new(),
        }
    }

    fn alloc_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        generation
    }
}

/// Capability token tying an in-flight probe task to its singleflight slot and generation.
#[derive(Clone)]
pub(crate) struct ProbeFlightToken {
    inner: Arc<Mutex<CacheInner>>,
    key: ProbeCacheKey,
    generation: u64,
}

impl ProbeFlightToken {
    /// Returns `true` if this probe is still the active singleflight owner for its key
    /// (neither invalidated nor superseded by a newer `ForceRefresh` or daemon shutdown).
    #[must_use]
    pub(crate) fn is_current(&self) -> bool {
        let guard = self
            .inner
            .lock()
            .expect("health probe cache mutex poisoned");
        !guard.shutting_down
            && guard
                .in_flight
                .get(&self.key)
                .is_some_and(|flight| flight.generation == self.generation)
    }
}

/// Thread-safe, cancel-safe TTL cache and singleflight coordinator for provider health probes.
pub(crate) struct HealthProbeCache {
    inner: Arc<Mutex<CacheInner>>,
}

impl HealthProbeCache {
    /// Creates an empty [`HealthProbeCache`].
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner::new())),
        }
    }

    /// Returns a cached health snapshot or coalesces onto / launches a singleflight live probe.
    ///
    /// `run_probe` receives a [`ProbeFlightToken`] so any side-effect commit (such as persisting
    /// quota discovered during probing) can verify singleflight ownership before mutating shared
    /// state.
    ///
    /// # Cancel safety
    ///
    /// Cancel-safe: dropping the returned future only stops waiting on the singleflight watch
    /// channel; the runtime-owned probe task continues to completion (or aborts cleanly during
    /// [`Self::shutdown`]).
    pub(crate) async fn probe_or_get<F, Fut>(
        &self,
        key: ProbeCacheKey,
        freshness: ProbeFreshness,
        run_probe: F,
    ) -> ProviderHealthStatus
    where
        F: FnOnce(ProbeFlightToken) -> Fut + Send + 'static,
        Fut: Future<Output = ProviderHealthStatus> + Send + 'static,
    {
        let rx = {
            let mut inner = self
                .inner
                .lock()
                .expect("health probe cache mutex poisoned");
            if inner.shutting_down {
                return ProviderHealthStatus::Unavailable {
                    error: RpcErrorObject::internal_error("daemon is shutting down"),
                };
            }

            let now = Instant::now();
            if matches!(freshness, ProbeFreshness::ForceRefresh) {
                Self::spawn_probe_locked(&mut inner, &self.inner, key, run_probe)
            } else {
                if let Some(cached) = inner.entries.get(&key)
                    && cached.expires_at > now
                {
                    return cached.status.clone();
                }
                if let Some(existing) = inner.in_flight.get(&key) {
                    existing.rx.clone()
                } else {
                    Self::spawn_probe_locked(&mut inner, &self.inner, key, run_probe)
                }
            }
        };

        wait_for_probe(rx).await
    }

    fn spawn_probe_locked<F, Fut>(
        inner: &mut CacheInner,
        shared: &Arc<Mutex<CacheInner>>,
        key: ProbeCacheKey,
        run_probe: F,
    ) -> watch::Receiver<Option<ProviderHealthStatus>>
    where
        F: FnOnce(ProbeFlightToken) -> Fut + Send + 'static,
        Fut: Future<Output = ProviderHealthStatus> + Send + 'static,
    {
        // Reap finished probe tasks synchronously so `probe_tasks` stays bounded on long-lived daemons.
        while inner.probe_tasks.try_join_next().is_some() {}

        let generation = inner.alloc_generation();
        let (tx, rx) = watch::channel(None);
        inner.in_flight.insert(
            key.clone(),
            InFlightProbe {
                generation,
                rx: rx.clone(),
            },
        );

        let flight = ProbeFlightToken {
            inner: Arc::clone(shared),
            key: key.clone(),
            generation,
        };
        let inner_ref = Arc::clone(shared);
        inner.probe_tasks.spawn(async move {
            let status = run_probe(flight).await;
            {
                let mut guard = inner_ref.lock().expect("health probe cache mutex poisoned");
                // Only the active owner of `in_flight[key]` may remove the slot and populate
                // `entries`; invalidation or a newer `ForceRefresh` removes/replaces `in_flight[key]`.
                if guard
                    .in_flight
                    .get(&key)
                    .is_some_and(|slot| slot.generation == generation)
                {
                    guard.in_flight.remove(&key);
                    if !guard.shutting_down {
                        let ttl = ttl_for_status(&status);
                        guard.entries.insert(
                            key,
                            CachedEntry {
                                status: status.clone(),
                                expires_at: Instant::now() + ttl,
                            },
                        );
                    }
                }
            }
            let _ = tx.send(Some(status));
        });

        rx
    }

    /// Evicts cached snapshots and clears active singleflight slots for `instance_id` so no older
    /// in-flight probe can commit side effects or repopulate stale results once it finishes.
    pub(crate) fn invalidate_instance(&self, instance_id: &ProviderInstanceId) {
        let mut inner = self
            .inner
            .lock()
            .expect("health probe cache mutex poisoned");
        inner
            .entries
            .retain(|key, _| &key.instance_id != instance_id);
        inner
            .in_flight
            .retain(|key, _| &key.instance_id != instance_id);
    }

    /// Aborts and joins every in-flight probe task and clears all cached entries.
    pub(crate) async fn shutdown(&self) {
        let mut tasks = {
            let mut inner = self
                .inner
                .lock()
                .expect("health probe cache mutex poisoned");
            inner.shutting_down = true;
            inner.entries.clear();
            inner.in_flight.clear();
            std::mem::take(&mut inner.probe_tasks)
        };
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
}

fn ttl_for_status(status: &ProviderHealthStatus) -> Duration {
    match status {
        ProviderHealthStatus::Healthy {
            auth: AuthStatus::Unauthenticated { .. },
            ..
        }
        | ProviderHealthStatus::Unavailable { .. } => UNHEALTHY_PROBE_CACHE_TTL,
        ProviderHealthStatus::Healthy { .. } => HEALTHY_PROBE_CACHE_TTL,
        _ => UNHEALTHY_PROBE_CACHE_TTL,
    }
}

async fn wait_for_probe(
    mut rx: watch::Receiver<Option<ProviderHealthStatus>>,
) -> ProviderHealthStatus {
    loop {
        if let Some(status) = rx.borrow_and_update().clone() {
            return status;
        }
        if rx.changed().await.is_err() {
            if let Some(status) = rx.borrow().clone() {
                return status;
            }
            return ProviderHealthStatus::Unavailable {
                error: RpcErrorObject::internal_error("provider health probe canceled"),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Notify;

    use super::*;

    fn healthy_status(version: &str) -> ProviderHealthStatus {
        ProviderHealthStatus::Healthy {
            cli_version: Some(version.to_owned()),
            supports_system_prompt_append: None,

            tier: None,
            auth: AuthStatus::Authenticated {
                auth_mode: "chatgpt".to_owned(),
                plan_type: None,
            },
            models: Vec::new(),
            allowed_permission_modes: Vec::new(),
            default_permission_mode: Some("auto".to_owned()),
        }
    }

    #[tokio::test]
    async fn singleflight_coalesces_concurrent_misses_and_force_refresh_bypasses_cache() {
        let cache = Arc::new(HealthProbeCache::new());
        let key = ProbeCacheKey {
            revision: 1,
            instance_id: ProviderInstanceId::try_new("prv_sf_1").unwrap(),
            model_id: None,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Notify::new());

        let c1 = Arc::clone(&cache);
        let k1 = key.clone();
        let calls1 = Arc::clone(&calls);
        let gate1 = Arc::clone(&gate);
        let t1 = tokio::spawn(async move {
            c1.probe_or_get(
                k1,
                ProbeFreshness::CachedOrProbe,
                move |flight| async move {
                    calls1.fetch_add(1, Ordering::SeqCst);
                    gate1.notified().await;
                    assert!(flight.is_current());
                    healthy_status("v1")
                },
            )
            .await
        });

        // Wait until first probe is registered in flight.
        tokio::task::yield_now().await;

        let c2 = Arc::clone(&cache);
        let k2 = key.clone();
        let calls2 = Arc::clone(&calls);
        let t2 = tokio::spawn(async move {
            c2.probe_or_get(
                k2,
                ProbeFreshness::CachedOrProbe,
                move |_flight| async move {
                    calls2.fetch_add(1, Ordering::SeqCst);
                    healthy_status("should-not-run")
                },
            )
            .await
        });

        tokio::task::yield_now().await;
        gate.notify_waiters();

        assert_eq!(t1.await.unwrap(), healthy_status("v1"));
        assert_eq!(t2.await.unwrap(), healthy_status("v1"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Subsequent CachedOrProbe hits cache without calling run_probe.
        let calls3 = Arc::clone(&calls);
        let cached = cache
            .probe_or_get(
                key.clone(),
                ProbeFreshness::CachedOrProbe,
                move |_flight| async move {
                    calls3.fetch_add(1, Ordering::SeqCst);
                    healthy_status("v2")
                },
            )
            .await;
        assert_eq!(cached, healthy_status("v1"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // ForceRefresh bypasses cache and updates stored value.
        let calls4 = Arc::clone(&calls);
        let refreshed = cache
            .probe_or_get(
                key.clone(),
                ProbeFreshness::ForceRefresh,
                move |flight| async move {
                    calls4.fetch_add(1, Ordering::SeqCst);
                    assert!(flight.is_current());
                    healthy_status("v2")
                },
            )
            .await;
        assert_eq!(refreshed, healthy_status("v2"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        cache.shutdown().await;
    }

    #[tokio::test]
    async fn invalidation_and_force_refresh_block_stale_probe_ownership_and_cache_write() {
        let cache = Arc::new(HealthProbeCache::new());
        let inst = ProviderInstanceId::try_new("prv_inv_1").unwrap();
        let key = ProbeCacheKey {
            revision: 1,
            instance_id: inst.clone(),
            model_id: None,
        };
        let gate = Arc::new(Notify::new());

        let c1 = Arc::clone(&cache);
        let k1 = key.clone();
        let g1 = Arc::clone(&gate);
        let t1 = tokio::spawn(async move {
            c1.probe_or_get(
                k1,
                ProbeFreshness::CachedOrProbe,
                move |flight| async move {
                    g1.notified().await;
                    assert!(
                        !flight.is_current(),
                        "invalidated probe must lose singleflight ownership"
                    );
                    healthy_status("stale")
                },
            )
            .await
        });

        tokio::task::yield_now().await;
        cache.invalidate_instance(&inst);
        gate.notify_waiters();
        assert_eq!(t1.await.unwrap(), healthy_status("stale"));

        // Cache must remain empty after invalidated probe finishes.
        let fresh = cache
            .probe_or_get(
                key.clone(),
                ProbeFreshness::CachedOrProbe,
                move |_flight| async move { healthy_status("fresh") },
            )
            .await;
        assert_eq!(fresh, healthy_status("fresh"));

        // Superseded slow probe loses ownership immediately once a newer ForceRefresh starts.
        let slow_gate = Arc::new(Notify::new());
        let c_slow = Arc::clone(&cache);
        let k_slow = key.clone();
        let g_slow = Arc::clone(&slow_gate);
        let slow_task = tokio::spawn(async move {
            c_slow
                .probe_or_get(k_slow, ProbeFreshness::ForceRefresh, move |flight| async move {
                    g_slow.notified().await;
                    assert!(
                        !flight.is_current(),
                        "superseded probe must see !is_current() even while newer ForceRefresh is pending"
                    );
                    healthy_status("slow-stale")
                })
                .await
        });

        tokio::task::yield_now().await;

        let fast_gate = Arc::new(Notify::new());
        let c_fast = Arc::clone(&cache);
        let k_fast = key.clone();
        let g_fast = Arc::clone(&fast_gate);
        let fast_task = tokio::spawn(async move {
            c_fast
                .probe_or_get(
                    k_fast,
                    ProbeFreshness::ForceRefresh,
                    move |flight| async move {
                        g_fast.notified().await;
                        assert!(flight.is_current());
                        healthy_status("fast-fresh")
                    },
                )
                .await
        });

        tokio::task::yield_now().await;
        // Release slow probe WHILE fast probe is still in-flight!
        slow_gate.notify_waiters();
        assert_eq!(slow_task.await.unwrap(), healthy_status("slow-stale"));

        fast_gate.notify_waiters();
        assert_eq!(fast_task.await.unwrap(), healthy_status("fast-fresh"));

        let cached = cache
            .probe_or_get(
                key,
                ProbeFreshness::CachedOrProbe,
                move |_flight| async move { healthy_status("unexpected") },
            )
            .await;
        assert_eq!(cached, healthy_status("fast-fresh"));

        cache.shutdown().await;
    }
}
