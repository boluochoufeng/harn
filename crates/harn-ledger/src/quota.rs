//! Per-account quota snapshot caching, sparse merge, rate-limit evaluation, and failover selection.

use std::collections::BTreeMap;

use harn_protocol::{DriverKind, ProviderInstanceId, QuotaBucket, QuotaSnapshot};

pub use harn_protocol::QuotaDisplayState;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum RuntimeRateLimitMark {
    #[default]
    Clear,
    Active {
        reset_at_ms: Option<i64>,
        observed_at_ms: i64,
    },
}

/// Stores the independent snapshot and runtime signal.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PersistedQuotaState {
    /// Contains the latest merged report.
    pub snapshot: Option<QuotaSnapshot>,
    /// Dates the report in Unix milliseconds.
    pub snapshot_at_ms: Option<i64>,
    /// Dates the last runtime limit in Unix milliseconds.
    pub limited_at_ms: Option<i64>,
    /// Dates its reset in Unix milliseconds.
    pub limit_reset_at_ms: Option<i64>,
}

/// Cached quota and rate-limit state for a single [`ProviderInstanceId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedQuota {
    instance_id: ProviderInstanceId,
    driver: DriverKind,
    snapshot: Option<QuotaSnapshot>,
    updated_at_ms: Option<i64>,
    runtime_mark: RuntimeRateLimitMark,
}

impl TrackedQuota {
    /// Returns the provider instance identifier.
    #[must_use]
    pub const fn instance_id(&self) -> &ProviderInstanceId {
        &self.instance_id
    }

    /// Returns the driver backend kind associated with this account.
    #[must_use]
    pub const fn driver(&self) -> DriverKind {
        self.driver
    }

    /// Returns the latest sparse-merged [`QuotaSnapshot`], if any has been recorded.
    #[must_use]
    pub const fn snapshot(&self) -> Option<&QuotaSnapshot> {
        self.snapshot.as_ref()
    }

    /// Returns the Unix epoch timestamp in milliseconds when [`Self::snapshot`] was last updated.
    #[must_use]
    pub const fn updated_at_ms(&self) -> Option<i64> {
        self.updated_at_ms
    }

