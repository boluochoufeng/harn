//! Orders provider quota updates across probes, explicit refreshes and live turns.

use std::collections::HashMap;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

use harn_ledger::{PersistedQuotaState, QuotaDisplayState, QuotaTracker};
use harn_protocol::{DriverKind, ProviderInstanceId, ProviderQuota, QuotaSnapshot};
use harn_store::{ProviderInstanceRecord, ProviderQuotaRecord, Store, StoreError};
use tokio::sync::Mutex as AsyncMutex;

use super::{health_cache::ProbeFlightToken, projection_hub::ProjectionHub};
use crate::ids::now_unix_ms;

/// Ties the merge policy to the source of a snapshot.
#[derive(Clone, Copy)]
pub(super) enum QuotaCommitOrder<'a> {
    /// Replaces the snapshot if the request and its optional health probe are still current.
    RequestTicket {
        ticket: u64,
        flight: Option<&'a ProbeFlightToken>,
    },
    /// Merges sparse live updates and supersedes older requests.
    LiveStreamPush,
}

/// Couples the account tracker to its per-instance commit order.
pub(super) struct Quotas {
    quota_tracker: Mutex<QuotaTracker>,
    changed: tokio::sync::Notify,
    /// Monotonic counter allocating start tickets for quota fetches and live stream pushes.
    next_quota_ticket: AtomicU64,
    /// Serializes `quota_tracker` merge + DB write + `quota.updated` broadcast and stores the
    /// highest accepted quota ticket per account so stale probes cannot overwrite newer snapshots.
    quota_update_lock: AsyncMutex<HashMap<ProviderInstanceId, u64>>,
}

impl Quotas {
    /// Hydrates accounts and their last persisted snapshots on daemon startup.
    pub(super) fn hydrate(
        instances: Vec<ProviderInstanceRecord>,
        rows: Vec<ProviderQuotaRecord>,
    ) -> Result<Self, StoreError> {
        let mut tracker = QuotaTracker::new();
        let mut persisted = HashMap::new();
        for row in rows {
            persisted.insert(
                row.instance_id,
                PersistedQuotaState {
                    snapshot: row
                        .snapshot_json
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()?,
                    snapshot_at_ms: row.snapshot_at_ms,
                    limited_at_ms: row.limited_at_ms,
                    limit_reset_at_ms: row.limit_reset_at_ms,
                },
            );
        }
        for inst in instances {
            let state = persisted.remove(&inst.id).unwrap_or_default();
            tracker.hydrate_account(inst.id, inst.driver_kind, state);
        }
        Ok(Self {
            quota_tracker: Mutex::new(tracker),
            changed: tokio::sync::Notify::new(),
            next_quota_ticket: AtomicU64::new(1),
            quota_update_lock: AsyncMutex::new(HashMap::new()),
        })
    }

