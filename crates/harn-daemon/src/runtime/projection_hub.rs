//! Orders projection writes and broadcasts against the subscriber resync boundary.

use harn_protocol::{
    AutoWakeHold, CatalogChangedNotification, CatalogSnapshotNotification,
    EventAppendedNotification, FocusCountsChangedNotification, ProjectionSnapshotEndNotification,
    QuotaUpdatedNotification, ThreadId, ThreadModelChangedNotification, ThreadQueue,
    ThreadQueueChangedNotification, ThreadStatus, ThreadStatusChangedNotification,
    ThreadStreamSnapshotNotification, WorkerBatchChangedNotification, WorkerBatchSummary,
    WorkspaceId,
};
use harn_store::{Store, StoreError};
use tokio::sync::{
    Mutex as AsyncMutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, broadcast,
};

use super::events::{BroadcastEnvelope, BroadcastMessage, EventBus};
use super::{
    project_to_dto, provider_to_dto, quotas::Quotas, stream_hub::StreamHub,
    thread_runtime::ThreadRuntime, thread_to_dto, workspace_to_dto,
};

/// Coordinates database commits with the corresponding subscriber notifications.
///
/// Acquire project, one thread, projection barrier, catalog, append, then focus or
/// runtime state locks in that order. Never reenter the writer-preferring barrier.
/// Live deltas take only the synchronous
/// `in_flight_lock`, which never spans an await. While holding `projection_barrier.write()`,
/// `snapshot` also acquires `ThreadRuntime::sessions`, `SessionSlot::read`, and
/// `Quotas::quota_tracker`.
pub(super) struct ProjectionHub {
    /// Serializes `store.append_event` + `event_bus.publish_event` so subscribers always observe
    /// `EventAppended` notifications in strictly increasing global `EventSeq` order.
    event_append_lock: AsyncMutex<()>,
    /// Serializes `store.focus_counts` + `event_bus.publish_focus_counts` so Focus Bar aggregates
    /// are never published in reverse order.
    focus_publish_lock: AsyncMutex<()>,
    /// Keeps catalog deltas in commit order when the store wakes concurrent RPC handlers.
    catalog_publish_lock: AsyncMutex<()>,
    /// Linearizes non-event projection mutations (`.read()`) against subscriber resync snapshots
    /// (`.write()`) so each snapshot pairs cleanly with an exact `EventBus::current_seq()` cut.
    projection_barrier: RwLock<()>,
    /// Broadcasts committed events and projections to subscribed connections.
    event_bus: EventBus,
}

/// Keeps a projection update inside the snapshot barrier through its final broadcast.
pub(crate) struct Publication<'a, Order = ()> {
    hub: &'a ProjectionHub,
    // Drop order is load-bearing: `_order` must drop before `_barrier` so the inner publish mutex
    // releases before `projection_barrier.read()`, strictly reversing acquisition order.
    _order: Order,
    _barrier: RwLockReadGuard<'a, ()>,
}

/// Holds the catalog lock from mutation through publication.
pub(crate) struct CatalogOrder<'a> {
    _guard: MutexGuard<'a, ()>,
}

/// Holds the append lock until the event reaches subscribers.
pub(super) struct EventOrder<'a> {
    _guard: MutexGuard<'a, ()>,
}

/// Releases append before catalog and finally the enclosing barrier.
pub(super) struct DispatchOrder<'a> {
    _append: MutexGuard<'a, ()>,
    _catalog: MutexGuard<'a, ()>,
}

fn batch_message(batch: WorkerBatchSummary) -> BroadcastMessage {
    BroadcastMessage::WorkerBatchChanged(WorkerBatchChangedNotification {
        parent_thread_id: batch.parent_thread_id.clone(),
        workspace_id: batch.workspace_id.clone(),
        batch,
    })
}

impl ProjectionHub {
    /// Orders one dispatch against both catalog changes and canonical events.
    pub(super) async fn catalog_and_append(&self) -> Publication<'_, DispatchOrder<'_>> {
        let barrier = self.projection_barrier.read().await;
        let catalog = self.catalog_publish_lock.lock().await;
        let append = self.event_append_lock.lock().await;
        Publication {
            hub: self,
            _order: DispatchOrder {
                _append: append,
                _catalog: catalog,
            },
            _barrier: barrier,
        }
    }

    /// Starts an empty bus with independent ordering for events, catalog and focus counts.
    pub(super) fn new() -> Self {
        Self {
            event_append_lock: AsyncMutex::new(()),
            focus_publish_lock: AsyncMutex::new(()),
            catalog_publish_lock: AsyncMutex::new(()),
            projection_barrier: RwLock::new(()),
            event_bus: EventBus::new(),
        }
    }

