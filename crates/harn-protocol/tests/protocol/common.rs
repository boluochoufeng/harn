//! Shared JSON round-trip assertion and sample fixture builders for protocol tests.

use harn_protocol::{QuotaBucket, QuotaSnapshot, QuotaWindow};

pub(crate) fn assert_json_round_trip<T>(value: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let encoded =
        serde_json::to_value(value).expect("protocol DTO must serialize to serde_json::Value");
    let decoded: T =
        serde_json::from_value(encoded).expect("serialized protocol DTO must deserialize cleanly");
    assert_eq!(&decoded, value);
}

pub(crate) fn sample_quota_snapshot() -> QuotaSnapshot {
    QuotaSnapshot {
        model_groups: Vec::new(),
        plan_type: Some("pro".to_owned()),
        ordinary_usage_allowed: Some(true),
        buckets: vec![QuotaBucket {
            limit_id: "codex".to_owned(),
            limit_name: Some("Codex".to_owned()),
            primary: Some(QuotaWindow {
                used_percent: 25,
                window_duration_mins: Some(300),
                resets_at_ms: Some(1_800_000_000_000),
            }),
            secondary: None,
            credits: None,
            spend_control_reached: Some(false),
            plan_type: Some("pro".to_owned()),
            rate_limit_reached_type: None,
        }],
    }
}