    /// Returns the raw earliest quota reset timestamp in milliseconds across all cached windows and
    /// any active runtime rate-limit signal (regardless of whether a given window is currently
    /// exhausted or already expired).
    ///
    /// For the actively limiting future reset timestamp at a specific `now_ms`, inspect
    /// [`Self::display_state`].
    #[must_use]
    pub fn earliest_reset_at_ms(&self) -> Option<i64> {
        let snapshot_reset = self
            .snapshot
            .as_ref()
            .and_then(QuotaSnapshot::earliest_reset_at_ms);
        let mark_reset = match self.runtime_mark {
            RuntimeRateLimitMark::Clear => None,
            RuntimeRateLimitMark::Active { reset_at_ms, .. } => reset_at_ms,
        };
        match (snapshot_reset, mark_reset) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Evaluates whether this account is available or rate-limited at `now_ms`.
    #[must_use]
    pub fn display_state(&self, now_ms: i64) -> QuotaDisplayState {
        let mut limited = false;
        let mut limiting_resets = Vec::new();

        let (limited_at_ms, reset_at_ms) = self.active_mark_times(now_ms);
        if limited_at_ms.is_some() {
            limited = true;
            limiting_resets.extend(reset_at_ms);
        }

        if let Some(snapshot) = &self.snapshot {
            let snapshot_status = evaluate_snapshot_limits(snapshot, now_ms);
            if snapshot_status.is_limited {
                limited = true;
                if let Some(reset) = snapshot_status.earliest_reset_at_ms {
                    limiting_resets.push(reset);
                }
            }
        }

        if limited {
            return QuotaDisplayState::RateLimited {
                earliest_reset_at_ms: limiting_resets.into_iter().min(),
            };
        }

        if self.snapshot.is_some() {
            QuotaDisplayState::Available
        } else if harn_protocol::driver_descriptor(self.driver).quota_support
            == harn_protocol::ProviderQuotaSupport::None
        {
            QuotaDisplayState::Unsupported
        } else {
            QuotaDisplayState::Unknown
        }
    }

    /// Returns the next future boundary among currently limiting signals.
    #[must_use]
    pub fn next_recheck_at_ms(&self, now_ms: i64) -> Option<i64> {
        match self.display_state(now_ms) {
            QuotaDisplayState::RateLimited {
                earliest_reset_at_ms,
            } => earliest_reset_at_ms,
            _ => None,
        }
    }

    /// Reports whether a stored limit needs cleanup even if the display state is unchanged.
    #[must_use]
    pub fn has_expired_runtime_mark(&self, now_ms: i64) -> bool {
        matches!(self.runtime_mark, RuntimeRateLimitMark::Active { reset_at_ms: Some(at), .. } if at <= now_ms)
    }

    /// Clears an elapsed runtime limit, reporting whether persistence must change.
    pub fn prune_expired_runtime_mark(&mut self, now_ms: i64) -> bool {
        if self.has_expired_runtime_mark(now_ms) {
            self.runtime_mark = RuntimeRateLimitMark::Clear;
            true
        } else {
            false
        }
    }

    fn mark_times(&self) -> (Option<i64>, Option<i64>) {
        match self.runtime_mark {
            RuntimeRateLimitMark::Clear => (None, None),
            RuntimeRateLimitMark::Active {
                observed_at_ms,
                reset_at_ms,
            } => (Some(observed_at_ms), reset_at_ms),
        }
    }

    fn active_mark_times(&self, now_ms: i64) -> (Option<i64>, Option<i64>) {
        if self.has_expired_runtime_mark(now_ms) {
            (None, None)
        } else {
            self.mark_times()
        }
    }

    /// Projects the current display state and only unexpired runtime limits.
    #[must_use]
    pub fn to_provider_quota(&self, now_ms: i64) -> harn_protocol::ProviderQuota {
        let (limited_at_ms, limit_reset_at_ms) = self.active_mark_times(now_ms);
        harn_protocol::ProviderQuota {
            instance_id: self.instance_id.clone(),
            state: self.display_state(now_ms),
            snapshot: self.snapshot.clone(),
            snapshot_at_ms: self.updated_at_ms,
            limited_at_ms,
            limit_reset_at_ms,
        }
    }

    /// Returns no row when the account has neither a snapshot nor a runtime limit.
    #[must_use]
    pub fn to_persisted_state(&self) -> Option<PersistedQuotaState> {
        let (limited_at_ms, limit_reset_at_ms) = self.mark_times();
        (self.snapshot.is_some() || limited_at_ms.is_some()).then(|| PersistedQuotaState {
            snapshot: self.snapshot.clone(),
            snapshot_at_ms: self.updated_at_ms,
            limited_at_ms,
            limit_reset_at_ms,
        })
    }

    fn max_used_percent(&self) -> Option<u32> {
        self.snapshot.as_ref().and_then(|snap| {
            snap.buckets
                .iter()
                .flat_map(|bucket| [bucket.primary.as_ref(), bucket.secondary.as_ref()])
                .flatten()
                .map(|window| window.used_percent)
                .max()
        })
    }
}

struct SnapshotLimitCheck {
    is_limited: bool,
    earliest_reset_at_ms: Option<i64>,
}

fn evaluate_snapshot_limits(snapshot: &QuotaSnapshot, now_ms: i64) -> SnapshotLimitCheck {
    let mut is_limited = false;
    let mut resets = Vec::new();

    for bucket in &snapshot.buckets {
        let bucket_check = evaluate_bucket_limits(bucket, now_ms);
        if bucket_check.is_limited {
            is_limited = true;
            if let Some(reset) = bucket_check.earliest_reset_at_ms {
                resets.push(reset);
            }
        }
    }

    let any_spendable_credits = snapshot.buckets.iter().any(bucket_has_spendable_credits);
    if snapshot.ordinary_usage_allowed == Some(false) && !any_spendable_credits {
        let all_resets: Vec<i64> = snapshot
            .buckets
            .iter()
            .flat_map(|bucket| [bucket.primary.as_ref(), bucket.secondary.as_ref()])
            .flatten()
            .filter_map(|window| window.resets_at_ms)
            .collect();
        let earliest_future = all_resets
            .iter()
            .copied()
            .filter(|&reset| now_ms < reset)
            .min();
        if all_resets.is_empty() || earliest_future.is_some() {
            is_limited = true;
            if let Some(reset) = earliest_future {
                resets.push(reset);
            }
        }
    }

    SnapshotLimitCheck {
        is_limited,
        earliest_reset_at_ms: resets.into_iter().min(),
    }
}

fn evaluate_bucket_limits(bucket: &QuotaBucket, now_ms: i64) -> SnapshotLimitCheck {
    let windows = [bucket.primary.as_ref(), bucket.secondary.as_ref()];
    let mut exhausted_resets = Vec::new();
    let mut any_exhausted_window = false;
    let mut any_active_exhausted_window = false;
    let mut all_known_resets = Vec::new();

    for window in windows.into_iter().flatten() {
        if let Some(reset) = window.resets_at_ms {
            all_known_resets.push(reset);
        }
        if window.used_percent >= 100 {
            any_exhausted_window = true;
            if window.resets_at_ms.is_none_or(|reset| now_ms < reset) {
                any_active_exhausted_window = true;
                if let Some(reset) = window.resets_at_ms {
                    exhausted_resets.push(reset);
                }
            }
        }
    }

    let earliest_future_known = all_known_resets
        .iter()
        .copied()
        .filter(|&reset| now_ms < reset)
        .min();

    if bucket.spend_control_reached == Some(true) {
        return SnapshotLimitCheck {
            is_limited: true,
            earliest_reset_at_ms: exhausted_resets.into_iter().min(),
        };
    }

    if bucket.rate_limit_reached_type.is_some() {
        if any_exhausted_window {
            if any_active_exhausted_window {
                return SnapshotLimitCheck {
                    is_limited: true,
                    earliest_reset_at_ms: exhausted_resets.into_iter().min(),
                };
            }
        } else if all_known_resets.is_empty() || earliest_future_known.is_some() {
            return SnapshotLimitCheck {
                is_limited: true,
                earliest_reset_at_ms: earliest_future_known,
            };
        }
    }

    if any_active_exhausted_window && !bucket_has_spendable_credits(bucket) {
        return SnapshotLimitCheck {
            is_limited: true,
            earliest_reset_at_ms: exhausted_resets.into_iter().min(),
        };
    }

    SnapshotLimitCheck {
        is_limited: false,
        earliest_reset_at_ms: None,
    }
}

fn bucket_has_spendable_credits(bucket: &QuotaBucket) -> bool {
    bucket
        .credits
        .as_ref()
        .is_some_and(|credits| credits.unlimited || credits.has_credits)
}

/// Tracks per-account quota snapshots and rate-limit state across provider instances.
#[derive(Debug, Default, Clone)]
pub struct QuotaTracker {
    accounts: BTreeMap<ProviderInstanceId, TrackedQuota>,
}

impl QuotaTracker {
    /// Creates an empty [`QuotaTracker`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a provider account instance so it is visible to healthy-failover queries even
    /// before its first quota snapshot arrives.
    ///
    /// If `instance_id` is already registered, updates its [`DriverKind`] while preserving cached
    /// quota state.
    pub fn register_account(&mut self, instance_id: ProviderInstanceId, driver: DriverKind) {
        self.accounts
            .entry(instance_id.clone())
            .and_modify(|entry| entry.driver = driver)
            .or_insert_with(|| TrackedQuota {
                instance_id,
                driver,
                snapshot: None,
                updated_at_ms: None,
                runtime_mark: RuntimeRateLimitMark::Clear,
            });
    }

