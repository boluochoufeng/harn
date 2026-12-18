//! Orders provider quota updates across probes, explicit refreshes and live turns.

use std::collections::HashMap;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

use harn_ledger::{QuotaAvailability, QuotaTracker};
use harn_protocol::{DriverKind, ProviderInstanceId, QuotaSnapshot, QuotaUpdatedNotification};
use harn_store::{ProviderInstanceRecord, Store};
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
    /// Monotonic counter allocating start tickets for quota fetches and live stream pushes.
    next_quota_ticket: AtomicU64,
    /// Serializes `quota_tracker` merge + DB write + `quota.updated` broadcast and stores the
    /// highest accepted quota ticket per account so stale probes cannot overwrite newer snapshots.
    quota_update_lock: AsyncMutex<HashMap<ProviderInstanceId, u64>>,
}

impl Quotas {
    /// Hydrates accounts and their last persisted snapshots on daemon startup.
    pub(super) fn hydrate(instances: Vec<ProviderInstanceRecord>) -> Self {
        let mut tracker = QuotaTracker::new();
        for inst in instances {
            tracker.register_account(inst.id.clone(), inst.driver_kind);
            if let Some(raw_json) = inst.quota_snapshot_json.as_deref() {
                match serde_json::from_str::<QuotaSnapshot>(raw_json) {
                    Ok(snapshot) => {
                        let ts = inst.quota_updated_at_ms.unwrap_or(inst.updated_at_ms);
                        tracker.replace_snapshot(inst.id, inst.driver_kind, snapshot, ts);
                    }
                    Err(err) => {
                        tracing::warn!(
                            instance_id = %inst.id,
                            error = %err,
                            "ignoring malformed persisted quota_snapshot_json on boot"
                        );
                    }
                }
            }
        }

        Self {
            quota_tracker: Mutex::new(tracker),
            next_quota_ticket: AtomicU64::new(1),
            quota_update_lock: AsyncMutex::new(HashMap::new()),
        }
    }

    /// Tracks a newly created provider before publishing it to subscribers.
    pub(super) fn register(&self, id: ProviderInstanceId, driver: DriverKind) {
        self.quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned")
            .register_account(id, driver);
    }

    /// Removes a deleted provider from in-memory quota tracking under the catalog lock.
    pub(super) fn unregister(&self, instance_id: &ProviderInstanceId) {
        self.quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned")
            .remove_account(instance_id);
    }

    /// Drops accepted-ticket bookkeeping for a removed provider after releasing the projection barrier.
    pub(super) async fn forget_ticket(&self, instance_id: &ProviderInstanceId) {
        self.quota_update_lock.lock().await.remove(instance_id);
    }

    /// Checks both live rate limits and cached windows.
    pub(super) fn availability(&self, instance_id: &ProviderInstanceId) -> QuotaAvailability {
        let tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        tracker.availability(instance_id, now_unix_ms())
    }

    /// Copies current account projections for a subscriber resync.
    pub(super) fn snapshots(&self) -> Vec<QuotaUpdatedNotification> {
        let tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        let now_ms = now_unix_ms();
        tracker
            .iter()
            .filter_map(|entry| {
                let quota_availability = entry.availability(now_ms);
                if entry.snapshot().is_none() && quota_availability == QuotaAvailability::Unknown {
                    return None;
                }
                Some(QuotaUpdatedNotification {
                    provider_instance_id: entry.instance_id().clone(),
                    quota_snapshot: entry.snapshot().cloned(),
                    updated_at_ms: entry.updated_at_ms(),
                    quota_availability,
                })
            })
            .collect()
    }

    /// Reserves the request's place before driver I/O starts.
    pub(super) fn allocate_ticket(&self) -> u64 {
        self.next_quota_ticket.fetch_add(1, Ordering::Relaxed)
    }

