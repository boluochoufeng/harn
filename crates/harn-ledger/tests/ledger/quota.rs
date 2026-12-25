//! Quota sparse merge, reset clearing, stale-snapshot handling, and failover ranking tests.

use harn_ledger::{QuotaDisplayState, QuotaTracker};
use harn_protocol::{DriverKind, QuotaBucket, QuotaSnapshot, QuotaWindow};

use crate::common::*;

#[test]
fn exhausted_model_pool_does_not_limit_the_account() {
    let mut tracker = QuotaTracker::new();
    let account = instance_id("agy");
    let snapshot = QuotaSnapshot {
        model_groups: vec![harn_protocol::ModelQuotaGroup {
            name: "One family".into(),
            pools: vec![harn_protocol::ModelQuotaPool {
                id: "weekly".into(),
                name: "Weekly".into(),
                remaining_basis_points: Some(0),
                resets_at_ms: Some(200),
            }],
        }],
        ..Default::default()
    };
    tracker.replace_snapshot(account.clone(), DriverKind::Agy, snapshot, 100);
    assert_eq!(
        tracker.display_state(&account, 101),
        QuotaDisplayState::Available
    );
}

#[test]
fn quota_tracker_sparse_merges_and_clears_after_primary_window_reset() {
    let mut tracker = QuotaTracker::new();
    let acct_a = instance_id("codex-a");

    let mut initial = single_bucket_snapshot(45, Some(10_000), None);
    initial.buckets[0].secondary = Some(QuotaWindow {
        used_percent: 20,
        window_duration_mins: Some(10_080),
        resets_at_ms: Some(50_000),
    });
    tracker.merge_snapshot(acct_a.clone(), DriverKind::Codex, initial, 1_000);
    assert_eq!(
        tracker.display_state(&acct_a, 1_500),
        QuotaDisplayState::Available
    );
    assert_eq!(tracker.earliest_reset_at_ms(&acct_a), Some(10_000));

    // Sparse push omits spend_control_reached, window_duration_mins, and secondary window.
    tracker.merge_snapshot(
        acct_a.clone(),
        DriverKind::Codex,
        QuotaSnapshot {
            model_groups: Vec::new(),
            plan_type: None,
            ordinary_usage_allowed: None,
            buckets: vec![QuotaBucket {
                limit_id: "codex".to_owned(),
                limit_name: None,
                primary: Some(QuotaWindow {
                    used_percent: 100,
                    window_duration_mins: None,
                    resets_at_ms: Some(10_000),
                }),
                secondary: None,
                credits: None,
                spend_control_reached: None,
                plan_type: None,
                rate_limit_reached_type: Some("rate_limit_reached".to_owned()),
            }],
        },
        2_000,
    );

    let entry = tracker.get(&acct_a).unwrap();
    assert_eq!(entry.updated_at_ms(), Some(2_000));
    let bucket = &entry.snapshot().unwrap().buckets[0];
    assert_eq!(bucket.spend_control_reached, Some(false));
    assert_eq!(
        bucket.primary.as_ref().unwrap().window_duration_mins,
        Some(300)
    );
    assert_eq!(bucket.secondary.as_ref().unwrap().used_percent, 20);

    // Rate-limited until primary window resets at 10_000; secondary at 20% does not keep it blocked.
    assert!(tracker.is_rate_limited(&acct_a, 5_000));
    assert_eq!(
        tracker.display_state(&acct_a, 5_000),
        QuotaDisplayState::RateLimited {
            earliest_reset_at_ms: Some(10_000),
        }
    );
    assert_eq!(
        tracker.display_state(&acct_a, 10_000),
        QuotaDisplayState::Available
    );
}

#[test]
fn quota_tracker_ranks_same_driver_healthy_failover_candidates() {
    let mut tracker = QuotaTracker::new();
    let acct_a = instance_id("codex-a");
    let acct_b = instance_id("codex-b");
    let acct_c = instance_id("codex-c");
    let acct_agy = instance_id("agy-1");

    tracker.register_account(acct_a.clone(), DriverKind::Codex);
    tracker.register_account(acct_b.clone(), DriverKind::Codex);
    tracker.register_account(acct_c.clone(), DriverKind::Codex);
    tracker.register_account(acct_agy.clone(), DriverKind::Agy);
    tracker.register_account(instance_id("qwen-1"), DriverKind::Qwen);
    assert_eq!(
        tracker.healthy_candidates(DriverKind::Agy, None, 5_000),
        vec![acct_agy.clone()]
    );
    assert_eq!(tracker.len(), 5);
    assert!(!tracker.is_empty());

    tracker.merge_snapshot(
        acct_a.clone(),
        DriverKind::Codex,
        single_bucket_snapshot(100, Some(10_000), Some("rate_limit_reached")),
        2_000,
    );
    tracker.merge_snapshot(
        acct_b.clone(),
        DriverKind::Codex,
        single_bucket_snapshot(15, Some(20_000), None),
        2_000,
    );

    // Known low-utilization acct_b beats unknown acct_c. Only healthy Codex accounts qualify.
    assert_eq!(
        tracker.healthy_candidates(DriverKind::Codex, Some(&acct_a), 5_000),
        vec![acct_b.clone(), acct_c.clone()]
    );

    // Runtime rate-limit mark excludes acct_c until reset_at_ms elapses.
    tracker.mark_rate_limited(acct_c.clone(), DriverKind::Codex, Some(8_000), 5_000);
    assert_eq!(
        tracker.display_state(&acct_c, 6_000),
        QuotaDisplayState::RateLimited {
            earliest_reset_at_ms: Some(8_000),
        }
    );
    assert_eq!(
        tracker.healthy_candidates(DriverKind::Codex, Some(&acct_a), 6_000),
        vec![acct_b.clone()]
    );
    assert_eq!(
        tracker.healthy_candidates(DriverKind::Codex, Some(&acct_a), 8_000),
        vec![acct_b, acct_c]
    );

    // Fresh healthy snapshot recovers acct_a and account removal works.
    tracker.replace_snapshot(
        acct_a.clone(),
        DriverKind::Codex,
        single_bucket_snapshot(5, Some(30_000), None),
        11_000,
    );
    assert_eq!(
        tracker.display_state(&acct_a, 11_000),
        QuotaDisplayState::Available
    );
    assert!(tracker.remove_account(&acct_agy));
    assert_eq!(tracker.len(), 4);
}

