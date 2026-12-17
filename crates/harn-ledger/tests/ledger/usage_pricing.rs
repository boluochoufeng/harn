//! Cumulative/incremental token usage deduplication and model pricing calculation tests.

use harn_ledger::{LedgerError, ModelPricing, PricingTable, UsageLedger, UsageTotals};
use harn_protocol::{UsageReport, UsageScope};

use crate::common::*;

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
    let total = ledger.account_usage(&acct).unwrap().totals();
    ledger.remove_thread(&thr_1);
    assert!(!ledger.has_thread(&thr_1));
    assert!(ledger.has_thread(&thr_2));
    assert_eq!(ledger.account_usage(&acct).unwrap().totals(), total);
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