    /// Restores a durable snapshot and limit without treating either as a fresh observation.
    pub fn hydrate_account(
        &mut self,
        instance_id: ProviderInstanceId,
        driver: DriverKind,
        state: PersistedQuotaState,
    ) {
        let runtime_mark = match state.limited_at_ms {
            Some(observed_at_ms) => RuntimeRateLimitMark::Active {
                observed_at_ms,
                reset_at_ms: state.limit_reset_at_ms,
            },
            None => RuntimeRateLimitMark::Clear,
        };
        self.accounts.insert(
            instance_id.clone(),
            TrackedQuota {
                instance_id,
                driver,
                snapshot: state.snapshot,
                updated_at_ms: state.snapshot_at_ms,
                runtime_mark,
            },
        );
    }

    /// Returns the first future display transition across all accounts.
    #[must_use]
    pub fn next_recheck_at_ms(&self, now_ms: i64) -> Option<i64> {
        self.iter()
            .filter_map(|q| q.next_recheck_at_ms(now_ms))
            .min()
    }

    /// Visits registered accounts for expiry maintenance.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut TrackedQuota> {
        self.accounts.values_mut()
    }

    /// Removes `instance_id` from quota tracking, returning `true` if it was present.
    pub fn remove_account(&mut self, instance_id: &ProviderInstanceId) -> bool {
        self.accounts.remove(instance_id).is_some()
    }