    /// Subscribes at the next broadcast sequence.
    pub(super) fn subscribe(&self) -> broadcast::Receiver<BroadcastEnvelope> {
        self.event_bus.subscribe()
    }

    /// Excludes snapshots from a mutation and its notifications.
    pub(super) async fn mutation(&self) -> Publication<'_> {
        Publication {
            hub: self,
            _order: (),
            _barrier: self.projection_barrier.read().await,
        }
    }

    /// Serializes catalog commits after entering the snapshot barrier.
    pub(super) async fn catalog(&self) -> Publication<'_, CatalogOrder<'_>> {
        let barrier = self.projection_barrier.read().await;
        Publication {
            hub: self,
            _order: CatalogOrder {
                _guard: self.catalog_publish_lock.lock().await,
            },
            _barrier: barrier,
        }
    }

    /// Preserves global event sequence order through publication.
    pub(super) async fn append(&self) -> Publication<'_, EventOrder<'_>> {
        let barrier = self.projection_barrier.read().await;
        Publication {
            hub: self,
            _order: EventOrder {
                _guard: self.event_append_lock.lock().await,
            },
            _barrier: barrier,
        }
    }

    /// Stops publications while reading the projections and their bus sequence.
    pub(super) async fn snapshot_boundary(&self) -> RwLockWriteGuard<'_, ()> {
        self.projection_barrier.write().await
    }

    /// Captures all applicable projections and the last bus sequence they supersede.
    pub(super) async fn snapshot(
        &self,
        store: &dyn Store,
        runtime: &ThreadRuntime,
        quotas: &Quotas,
        streams: &StreamHub,
        workspace_filter: Option<&WorkspaceId>,
    ) -> Result<
        (
            u64,
            u64,
            Vec<BroadcastMessage>,
            Vec<ThreadStreamSnapshotNotification>,
        ),
        StoreError,
    > {
        let _barrier = self.snapshot_boundary().await;
        let mut out = Vec::new();
        let threads = store.list_threads(workspace_filter).await?;
        let mut queues = store.thread_queues(None).await?;
        for thr in &threads {
            if let Some(slot) = runtime.get_existing_session_slot(&thr.id).await
                && let Some(record) = slot.read().await.as_ref()
                && let Some(rx) = record.session.model_updates()
                && rx.has_changed().is_ok()
            {
                out.push(BroadcastMessage::ThreadModelChanged(
                    ThreadModelChangedNotification {
                        thread_id: thr.id.clone(),
                        workspace_id: thr.workspace_id.clone(),
                        model: rx.borrow().clone(),
                    },
                ));
            }
            if let Some(queue) = queues.remove(&thr.id) {
                out.push(BroadcastMessage::ThreadQueueChanged(
                    ThreadQueueChangedNotification {
                        thread_id: thr.id.clone(),
                        workspace_id: thr.workspace_id.clone(),
                        queue,
                    },
                ));
            }
            out.push(BroadcastMessage::ThreadStatusChanged(
                ThreadStatusChangedNotification {
                    thread_id: thr.id.clone(),
                    workspace_id: thr.workspace_id.clone(),
                    status: thr.status.clone(),
                },
            ));
        }
        if workspace_filter.is_none() {
            let projects = store.list_projects(None).await?;
            let workspaces = store.list_workspaces(None).await?;
            let instances = store.list_provider_instances().await?;
            out.insert(
                0,
                BroadcastMessage::CatalogSnapshot(CatalogSnapshotNotification {
                    projects: projects.into_iter().map(project_to_dto).collect(),
                    workspaces: workspaces.into_iter().map(workspace_to_dto).collect(),
                    threads: threads.into_iter().map(thread_to_dto).collect(),
                    provider_instances: instances
                        .into_iter()
                        .map(|record| {
                            let availability = quotas.availability(&record.id);
                            provider_to_dto(record, availability)
                        })
                        .collect(),
                }),
            );
        }
        let counts = store.focus_counts().await?;
        out.push(BroadcastMessage::FocusCountsChanged(
            FocusCountsChangedNotification::from(counts),
        ));
        out.extend(
            quotas
                .snapshots()
                .into_iter()
                .map(BroadcastMessage::QuotaUpdated),
        );
        out.extend(
            store
                .list_worker_batches(None, workspace_filter)
                .await?
                .into_iter()
                .map(batch_message),
        );
        out.push(BroadcastMessage::ProjectionSnapshotEnd(
            ProjectionSnapshotEndNotification {},
        ));
        let cut_bus_seq = self.event_bus.current_seq();
        let (cut_stream_seq, snapshots) = streams.snapshot_for_workspace(workspace_filter);
        Ok((cut_bus_seq, cut_stream_seq, out, snapshots))
    }
}

