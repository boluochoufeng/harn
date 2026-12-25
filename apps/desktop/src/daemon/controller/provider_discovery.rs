//! Scopes executable discovery, account health and quota requests to the live projection.

use super::{DaemonController, Operation};
use crate::catalog::{CatalogState, Update};
use crate::provider::{ProbeKey, ProbeState, Probes};
use gpui_kit::Context;
use harn_protocol::{
    AuthStatus, DriverDiscovery, ProbeFreshness, ProviderHealthStatus, ProviderInstance,
    ProviderInstanceHealth, ProviderInstanceId, ProviderProbeHealthParams, ProviderQuotaSupport,
    ProviderRefreshQuotaParams, RpcErrorData, RpcErrorKind, driver_descriptor,
};
use std::collections::HashMap;

/// Reports the last executable scan for this subscription.
#[derive(Default)]
pub(crate) enum DriverDiscoveryState {
    #[default]
    Idle,
    Loading,
    Ready(Vec<DriverDiscovery>),
    Error(String),
}

/// Describes a single account refresh independently of its last good snapshot.
#[derive(Default)]
pub(crate) enum QuotaRefreshState {
    #[default]
    Idle,
    Loading,
    Error(String),
}

/// Shares discovery across the workbench independently of modal visibility.
#[derive(Default)]
pub(super) struct ProviderDiscovery {
    drivers: DriverDiscoveryState,
    pending: bool,
    probes: Probes,
    refreshes: HashMap<ProviderInstanceId, (u64, QuotaRefreshState)>,
}

impl ProviderDiscovery {
    fn prune_stale_providers(&mut self, catalog: &CatalogState) {
        self.probes.prune_stale_providers(catalog);
        self.refreshes.retain(|id, (revision, _)| {
            catalog
                .provider(id)
                .is_some_and(|p| p.revision == *revision)
        });
    }
}

