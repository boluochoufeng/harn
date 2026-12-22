//! GPUI-side daemon lifecycle controller owning the status model, background bridge, and
//! subscriptions.

use gpui_kit::component::WindowExt as _;
use gpui_kit::{Context, FocusHandle, Subscription, Task, Window};
use harn_client::{ClientConfig, ClientError};
use tokio::sync::{mpsc, watch};

use super::bridge::DaemonBridge;
use super::state::{
    DaemonBootstrap, DaemonConnectionState, DaemonErrorReport, DaemonEvent, DaemonStatusModel,
};

use super::Operation;
use crate::catalog::DaemonOpId;

/// Bounds the number of ordered daemon events processed per GPUI update.
const EVENT_BATCH_SIZE: usize = 128;

fn apply_batch(
    status: &mut DaemonStatusModel,
    first: DaemonEvent,
    events: &mut mpsc::Receiver<DaemonEvent>,
) -> bool {
    let mut changed = status.apply_event(first);
    for _ in 1..EVENT_BATCH_SIZE {
        let Ok(event) = events.try_recv() else { break };
        changed |= status.apply_event(event);
    }
    changed
}

type BridgePair = (DaemonBridge, mpsc::Receiver<DaemonEvent>);

/// Encapsulated desktop controller managing `harnd` connection state and background Tokio bridge
/// teardown.
pub(crate) struct DaemonController {
    target: Option<ClientConfig>,
    status: DaemonStatusModel,
    bridge: Option<DaemonBridge>,
    stopped_rx: Option<watch::Receiver<bool>>,
    event_task: Option<Task<()>>,
    focus_handle: FocusHandle,
}