    fn tracker(&self) -> std::sync::MutexGuard<'_, QuotaTracker> {
        self.quota_tracker
            .lock()
            .expect("quota mutations preserve tracker invariants")
    }

    /// Returns the current projection if the account is registered.
    pub(super) fn current(&self, id: &ProviderInstanceId) -> Option<ProviderQuota> {
        self.tracker()
            .get(id)
            .map(|entry| entry.to_provider_quota(now_unix_ms()))
    }

    /// Tracks a newly created provider before publishing it to subscribers.
    pub(super) fn register(&self, id: ProviderInstanceId, driver: DriverKind) {
        self.quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned")
            .register_account(id, driver);
        self.changed.notify_one();
    }

    /// Removes a deleted provider from in-memory quota tracking under the catalog lock.
    pub(super) fn unregister(&self, instance_id: &ProviderInstanceId) {
        self.quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned")
            .remove_account(instance_id);
        self.changed.notify_one();
    }

    /// Serializes account deletion with outstanding quota writes before taking the catalog lock.
    pub(super) async fn lock_updates(
        &self,
    ) -> tokio::sync::MutexGuard<'_, HashMap<ProviderInstanceId, u64>> {
        self.quota_update_lock.lock().await
    }

    /// Checks both live rate limits and cached windows.
    pub(super) fn availability(&self, instance_id: &ProviderInstanceId) -> QuotaDisplayState {
        let tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        tracker.display_state(instance_id, now_unix_ms())
    }

    /// Copies current account projections for a subscriber resync.
    pub(super) fn snapshots(&self) -> Vec<ProviderQuota> {
        let tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        let now_ms = now_unix_ms();
        tracker
            .iter()
            .map(|entry| entry.to_provider_quota(now_ms))
            .collect()
    }

    /// Reserves the request's place before driver I/O starts.
    pub(super) fn allocate_ticket(&self) -> u64 {
        self.next_quota_ticket.fetch_add(1, Ordering::Relaxed)
    }

    // Stage just this account so a failed write cannot change the live ledger.
    fn stage_account(&self, id: &ProviderInstanceId) -> Option<QuotaTracker> {
        let tracker = self.tracker();
        let entry = tracker.get(id)?;
        let mut candidate = QuotaTracker::new();
        candidate.hydrate_account(
            id.clone(),
            entry.driver(),
            entry.to_persisted_state().unwrap_or_default(),
        );
        Some(candidate)
    }

    // The update lock excludes competing writes and removal across the store await.
    async fn persist_and_commit(
        &self,
        store: &dyn Store,
        driver: DriverKind,
        projection: &ProviderQuota,
    ) -> Result<(), StoreError> {
        persist(store, projection).await?;
        self.tracker().hydrate_account(
            projection.instance_id.clone(),
            driver,
            PersistedQuotaState {
                snapshot: projection.snapshot.clone(),
                snapshot_at_ms: projection.snapshot_at_ms,
                limited_at_ms: projection.limited_at_ms,
                limit_reset_at_ms: projection.limit_reset_at_ms,
            },
        );
        Ok(())
    }

    /// Commits the latest eligible snapshot through persistence and publication.
    pub(super) async fn record(
        &self,
        store: &dyn Store,
        projections: &ProjectionHub,
        instance_id: &ProviderInstanceId,
        driver_kind: DriverKind,
        snapshot: QuotaSnapshot,
        order: QuotaCommitOrder<'_>,
    ) -> Result<(), StoreError> {
        let mut accepted_tickets = self.quota_update_lock.lock().await;
        // Acquire the projection read barrier BEFORE deciding singleflight/ticket ownership so
        // an invalidation or newer force-refresh arriving while waiting on a resync snapshot
        // still vetoes this commit immediately before mutating the tracker.
        let publication = projections.mutation().await;
        if let QuotaCommitOrder::RequestTicket {
            flight: Some(flight),
            ..
        } = order
            && !flight.is_current()
        {
            return Ok(());
        }

        let ticket = match order {
            QuotaCommitOrder::RequestTicket { ticket, .. } => ticket,
            QuotaCommitOrder::LiveStreamPush => self.allocate_ticket(),
        };
        let last_accepted = accepted_tickets.get(instance_id).copied().unwrap_or(0);
        if ticket < last_accepted {
            return Ok(());
        }

        let now_ms = now_unix_ms();
        let Some(mut candidate) = self.stage_account(instance_id) else {
            return Ok(());
        };
        if candidate
            .get(instance_id)
            .and_then(|q| q.updated_at_ms())
            .is_some_and(|ts| ts > now_ms)
        {
            return Ok(());
        }
        let entry = match order {
            QuotaCommitOrder::RequestTicket { .. } => {
                candidate.replace_snapshot(instance_id.clone(), driver_kind, snapshot, now_ms)
            }
            QuotaCommitOrder::LiveStreamPush => {
                candidate.merge_snapshot(instance_id.clone(), driver_kind, snapshot, now_ms)
            }
        };
        let projection = entry.to_provider_quota(now_ms);
        self.persist_and_commit(store, driver_kind, &projection)
            .await?;
        accepted_tickets.insert(instance_id.clone(), ticket);
        publication.publish_quota_updated(projection);
        self.changed.notify_one();
        Ok(())
    }

    /// Supersedes older probes when a turn encounters a runtime limit.
    pub(super) async fn mark_rate_limited(
        &self,
        store: &dyn Store,
        projections: &ProjectionHub,
        instance_id: &ProviderInstanceId,
        driver_kind: DriverKind,
        reset_at_ms: Option<i64>,
    ) -> Result<(), StoreError> {
        let mut tickets = self.quota_update_lock.lock().await;
        let publication = projections.mutation().await;
        let Some(mut candidate) = self.stage_account(instance_id) else {
            return Ok(());
        };
        let ticket = self.allocate_ticket();
        let now = now_unix_ms();
        candidate.mark_rate_limited(instance_id.clone(), driver_kind, reset_at_ms, now);
        let projection = candidate
            .get(instance_id)
            .expect("the staged account remains registered")
            .to_provider_quota(now);
        self.persist_and_commit(store, driver_kind, &projection)
            .await?;
        tickets.insert(instance_id.clone(), ticket);
        publication.publish_quota_updated(projection);
        self.changed.notify_one();
        Ok(())
    }

    /// Sleeps until the next limiting boundary or a change to the schedule.
    pub(super) async fn run_timer(
        &self,
        store: &dyn Store,
        projections: &ProjectionHub,
    ) -> Result<(), StoreError> {
        let mut previous = now_unix_ms();
        loop {
            let deadline = {
                let _updates = self.quota_update_lock.lock().await;
                let publication = projections.mutation().await;
                let now = now_unix_ms();
                let updates = self
                    .tracker()
                    .iter()
                    .filter_map(|entry| {
                        let expired = entry.has_expired_runtime_mark(now);
                        (expired || entry.display_state(previous) != entry.display_state(now))
                            .then(|| (expired, entry.driver(), entry.to_provider_quota(now)))
                    })
                    .collect::<Vec<_>>();
                for (expired, driver, quota) in updates {
                    if expired {
                        self.persist_and_commit(store, driver, &quota).await?;
                    }
                    publication.publish_quota_updated(quota);
                }
                previous = now;
                self.tracker().next_recheck_at_ms(now)
            };
            if let Some(at) = deadline {
                let delay = std::time::Duration::from_millis(
                    at.saturating_sub(now_unix_ms()).max(0).cast_unsigned(),
                );
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = self.changed.notified() => {}
                }
            } else {
                self.changed.notified().await
            }
        }
    }
}