#[test]
fn quota_tracker_ignores_stale_snapshots_and_reports_only_active_future_resets() {
    let mut tracker = QuotaTracker::new();
    let acct = instance_id("codex-order");

    // Newer rate-limited snapshot arrives first (t = 2_000).
    tracker.merge_snapshot(
        acct.clone(),
        DriverKind::Codex,
        single_bucket_snapshot(100, Some(10_000), Some("rate_limit_reached")),
        2_000,
    );
    // Delayed older healthy snapshot (t = 1_000) must not overwrite newer state.
    tracker.merge_snapshot(
        acct.clone(),
        DriverKind::Codex,
        single_bucket_snapshot(10, Some(9_000), None),
        1_000,
    );
    tracker.replace_snapshot(
        acct.clone(),
        DriverKind::Codex,
        single_bucket_snapshot(5, Some(8_000), None),
        1_500,
    );
    assert_eq!(tracker.get(&acct).unwrap().updated_at_ms(), Some(2_000));
    assert!(tracker.is_rate_limited(&acct, 5_000));

    // Expired primary (10_000) + active secondary with unknown reset (None): at 12_000 must report
    // RateLimited { earliest_reset_at_ms: None } rather than expired 10_000.
    let mut unknown_sec = single_bucket_snapshot(100, Some(10_000), Some("rate_limit_reached"));
    unknown_sec.buckets[0].secondary = Some(QuotaWindow {
        used_percent: 100,
        window_duration_mins: Some(10_080),
        resets_at_ms: None,
    });
    tracker.replace_snapshot(acct.clone(), DriverKind::Codex, unknown_sec, 3_000);
    assert_eq!(
        tracker.display_state(&acct, 12_000),
        QuotaDisplayState::RateLimited {
            earliest_reset_at_ms: None,
        }
    );

    // ordinary_usage_allowed=false remains active while a later window (50_000) has not reset.
    let mut ord_blocked = single_bucket_snapshot(40, Some(10_000), None);
    ord_blocked.ordinary_usage_allowed = Some(false);
    ord_blocked.buckets[0].secondary = Some(QuotaWindow {
        used_percent: 60,
        window_duration_mins: Some(10_080),
        resets_at_ms: Some(50_000),
    });
    tracker.replace_snapshot(acct.clone(), DriverKind::Codex, ord_blocked, 4_000);
    assert_eq!(
        tracker.display_state(&acct, 12_000),
        QuotaDisplayState::RateLimited {
            earliest_reset_at_ms: Some(50_000),
        }
    );
    assert_eq!(
        tracker.display_state(&acct, 50_000),
        QuotaDisplayState::Available
    );

    // Spend-control cap is independent of healthy sliding rate windows and must report None reset.
    let mut spend_cap = single_bucket_snapshot(20, Some(25_000), None);
    spend_cap.buckets[0].spend_control_reached = Some(true);
    tracker.replace_snapshot(acct.clone(), DriverKind::Codex, spend_cap, 5_000);
    assert_eq!(
        tracker.display_state(&acct, 6_000),
        QuotaDisplayState::RateLimited {
            earliest_reset_at_ms: None,
        }
    );
}

#[test]
fn hydrated_limits_recheck_active_boundaries_and_omit_expired_marks() {
    use harn_ledger::PersistedQuotaState;
    let mut tracker = QuotaTracker::new();
    let codex = instance_id("codex");
    let cursor = instance_id("cursor");
    let persisted = PersistedQuotaState {
        snapshot: Some(single_bucket_snapshot(100, Some(300), None)),
        snapshot_at_ms: Some(50),
        limited_at_ms: Some(100),
        limit_reset_at_ms: Some(200),
    };
    tracker.hydrate_account(codex.clone(), DriverKind::Codex, persisted.clone());
    tracker.hydrate_account(
        cursor.clone(),
        DriverKind::Cursor,
        PersistedQuotaState {
            limited_at_ms: Some(110),
            limit_reset_at_ms: Some(150),
            ..Default::default()
        },
    );
    assert_eq!(
        tracker.get(&codex).unwrap().to_persisted_state(),
        Some(persisted)
    );
    assert_eq!(tracker.next_recheck_at_ms(110), Some(150));
    assert_eq!(
        tracker.display_state(&cursor, 150),
        QuotaDisplayState::Unsupported
    );
    assert_eq!(tracker.next_recheck_at_ms(150), Some(200));
    for account in tracker.iter() {
        assert!(!account.has_expired_runtime_mark(149));
        assert!(account.has_expired_runtime_mark(200));
        let quota = account.to_provider_quota(200);
        assert_eq!(quota.limited_at_ms, None);
        assert_eq!(quota.limit_reset_at_ms, None);
    }
    assert_eq!(tracker.next_recheck_at_ms(200), Some(300));
    assert_eq!(tracker.next_recheck_at_ms(300), None);
    assert_eq!(
        tracker.display_state(&codex, 300),
        QuotaDisplayState::Available
    );
}
