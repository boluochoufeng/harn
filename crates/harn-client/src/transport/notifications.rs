//! Decodes server pushes into a single ordered stream with bounded frame and byte counts.

use std::sync::Arc;

use harn_protocol as protocol;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use super::Shared;
use crate::{ClientError, ConnectionError};

/// Accommodates a large projection snapshot while bounding per-entry overhead.
const MAX_QUEUED_NOTIFICATIONS: usize = 4096;
/// Limits buffered JSON wire bytes independently of the per-frame protocol cap.
const MAX_QUEUED_NOTIFICATION_BYTES: usize = 64 * 1024 * 1024;

/// Represents one daemon push in socket arrival order.
#[derive(Debug)]
#[non_exhaustive]
pub enum ServerNotification {
    /// Carries a [`protocol::NOTIF_EVENT_APPENDED`] update.
    EventAppended(Box<protocol::EventAppendedNotification>),
    /// Carries a [`protocol::NOTIF_CATALOG_SNAPSHOT`] update.
    CatalogSnapshot(protocol::CatalogSnapshotNotification),
    /// Carries a [`protocol::NOTIF_CATALOG_CHANGED`] update.
    CatalogChanged(Box<protocol::CatalogChangedNotification>),
    /// Carries a [`protocol::NOTIF_THREAD_MODEL_CHANGED`] update.
    ThreadModelChanged(protocol::ThreadModelChangedNotification),
    /// Carries a [`protocol::NOTIF_THREAD_QUEUE_CHANGED`] update.
    ThreadQueueChanged(protocol::ThreadQueueChangedNotification),
    /// Carries a [`protocol::NOTIF_THREAD_STATUS_CHANGED`] update.
    ThreadStatusChanged(protocol::ThreadStatusChangedNotification),
    /// Carries a [`protocol::NOTIF_THREAD_STREAM_DELTA`] update.
    ThreadStreamDelta(protocol::ThreadStreamDeltaNotification),
    /// Carries a [`protocol::NOTIF_THREAD_STREAM_SNAPSHOT`] update.
    ThreadStreamSnapshot(protocol::ThreadStreamSnapshotNotification),
    /// Carries a [`protocol::NOTIF_FOCUS_COUNTS_CHANGED`] update.
    FocusCountsChanged(protocol::FocusCountsChangedNotification),
    /// Carries a [`protocol::NOTIF_QUOTA_UPDATED`] update.
    QuotaUpdated(protocol::QuotaUpdatedNotification),
    /// Carries a [`protocol::NOTIF_WORKER_BATCH_CHANGED`] update.
    WorkerBatchChanged(Box<protocol::WorkerBatchChangedNotification>),
    /// Carries a [`protocol::NOTIF_PROJECTION_SNAPSHOT_END`] update.
    ProjectionSnapshotEnd(protocol::ProjectionSnapshotEndNotification),
    /// Preserves the full envelope of an unrecognized method.
    Unknown(protocol::RpcNotification),
}

impl ServerNotification {
    /// Rejects missing or malformed payloads for recognized methods.
    pub(super) fn decode(raw: protocol::RpcNotification) -> Result<Self, ConnectionError> {
        let protocol::RpcNotification { method, params } = raw;

        match method.as_str() {
            protocol::NOTIF_EVENT_APPENDED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::EventAppended)
            }
            protocol::NOTIF_CATALOG_SNAPSHOT => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::CatalogSnapshot)
            }
            protocol::NOTIF_CATALOG_CHANGED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::CatalogChanged)
            }
            protocol::NOTIF_THREAD_MODEL_CHANGED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::ThreadModelChanged)
            }
            protocol::NOTIF_THREAD_QUEUE_CHANGED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::ThreadQueueChanged)
            }
            protocol::NOTIF_THREAD_STATUS_CHANGED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::ThreadStatusChanged)
            }
            protocol::NOTIF_THREAD_STREAM_DELTA => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::ThreadStreamDelta)
            }
            protocol::NOTIF_THREAD_STREAM_SNAPSHOT => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::ThreadStreamSnapshot)
            }
            protocol::NOTIF_FOCUS_COUNTS_CHANGED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::FocusCountsChanged)
            }
            protocol::NOTIF_QUOTA_UPDATED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::QuotaUpdated)
            }
            protocol::NOTIF_WORKER_BATCH_CHANGED => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::WorkerBatchChanged)
            }
            protocol::NOTIF_PROJECTION_SNAPSHOT_END => {
                serde_json::from_value(params.unwrap_or_default()).map(Self::ProjectionSnapshotEnd)
            }
            _ => {
                return Ok(Self::Unknown(protocol::RpcNotification::new(
                    method, params,
                )));
            }
        }
        .map_err(|source| ConnectionError::InvalidNotification { method, source })
    }
}

struct Queued {
    notification: ServerNotification,
    _bytes: OwnedSemaphorePermit,
}

/// Owns the sole sender so termination closes the stream even with surviving handles.
pub(super) struct Queue {
    tx: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
}

