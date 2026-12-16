//! Live server-to-client push notification broadcast hub.

use std::sync::{Arc, Mutex};

use harn_protocol::{
    CatalogChangedNotification, CatalogSnapshotNotification, EventAppendedNotification,
    FocusCounts, FocusCountsChangedNotification, NOTIF_CATALOG_CHANGED, NOTIF_CATALOG_SNAPSHOT,
    NOTIF_EVENT_APPENDED, NOTIF_FOCUS_COUNTS_CHANGED, NOTIF_PROJECTION_SNAPSHOT_END,
    NOTIF_QUOTA_UPDATED, NOTIF_THREAD_MODEL_CHANGED, NOTIF_THREAD_QUEUE_CHANGED,
    NOTIF_THREAD_STATUS_CHANGED, NOTIF_WORKER_BATCH_CHANGED, ProjectionSnapshotEndNotification,
    QuotaUpdatedNotification, RpcNotification, ThreadModelChangedNotification,
    ThreadQueueChangedNotification, ThreadStatusChangedNotification,
    WorkerBatchChangedNotification, WorkspaceId,
};
use tokio::sync::broadcast;

/// Capacity of the daemon-wide push notification broadcast ring buffer.
const EVENT_BUS_CAPACITY: usize = 1024;

/// Envelope tagging every broadcast notification with a strictly monotonic in-memory sequence
/// number so subscribers can discard pre-snapshot projection frames after initial subscribe or lag.
#[derive(Debug, Clone)]
pub(crate) struct BroadcastEnvelope {
    pub(crate) bus_seq: u64,
    pub(crate) message: Arc<BroadcastMessage>,
}

/// Typed server push notification broadcast across subscribed client connections.
#[derive(Debug, Clone)]
pub(crate) enum BroadcastMessage {
    /// Initializes the global catalog before its dependent projections.
    CatalogSnapshot(CatalogSnapshotNotification),
    /// Applies a committed catalog mutation to global subscribers.
    CatalogChanged(CatalogChangedNotification),
    EventAppended(EventAppendedNotification),
    ThreadModelChanged(ThreadModelChangedNotification),
    ThreadQueueChanged(ThreadQueueChangedNotification),
    ThreadStatusChanged(ThreadStatusChangedNotification),
    FocusCountsChanged(FocusCountsChangedNotification),
    QuotaUpdated(QuotaUpdatedNotification),
    /// Routes one assignment group by its parent workspace.
    WorkerBatchChanged(WorkerBatchChangedNotification),
    /// Ends the entire projection burst, including live streams.
    ProjectionSnapshotEnd(ProjectionSnapshotEndNotification),
}

impl BroadcastMessage {
    /// Returns `true` if this notification should be delivered to a subscriber filtered to
    /// `workspace_filter` (`None` accepts all notifications).
    #[must_use]
    pub(crate) fn matches_workspace(&self, workspace_filter: Option<&WorkspaceId>) -> bool {
        let Some(target) = workspace_filter else {
            return true;
        };
        match self {
            Self::CatalogSnapshot(_) | Self::CatalogChanged(_) => false,
            Self::EventAppended(notif) => &notif.workspace_id == target,
            Self::ThreadModelChanged(notif) => &notif.workspace_id == target,
            Self::ThreadQueueChanged(notif) => &notif.workspace_id == target,
            Self::ThreadStatusChanged(notif) => &notif.workspace_id == target,
            Self::WorkerBatchChanged(notif) => &notif.workspace_id == target,
            Self::ProjectionSnapshotEnd(_)
            | Self::FocusCountsChanged(_)
            | Self::QuotaUpdated(_) => true,
        }
    }