    /// Returns the last accepted snapshot and its timestamp.
    pub(super) fn current_snapshot(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> Option<(QuotaSnapshot, i64)> {
        let tracker = self
            .quota_tracker
            .lock()
            .expect("quota tracker mutex poisoned");
        tracker
            .get(instance_id)
            .and_then(|entry| Some((entry.snapshot()?.clone(), entry.updated_at_ms()?)))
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
    ) -> Option<(QuotaSnapshot, i64)> {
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
            return self.current_snapshot(instance_id);
        }

        let ticket = match order {
            QuotaCommitOrder::RequestTicket { ticket, .. } => ticket,
            QuotaCommitOrder::LiveStreamPush => self.allocate_ticket(),
        };
        let last_accepted = accepted_tickets.get(instance_id).copied().unwrap_or(0);
        if ticket < last_accepted {
            return self.current_snapshot(instance_id);
        }

        let now_ms = now_unix_ms();
        let (effective_snapshot, effective_ts, quota_availability) = {
            let mut tracker = self
                .quota_tracker
                .lock()
                .expect("quota tracker mutex poisoned");
            // Do not resurrect a provider removed while a probe or refresh was in flight.
            let existing = tracker.get(instance_id)?;
            let prev = existing.snapshot().cloned().zip(existing.updated_at_ms());
            if let Some((prev_snap, prev_ts)) = prev
                && now_ms < prev_ts
            {
                // Guard against host wall-clock regression overwriting a fresher persisted snapshot.
                (prev_snap, prev_ts, None)
            } else {
                let entry = match order {
                    QuotaCommitOrder::RequestTicket { .. } => tracker.replace_snapshot(
                        instance_id.clone(),
                        driver_kind,
                        snapshot.clone(),
                        now_ms,
                    ),
                    QuotaCommitOrder::LiveStreamPush => tracker.merge_snapshot(
                        instance_id.clone(),
                        driver_kind,
                        snapshot.clone(),
                        now_ms,
                    ),
                };
                let merged = entry.snapshot().cloned().unwrap_or(snapshot);
                let ts = entry.updated_at_ms().unwrap_or(now_ms);
                (merged, ts, Some(tracker.availability(instance_id, now_ms)))
            }
        };

        if let Some(quota_availability) = quota_availability {
            accepted_tickets.insert(instance_id.clone(), ticket);
            if let Ok(json_str) = serde_json::to_string(&effective_snapshot)
                && let Err(err) = store
                    .update_provider_quota(instance_id, json_str, effective_ts)
                    .await
            {
                tracing::warn!(
                    instance_id = %instance_id,
                    error = %err,
                    "failed to persist updated provider quota snapshot"
                );
            }
            publication.publish_quota_updated(QuotaUpdatedNotification {
                provider_instance_id: instance_id.clone(),
                quota_snapshot: Some(effective_snapshot.clone()),
                updated_at_ms: Some(effective_ts),
                quota_availability,
            });
        }

        Some((effective_snapshot, effective_ts))
    }

    /// Supersedes outstanding requests when a live turn hits a rate limit.
    pub(super) async fn mark_rate_limited(
        &self,
        projections: &ProjectionHub,
        instance_id: &ProviderInstanceId,
        driver_kind: DriverKind,
        reset_at_ms: Option<i64>,
    ) {
        let mut accepted_tickets = self.quota_update_lock.lock().await;
        let publication = projections.mutation().await;
        let notification = {
            let mut tracker = self
                .quota_tracker
                .lock()
                .expect("quota tracker mutex poisoned");
            if tracker.get(instance_id).is_none() {
                return;
            }
            let now_ms = now_unix_ms();
            tracker.mark_rate_limited(instance_id.clone(), driver_kind, reset_at_ms, now_ms);
            let entry = tracker
                .get(instance_id)
                .expect("marking a rate limit registers the account");
            QuotaUpdatedNotification {
                provider_instance_id: instance_id.clone(),
                quota_snapshot: entry.snapshot().cloned(),
                updated_at_ms: entry.updated_at_ms(),
                quota_availability: entry.availability(now_ms),
            }
        };
        accepted_tickets.insert(instance_id.clone(), self.allocate_ticket());
        publication.publish_quota_updated(notification);
    }
}
