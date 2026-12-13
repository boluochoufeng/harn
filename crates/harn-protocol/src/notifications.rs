//! Server-to-client JSON-RPC push notification method constants and payload DTOs.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::agent::{ModelInfo, QuotaSnapshot};
use crate::domain::{EventKind, FocusCounts, ThreadStatus};
use crate::ids::{EventSeq, ProviderInstanceId, ThreadId, TurnId, WorkspaceId};

/// Server push notification emitted whenever a canonical event is appended (or replayed).
pub const NOTIF_EVENT_APPENDED: &str = "event.appended";

/// Reports the session's latest model-specific configuration.
pub const NOTIF_THREAD_MODEL_CHANGED: &str = "thread.model_changed";

/// Replaces the model options for a single live thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadModelChangedNotification {
    /// Identifies the session owner.
    pub thread_id: ThreadId,
    /// Limits delivery to subscribers of the owning workspace.
    pub workspace_id: WorkspaceId,
    /// Supplies the active model or clears the override when the session ends.
    pub model: Option<ModelInfo>,
}

/// Server push notification emitted whenever a thread transitions [`ThreadStatus`].
pub const NOTIF_THREAD_STATUS_CHANGED: &str = "thread.status_changed";

/// Server push notification emitted whenever global Focus Bar attention counts change.
pub const NOTIF_FOCUS_COUNTS_CHANGED: &str = "focus.counts_changed";

/// Server push notification emitted whenever a provider account's quota snapshot updates.
pub const NOTIF_QUOTA_UPDATED: &str = "quota.updated";

/// Payload for [`NOTIF_EVENT_APPENDED`] (`event.appended`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EventAppendedNotification {
    /// Strictly monotonic global canonical event sequence cursor.
    pub seq: EventSeq,
    /// Owning thread identifier.
    pub thread_id: ThreadId,
    /// Owning workspace identifier (used for client projection and workspace filtering).
    pub workspace_id: WorkspaceId,
    /// Optional turn identifier associated with this event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// Canonical event discriminator.
    pub kind: EventKind,
    /// Structured JSON event payload.
    pub payload: Value,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

/// Payload for [`NOTIF_THREAD_STATUS_CHANGED`] (`thread.status_changed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadStatusChangedNotification {
    /// Target thread identifier.
    pub thread_id: ThreadId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// New deterministic lifecycle state.
    pub status: ThreadStatus,
}

/// Payload for [`NOTIF_FOCUS_COUNTS_CHANGED`] (`focus.counts_changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FocusCountsChangedNotification {
    /// Threads blocked on human approval or input.
    pub needs_decision: u32,
    /// Threads with an unread completed turn.
    pub ready: u32,
    /// Threads currently in an error state.
    pub error: u32,
}

impl From<FocusCounts> for FocusCountsChangedNotification {
    fn from(counts: FocusCounts) -> Self {
        Self {
            needs_decision: counts.needs_decision,
            ready: counts.ready,
            error: counts.error,
        }
    }
}

impl From<FocusCountsChangedNotification> for FocusCounts {
    fn from(notif: FocusCountsChangedNotification) -> Self {
        Self {
            needs_decision: notif.needs_decision,
            ready: notif.ready,
            error: notif.error,
        }
    }
}

/// Payload for [`NOTIF_QUOTA_UPDATED`] (`quota.updated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuotaUpdatedNotification {
    /// Provider account instance whose quota snapshot changed.
    pub provider_instance_id: ProviderInstanceId,
    /// Latest merged quota snapshot.
    pub quota_snapshot: QuotaSnapshot,
    /// Snapshot timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Publishes a full queue snapshot on mutation and subscription.
pub const NOTIF_THREAD_QUEUE_CHANGED: &str = "thread.queue_changed";

/// Pending follow-ups for one thread, including empty snapshots after dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadQueueChangedNotification {
    /// Identifies the owning thread.
    pub thread_id: ThreadId,
    /// Routes the projection to workspace subscribers.
    pub workspace_id: WorkspaceId,
    /// Replaces earlier revisions of the queue.
    pub queue: crate::thread::ThreadQueue,
}
