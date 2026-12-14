use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use harn_ledger::{
    ACCOUNTS_DIR_NAME, AccountHomes, LedgerError, ModelPricing, PricingTable, QuotaAvailability,
    QuotaTracker, UsageLedger, UsageTotals,
};
use harn_protocol::{
    DriverKind, HomeIsolation, ProviderInstanceId, QuotaBucket, QuotaCredits, QuotaSnapshot,
    QuotaWindow, ThreadId, UsageReport, UsageScope,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock must be after unix epoch")
            .as_nanos();
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("harn-ledger-{prefix}-{pid}-{nanos}"));
        fs::create_dir_all(&path).expect("failed to create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn instance_id(raw: &str) -> ProviderInstanceId {
    ProviderInstanceId::try_new(raw).expect("test ProviderInstanceId must be valid")
}

fn thread_id(raw: &str) -> ThreadId {
    ThreadId::try_new(raw).expect("test ThreadId must be valid")
}

fn single_bucket_snapshot(
    used_percent: u32,
    resets_at_ms: Option<i64>,
    rate_limit_reached_type: Option<&str>,
) -> QuotaSnapshot {
    QuotaSnapshot {
        model_groups: Vec::new(),
        plan_type: Some("pro".to_owned()),
        ordinary_usage_allowed: Some(true),
        buckets: vec![QuotaBucket {
            limit_id: "codex".to_owned(),
            limit_name: Some("Codex".to_owned()),
            primary: Some(QuotaWindow {
                used_percent,
                window_duration_mins: Some(300),
                resets_at_ms,
            }),
            secondary: None,
            credits: Some(QuotaCredits {
                has_credits: false,
                unlimited: false,
                balance: Some("0.00".to_owned()),
            }),
            spend_control_reached: Some(false),
            plan_type: Some("pro".to_owned()),
            rate_limit_reached_type: rate_limit_reached_type.map(str::to_owned),
        }],
    }
}

#[test]
fn isolated_home_creation_sets_private_permissions_and_preserves_host_codex_dir() {
    let sandbox = TempDir::new("isolation");
    let fake_host_codex = sandbox.path().join("host-codex");
    fs::create_dir_all(&fake_host_codex).unwrap();
    let sentinel_file = fake_host_codex.join("config.toml");
    fs::write(&sentinel_file, "model = \"host-model\"\n").unwrap();
    let before_meta = fs::metadata(&sentinel_file).unwrap();

    let data_dir = sandbox.path().join("harn-data");
    let homes = AccountHomes::from_data_dir(&data_dir);
    assert_eq!(homes.accounts_root(), data_dir.join(ACCOUNTS_DIR_NAME));

    let acct_a = instance_id("codex-acct-a");
    assert_eq!(
        homes
            .prepare_isolation(&HomeIsolation::HostDefault, &acct_a)
            .unwrap(),
        None
    );
    assert!(!homes.accounts_root().exists());
    let home = homes
        .prepare_isolation(&HomeIsolation::Managed, &acct_a)
        .unwrap()
        .unwrap();
    assert_eq!(home, data_dir.join("accounts").join("codex-acct-a"));
    assert!(home.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let root_mode = fs::metadata(homes.accounts_root())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let acct_mode = fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(root_mode, 0o700, "accounts root must be 0o700");
        assert_eq!(acct_mode, 0o700, "account home must be 0o700");

        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        homes.ensure_home_dir(&acct_a).unwrap();
        let tightened = fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(tightened, 0o700);
    }

    let after_meta = fs::metadata(&sentinel_file).unwrap();
    assert_eq!(before_meta.len(), after_meta.len());
    assert_eq!(
        fs::read_to_string(&sentinel_file).unwrap(),
        "model = \"host-model\"\n"
    );
}

#[test]
fn rejects_traversal_hidden_and_unsafe_instance_ids() {
    let sandbox = TempDir::new("unsafe-ids");
    let homes = AccountHomes::from_data_dir(sandbox.path());

    for bad in [
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        ".hidden",
        "acct with spaces",
        "acct:colon",
    ] {
        let id = instance_id(bad);
        let err = homes.ensure_home_dir(&id).unwrap_err();
        assert!(
            matches!(err, LedgerError::InvalidInstanceId { .. }),
            "expected InvalidInstanceId for `{bad}`, got {err:?}"
        );
    }

    let too_long = instance_id(&"a".repeat(129));
    assert!(matches!(
        homes.ensure_home_dir(&too_long).unwrap_err(),
        LedgerError::InvalidInstanceId { .. }
    ));

    let empty_root = AccountHomes::new("");
    let ok_id = instance_id("valid-1");
    assert!(matches!(
        empty_root.resolve_home_dir(&ok_id).unwrap_err(),
        LedgerError::UnsafePath { .. }
    ));
}

