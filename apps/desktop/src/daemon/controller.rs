//! Owns daemon session tasks, reconnect timers and history requests on the UI thread.

mod provider_discovery;
mod workspace_brief;
use super::state::{ProjectionGen, SessionGen};
pub(crate) use provider_discovery::{DriverDiscoveryState, QuotaRefreshState};
pub(crate) use workspace_brief::Brief;

use std::collections::HashMap;

use gpui_kit::component::WindowExt as _;
use gpui_kit::{Context, Subscription, Task, Window};
use harn_client::{ClientConfig, ClientError};
use harn_protocol::ThreadId;
use tokio::sync::{mpsc, watch};

use super::bridge::{DaemonBridge, LocalLaunch};
use crate::{
    DesktopLifecycle,
    env::{LaunchEnvCache, LaunchEnvMode},
};

use super::state::{
    DaemonBootstrap, DaemonConnectionState, DaemonErrorReport, DaemonEvent, DaemonStatusModel,
    HistoryRequest,
};
use super::{HistoryMode, Operation};
use crate::catalog::DaemonOpId;

enum LocalAction {
    Stop,
    Restart(harn_protocol::DaemonInstanceId),
}

/// Bounds the number of ordered daemon events processed per GPUI update.
const EVENT_BATCH_SIZE: usize = 128;

/// Matches the daemon's default count for a directional history page.
const HISTORY_PAGE_SIZE: u32 = 100;

fn apply_batch(
    mut apply: impl FnMut(DaemonEvent) -> bool,
    first: DaemonEvent,
    events: &mut mpsc::Receiver<DaemonEvent>,
) -> bool {
    let mut changed = apply(first);
    for _ in 1..EVENT_BATCH_SIZE {
        let Ok(event) = events.try_recv() else { break };
        changed |= apply(event);
    }
    changed
}

type BridgePair = (DaemonBridge, mpsc::Receiver<DaemonEvent>);

/// Encapsulated desktop controller managing `harnd` connection state and background Tokio bridge
/// teardown.
pub(crate) struct DaemonController<V> {
    discovery_scope: (SessionGen, ProjectionGen),
    providers: provider_discovery::ProviderDiscovery,
    workspace_brief: workspace_brief::WorkspaceBrief,
    project: fn(&mut V) -> &mut Self,
    target: Option<ClientConfig>,
    status: DaemonStatusModel,
    bridge: Option<DaemonBridge>,
    stopped_rx: Option<watch::Receiver<bool>>,
    event_task: Option<Task<()>>,
    history_tasks: HashMap<ThreadId, (HistoryRequest, Task<()>)>,
    reconnect_task: Option<Task<()>>,
    launch_env: LaunchEnvMode,
    cache: LaunchEnvCache,
    pending: Option<LocalAction>,
}