async fn persist(store: &dyn Store, q: &ProviderQuota) -> Result<(), StoreError> {
    if q.snapshot.is_none() && q.limited_at_ms.is_none() {
        return store.delete_provider_quota(&q.instance_id).await;
    }
    store
        .upsert_provider_quota(ProviderQuotaRecord {
            instance_id: q.instance_id.clone(),
            snapshot_json: q.snapshot.as_ref().map(serde_json::to_string).transpose()?,
            snapshot_at_ms: q.snapshot_at_ms,
            limited_at_ms: q.limited_at_ms,
            limit_reset_at_ms: q.limit_reset_at_ms,
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use harn_store::TursoStore;

    #[tokio::test]
    async fn failed_quota_writes_leave_the_account_and_ticket_order_unchanged() {
        // An unmigrated database rejects both quota upserts and deletes.
        let store = TursoStore::open(":memory:").await.unwrap();
        let hub = ProjectionHub::new();
        let receiver = hub.subscribe();
        let quotas = Quotas::hydrate(vec![], vec![]).unwrap();
        let id = ProviderInstanceId::try_new("account").unwrap();
        let driver = DriverKind::Codex;
        quotas.register(id.clone(), driver);
        let before = quotas.current(&id).unwrap();
        let ticket = quotas.allocate_ticket();
        for order in [
            QuotaCommitOrder::RequestTicket {
                ticket,
                flight: None,
            },
            QuotaCommitOrder::LiveStreamPush,
        ] {
            quotas
                .record(&store, &hub, &id, driver, QuotaSnapshot::default(), order)
                .await
                .unwrap_err();
            assert_eq!(quotas.current(&id), Some(before.clone()));
            assert!(quotas.lock_updates().await.is_empty());
        }
        quotas
            .mark_rate_limited(&store, &hub, &id, driver, None)
            .await
            .unwrap_err();
        assert_eq!(quotas.current(&id), Some(before));
        assert!(quotas.lock_updates().await.is_empty());

        let expired = PersistedQuotaState {
            limited_at_ms: Some(1),
            limit_reset_at_ms: Some(2),
            ..Default::default()
        };
        quotas
            .tracker()
            .hydrate_account(id.clone(), driver, expired.clone());
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            quotas.run_timer(&store, &hub),
        )
        .await
        .expect("the expired mark requires immediate deletion")
        .unwrap_err();
        assert_eq!(
            quotas.tracker().get(&id).unwrap().to_persisted_state(),
            Some(expired)
        );
        assert!(receiver.is_empty());
        store.close().await.unwrap();
    }
}