#[test]
fn rejects_non_directory_and_symlink_account_targets() {
    let sandbox = TempDir::new("symlinks");
    let homes = AccountHomes::from_data_dir(sandbox.path());
    fs::create_dir_all(homes.accounts_root()).unwrap();

    let file_acct = instance_id("occupied-by-file");
    fs::write(homes.accounts_root().join("occupied-by-file"), "not a dir").unwrap();
    assert!(matches!(
        homes.ensure_home_dir(&file_acct).unwrap_err(),
        LedgerError::UnsafePath { .. }
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = sandbox.path().join("outside-target");
        fs::create_dir_all(&outside).unwrap();

        let sym_acct = instance_id("symlinked-acct");
        symlink(&outside, homes.accounts_root().join("symlinked-acct")).unwrap();
        assert!(matches!(
            homes.ensure_home_dir(&sym_acct).unwrap_err(),
            LedgerError::UnsafePath { .. }
        ));

        let linked_root = sandbox.path().join("linked-root");
        symlink(&outside, &linked_root).unwrap();
        let bad_homes = AccountHomes::new(&linked_root);
        assert!(matches!(
            bad_homes
                .ensure_home_dir(&instance_id("valid-acct"))
                .unwrap_err(),
            LedgerError::UnsafePath { .. }
        ));
    }
}

#[test]
fn custom_home_is_created_and_hardened_outside_the_accounts_root() {
    let sandbox = TempDir::new("custom");
    let homes = AccountHomes::from_data_dir(sandbox.path());
    let id = instance_id("custom");
    let path = sandbox.path().join("nested/home");
    let isolation = HomeIsolation::Custom {
        path: format!(" {} ", path.display()),
    };
    let home = homes.prepare_isolation(&isolation, &id).unwrap();
    assert_eq!(home, Some(path.canonicalize().unwrap()));
    assert!(path.is_dir());
    assert!(!homes.accounts_root().exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        homes.prepare_isolation(&isolation, &id).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
}

#[test]
fn custom_home_rejects_empty_relative_file_and_symlink_paths() {
    let sandbox = TempDir::new("custom-invalid");
    let homes = AccountHomes::from_data_dir(sandbox.path());
    let id = instance_id("custom");
    let reject = |path: String| {
        assert!(matches!(
            homes.prepare_isolation(&HomeIsolation::Custom { path }, &id),
            Err(LedgerError::UnsafePath { .. })
        ));
    };
    reject(" ".to_owned());
    reject("relative".to_owned());
    let file = sandbox.path().join("file");
    fs::write(&file, "").unwrap();
    reject(file.display().to_string());
    #[cfg(unix)]
    {
        let link = sandbox.path().join("link");
        std::os::unix::fs::symlink(sandbox.path(), &link).unwrap();
        reject(link.display().to_string());
        reject(format!("{}/", link.display()));
    }
}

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
        tracker.availability(&account, 101),
        QuotaAvailability::Available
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
        tracker.availability(&acct_a, 1_500),
        QuotaAvailability::Available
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
        tracker.availability(&acct_a, 5_000),
        QuotaAvailability::RateLimited {
            earliest_reset_at_ms: Some(10_000),
        }
    );
    assert_eq!(
        tracker.availability(&acct_a, 10_000),
        QuotaAvailability::Available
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
        tracker.availability(&acct_c, 6_000),
        QuotaAvailability::RateLimited {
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
        tracker.availability(&acct_a, 11_000),
        QuotaAvailability::Available
    );
    assert!(tracker.remove_account(&acct_agy));
    assert_eq!(tracker.len(), 4);
}

#[test]
fn usage_ledger_deduplicates_cumulative_reports_per_thread() {
    let mut ledger = UsageLedger::new();
    let acct = instance_id("codex-a");
    let thr_1 = thread_id("thr_codex_1");
    let thr_2 = thread_id("thr_codex_2");

    assert!(
        ledger
            .record_usage(&acct, &thr_1, Some("gpt-6.2-sol"), &UsageReport::default())
            .is_zero()
    );
    assert!(ledger.thread_usage(&thr_1).is_none());

    let call_1 = UsageReport {
        scope: UsageScope::Cumulative,
        input_tokens: Some(18_552),
        cached_input_tokens: Some(13_696),
        cache_write_input_tokens: Some(0),
        output_tokens: Some(53),
        reasoning_output_tokens: Some(0),
        total_tokens: Some(18_605),
        context_used_tokens: Some(18_605),
        context_window_tokens: Some(475_000),
    };
    let d1 = ledger.record_usage(&acct, &thr_1, Some("gpt-6.2-sol"), &call_1);
    assert_eq!(d1.total_tokens, 18_605);

    let call_2 = UsageReport {
        scope: UsageScope::Cumulative,
        input_tokens: Some(37_224),
        cached_input_tokens: Some(32_128),
        cache_write_input_tokens: Some(0),
        output_tokens: Some(72),
        reasoning_output_tokens: Some(12),
        total_tokens: Some(37_296),
        context_used_tokens: Some(18_691),
        context_window_tokens: Some(475_000),
    };
    let d2 = ledger.record_usage(&acct, &thr_1, Some("gpt-6.2-sol"), &call_2);
    assert_eq!(d2.input_tokens, 18_672);
    assert_eq!(d2.cached_input_tokens, 18_432);
    assert_eq!(d2.output_tokens, 19);
    assert_eq!(d2.reasoning_output_tokens, 12);
    assert_eq!(d2.total_tokens, 18_691);

    // Replaying identical cumulative snapshot is idempotent.
    assert!(
        ledger
            .record_usage(&acct, &thr_1, Some("gpt-6.2-sol"), &call_2)
            .is_zero()
    );

    let summary = ledger.thread_usage(&thr_1).unwrap();
    assert_eq!(summary.totals().input_tokens, 37_224);
    assert_eq!(summary.totals().cached_input_tokens, 32_128);
    assert_eq!(summary.totals().output_tokens, 72);
    assert_eq!(summary.totals().total_tokens, 37_296);
    assert_eq!(summary.context_used_tokens(), Some(18_691));
    assert_eq!(summary.context_window_tokens(), Some(475_000));

    // Separate thread on the same account aggregates cleanly and supports baseline reset.
    let thr_2_report = UsageReport {
        scope: UsageScope::Cumulative,
        input_tokens: Some(1_000),
        cached_input_tokens: Some(200),
        cache_write_input_tokens: None,
        output_tokens: Some(100),
        reasoning_output_tokens: None,
        total_tokens: None,
        context_used_tokens: None,
        context_window_tokens: None,
    };
    ledger.record_usage(&acct, &thr_2, Some("gpt-6.2-sol"), &thr_2_report);
    assert_eq!(
        ledger.account_usage(&acct).unwrap().totals().total_tokens,
        38_396
    );

    ledger.reset_thread_cumulative_baseline(&thr_2);
    ledger.record_usage(
        &acct,
        &thr_2,
        Some("gpt-6.2-sol"),
        &UsageReport {
            scope: UsageScope::Cumulative,
            input_tokens: Some(400),
            output_tokens: Some(50),
            total_tokens: Some(450),
            ..UsageReport::default()
        },
    );
    assert_eq!(
        ledger.thread_usage(&thr_2).unwrap().totals().input_tokens,
        1_400
    );
}

#[test]
fn seed_thread_cumulative_report_and_baseline_prevent_restart_double_counting() {
    let mut ledger = UsageLedger::new();
    let acct = instance_id("codex-resume");
    let thr = thread_id("thr_resume_1");
    assert!(!ledger.has_thread(&thr));

    // Seed from the last persisted cumulative report of the resumed provider session.
    let prior_report = UsageReport {
        scope: UsageScope::Cumulative,
        input_tokens: Some(18_381),
        cached_input_tokens: Some(13_696),
        output_tokens: Some(45),
        total_tokens: Some(18_426),
        ..UsageReport::default()
    };
    ledger.seed_thread_cumulative_report(&thr, &prior_report);
    assert!(ledger.has_thread(&thr));

    // Replayed post-resume baseline report yields zero delta.
    assert!(
        ledger
            .record_usage(&acct, &thr, None, &prior_report)
            .is_zero()
    );

    // Subsequent cumulative report yields only the new turn delta.
    let resumed_turn = UsageReport {
        scope: UsageScope::Cumulative,
        input_tokens: Some(36_830),
        cached_input_tokens: Some(32_000),
        output_tokens: Some(56),
        total_tokens: Some(36_886),
        ..UsageReport::default()
    };
    let delta = ledger.record_usage(&acct, &thr, None, &resumed_turn);
    assert_eq!(delta.input_tokens, 18_449);
    assert_eq!(delta.cached_input_tokens, 18_304);
    assert_eq!(delta.output_tokens, 11);
    assert_eq!(delta.total_tokens, 18_460);

    // Fallback totals seeding also works when no prior UsageReported event exists.
    let thr_fallback = thread_id("thr_resume_2");
    ledger.seed_thread_cumulative_baseline(
        &thr_fallback,
        UsageTotals {
            input_tokens: 1_000,
            output_tokens: 200,
            total_tokens: 1_200,
            ..UsageTotals::default()
        },
    );
    let delta2 = ledger.record_usage(
        &acct,
        &thr_fallback,
        None,
        &UsageReport {
            scope: UsageScope::Cumulative,
            input_tokens: Some(1_250),
            output_tokens: Some(230),
            total_tokens: Some(1_480),
            ..UsageReport::default()
        },
    );
    assert_eq!(delta2.input_tokens, 250);
    assert_eq!(delta2.output_tokens, 30);
    assert_eq!(delta2.total_tokens, 280);
}

#[test]
fn usage_ledger_accumulates_incremental_and_context_only_reports() {
    let mut ledger = UsageLedger::new();
    let acct = instance_id("acp-a");
    let thr = thread_id("thr_acp_1");

    let inc = UsageReport {
        scope: UsageScope::Incremental,
        input_tokens: Some(500),
        cached_input_tokens: Some(100),
        cache_write_input_tokens: Some(50),
        output_tokens: Some(200),
        reasoning_output_tokens: Some(40),
        total_tokens: Some(700),
        context_used_tokens: Some(500),
        context_window_tokens: Some(128_000),
    };
    ledger.record_usage(&acct, &thr, Some("openai/gpt-6.2-sol"), &inc);
    ledger.record_usage(&acct, &thr, Some("openai/gpt-6.2-sol"), &inc);

    assert_eq!(
        ledger.thread_usage(&thr).unwrap().totals(),
        UsageTotals {
            input_tokens: 1_000,
            cached_input_tokens: 200,
            cache_write_input_tokens: 100,
            output_tokens: 400,
            reasoning_output_tokens: 80,
            total_tokens: 1_400,
        }
    );

    let thr_ctx = thread_id("thr_ctx_only");
    let ctx_delta = ledger.record_usage(
        &acct,
        &thr_ctx,
        Some("unpriced-local-model"),
        &UsageReport {
            scope: UsageScope::Incremental,
            context_used_tokens: Some(4_096),
            context_window_tokens: Some(128_000),
            ..UsageReport::default()
        },
    );
    assert!(ctx_delta.is_zero());
    assert_eq!(
        ledger.thread_usage(&thr_ctx).unwrap().context_used_tokens(),
        Some(4_096)
    );
}

#[test]
fn pricing_table_applies_cache_discounts_and_honestly_returns_none_for_unknown_models() {
    let mut pricing = PricingTable::new();
    assert!(pricing.is_empty());

    assert!(matches!(
        ModelPricing::try_new(-1.0, None, None, 10.0).unwrap_err(),
        LedgerError::InvalidPricing { .. }
    ));
    assert!(matches!(
        ModelPricing::try_new(2.0, Some(f64::NAN), None, 10.0).unwrap_err(),
        LedgerError::InvalidPricing { .. }
    ));
    assert!(matches!(
        ModelPricing::try_new(2.0, None, Some(f64::INFINITY), 10.0).unwrap_err(),
        LedgerError::InvalidPricing { .. }
    ));

    let schedule = ModelPricing::try_new(2.0, Some(0.5), Some(2.5), 10.0).unwrap();
    assert!(matches!(
        pricing.insert("   ", schedule).unwrap_err(),
        LedgerError::InvalidPricing { .. }
    ));
    pricing.insert("gpt-6.2-sol", schedule).unwrap();
    assert_eq!(pricing.len(), 1);
    assert_eq!(pricing.get("openai/gpt-6.2-sol"), Some(&schedule));
    assert_eq!(pricing.get("unknown-model"), None);

    // 300k uncached ($0.60) + 600k cached ($0.30) + 100k cache_write ($0.25) + 500k output ($5.00) = $6.15.
    let usage = UsageTotals {
        input_tokens: 1_000_000,
        cached_input_tokens: 600_000,
        cache_write_input_tokens: 100_000,
        output_tokens: 500_000,
        reasoning_output_tokens: 200_000,
        total_tokens: 1_500_000,
    };
    let cost = pricing
        .estimate_cost_usd("openai/gpt-6.2-sol", &usage)
        .unwrap();
    assert!((cost - 6.15).abs() < 1e-9, "expected $6.15, got {cost}");
    assert_eq!(pricing.estimate_cost_usd("mystery-model", &usage), None);

    let mut ledger = UsageLedger::new();
    let acct = instance_id("codex-a");
    let thr_known = thread_id("thr_known");
    let thr_unknown = thread_id("thr_unknown");
    assert_eq!(ledger.estimate_thread_cost_usd(&thr_known, &pricing), None);

    ledger.record_usage(
        &acct,
        &thr_known,
        Some("gpt-6.2-sol"),
        &UsageReport {
            scope: UsageScope::Incremental,
            input_tokens: Some(1_000_000),
            cached_input_tokens: Some(600_000),
            cache_write_input_tokens: Some(100_000),
            output_tokens: Some(500_000),
            reasoning_output_tokens: Some(200_000),
            total_tokens: Some(1_500_000),
            ..UsageReport::default()
        },
    );
    let known_cost = ledger
        .estimate_thread_cost_usd(&thr_known, &pricing)
        .unwrap();
    assert!((known_cost - 6.15).abs() < 1e-9);
    assert!(ledger.estimate_account_cost_usd(&acct, &pricing).is_some());

    // Unpriced model usage makes aggregate account cost honestly None (never fabricated 0.0).
    ledger.record_usage(
        &acct,
        &thr_unknown,
        Some("unpriced-local-model"),
        &UsageReport {
            scope: UsageScope::Incremental,
            input_tokens: Some(500),
            output_tokens: Some(100),
            total_tokens: Some(600),
            ..UsageReport::default()
        },
    );
    assert_eq!(
        ledger.estimate_thread_cost_usd(&thr_unknown, &pricing),
        None
    );
    assert_eq!(ledger.estimate_account_cost_usd(&acct, &pricing), None);
}

#[test]
fn sparse_cumulative_derives_merged_total_and_total_only_usage_returns_none_cost() {
    let mut pricing = PricingTable::new();
    let schedule = ModelPricing::try_new(2.0, Some(0.5), None, 10.0).unwrap();
    pricing.insert("gpt-6.2-sol", schedule).unwrap();

    // Split cumulative metrics: input first, output second, both omitting total_tokens.
    let mut ledger = UsageLedger::new();
    let acct = instance_id("codex-sparse");
    let thr_split = thread_id("thr_split");
    let d1 = ledger.record_usage(
        &acct,
        &thr_split,
        Some("gpt-6.2-sol"),
        &UsageReport {
            scope: UsageScope::Cumulative,
            input_tokens: Some(100),
            ..UsageReport::default()
        },
    );
    assert_eq!(d1.total_tokens, 100);
    let d2 = ledger.record_usage(
        &acct,
        &thr_split,
        Some("gpt-6.2-sol"),
        &UsageReport {
            scope: UsageScope::Cumulative,
            output_tokens: Some(50),
            ..UsageReport::default()
        },
    );
    assert_eq!(d2.output_tokens, 50);
    assert_eq!(d2.total_tokens, 50);
    let split_totals = ledger.thread_usage(&thr_split).unwrap().totals();
    assert_eq!(split_totals.input_tokens, 100);
    assert_eq!(split_totals.output_tokens, 50);
    assert_eq!(split_totals.total_tokens, 150);
    assert!(
        ledger
            .estimate_thread_cost_usd(&thr_split, &pricing)
            .is_some()
    );

    // Known-price model reporting only total_tokens must return None rather than $0.00.
    let thr_total_only = thread_id("thr_total_only");
    ledger.record_usage(
        &acct,
        &thr_total_only,
        Some("gpt-6.2-sol"),
        &UsageReport {
            scope: UsageScope::Incremental,
            total_tokens: Some(100),
            ..UsageReport::default()
        },
    );
    let total_only_usage = ledger.thread_usage(&thr_total_only).unwrap().totals();
    assert_eq!(schedule.estimate_cost_usd(&total_only_usage), None);
    assert_eq!(
        pricing.estimate_cost_usd("gpt-6.2-sol", &total_only_usage),
        None
    );
    assert_eq!(
        ledger.estimate_thread_cost_usd(&thr_total_only, &pricing),
        None
    );
    assert_eq!(ledger.estimate_account_cost_usd(&acct, &pricing), None);

    // Partial-directional reports (subset cached_input only or incomplete input < total) must also
    // return None instead of fabricating $0.00 or undercounting omitted tokens.
    let thr_subset_only = thread_id("thr_subset_only");
    ledger.record_usage(
        &acct,
        &thr_subset_only,
        Some("gpt-6.2-sol"),
        &UsageReport {
            scope: UsageScope::Incremental,
            cached_input_tokens: Some(50),
            total_tokens: Some(100),
            ..UsageReport::default()
        },
    );
    let subset_usage = ledger.thread_usage(&thr_subset_only).unwrap().totals();
    assert_eq!(schedule.estimate_cost_usd(&subset_usage), None);
    assert_eq!(
        ledger.estimate_thread_cost_usd(&thr_subset_only, &pricing),
        None
    );

    let thr_partial_input = thread_id("thr_partial_input");
    ledger.record_usage(
        &acct,
        &thr_partial_input,
        Some("gpt-6.2-sol"),
        &UsageReport {
            scope: UsageScope::Incremental,
            input_tokens: Some(40),
            total_tokens: Some(100),
            ..UsageReport::default()
        },
    );
    let partial_usage = ledger.thread_usage(&thr_partial_input).unwrap().totals();
    assert_eq!(schedule.estimate_cost_usd(&partial_usage), None);
    assert_eq!(
        ledger.estimate_thread_cost_usd(&thr_partial_input, &pricing),
        None
    );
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
        tracker.availability(&acct, 12_000),
        QuotaAvailability::RateLimited {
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
        tracker.availability(&acct, 12_000),
        QuotaAvailability::RateLimited {
            earliest_reset_at_ms: Some(50_000),
        }
    );
    assert_eq!(
        tracker.availability(&acct, 50_000),
        QuotaAvailability::Available
    );

    // Spend-control cap is independent of healthy sliding rate windows and must report None reset.
    let mut spend_cap = single_bucket_snapshot(20, Some(25_000), None);
    spend_cap.buckets[0].spend_control_reached = Some(true);
    tracker.replace_snapshot(acct.clone(), DriverKind::Codex, spend_cap, 5_000);
    assert_eq!(
        tracker.availability(&acct, 6_000),
        QuotaAvailability::RateLimited {
            earliest_reset_at_ms: None,
        }
    );
}

#[test]
fn pricing_deserialization_validates_rates_and_model_keys() {
    let valid = ModelPricing::try_new(2.0, Some(0.5), Some(2.5), 10.0).unwrap();
    let json_pricing = serde_json::to_string(&valid).unwrap();
    let round_trip: ModelPricing = serde_json::from_str(&json_pricing).unwrap();
    assert_eq!(round_trip, valid);

    let neg_pricing = serde_json::from_str::<ModelPricing>(
        r#"{"input_usd_per_million":-1.0,"output_usd_per_million":10.0}"#,
    );
    assert!(neg_pricing.is_err());

    let mut table = PricingTable::new();
    table.insert("gpt-6.2-sol", valid).unwrap();
    let json_table = serde_json::to_string(&table).unwrap();
    let rt_table: PricingTable = serde_json::from_str(&json_table).unwrap();
    assert_eq!(rt_table, table);

    let blank_key = serde_json::from_str::<PricingTable>(
        r#"{"entries":{"   ":{"input_usd_per_million":2.0,"output_usd_per_million":10.0}}}"#,
    );
    assert!(blank_key.is_err());
}