impl Queue {
    /// Charges the wire length until the notification is consumed.
    pub(super) fn push(
        &self,
        notification: ServerNotification,
        len: u32,
    ) -> Result<(), ConnectionError> {
        let overflow = || ConnectionError::NotificationOverflow {
            max_frames: MAX_QUEUED_NOTIFICATIONS,
            max_bytes: MAX_QUEUED_NOTIFICATION_BYTES,
        };
        let bytes = self
            .bytes
            .clone()
            .try_acquire_many_owned(len)
            .map_err(|_| overflow())?;
        match self.tx.try_send(Queued {
            notification,
            _bytes: bytes,
        }) {
            Ok(()) | Err(TrySendError::Closed(_)) => Ok(()),
            Err(TrySendError::Full(_)) => Err(overflow()),
        }
    }
}

/// Receives the session's single FIFO stream, including replay before the subscription response.
#[derive(Debug)]
pub struct NotificationReceiver {
    shared: Arc<Shared>,
    rx: mpsc::Receiver<Queued>,
    finished: bool,
}

/// Installs the notification path before any handshake reads.
pub(super) fn channel() -> (Arc<Shared>, NotificationReceiver) {
    let (tx, rx) = mpsc::channel(MAX_QUEUED_NOTIFICATIONS);
    let shared = Arc::new(Shared::new(Queue {
        tx,
        bytes: Arc::new(Semaphore::new(MAX_QUEUED_NOTIFICATION_BYTES)),
    }));
    (
        shared.clone(),
        NotificationReceiver {
            shared,
            rx,
            finished: false,
        },
    )
}

impl NotificationReceiver {
    /// Returns the current FIFO length for draining a finite prefix after an RPC completes.
    #[must_use]
    pub fn queued_len(&self) -> usize {
        self.rx.len()
    }

    /// Receives the next notification or returns `None` after local closure and queue drain.
    ///
    /// # Errors
    ///
    /// Returns a fatal connection error once after all previously queued notifications.
    /// All subsequent calls return `Ok(None)`.
    ///
    /// # Cancel safety
    ///
    /// Cancelling a pending receive leaves the next notification in the queue.
    pub async fn recv(&mut self) -> Result<Option<ServerNotification>, ClientError> {
        if self.finished {
            return Ok(None);
        }
        if let Some(item) = self.rx.recv().await {
            return Ok(Some(item.notification));
        }
        self.finished = true;
        match self.shared.error() {
            Some(error @ ClientError::Connection(_)) => Err(error),
            _ => Ok(None),
        }
    }
}

impl Drop for NotificationReceiver {
    fn drop(&mut self) {
        self.shared.drop_receiver();
    }
}

#[cfg(test)]
mod tests {
    //! Checks notification decoding and nonblocking queue behavior.

    use super::*;

    #[tokio::test]
    async fn queued_length_freezes_a_prefix_without_consuming_it() {
        let (shared, mut receiver) = channel();
        let push = || {
            ServerNotification::ProjectionSnapshotEnd(
                protocol::ProjectionSnapshotEndNotification {},
            )
        };
        shared.notify(push(), 1).unwrap();
        let prefix = receiver.queued_len();
        shared.notify(push(), 1).unwrap();
        assert_eq!(prefix, 1);
        assert_eq!(receiver.queued_len(), 2);
        receiver.recv().await.unwrap().unwrap();
        assert_eq!(receiver.queued_len(), 1);
    }

    #[test]
    fn closed_queue_releases_byte_permits_without_reporting_overflow() {
        let (tx, rx) = mpsc::channel(1);
        let queue = Queue {
            tx,
            bytes: Arc::new(Semaphore::new(100)),
        };
        drop(rx);
        let item = ServerNotification::Unknown(protocol::RpcNotification::new("test.event", None));
        queue.push(item, 42).unwrap();
        assert_eq!(queue.bytes.available_permits(), 100);
    }

    #[test]
    fn known_methods_never_fall_through_to_unknown_on_missing_payload() {
        for method in [
            protocol::NOTIF_EVENT_APPENDED,
            protocol::NOTIF_CATALOG_SNAPSHOT,
            protocol::NOTIF_CATALOG_CHANGED,
            protocol::NOTIF_THREAD_MODEL_CHANGED,
            protocol::NOTIF_THREAD_QUEUE_CHANGED,
            protocol::NOTIF_THREAD_STATUS_CHANGED,
            protocol::NOTIF_THREAD_STREAM_DELTA,
            protocol::NOTIF_THREAD_STREAM_SNAPSHOT,
            protocol::NOTIF_FOCUS_COUNTS_CHANGED,
            protocol::NOTIF_QUOTA_UPDATED,
            protocol::NOTIF_WORKER_BATCH_CHANGED,
            protocol::NOTIF_PROJECTION_SNAPSHOT_END,
        ] {
            let raw = protocol::RpcNotification::new(method, None);
            assert!(
                matches!(ServerNotification::decode(raw),
                    Err(ConnectionError::InvalidNotification {method: actual, ..}) if actual == method
                ),
                "{method}"
            );
        }
    }
}
