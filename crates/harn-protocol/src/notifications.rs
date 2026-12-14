//! Server-to-client JSON-RPC push notification method constants and payload DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::{ModelInfo, QuotaSnapshot};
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
    /// Adds or replaces a provider account by ID.
    ProviderInstanceUpserted {
        /// Supplies the committed account metadata.
        instance: ProviderInstance,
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