    /// Converts this broadcast message into a wire [`RpcNotification`].
    pub(crate) fn to_notification(&self) -> Result<RpcNotification, serde_json::Error> {
        match self {
            Self::CatalogSnapshot(notif) => Ok(RpcNotification::new(
                NOTIF_CATALOG_SNAPSHOT,
                Some(serde_json::to_value(notif)?),
            )),
            Self::CatalogChanged(notif) => Ok(RpcNotification::new(
                NOTIF_CATALOG_CHANGED,
                Some(serde_json::to_value(notif)?),
            )),
            Self::EventAppended(notif) => Ok(RpcNotification::new(
                NOTIF_EVENT_APPENDED,
                Some(serde_json::to_value(notif)?),
            )),
            Self::ThreadModelChanged(notif) => Ok(RpcNotification::new(
                NOTIF_THREAD_MODEL_CHANGED,
                Some(serde_json::to_value(notif)?),
            )),
            Self::ThreadQueueChanged(notif) => Ok(RpcNotification::new(
                NOTIF_THREAD_QUEUE_CHANGED,
                Some(serde_json::to_value(notif)?),
            )),
            Self::ThreadStatusChanged(notif) => Ok(RpcNotification::new(
                NOTIF_THREAD_STATUS_CHANGED,
                Some(serde_json::to_value(notif)?),
            )),
            Self::FocusCountsChanged(notif) => Ok(RpcNotification::new(
                NOTIF_FOCUS_COUNTS_CHANGED,
                Some(serde_json::to_value(notif)?),
            )),
            Self::WorkerBatchChanged(notif) => Ok(RpcNotification::new(
                NOTIF_WORKER_BATCH_CHANGED,
                Some(serde_json::to_value(notif)?),
            )),
            Self::ProjectionSnapshotEnd(notif) => Ok(RpcNotification::new(
                NOTIF_PROJECTION_SNAPSHOT_END,
                Some(serde_json::to_value(notif)?),
            )),
            Self::QuotaUpdated(notif) => Ok(RpcNotification::new(
                NOTIF_QUOTA_UPDATED,
                Some(serde_json::to_value(notif)?),
            )),
        }
    }
}

/// Multi-producer, multi-subscriber notification broadcast channel with strictly monotonic bus
/// sequencing.
#[derive(Debug, Clone)]
pub(crate) struct EventBus {
    tx: broadcast::Sender<BroadcastEnvelope>,
    /// Serializes sequence assignment and `tx.send` so envelopes always enter the broadcast ring
    /// in strictly ascending `bus_seq` order and `current_seq()` reflects only published items.
    seq_lock: Arc<Mutex<u64>>,
}

impl EventBus {
    #[must_use]
    pub(crate) fn new() -> Self {
        let (tx, _rx) = broadcast::channel(EVENT_BUS_CAPACITY);
        Self {
            tx,
            seq_lock: Arc::new(Mutex::new(0)),
        }
    }

    #[must_use]
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<BroadcastEnvelope> {
        self.tx.subscribe()
    }

    /// Returns the highest `bus_seq` already published into the broadcast ring (`0` before any
    /// notification is sent).
    #[must_use]
    pub(crate) fn current_seq(&self) -> u64 {
        *self
            .seq_lock
            .lock()
            .expect("event bus sequence mutex poisoned")
    }

    pub(super) fn publish(&self, message: BroadcastMessage) {
        let mut seq = self
            .seq_lock
            .lock()
            .expect("event bus sequence mutex poisoned");
        *seq = seq.saturating_add(1);
        let _ = self.tx.send(BroadcastEnvelope {
            bus_seq: *seq,
            message: Arc::new(message),
        });
    }

    /// Publishes a committed mutation while the caller holds the projection barrier.
    pub(crate) fn publish_catalog_changed(&self, notification: CatalogChangedNotification) {
        self.publish(BroadcastMessage::CatalogChanged(notification));
    }

    pub(crate) fn publish_event(&self, notification: EventAppendedNotification) {
        self.publish(BroadcastMessage::EventAppended(notification));
    }

    pub(crate) fn publish_thread_status(&self, notification: ThreadStatusChangedNotification) {
        self.publish(BroadcastMessage::ThreadStatusChanged(notification));
    }

    pub(crate) fn publish_focus_counts(&self, counts: FocusCounts) {
        self.publish(BroadcastMessage::FocusCountsChanged(
            FocusCountsChangedNotification::from(counts),
        ));
    }

    pub(super) fn publish_quota_updated(&self, notification: QuotaUpdatedNotification) {
        self.publish(BroadcastMessage::QuotaUpdated(notification));
    }
}