impl<V: 'static> DaemonController<V> {
    /// Initializes daemon connectivity from `bootstrap` and attaches window/application teardown
    /// subscriptions onto `V`.
    pub(crate) fn new(
        bootstrap: DaemonBootstrap,
        project: fn(&mut V) -> &mut Self,
        reconcile: fn(&mut V),
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> (Self, Vec<Subscription>) {
        let cache = cx.default_global::<DesktopLifecycle>().launch_env.clone();
        let launch_env = match &bootstrap {
            DaemonBootstrap::EnsureLocal { launch_env, .. } => *launch_env,
            _ => LaunchEnvMode::detect(),
        };
        let (target, status, bridge_pair) = init_daemon_bootstrap(bootstrap, &cache);
        let mut subscriptions = Vec::new();

        let (bridge, stopped_rx, event_task) = match bridge_pair {
            Some((bridge, mut event_rx)) => {
                let stopped_rx = bridge.stopped_watcher();
                let event_task = cx.spawn_in(window, async move |this, cx| {
                    while let Some(event) = event_rx.recv().await {
                        let ok = this
                            .update_in(cx, |view, window, cx| {
                                let dialog = window.has_active_dialog(cx);
                                let mut apply = |event: DaemonEvent| {
                                    use super::state::Event;
                                    let membership = matches!(
                                        event.1,
                                        Event::Snapshot { .. }
                                            | Event::Update(crate::catalog::Update::Catalog(_))
                                            | Event::Ordered(..)
                                    );
                                    let changed = project(view).apply_event(event, cx);
                                    if membership && changed {
                                        project(view).providers_changed();
                                        reconcile(view);
                                    }
                                    changed
                                };
                                // A removal review must see even a transient change to its member set.
                                let changed = if dialog {
                                    apply(event)
                                } else {
                                    apply_batch(apply, event, &mut event_rx)
                                };
                                if changed {
                                    project(view).sync_history(cx);
                                    project(view).schedule_reconnect(cx);
                                    cx.notify();
                                }
                            })
                            .is_ok();
                        if !ok {
                            break;
                        }
                    }
                });

                let this_window_id = window.window_handle().window_id();
                let weak_for_close = cx.entity().downgrade();
                subscriptions.push(cx.on_window_closed(move |cx, closed_window_id| {
                    if closed_window_id == this_window_id {
                        let _ = weak_for_close.update(cx, |view, _cx| {
                            let _ = project(view).initiate_shutdown();
                        });
                    }
                }));
                subscriptions.push(cx.on_app_quit(move |view, _cx| {
                    let stopped_rx = project(view).initiate_shutdown();
                    async move {
                        if let Some(rx) = stopped_rx {
                            DaemonBridge::wait_stopped(rx).await;
                        }
                    }
                }));
                subscriptions.push(cx.on_release(move |view, _cx| {
                    let _ = project(view).initiate_shutdown();
                }));

                (Some(bridge), Some(stopped_rx), Some(event_task))
            }
            None => (None, None, None),
        };

        (
            Self {
                discovery_scope: Default::default(),
                providers: Default::default(),
                workspace_brief: Default::default(),
                project,
                target,
                status,
                bridge,
                stopped_rx,
                event_task,
                history_tasks: HashMap::new(),
                reconnect_task: None,
                launch_env,
                cache,
                pending: None,
            },
            subscriptions,
        )
    }

    /// Pins dependent requests to a single committed projection.
    pub(crate) fn scope(&self) -> (SessionGen, ProjectionGen) {
        (self.status.session, self.status.projection)
    }

    /// Invalidates cached queries before resolving settings for a new projection.
    fn sync_discovery(&mut self) {
        if self.discovery_scope != self.scope() {
            self.discovery_scope = self.scope();
            self.providers = Default::default();
            self.workspace_brief = Default::default();
        }
    }

    fn apply_event(&mut self, event: DaemonEvent, cx: &mut Context<V>) -> bool {
        use super::state::Event;
        if event.0 == self.status.session {
            match event.1 {
                Event::Stopped => {
                    self.status.apply_event(event);
                    match self.pending.take() {
                        Some(LocalAction::Restart(previous)) => {
                            self.launch(Some(previous));
                        }
                        _ => cx.global_mut::<DesktopLifecycle>().daemon_stopped_by_user = true,
                    }
                    return true;
                }
                Event::StopRejected(_) | Event::Failed(_) if self.pending.is_some() => {
                    self.pending = None;
                    if matches!(event.1, Event::Failed(_)) {
                        self.status.suppress_reconnect();
                    }
                }
                Event::Connected(_) if self.local() => {
                    cx.global_mut::<DesktopLifecycle>().daemon_stopped_by_user = false
                }
                _ => {}
            }
        }
        self.status.apply_event(event)
    }

    /// Identifies a home-backed endpoint managed by this desktop.
    pub(crate) fn local(&self) -> bool {
        self.target
            .as_ref()
            .and_then(|c| c.target().home())
            .is_some()
    }

    /// Distinguishes deliberate local shutdown from a detached session.
    pub(crate) fn stopped_by_user(&self, cx: &gpui_kit::App) -> bool {
        self.local()
            && matches!(
                self.status.connection(),
                DaemonConnectionState::Disconnected | DaemonConnectionState::Error(_)
            )
            && cx.global::<DesktopLifecycle>().daemon_stopped_by_user
    }

    /// Blocks competing lifecycle actions until shutdown finishes.
    pub(crate) fn stopping(&self) -> bool {
        self.pending.is_some()
    }

    /// Starts a new local daemon if the endpoint is absent.
    pub(crate) fn start_local_daemon(&mut self, cx: &mut Context<V>) {
        if self.local()
            && self.can_quick_refresh()
            && !matches!(
                self.status.connection(),
                DaemonConnectionState::Connected { .. }
            )
        {
            cx.global_mut::<DesktopLifecycle>().daemon_stopped_by_user = false;
            self.launch(None);
            cx.notify();
        }
    }

    fn launch(&mut self, previous: Option<harn_protocol::DaemonInstanceId>) -> bool {
        self.begin_connect(Some(LocalLaunch {
            cache: self.cache.clone(),
            mode: self.launch_env,
            previous,
        }))
    }

    fn begin_connect(&mut self, launch: Option<LocalLaunch>) -> bool {
        let (Some(bridge), Some(config)) = (&self.bridge, self.target.clone()) else {
            return false;
        };
        self.history_tasks.clear();
        self.reconnect_task = None;
        let (session, op) = self.status.begin_connect();
        if let Some(launch) = launch {
            bridge.ensure_local(session, op, config, launch);
        } else {
            bridge.connect(session, op, config);
        }
        true
    }

    /// Requests idle shutdown while retaining the session on rejection.
    pub(crate) fn stop_local_daemon(&mut self) {
        self.shutdown(LocalAction::Stop);
    }

    /// Retains the current instance identity until the replacement handshake.
    pub(crate) fn restart_local_daemon(&mut self) {
        if let DaemonConnectionState::Connected { snapshot, .. } = self.status.connection() {
            self.shutdown(LocalAction::Restart(
                snapshot.hello.daemon.instance_id.clone(),
            ));
        }
    }

    fn shutdown(&mut self, action: LocalAction) {
        if self.local()
            && self.can_refresh()
            && let Some(bridge) = &self.bridge
        {
            self.pending = Some(action);
            self.reconnect_task = None;
            self.status.status_error = None;
            bridge.stop_local_daemon(self.status.session);
        }
    }

    /// Keeps the error visible while a single session-scoped timer is pending.
    fn schedule_reconnect(&mut self, cx: &mut Context<V>) {
        let Some(delay) = self.status.reconnect_delay() else {
            return;
        };
        if self.stopping() || self.reconnect_task.is_some() {
            return;
        }
        let session = self.status.session;
        let project = self.project;
        self.reconnect_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |view, cx| {
                let controller = project(view);
                if controller.status.session != session
                    || controller.status.reconnect_delay().is_none()
                {
                    return;
                }
                controller.reconnect_task = None;
                if let (Some(bridge), Some(config)) =
                    (&controller.bridge, controller.target.clone())
                {
                    let (session, op) = controller.status.dial();
                    bridge.connect(session, op, config);
                    cx.notify();
                }
            });
        }));
    }

    #[cfg(test)]
    /// Uses a fixed virtual-clock interval for socket lifecycle tests.
    pub(crate) fn set_retry_delay(&mut self, delay: std::time::Duration) {
        self.status.set_retry_delay(delay);
    }

    /// Allows manual retries to launch a missing local daemon unless the user stopped it.
    pub(crate) fn connect(&mut self, cx: &gpui_kit::App) -> bool {
        if self.stopping() {
            return false;
        }
        if self.local() && !cx.global::<DesktopLifecycle>().daemon_stopped_by_user {
            self.launch(None)
        } else {
            self.begin_connect(None)
        }
    }

    /// Initiates a status refresh (or reconnect if currently disconnected/error), returning `true`
    /// if state transitioned.
    pub(crate) fn refresh(&mut self, cx: &gpui_kit::App) -> bool {
        if !self.can_quick_refresh() {
            return false;
        }
        if let Some(op) = self.status.begin_refresh()
            && let Some(bridge) = &self.bridge
        {
            bridge.refresh(self.status.session, op);
            true
        } else {
            self.connect(cx)
        }
    }

    /// Submits a typed RPC only against the current synchronized projection.
    pub(crate) fn request<T, F>(
        &mut self,
        operation: Operation,
        call: impl FnOnce(harn_client::ClientHandle) -> F + Send + 'static,
    ) -> Option<(
        DaemonOpId,
        tokio::sync::oneshot::Receiver<Result<T, ClientError>>,
    )>
    where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, ClientError>> + Send + 'static,
    {
        if !self.status.synced {
            return None;
        }
        let bridge = self.bridge.as_ref()?;
        let op = self.status.ops.next();
        let lifetime = match operation {
            Operation::Query => super::bridge::Lifetime::Receiver,
            Operation::Write => super::bridge::Lifetime::Session,
            Operation::Remove(scope) => {
                let current =
                    scope.revalidated(self.status.catalog.as_deref()?, &self.status.locks)?;
                if !self.status.locks.acquire(op, current) {
                    return None;
                }
                super::bridge::Lifetime::Session
            }
        };
        Some((op, bridge.request(self.status.session, op, lifetime, call)))
    }

    /// Dispatches the active page first, then fills remaining recovery slots.
    fn sync_history(&mut self, cx: &mut Context<V>) {
        let active = self.status.begin_history();
        self.history_tasks
            .retain(|_, (tag, _)| self.status.owns_page(tag));
        if let Some(tag) = active {
            self.fetch_page(tag, cx);
        }
        for tag in self.status.background_pages() {
            self.fetch_page(tag, cx);
        }
    }

    /// Starts a user-requested page or a cancellable backward search.
    pub(crate) fn load_earlier(&mut self, mode: HistoryMode, cx: &mut Context<V>) {
        if let Some(tag) = self.status.reserve_page(mode) {
            self.fetch_page(tag, cx);
        }
    }

    /// Drops the search receiver and invalidates its tag.
    pub(crate) fn cancel_search(&mut self) {
        if self.status.page_mode() == Some(HistoryMode::Search) {
            self.status.stop_search();
            self.history_tasks
                .retain(|_, (tag, _)| self.status.owns_page(tag));
        }
    }

    fn fetch_page(&mut self, tag: super::state::HistoryRequest, cx: &mut Context<V>) {
        let project = self.project;
        let params = harn_protocol::ThreadEventsParams {
            thread_id: tag.thread.clone(),
            cursor: tag.cursor,
            limit: Some(HISTORY_PAGE_SIZE),
        };
        let Some((_, rx)) = self.request(Operation::Query, move |handle| async move {
            handle.thread_events(&params).await
        }) else {
            self.status
                .finish_history(tag, Err("History connection unavailable".into()));
            return;
        };
        self.history_tasks.insert(
            tag.thread.clone(),
            (
                tag.clone(),
                cx.spawn(async move |this, cx| {
                    let result = match rx.await {
                        Ok(result) => result.map_err(|e| e.to_string()),
                        Err(_) => Err("History request interrupted".into()),
                    };
                    let _ = this.update(cx, |view, cx| {
                        let controller = project(view);
                        let mode = tag.mode;
                        if controller.status.finish_history(tag, result) {
                            if mode == HistoryMode::Search {
                                controller.load_earlier(mode, cx);
                            }
                            controller.sync_history(cx);
                            cx.notify();
                        }
                    });
                }),
            ),
        );
    }

    /// Immediately retries the failed boundary of the selected thread.
    pub(crate) fn retry_history(&mut self, id: &harn_protocol::ThreadId, cx: &mut Context<V>) {
        self.status.retry(id);
        if self.status.is_recovering(id) {
            self.sync_history(cx);
            return;
        }
        if self
            .status
            .timeline
            .get(id)
            .is_some_and(|t| t.earlier().is_some())
        {
            self.load_earlier(HistoryMode::Earlier, cx);
        } else {
            self.sync_history(cx);
        }
    }

    /// Requests canonical events missing between the last snapshot and a committed send.
    pub(crate) fn align_receipt(
        &mut self,
        id: &ThreadId,
        seq: harn_protocol::EventSeq,
        cx: &mut Context<V>,
    ) {
        self.status.align_receipt(id, seq);
        self.sync_history(cx);
    }

    /// Rejects stale worker lookups even when a newer push uses the same batch ID.
    pub(crate) fn merge_worker_batch(
        &mut self,
        parent: &harn_protocol::ThreadId,
        batch: harn_protocol::WorkerBatchSummary,
        expected: u64,
    ) -> bool {
        self.status
            .catalog
            .as_mut()
            .is_some_and(|c| c.merge_worker_batch(parent, batch, expected))
    }

    /// Drains workspace identifiers whose diffs were invalidated by committed thread events.
    pub(crate) fn take_dirty_diff_workspaces(&mut self) -> Vec<harn_protocol::WorkspaceId> {
        self.status.take_dirty_diff_workspaces()
    }

    /// Applies a queue reply through the same revision gate as a notification.
    pub(crate) fn merge_queue(
        &mut self,
        id: harn_protocol::ThreadId,
        queue: harn_protocol::ThreadQueue,
    ) {
        if let Some(c) = self.status.catalog.as_mut() {
            c.merge_queue(id, queue);
        }
    }

    /// Makes a successful create navigable if its push has not yet arrived.
    pub(crate) fn include_created(&mut self, thread: harn_protocol::Thread) {
        if let Some(c) = &mut self.status.catalog
            && c.workspace(&thread.workspace_id).is_some()
            && c.thread(&thread.id).is_none()
        {
            c.apply(crate::catalog::Update::Catalog(Box::new(
                harn_protocol::CatalogChangedNotification::ThreadUpserted { thread },
            )));
        }
    }

    /// Exposes navigation for explicit workspace and tab clicks.
    pub(crate) fn navigation_mut(&mut self) -> &mut crate::catalog::NavigationState {
        &mut self.status.navigation
    }

    /// Applies an explicit navigation operation against the committed projection.
    pub(crate) fn navigate(
        &mut self,
        change: impl FnOnce(&crate::catalog::CatalogState, &mut crate::catalog::NavigationState),
        cx: &mut Context<V>,
    ) {
        if let Some(c) = self.status.catalog.as_deref() {
            change(c, &mut self.status.navigation);
            if let Some(active) = &self.status.navigation.active_workspace
                && let Some(workspace) = c.workspace(active)
            {
                self.status
                    .navigation
                    .collapsed_projects
                    .remove(&workspace.project_id);
            }
            self.sync_history(cx);
        }
    }

    /// Resolves a clicked row against the latest committed snapshot.
    pub(crate) fn select_workspace(
        &mut self,
        id: &harn_protocol::WorkspaceId,
        cx: &mut Context<V>,
    ) {
        if let Some(catalog) = &self.status.catalog {
            if let Some(workspace) = catalog.workspace(id) {
                self.status
                    .navigation
                    .collapsed_projects
                    .remove(&workspace.project_id);
            }
            self.status.navigation.select_workspace(catalog, id);
            self.sync_history(cx);
        }
    }

    /// Ignores stale tab clicks after removal or a workspace switch.
    pub(crate) fn select_thread(&mut self, id: &harn_protocol::ThreadId, cx: &mut Context<V>) {
        if let Some(thread) = self.status.catalog.as_ref().and_then(|c| c.thread(id))
            && Some(&thread.workspace_id) == self.status.navigation.active_workspace.as_ref()
        {
            self.status.navigation.select_thread(thread);
            self.sync_history(cx);
        }
    }

    /// Initiates an explicit disconnect, returning `true` if state transitioned.
    pub(crate) fn disconnect(&mut self) -> bool {
        if self.stopping() {
            return false;
        }
        let Some(bridge) = &self.bridge else {
            return false;
        };
        self.history_tasks.clear();
        self.reconnect_task = None;
        let session = self.status.begin_disconnect();
        bridge.disconnect(session);
        true
    }

    /// Cancels the UI daemon event task and initiates non-blocking bridge shutdown.
    pub(crate) fn initiate_shutdown(&mut self) -> Option<watch::Receiver<bool>> {
        self.history_tasks.clear();
        self.reconnect_task = None;
        self.event_task = None;
        if let Some(mut bridge) = self.bridge.take() {
            self.status.begin_disconnect();
            bridge.initiate_shutdown();
            self.stopped_rx = Some(bridge.stopped_watcher());
        }
        self.stopped_rx.clone()
    }

    /// Reserves and settles read receipts against the current timeline.
    pub(crate) fn receipts(&mut self) -> &mut crate::timeline::ReceiptBook {
        &mut self.status.timeline.receipts
    }

    /// Returns the pure daemon connection state model.
    #[must_use]
    pub(crate) const fn status(&self) -> &DaemonStatusModel {
        &self.status
    }

    /// Returns `true` when connecting or reconnecting can be initiated.
    #[must_use]
    pub(crate) const fn can_connect(&self) -> bool {
        self.target.is_some() && self.bridge.is_some() && self.pending.is_none()
    }

    /// Returns `true` when an active connected session is idle and ready for an in-place refresh.
    #[must_use]
    pub(crate) const fn can_refresh(&self) -> bool {
        self.can_connect()
            && matches!(
                self.status.connection(),
                DaemonConnectionState::Connected {
                    sync: super::state::ConnectedSyncState::Idle,
                    ..
                }
            )
    }

    /// Returns `true` when the sidebar daemon card refresh icon is enabled.
    #[must_use]
    pub(crate) const fn can_quick_refresh(&self) -> bool {
        self.can_connect() && !self.status.is_busy()
    }

    /// Returns `true` when an active or pending connection can be disconnected.
    #[must_use]
    pub(crate) fn can_disconnect(&self) -> bool {
        self.can_connect()
            && (self.status.reconnect_delay().is_some()
                || matches!(
                    self.status.connection(),
                    DaemonConnectionState::Connected { .. } | DaemonConnectionState::Connecting
                ))
    }

    /// Returns whether the background daemon event consumer task is still retained.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn has_event_task(&self) -> bool {
        self.event_task.is_some()
    }

    /// Returns a clone of the watch receiver tracking background daemon runtime shutdown.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn stopped_watcher(&self) -> Option<watch::Receiver<bool>> {
        self.stopped_rx.clone()
    }
}