impl Publication<'_, DispatchOrder<'_>> {
    /// Registers an isolated workspace before any of its children.
    pub(super) fn publish_workspace(&self, workspace: harn_protocol::Workspace) {
        self.hub
            .event_bus
            .publish_catalog_changed(CatalogChangedNotification::WorkspaceUpserted { workspace });
    }

    /// Announces a new child before its first event.
    pub(super) fn publish_child(&self, thread: harn_protocol::Thread) {
        self.hub
            .event_bus
            .publish_catalog_changed(CatalogChangedNotification::ThreadUpserted { thread });
    }
    /// Publishes a child reservation before the group's focus update.
    pub(super) fn publish_status(&self, thread: &harn_store::ThreadRecord) {
        self.hub
            .event_bus
            .publish_thread_status(ThreadStatusChangedNotification {
                thread_id: thread.id.clone(),
                workspace_id: thread.workspace_id.clone(),
                status: thread.status.clone(),
            });
    }
    /// Preserves event sequence order for the entire dispatch.
    pub(super) fn publish_event(&self, event: EventAppendedNotification) {
        self.hub.event_bus.publish_event(event);
    }
}

impl Publication<'_, CatalogOrder<'_>> {
    /// Reflects the committed automatic delivery gate in the thread catalog.
    pub(crate) fn publish_hold(
        &self,
        thread: &harn_store::ThreadRecord,
        hold: AutoWakeHold,
        updated_at_ms: i64,
    ) {
        self.publish_catalog_changed(CatalogChangedNotification::ThreadHoldAutoWakeUpdated {
            thread_id: thread.id.clone(),
            workspace_id: thread.workspace_id.clone(),
            hold_auto_wake: hold == AutoWakeHold::Hold,
            updated_at_ms,
        });
    }

    /// Publishes the committed catalog change before releasing the catalog lock.
    pub(crate) fn publish_catalog_changed(&self, change: CatalogChangedNotification) {
        self.hub.event_bus.publish_catalog_changed(change);
    }
}

impl Publication<'_, EventOrder<'_>> {
    /// Publishes an event while the append order is reserved.
    pub(super) fn publish_event(&self, event: EventAppendedNotification) {
        self.hub.event_bus.publish_event(event);
    }
}

impl<Order> Publication<'_, Order> {
    /// Publishes the current batch to subscribers in its parent's workspace.
    pub(crate) fn publish_worker_batch(&self, batch: WorkerBatchSummary) {
        self.hub.event_bus.publish(batch_message(batch));
    }

    /// Recomputes the focus aggregate in the same order as its notifications.
    pub(crate) async fn publish_focus(&self, store: &dyn Store) {
        let _focus_guard = self.hub.focus_publish_lock.lock().await;
        match store.focus_counts().await {
            Ok(counts) => self.hub.event_bus.publish_focus_counts(counts),
            Err(err) => tracing::warn!(error = %err, "failed to recompute focus_counts"),
        }
    }

    /// Publishes a thread status followed by the resulting focus counts.
    pub(super) async fn publish_status_and_focus(
        &self,
        store: &dyn Store,
        thread_id: &ThreadId,
        workspace_id: &WorkspaceId,
        status: ThreadStatus,
    ) {
        self.hub
            .event_bus
            .publish_thread_status(ThreadStatusChangedNotification {
                thread_id: thread_id.clone(),
                workspace_id: workspace_id.clone(),
                status,
            });
        self.publish_focus(store).await;
    }

    /// Publishes the current account availability and any cached snapshot.
    pub(super) fn publish_quota_updated(&self, quota: QuotaUpdatedNotification) {
        self.hub.event_bus.publish_quota_updated(quota);
    }

    /// Reflects the current session's model selection.
    pub(super) fn publish_model(&self, model: ThreadModelChangedNotification) {
        self.hub
            .event_bus
            .publish(BroadcastMessage::ThreadModelChanged(model));
    }

    /// Publishes a committed queue revision.
    pub(super) fn publish_queue(
        &self,
        id: &ThreadId,
        workspace_id: &WorkspaceId,
        queue: ThreadQueue,
    ) {
        self.hub
            .event_bus
            .publish(BroadcastMessage::ThreadQueueChanged(
                ThreadQueueChangedNotification {
                    thread_id: id.clone(),
                    workspace_id: workspace_id.clone(),
                    queue,
                },
            ));
    }
}
