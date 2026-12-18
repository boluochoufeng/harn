//! Server-to-client JSON-RPC push notification method constants and payload DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::{AssistantMessagePhase, ModelInfo, QuotaSnapshot};
use crate::domain::{EventKind, FocusCounts, ThreadStatus};
use crate::event::EventPayload;
use crate::ids::{EventSeq, ProjectId, ProviderInstanceId, ThreadId, TurnId, WorkspaceId};
use crate::provider::QuotaAvailability;
use crate::{Project, ProviderInstance, Thread, Workspace};

/// Replaces the global catalog on subscription or lag recovery.
pub const NOTIF_CATALOG_SNAPSHOT: &str = "catalog.snapshot";

/// Reports a committed change to the global catalog.
pub const NOTIF_CATALOG_CHANGED: &str = "catalog.changed";

/// Supplies the catalog underlying the accompanying thread and quota projections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CatalogSnapshotNotification {
    /// Lists all registered projects.
    pub projects: Vec<Project>,
    /// Lists the workspaces belonging to those projects.
    pub workspaces: Vec<Workspace>,
    /// Lists conversations across all workspaces.
    pub threads: Vec<Thread>,
    /// Lists the provider accounts available to threads.
    pub provider_instances: Vec<ProviderInstance>,
}

/// Updates the most recent [`CatalogSnapshotNotification`] on unfiltered subscriptions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum CatalogChangedNotification {
    /// Updates dispatch eligibility for one account.
    ProviderWorkerAccessUpdated {
        /// Identifies the affected account.
        instance_id: ProviderInstanceId,
        /// Reports whether new assignments are allowed.
        allow_as_worker: bool,
        /// Records the change in Unix milliseconds.
        updated_at_ms: i64,
    },
    /// Updates automatic result delivery for one parent.
    ThreadHoldAutoWakeUpdated {
        /// Identifies the affected parent.
        thread_id: ThreadId,
        /// Routes the change by the parent's workspace.
        workspace_id: WorkspaceId,
        /// Indicates that automatic delivery is suspended.
        hold_auto_wake: bool,
        /// Records the change in Unix milliseconds.
        updated_at_ms: i64,
    },
    /// Adds or replaces a project by ID.
    ProjectUpserted {
        /// Supplies the committed project metadata.
        project: Project,
    },
    /// Removes a project and all its workspaces and threads.
    ProjectRemoved {
        /// Identifies the deleted project.
        project_id: ProjectId,
        /// Identifies the workspaces deleted with the project.
        removed_workspace_ids: Vec<WorkspaceId>,
    },
    /// Adds or replaces a workspace by ID.
    WorkspaceUpserted {
        /// Supplies the committed workspace metadata.
        workspace: Workspace,
    },
    /// Removes workspaces and their threads while retaining detached children.
    WorkspacesRemoved {
        /// Identifies all deleted workspaces, including removed descendants.
        removed_workspace_ids: Vec<WorkspaceId>,
        /// Identifies surviving children whose parent link was cleared.
        detached_child_ids: Vec<WorkspaceId>,
    },
    /// Adds or replaces a thread by ID.
    ThreadUpserted {
        /// Supplies the committed thread state.
        thread: Thread,
    },
    /// Removes a thread while retaining surviving detached child threads.
    ThreadRemoved {
        /// Identifier of the deleted thread.
        thread_id: ThreadId,
        /// Workspace that owned the deleted thread.
        workspace_id: WorkspaceId,
        /// Surviving child threads whose `parent_thread_id` was cleared.
        detached_child_ids: Vec<ThreadId>,
    },
    /// Adds or replaces a provider account by ID.
    ProviderInstanceUpserted {
        /// Supplies the committed account metadata.
        instance: ProviderInstance,
    },
    /// Removes a provider account by ID.
    ProviderInstanceRemoved {
        /// Identifier of the deleted provider account.
        instance_id: ProviderInstanceId,
    },
    /// Changes system instructions independently of live quota updates.
    ProviderSystemPromptUpdated {
        /// Identifies the affected provider account.
        instance_id: ProviderInstanceId,
        /// Replaces the appended instructions or clears them when null.
        system_prompt_append: Option<String>,
        /// Records the change time in Unix epoch milliseconds.
        updated_at_ms: i64,
    },
}

/// Server push notification emitted whenever a canonical event is appended (or replayed).
pub const NOTIF_EVENT_APPENDED: &str = "event.appended";

/// Appends one live chunk without advancing the durable event cursor.
pub const NOTIF_THREAD_STREAM_DELTA: &str = "thread.stream_delta";