    /// Returns the number of tracked provider instances.
    #[must_use]
    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    /// Returns `true` if no provider instances are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }

    /// Merges a sparse [`QuotaSnapshot`] push update onto `instance_id` using
    /// [`QuotaSnapshot::merge_sparse`].
    ///
    /// Automatically registers the account if not previously registered. Ignores out-of-order
    /// updates whose `updated_at_ms` is strictly older than the cached snapshot timestamp, and
    /// clears an older runtime rate-limit mark when the merged snapshot reports available capacity.
    pub fn merge_snapshot(
        &mut self,
        instance_id: ProviderInstanceId,
        driver: DriverKind,
        update: QuotaSnapshot,
        updated_at_ms: i64,
    ) -> &TrackedQuota {
        let entry = self
            .accounts
            .entry(instance_id.clone())
            .or_insert_with(|| TrackedQuota {
                instance_id,
                driver,
                snapshot: None,
                updated_at_ms: None,
                runtime_mark: RuntimeRateLimitMark::Clear,
            });
        if entry.updated_at_ms.is_some_and(|prev| updated_at_ms < prev) {
            return entry;
        }
        entry.driver = driver;
        if let Some(existing) = &mut entry.snapshot {
            existing.merge_sparse(update);
        } else {
            let mut fresh = QuotaSnapshot::default();
            fresh.merge_sparse(update);
            entry.snapshot = Some(fresh);
        }
        entry.updated_at_ms = Some(updated_at_ms);
        clear_superseded_runtime_mark(entry, updated_at_ms);
        entry
    }

    /// Replaces the cached snapshot for `instance_id` with a fresh full read snapshot.
    ///
    /// Ignores out-of-order snapshots whose `updated_at_ms` is strictly older than the currently
    /// cached snapshot timestamp.
    pub fn replace_snapshot(
        &mut self,
        instance_id: ProviderInstanceId,
        driver: DriverKind,
        mut snapshot: QuotaSnapshot,
        updated_at_ms: i64,
    ) -> &TrackedQuota {
        snapshot.buckets.sort_by(|a, b| a.limit_id.cmp(&b.limit_id));
        let entry = self
            .accounts
            .entry(instance_id.clone())
            .or_insert_with(|| TrackedQuota {
                instance_id,
                driver,
                snapshot: None,
                updated_at_ms: None,
                runtime_mark: RuntimeRateLimitMark::Clear,
            });
        if entry.updated_at_ms.is_some_and(|prev| updated_at_ms < prev) {
            return entry;
        }
        entry.driver = driver;
        entry.snapshot = Some(snapshot);
        entry.updated_at_ms = Some(updated_at_ms);
        clear_superseded_runtime_mark(entry, updated_at_ms);
        entry
    }

    /// Records a runtime rate-limit failure (for example, from `TurnFailureKind::RateLimited`)
    /// even when no quota push frame has arrived yet.
    ///
    /// Ignores stale marks whose `observed_at_ms` is strictly older than a newer cached snapshot or
    /// previously recorded runtime rate-limit mark.
    pub fn mark_rate_limited(
        &mut self,
        instance_id: ProviderInstanceId,
        driver: DriverKind,
        reset_at_ms: Option<i64>,
        observed_at_ms: i64,
    ) {
        let entry = self
            .accounts
            .entry(instance_id.clone())
            .or_insert_with(|| TrackedQuota {
                instance_id,
                driver,
                snapshot: None,
                updated_at_ms: None,
                runtime_mark: RuntimeRateLimitMark::Clear,
            });
        if entry
            .updated_at_ms
            .is_some_and(|prev| observed_at_ms < prev)
        {
            return;
        }
        if let RuntimeRateLimitMark::Active {
            observed_at_ms: prev_obs,
            ..
        } = entry.runtime_mark
            && observed_at_ms < prev_obs
        {
            return;
        }
        entry.driver = driver;
        entry.runtime_mark = RuntimeRateLimitMark::Active {
            reset_at_ms,
            observed_at_ms,
        };
    }