fn init_daemon_bootstrap(
    daemon: DaemonBootstrap,
    cache: &LaunchEnvCache,
) -> (Option<ClientConfig>, DaemonStatusModel, Option<BridgePair>) {
    let (config, auto_connect, launch) = match daemon {
        #[cfg(any(debug_assertions, test))]
        DaemonBootstrap::Disabled => {
            return (
                None,
                DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected),
                None,
            );
        }
        DaemonBootstrap::ConfigurationError(error) => {
            return (
                None,
                DaemonStatusModel::new_with_target(None, DaemonConnectionState::Error(error)),
                None,
            );
        }
        DaemonBootstrap::Manual(config) => (config, false, None),
        DaemonBootstrap::ConnectOnly(config) => (config, true, None),
        DaemonBootstrap::EnsureLocal { config, launch_env } => (
            config,
            true,
            Some(LocalLaunch {
                cache: cache.clone(),
                mode: launch_env,
                previous: None,
            }),
        ),
    };
    let target_socket = config.socket_path().to_path_buf();
    let (bridge, event_rx) = match DaemonBridge::spawn() {
        Ok(pair) => pair,
        Err(err) => {
            return (
                Some(config),
                DaemonStatusModel::new_with_target(
                    Some(target_socket),
                    DaemonConnectionState::Error(DaemonErrorReport::configuration(
                        "Daemon bridge startup failed",
                        err.to_string(),
                    )),
                ),
                None,
            );
        }
    };

    let mut model = DaemonStatusModel::new_with_target(
        Some(target_socket),
        DaemonConnectionState::Disconnected,
    );
    if config.target().home().is_some() {
        model.launch_source = cache.source();
    }
    if auto_connect {
        let (session, op_id) = model.begin_connect();
        if let Some(launch) = launch {
            bridge.ensure_local(session, op_id, config.clone(), launch);
        } else {
            bridge.connect(session, op_id, config.clone());
        }
    }
    (Some(config), model, Some((bridge, event_rx)))
}

