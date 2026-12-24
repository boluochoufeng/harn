//! Case-insensitive-unique lowercase identifier generation and wall-clock timestamps.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher as _, Hasher as _};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use harn_protocol::{
    AnnotationId, DaemonInstanceId, ProjectId, ProviderInstanceId, ThreadId, TurnId, WorkerBatchId,
    WorkerRunId, WorkspaceId,
};

/// Generates an independent boot identity even across rapid process restarts.
///
/// # Panics
///
/// Panics if the OS cannot supply UUID randomness or the protocol rejects a prefixed UUID.
pub(crate) fn next_daemon_instance_id() -> DaemonInstanceId {
    DaemonInstanceId::try_new(format!("dmon_{}", uuid::Uuid::new_v4().simple()))
        .expect("a prefixed lowercase UUID satisfies the protocol identifier grammar")
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);
static PROCESS_SALT: OnceLock<u16> = OnceLock::new();

/// Returns the current Unix epoch timestamp in milliseconds.
#[must_use]
pub(crate) fn now_unix_ms() -> i64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
}

fn process_salt() -> u16 {
    *PROCESS_SALT.get_or_init(|| {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        hasher.write_u32(nanos);
        let digest = hasher.finish();
        u16::try_from(digest & 0xffff).expect("masked 16-bit digest fits in u16")
    })
}

/// Generates a strictly lowercase ASCII, sortable, case-insensitive-unique entity identifier.
///
/// Format: `<prefix>_<timestamp_ms_12hex><process_salt_4hex><counter_6hex>`.
fn next_raw_id(prefix: &'static str) -> String {
    let ts_ms = u64::try_from(now_unix_ms()).unwrap_or(0) & 0x0000_ffff_ffff_ffff;
    let salt = process_salt();
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x00ff_ffff;
    format!("{prefix}_{ts_ms:012x}{salt:04x}{seq:06x}")
}

#[must_use]
pub(crate) fn next_project_id() -> ProjectId {
    ProjectId::try_new(next_raw_id("prj")).expect("generated lowercase project id is always valid")
}

#[must_use]
pub(crate) fn next_workspace_id() -> WorkspaceId {
    WorkspaceId::try_new(next_raw_id("ws"))
        .expect("generated lowercase workspace id is always valid")
}

#[must_use]
pub(crate) fn next_provider_instance_id() -> ProviderInstanceId {
    ProviderInstanceId::try_new(next_raw_id("prv"))
        .expect("generated lowercase provider instance id is always valid")
}

#[must_use]
pub(crate) fn next_thread_id() -> ThreadId {
    ThreadId::try_new(next_raw_id("thr")).expect("generated lowercase thread id is always valid")
}

#[must_use]
pub(crate) fn next_turn_id() -> TurnId {
    TurnId::try_new(next_raw_id("trn")).expect("generated lowercase turn id is always valid")
}

#[must_use]
pub(crate) fn next_annotation_id() -> AnnotationId {
    AnnotationId::try_new(next_raw_id("ann"))
        .expect("generated lowercase annotation id is always valid")
}

/// Allocates a sortable identifier for a dispatch.
pub(crate) fn next_worker_batch_id() -> WorkerBatchId {
    WorkerBatchId::try_new(next_raw_id("wbt"))
        .expect("generated batch IDs use the protocol alphabet")
}

/// Allocates a sortable identifier for a single assignment.
pub(crate) fn next_worker_run_id() -> WorkerRunId {
    WorkerRunId::try_new(next_raw_id("wrun")).expect("generated run IDs use the protocol alphabet")
}

#[cfg(test)]
mod tests {
    use harn_ledger::AccountHomes;

    use super::*;

    #[test]
    fn generated_ids_are_lowercase_unique_and_account_home_safe() {
        let p1 = next_provider_instance_id();
        let p2 = next_provider_instance_id();
        assert_ne!(p1, p2);
        assert_eq!(p1.as_str(), p1.as_str().to_ascii_lowercase());
        assert_eq!(p2.as_str(), p2.as_str().to_ascii_lowercase());
        assert!(p1.as_str().starts_with("prv_"));
        assert!(AccountHomes::validate_instance_segment(&p1).is_ok());
        assert!(AccountHomes::validate_instance_segment(&p2).is_ok());
    }
}