    /// Returns the tracked quota entry for `instance_id`, if registered.
    #[must_use]
    pub fn get(&self, instance_id: &ProviderInstanceId) -> Option<&TrackedQuota> {
        self.accounts.get(instance_id)
    }

    /// Iterates over all tracked provider account quota entries in deterministic ID order.
    pub fn iter(&self) -> impl Iterator<Item = &TrackedQuota> {
        self.accounts.values()
    }

    /// Evaluates [`QuotaDisplayState`] for `instance_id` at `now_ms`.
    #[must_use]
    pub fn display_state(
        &self,
        instance_id: &ProviderInstanceId,
        now_ms: i64,
    ) -> QuotaDisplayState {
        self.accounts
            .get(instance_id)
            .map_or(QuotaDisplayState::Unknown, |entry| {
                entry.display_state(now_ms)
            })
    }

    /// Returns `true` if `instance_id` is currently rate-limited at `now_ms`.
    #[must_use]
    pub fn is_rate_limited(&self, instance_id: &ProviderInstanceId, now_ms: i64) -> bool {
        self.display_state(instance_id, now_ms).is_rate_limited()
    }

    /// Returns the raw earliest known quota reset timestamp in milliseconds for `instance_id`.
    #[must_use]
    pub fn earliest_reset_at_ms(&self, instance_id: &ProviderInstanceId) -> Option<i64> {
        self.accounts
            .get(instance_id)
            .and_then(TrackedQuota::earliest_reset_at_ms)
    }

    /// Lists healthy same-driver failover candidates (excluding `exclude`, if specified) ordered
    /// deterministically: known accounts with the lowest peak window utilization first, followed by
    /// accounts with unknown utilization, breaking ties by [`ProviderInstanceId`].
    ///
    /// Note: this ranks accounts purely by quota availability; callers selecting an actual
    /// failover target should intersect these candidates with auth/health and target-model checks.
    #[must_use]
    pub fn healthy_candidates(
        &self,
        driver: DriverKind,
        exclude: Option<&ProviderInstanceId>,
        now_ms: i64,
    ) -> Vec<ProviderInstanceId> {
        let mut ranked: Vec<(bool, u32, &ProviderInstanceId)> = self
            .accounts
            .values()
            .filter(|entry| entry.driver == driver)
            .filter(|entry| exclude.is_none_or(|excluded| excluded != &entry.instance_id))
            .filter(|entry| !entry.display_state(now_ms).is_rate_limited())
            .map(|entry| match entry.max_used_percent() {
                Some(used) => (false, used, &entry.instance_id),
                None => (true, u32::MAX, &entry.instance_id),
            })
            .collect();
        ranked.sort();
        ranked
            .into_iter()
            .map(|(_, _, instance_id)| instance_id.clone())
            .collect()
    }
}

fn clear_superseded_runtime_mark(entry: &mut TrackedQuota, updated_at_ms: i64) {
    let RuntimeRateLimitMark::Active { observed_at_ms, .. } = entry.runtime_mark else {
        return;
    };
    if updated_at_ms >= observed_at_ms
        && let Some(snapshot) = &entry.snapshot
        && !evaluate_snapshot_limits(snapshot, updated_at_ms).is_limited
    {
        entry.runtime_mark = RuntimeRateLimitMark::Clear;
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<QuotaTracker>();
    assert_send_sync::<TrackedQuota>();
    assert_send_sync::<QuotaDisplayState>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_hides_expired_runtime_mark_before_persistent_cleanup() {
        let mut tracker = QuotaTracker::new();
        let id = ProviderInstanceId::try_new("account").unwrap();
        let stored = PersistedQuotaState {
            limited_at_ms: Some(100),
            limit_reset_at_ms: Some(200),
            ..Default::default()
        };
        tracker.hydrate_account(id.clone(), DriverKind::Qwen, stored.clone());
        let entry = tracker.get(&id).unwrap();
        let active = entry.to_provider_quota(199);
        assert_eq!(active.limited_at_ms, Some(100));
        assert_eq!(active.limit_reset_at_ms, Some(200));
        let expired = entry.to_provider_quota(200);
        assert_eq!(expired.state, QuotaDisplayState::Unsupported);
        assert_eq!(expired.limited_at_ms, None);
        assert_eq!(expired.limit_reset_at_ms, None);
        assert_eq!(entry.to_persisted_state(), Some(stored));
    }
}