#[cfg(test)]
mod tests {
    //! Checks bounded, ordered application before notifying GPUI.

    use super::super::state::{DaemonSnapshot, Event, SessionGen};
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn startup_loss_and_late_disconnect_events_cannot_arm_a_retry() {
        let mut status =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, _) = status.begin_connect();
        let lost = || {
            DaemonEvent(
                session,
                Event::Failed(DaemonErrorReport::from_client_error(&ClientError::Closed)),
            )
        };
        let (_tx, mut rx) = mpsc::channel(EVENT_BATCH_SIZE);
        assert!(apply_batch(|e| status.apply_event(e), lost(), &mut rx));
        assert!(matches!(
            status.connection(),
            DaemonConnectionState::Error(_)
        ));
        assert!(status.reconnect_delay().is_none());
        status.begin_disconnect();
        assert!(!apply_batch(|e| status.apply_event(e), lost(), &mut rx));
        assert!(status.reconnect_delay().is_none());
        assert!(matches!(
            status.connection(),
            DaemonConnectionState::Disconnected
        ));
    }

    #[test]
    fn batch_applies_every_ready_event_in_order_up_to_the_limit() {
        let mut status =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, _) = status.begin_connect();
        assert!(status.apply_event(DaemonEvent(
            session,
            Event::Connected(DaemonSnapshot {
                hello: Box::new(harn_protocol::SystemHelloResult {
                    daemon: crate::daemon::test_identity("test"),
                    latest_event_seq: Default::default()
                }),
                status: None,
            })
        )));
        let (tx, mut rx) = mpsc::channel(EVENT_BATCH_SIZE);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = |i| {
            let seen = seen.clone();
            Event::RpcCompleted(
                DaemonOpId::default(),
                Box::new(move || seen.lock().unwrap().push(i)),
            )
        };
        let first = DaemonEvent(
            session,
            Event::Snapshot {
                catalog: Box::default(),
                events: vec![],
                streams: vec![],
                tail: vec![],
            },
        );
        for i in 0..EVENT_BATCH_SIZE {
            assert!(tx.try_send(DaemonEvent(session, record(i))).is_ok());
        }
        assert!(apply_batch(|e| status.apply_event(e), first, &mut rx));
        assert_eq!(rx.len(), 1);
        assert!(status.synced);
        assert_eq!(seen.lock().unwrap().len(), EVENT_BATCH_SIZE - 1);
        assert!(apply_batch(
            |e| status.apply_event(e),
            rx.try_recv().unwrap(),
            &mut rx
        ));
        assert_eq!(
            *seen.lock().unwrap(),
            (0..EVENT_BATCH_SIZE).collect::<Vec<_>>()
        );
        assert!(!apply_batch(
            |e| status.apply_event(e),
            DaemonEvent(SessionGen::default(), Event::Resyncing),
            &mut rx
        ));
    }
}