impl<V: 'static> DaemonController<V> {
    /// Applies a newer revision without resurrecting deleted accounts.
    pub(crate) fn accept_provider(&mut self, instance: ProviderInstance) {
        if let Some(c) = self.status.catalog.as_mut()
            && let Some(p) = c
                .provider_instances
                .iter_mut()
                .find(|p| p.id == instance.id)
            && p.revision < instance.revision
        {
            *p = instance;
            self.providers_changed();
        }
    }

    /// Starts a live probe even when the creation push preceded the reply.
    pub(crate) fn provider_added(&mut self, instance: ProviderInstance, cx: &mut Context<V>) {
        let Some(c) = self.status.catalog.as_mut() else {
            return;
        };
        let key = ProbeKey::account(&instance);
        if c.provider(&instance.id).is_none() {
            c.apply(Update::Catalog(Box::new(
                harn_protocol::CatalogChangedNotification::ProviderInstanceUpserted { instance },
            )));
        }
        self.probe(key, ProbeFreshness::ForceRefresh, cx);
    }

    /// Invalidates retired revisions before any subsequent RPC completion.
    pub(super) fn providers_changed(&mut self) {
        self.sync_discovery();
        if let Some(c) = self.status.catalog.as_deref() {
            self.providers.prune_stale_providers(c);
            self.providers.pending = true;
        }
    }

    /// Dispatches background probes after foreground history and review requests.
    pub(crate) fn sync_providers(&mut self, cx: &mut Context<V>) {
        self.sync_discovery();
        if !self.status.synced || !std::mem::take(&mut self.providers.pending) {
            return;
        }
        let Some(c) = self.status.catalog.as_deref() else {
            return;
        };
        if c.projects.is_empty() || c.provider_instances.is_empty() {
            self.load_driver_discovery(false, cx);
        }
        self.probe_all_providers(ProbeFreshness::CachedOrProbe, cx);
    }

    /// Exposes the last driver scan without starting a new request.
    pub(crate) fn driver_discovery(&self) -> &DriverDiscoveryState {
        &self.providers.drivers
    }

    /// Coalesces scans and allows an explicit retry after installation.
    pub(crate) fn load_driver_discovery(&mut self, force: bool, cx: &mut Context<V>) {
        self.sync_discovery();
        if matches!(self.providers.drivers, DriverDiscoveryState::Loading)
            || (!force && !matches!(self.providers.drivers, DriverDiscoveryState::Idle))
        {
            return;
        }
        let Some((_, rx)) = self.request(Operation::Query, |h| async move {
            h.provider_discover_drivers().await
        }) else {
            return;
        };
        self.providers.drivers = DriverDiscoveryState::Loading;
        let scope = self.scope();
        let project = self.project;
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(Ok(list)) => DriverDiscoveryState::Ready(list),
                Ok(Err(e)) => DriverDiscoveryState::Error(e.to_string()),
                Err(_) => DriverDiscoveryState::Error("Detection interrupted".into()),
            };
            let _ = this.update(cx, |view, cx| {
                let c = project(view);
                if c.scope() == scope && c.status.synced {
                    c.providers.drivers = result;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Returns the current account observation shared by all views.
    pub(crate) fn account_probe(&self, instance: &ProviderInstance) -> &ProbeState {
        self.probe_state(&ProbeKey::account(instance))
    }

    /// Starts one independent request for each missing or explicitly refreshed account.
    pub(crate) fn probe_all_providers(&mut self, freshness: ProbeFreshness, cx: &mut Context<V>) {
        let Some(c) = self.status.catalog.as_ref() else {
            return;
        };
        let keys = c
            .provider_instances
            .iter()
            .map(ProbeKey::account)
            .filter(|k| {
                freshness == ProbeFreshness::ForceRefresh
                    || matches!(self.probe_state(k), ProbeState::Unknown)
            })
            .collect::<Vec<_>>();
        for key in keys {
            self.probe(key, freshness, cx)
        }
    }

    /// Reads provider capabilities for the selected projection.
    pub(crate) fn probe_state(&self, key: &ProbeKey) -> &ProbeState {
        self.providers.probes.state(key)
    }

    /// Dispatches an account or model probe once, unless explicitly retried.
    pub(crate) fn probe(&mut self, key: ProbeKey, freshness: ProbeFreshness, cx: &mut Context<V>) {
        self.sync_discovery();
        if !self.status.synced
            || !self
                .status
                .catalog
                .as_ref()
                .and_then(|c| c.provider(&key.provider))
                .is_some_and(|p| p.revision == key.revision)
            || (freshness == ProbeFreshness::CachedOrProbe
                && !matches!(self.probe_state(&key), ProbeState::Unknown))
        {
            return;
        }
        let Some(ticket) = self.providers.probes.begin(key.clone(), freshness) else {
            return;
        };
        let params = ProviderProbeHealthParams {
            instance_id: key.provider.clone(),
            model_id: key.model.clone(),
            freshness,
        };
        let scope = self.scope();
        let project = self.project;
        let Some((_, rx)) = self.request(Operation::Query, move |h| async move {
            h.provider_probe_health(&params).await
        }) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(Ok(res)) => Ok(res),
                Ok(Err(e)) => match e.rpc_error() {
                    Some(error)
                        if matches!(
                            error.data,
                            Some(RpcErrorData::Structured(
                                RpcErrorKind::AuthenticationRequired { .. }
                                    | RpcErrorKind::DriverUnavailable { .. }
                            ))
                        ) =>
                    {
                        Ok(ProviderInstanceHealth {
                            instance_id: key.provider.clone(),
                            health: ProviderHealthStatus::Unavailable {
                                error: error.clone(),
                            },
                        })
                    }
                    _ => Err(e.to_string()),
                },
                Err(_) => Err("Probe interrupted".into()),
            };
            let _ = this.update(cx, |v, cx| {
                let c = project(v);
                if c.scope() == scope
                    && c.status.synced
                    && c.status
                        .catalog
                        .as_ref()
                        .and_then(|catalog| catalog.provider(&key.provider))
                        .is_some_and(|p| p.revision == key.revision)
                    && c.providers.probes.finish(&key, ticket, result)
                {
                    if key.model.is_none() {
                        c.initial_quota(&key.provider, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn initial_quota(&mut self, id: &ProviderInstanceId, cx: &mut Context<V>) {
        let Some(c) = self.status.catalog.as_ref() else {
            return;
        };
        let Some(p) = c.provider(id) else { return };
        let ProbeState::Ready(health) = self.account_probe(p) else {
            return;
        };
        let ProviderHealthStatus::Healthy { auth, .. } = &health.health else {
            return;
        };
        if !matches!(auth, AuthStatus::Unauthenticated { .. })
            && driver_descriptor(p.driver_kind).quota_support == ProviderQuotaSupport::Independent
            && !self.providers.refreshes.contains_key(id)
            && c.quotas.get(id).is_none_or(|q| q.snapshot.is_none())
        {
            self.refresh_provider_quota(id.clone(), cx);
        }
    }

    /// Refreshes independent quotas alongside a full health scan.
    pub(crate) fn refresh_all_quotas(&mut self, cx: &mut Context<V>) {
        let Some(c) = self.status.catalog.as_ref() else {
            return;
        };
        let ids = c
            .provider_instances
            .iter()
            .filter(|p| {
                driver_descriptor(p.driver_kind).quota_support == ProviderQuotaSupport::Independent
            })
            .map(|p| p.id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            self.refresh_provider_quota(id, cx)
        }
    }

    /// Reads per-account progress and errors without hiding cached quota.
    pub(crate) fn quota_refresh_state(&self, id: &ProviderInstanceId) -> &QuotaRefreshState {
        self.providers
            .refreshes
            .get(id)
            .map_or(&QuotaRefreshState::Idle, |(_, state)| state)
    }

    /// Refreshes one quota without overwriting a newer subscription update.
    pub(crate) fn refresh_provider_quota(&mut self, id: ProviderInstanceId, cx: &mut Context<V>) {
        self.sync_discovery();
        if matches!(self.quota_refresh_state(&id), QuotaRefreshState::Loading) {
            return;
        }
        let Some(c) = self.status.catalog.as_ref() else {
            return;
        };
        let Some(p) = c.provider(&id) else { return };
        let revision = p.revision;
        let before = c.quotas.get(&id).cloned();
        let params = ProviderRefreshQuotaParams {
            instance_id: id.clone(),
        };
        let Some((_, rx)) = self.request(Operation::Query, move |h| async move {
            h.provider_refresh_quota(&params).await
        }) else {
            return;
        };
        self.providers
            .refreshes
            .insert(id.clone(), (revision, QuotaRefreshState::Loading));
        let scope = self.scope();
        let project = self.project;
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |view, cx| {
                let c = project(view);
                if c.scope() != scope || !c.status.synced {
                    return;
                }
                let Some(catalog) = c.status.catalog.as_mut() else {
                    return;
                };
                if !catalog
                    .provider(&id)
                    .is_some_and(|p| p.revision == revision)
                {
                    return;
                }
                let state = match result {
                    Ok(Ok(q)) if q.instance_id == id => {
                        if catalog.quotas.get(&id) == before.as_ref() {
                            catalog.apply(Update::Quota(q));
                        }
                        QuotaRefreshState::Idle
                    }
                    Ok(Ok(_)) => QuotaRefreshState::Error("Account mismatch".into()),
                    Ok(Err(e)) => QuotaRefreshState::Error(e.to_string()),
                    Err(_) => QuotaRefreshState::Error("Quota refresh interrupted".into()),
                };
                c.providers.refreshes.insert(id, (revision, state));
                cx.notify();
            });
        })
        .detach();
    }
}