/// Replaces a turn's live items on subscription, lag recovery, or cleanup.
pub const NOTIF_THREAD_STREAM_SNAPSHOT: &str = "thread.stream_snapshot";

/// Describes an incremental update to an unfinished provider item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StreamDelta {
    /// Appends assistant text in delivery order.
    AssistantMessage {
        /// Identifies the provider message within the turn.
        item_id: String,
        /// Supplies the next text fragment.
        delta: String,
        /// Distinguishes commentary from the final answer when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        phase: Option<AssistantMessagePhase>,
    },
    /// Extends a section of the reasoning summary.
    Reasoning {
        /// Identifies the provider reasoning item.
        item_id: String,
        /// Selects the zero-based section to extend.
        summary_index: u32,
        /// Supplies the next summary fragment.
        delta: String,
    },
    /// Appends output from a running tool.
    ToolOutput {
        /// Links the output to its invocation.
        tool_call_id: String,
        /// Supplies the next stdout or stderr fragment.
        delta: String,
    },
}

/// Delivers a live update through [`NOTIF_THREAD_STREAM_DELTA`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadStreamDeltaNotification {
    /// Identifies the conversation receiving the update.
    pub thread_id: ThreadId,
    /// Routes the update to workspace subscribers.
    pub workspace_id: WorkspaceId,
    /// Scopes item identifiers to the active turn.
    pub turn_id: TurnId,
    /// Extends the corresponding live item.
    pub delta: StreamDelta,
    /// Records receipt in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

/// Supplies the buffered content of an unfinished item at a stream boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StreamSnapshotItem {
    /// Restores an unfinished assistant message.
    AssistantMessage {
        /// Identifies the provider message within the turn.
        item_id: String,
        /// Contains the buffered message prefix.
        text: String,
        /// Distinguishes commentary from the final answer when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        phase: Option<AssistantMessagePhase>,
        /// Records the first chunk in Unix epoch milliseconds.
        started_at_ms: i64,
    },
    /// Restores the reasoning sections of an unfinished item.
    Reasoning {
        /// Identifies the provider reasoning item.
        item_id: String,
        /// Lists buffered sections by zero-based summary index.
        summary_parts: Vec<String>,
        /// Records the first chunk in Unix epoch milliseconds.
        started_at_ms: i64,
    },
    /// Restores recent output from a running tool.
    ToolOutput {
        /// Links the output to its invocation.
        tool_call_id: String,
        /// Contains a bounded tail of stdout and stderr.
        output: String,
        /// Records the latest chunk in Unix epoch milliseconds.
        updated_at_ms: i64,
    },
}

/// Replaces one turn's live content through [`NOTIF_THREAD_STREAM_SNAPSHOT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadStreamSnapshotNotification {
    /// Identifies the conversation receiving the replacement.
    pub thread_id: ThreadId,
    /// Routes the snapshot to workspace subscribers.
    pub workspace_id: WorkspaceId,
    /// Scopes the replacement to one turn.
    pub turn_id: TurnId,
    /// Lists items in first-seen order or clears the turn when empty.
    pub items: Vec<StreamSnapshotItem>,
    /// Records the last update in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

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

/// Publishes changes to an account's quota snapshot or availability.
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
    /// Strongly-typed canonical event discriminator (`kind`) and payload (`payload`).
    #[serde(flatten)]
    pub payload: EventPayload,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

impl EventAppendedNotification {
    /// Returns the canonical [`EventKind`] discriminator for this notification.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        self.payload.kind()
    }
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
    /// Provider account instance whose quota state changed.
    pub provider_instance_id: ProviderInstanceId,
    /// Reports account availability evaluated by the daemon.
    #[serde(default)]
    pub quota_availability: QuotaAvailability,
    /// Latest merged quota snapshot, if observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_snapshot: Option<QuotaSnapshot>,
    /// Snapshot timestamp in Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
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

/// Publishes a single batch independently of the catalog frame.
pub const NOTIF_WORKER_BATCH_CHANGED: &str = "worker.batch_changed";

/// Marks the end of a subscription or recovery snapshot.
pub const NOTIF_PROJECTION_SNAPSHOT_END: &str = "projection.snapshot_end";

/// Replaces a batch in the parent workspace projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkerBatchChangedNotification {
    /// Identifies the receiving conversation.
    pub parent_thread_id: ThreadId,
    /// Routes delivery by the parent's workspace.
    pub workspace_id: WorkspaceId,
    /// Supplies the complete current batch.
    pub batch: crate::WorkerBatchSummary,
}

/// Completes the coordinated catalog, queue and batch snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProjectionSnapshotEndNotification {}
