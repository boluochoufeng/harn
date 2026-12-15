//! Shared temporary directories and ID/quota builders for `harn-ledger` tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use harn_protocol::{
    ProviderInstanceId, QuotaBucket, QuotaCredits, QuotaSnapshot, QuotaWindow, ThreadId,
};

pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock must be after unix epoch")
            .as_nanos();
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("harn-ledger-{prefix}-{pid}-{nanos}"));
        fs::create_dir_all(&path).expect("failed to create temp test dir");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn instance_id(raw: &str) -> ProviderInstanceId {
    ProviderInstanceId::try_new(raw).expect("test ProviderInstanceId must be valid")
}

pub(crate) fn thread_id(raw: &str) -> ThreadId {
    ThreadId::try_new(raw).expect("test ThreadId must be valid")
}

pub(crate) fn single_bucket_snapshot(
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