impl DaemonController {
    /// Initializes daemon connectivity from `bootstrap` and attaches window/application teardown
    /// subscriptions onto `V`.
    pub(crate) fn new<V: 'static>(
        bootstrap: DaemonBootstrap,
        project: fn(&mut V) -> &mut Self,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> (Self, Vec<Subscription>) {
        let focus_handle = cx.focus_handle();
        let (target, status, bridge_pair) = init_daemon_bootstrap(bootstrap);
        let mut subscriptions = Vec::new();

        let (bridge, stopped_rx, event_task) = match bridge_pair {
            Some((bridge, mut event_rx)) => {
                let stopped_rx = bridge.stopped_watcher();
                let event_task = cx.spawn_in(window, async move |this, cx| {
                    while let Some(event) = event_rx.recv().await {
                        let ok = this
                            .update_in(cx, |view, window, cx| {
                                let status = &mut project(view).status;
                                // A removal review must see even a transient change to its member set.
                                let changed = if window.has_active_dialog(cx) {
                                    status.apply_event(event)
                                } else {
                                    apply_batch(status, event, &mut event_rx)
                                };
                                if changed {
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
                target,
                status,
                bridge,
                stopped_rx,
                event_task,
                focus_handle,
            },
            subscriptions,
        )
    }

    /// Initiates a fresh connect/reconnect attempt, returning `true` if state transitioned.
    pub(crate) fn connect(&mut self) -> bool {
        let Some(config) = self.target.clone() else {
            return false;
        };
        let Some(bridge) = &self.bridge else {
            return false;
        };
        let (session, op_id) = self.status.begin_connect();
        bridge.connect(session, op_id, config);
        true
    }

    /// Initiates a status refresh (or reconnect if currently disconnected/error), returning `true`
    /// if state transitioned.
    pub(crate) fn refresh(&mut self) -> bool {
        if !self.can_quick_refresh() {
            return false;
        }
        if let Some(op) = self.status.begin_refresh()
            && let Some(bridge) = &self.bridge
        {
            bridge.refresh(self.status.session, op);
            true
        } else {
            self.connect()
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

    /// Exposes navigation for explicit workspace and tab clicks.
    pub(crate) fn navigation_mut(&mut self) -> &mut crate::catalog::NavigationState {
        &mut self.status.navigation
    }

    /// Applies an explicit navigation operation against the committed projection.
    pub(crate) fn navigate(
        &mut self,
        change: impl FnOnce(&crate::catalog::CatalogState, &mut crate::catalog::NavigationState),
    ) {
        if let Some(c) = self.status.catalog.as_deref() {
            change(c, &mut self.status.navigation);
        }
    }

    /// Resolves a clicked row against the latest committed snapshot.
    pub(crate) fn select_workspace(&mut self, id: &harn_protocol::WorkspaceId) {
        if let Some(catalog) = &self.status.catalog {
            self.status.navigation.select_workspace(catalog, id);
        }
    }

    /// Ignores stale tab clicks after removal or a workspace switch.
    pub(crate) fn select_thread(&mut self, id: &harn_protocol::ThreadId) {
        if let Some(thread) = self.status.catalog.as_ref().and_then(|c| c.thread(id))
            && Some(&thread.workspace_id) == self.status.navigation.active_workspace.as_ref()
        {
            self.status.navigation.select_thread(thread);
        }
    }

    /// Initiates an explicit disconnect, returning `true` if state transitioned.
    pub(crate) fn disconnect(&mut self) -> bool {
        let Some(bridge) = &self.bridge else {
            return false;
        };
        let session = self.status.begin_disconnect();
        bridge.disconnect(session);
        true
    }

    /// Cancels the UI daemon event task and initiates non-blocking bridge shutdown.
    pub(crate) fn initiate_shutdown(&mut self) -> Option<watch::Receiver<bool>> {
        self.event_task = None;
        if let Some(mut bridge) = self.bridge.take() {
            bridge.initiate_shutdown();
            self.stopped_rx = Some(bridge.stopped_watcher());
        }
        self.stopped_rx.clone()
    }

    /// Returns the pure daemon connection state model.
    #[must_use]
    pub(crate) const fn status(&self) -> &DaemonStatusModel {
        &self.status
    }

    /// Returns the focus handle for the full-stage Daemon Status diagnostics page.
    #[must_use]
    pub(crate) const fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Returns `true` when connecting or reconnecting can be initiated.
    #[must_use]
    pub(super) const fn can_connect(&self) -> bool {
        self.target.is_some() && self.bridge.is_some()
    }

    /// Returns `true` when an active connected session is idle and ready for an in-place refresh.
    #[must_use]
    pub(super) const fn can_refresh(&self) -> bool {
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
    pub(super) const fn can_disconnect(&self) -> bool {
        self.bridge.is_some()
            && matches!(
                self.status.connection(),
                DaemonConnectionState::Connected { .. } | DaemonConnectionState::Connecting
            )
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
) -> (Option<ClientConfig>, DaemonStatusModel, Option<BridgePair>) {
    match daemon {
        DaemonBootstrap::Disabled => (
            None,
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected),
            None,
        ),
        DaemonBootstrap::AutoConnect(config_res) => start_daemon_with_config(config_res, true),
        #[cfg(test)]
        DaemonBootstrap::Manual(config_res) => start_daemon_with_config(config_res, false),
    }
}

fn start_daemon_with_config(
    config_res: Result<ClientConfig, ClientError>,
    auto_connect: bool,
) -> (Option<ClientConfig>, DaemonStatusModel, Option<BridgePair>) {
    let config = match config_res {
        Ok(cfg) => cfg,
        Err(err) => {
            return (
                None,
                DaemonStatusModel::new_with_target(
                    None,
                    DaemonConnectionState::Error(DaemonErrorReport::from_client_error(&err)),
                ),
                None,
            );
        }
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
    if auto_connect {
        let (session, op_id) = model.begin_connect();
        bridge.connect(session, op_id, config.clone());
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
    fn batch_applies_every_ready_event_in_order_up_to_the_limit() {
        let mut status =
            DaemonStatusModel::new_with_target(None, DaemonConnectionState::Disconnected);
        let (session, _) = status.begin_connect();
        assert!(status.apply_event(DaemonEvent(
            session,
            Event::Connected(DaemonSnapshot {
                socket_path: "/tmp/test".into(),
                hello: harn_protocol::SystemHelloResult {
                    harnd_version: "test".into(),
                    host_arch: "test".into(),
                    host_os: "test".into(),
                    latest_event_seq: Default::default()
                },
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
        let first = DaemonEvent(session, Event::Snapshot(Box::default()));
        for i in 0..EVENT_BATCH_SIZE {
            assert!(tx.try_send(DaemonEvent(session, record(i))).is_ok());
        }
        assert!(apply_batch(&mut status, first, &mut rx));
        assert_eq!(rx.len(), 1);
        assert!(status.synced);
        assert_eq!(seen.lock().unwrap().len(), EVENT_BATCH_SIZE - 1);
        assert!(apply_batch(&mut status, rx.try_recv().unwrap(), &mut rx));
        assert_eq!(
            *seen.lock().unwrap(),
            (0..EVENT_BATCH_SIZE).collect::<Vec<_>>()
        );
        assert!(!apply_batch(
            &mut status,
            DaemonEvent(SessionGen::default(), Event::Resyncing),
            &mut rx
        ));
    }
}
