//! Daemon runtime coordinating drivers, deterministic thread state machine, ledger, and events.

mod events;
mod health_cache;
mod mapping;
mod projection_hub;
mod providers;
mod queue;
mod quotas;
mod stream_hub;
mod thread_runtime;
mod threads;
mod turn;
mod workers;
pub(crate) use workers::{BridgeIdentity, MAX_WORKERS_PER_BATCH};

use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_ledger::{AccountHomes, QuotaAvailability, UsageLedger};
use harn_protocol::{
    ApprovalId, DaemonIdentity, EventPayload, ProviderInstanceId, RpcErrorObject,
    ThreadStreamSnapshotNotification, WorkspaceId,
};
use harn_store::{Store, StoreError};
use harn_vcs::WorkspaceVcs;
use tokio::sync::{broadcast, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time;

use crate::drivers::DriverRegistry;
use crate::error::DaemonError;
use crate::workspace::Workspaces;
#[cfg(test)]
pub(crate) use events::EventBus;
pub(crate) use events::{BroadcastEnvelope, BroadcastMessage};
use health_cache::HealthProbeCache;
use mapping::{provider_to_dto, thread_to_dto};
use projection_hub::{CatalogOrder, ProjectionHub, Publication};
use quotas::Quotas;
#[cfg(test)]
pub(crate) use stream_hub::STREAM_BUS_CAPACITY;
use stream_hub::StreamHub;
pub(crate) use stream_hub::{StreamEnvelope, StreamMessage};
use thread_runtime::ThreadRuntime;
use turn::{ClaimedTurn, TurnStream};

pub(crate) use mapping::{
    map_create_error, path_to_utf8, project_to_dto, resolve_optional_label, stored_event_to_dto,
    validate_existing_directory, workspace_to_dto,
};
pub use mapping::{map_driver_error, map_store_error};

/// Maximum time waited for accepted runtime-owned operations (`workspace.create` / `remove`,
/// lock-guarded mutations) to finish during daemon shutdown before aborting. Matches the CLI's
/// 60s VCS RPC budget; returns immediately when no operations are active.
const OWNED_OPS_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(60);

/// Error code persisted when a thread is reconciled after an abnormal daemon restart.
const BOOT_RECONCILE_ERROR_CODE: &str = "daemon_restarted";

/// Human-readable message persisted when a thread is reconciled on daemon boot.
const BOOT_RECONCILE_ERROR_MESSAGE: &str = "daemon restarted while turn was active";

struct OwnedOpsState {
    shutting_down: bool,
    tasks: JoinSet<()>,
}

impl OwnedOpsState {
    fn new() -> Self {
        Self {
            shutting_down: false,
            tasks: JoinSet::new(),
        }
    }
}

struct PendingDecisionItem {
    approval_id: ApprovalId,
    secret_ids: HashSet<String>,
    event_payload: EventPayload,
}

/// Shared runtime state owned by a running [`crate::DaemonServer`].
pub(crate) struct DaemonRuntime {
    /// Provides the single writer shared by runtime operations and projections.
    pub(crate) store: Arc<dyn Store>,
    drivers: DriverRegistry,
    pub(crate) vcs: Arc<dyn WorkspaceVcs>,
    account_homes: AccountHomes,
    /// Coordinates the disk layout and lifecycle locks for workspaces.
    pub(crate) workspaces: Workspaces,
    quotas: Quotas,
    /// In-memory TTL cache and singleflight coordinator for `provider.probe_health`.
    health_cache: HealthProbeCache,
    /// Runtime-owned side-effecting operations that survive client disconnects and are drained on
    /// daemon shutdown before closing sessions and reclaiming the store.
    owned_ops: Mutex<OwnedOpsState>,
    usage_ledger: Mutex<UsageLedger>,
    /// Owns live turns and session teardown across workspace and daemon shutdown.
    pub(crate) threads: ThreadRuntime,
    projections: Arc<ProjectionHub>,
    /// Holds live turn content outside the durable event log.
    pub(crate) streams: StreamHub,
    shutdown_tx: watch::Sender<bool>,
    fatal_store_error: Mutex<Option<StoreError>>,
    /// Reports the immutable identity negotiated on every connection.
    pub(crate) identity: DaemonIdentity,
    cgroup_available: Option<bool>,
    worker_bridge_socket: Option<PathBuf>,
}

impl DaemonRuntime {
    /// Initializes runtime state, reconciles interrupted threads from prior crashes, and hydrates
    /// [`harn_ledger::QuotaTracker`] from persisted provider account instances.
    ///
    /// # Errors
    ///
    /// Reports failures reconciling interrupted work or reading provider accounts.
    #[expect(
        clippy::too_many_arguments,
        reason = "server supplies the bound socket alongside the runtime dependencies"
    )]
    pub(crate) async fn initialize(
        store: Arc<dyn Store>,
        drivers: DriverRegistry,
        vcs: Arc<dyn WorkspaceVcs>,
        account_homes: AccountHomes,
        worktrees_dir: PathBuf,
        shutdown_tx: watch::Sender<bool>,
        identity: DaemonIdentity,
        worker_bridge_socket: Option<PathBuf>,
    ) -> Result<Arc<Self>, DaemonError> {
        let reconciled = store
            .reconcile_interrupted_threads_on_boot(
                BOOT_RECONCILE_ERROR_CODE,
                BOOT_RECONCILE_ERROR_MESSAGE,
            )
            .await?;
        if reconciled.failed_runs != 0
            || reconciled.uncertain_deliveries != 0
            || reconciled.held_parents != 0
        {
            tracing::info!(
                failed_runs = reconciled.failed_runs,
                uncertain_deliveries = reconciled.uncertain_deliveries,
                held_parents = reconciled.held_parents,
                "reconciled worker state on boot"
            );
        }
        if !reconciled.threads.is_empty() {
            tracing::info!(
                count = reconciled.threads.len(),
                "reconciled interrupted threads to error state on boot"
            );
        }

        let instances = store.list_provider_instances().await?;
        Ok(Arc::new(Self {
            store,
            drivers,
            vcs,
            account_homes,
            workspaces: Workspaces::new(worktrees_dir),
            quotas: Quotas::hydrate(instances),
            health_cache: HealthProbeCache::new(),
            owned_ops: Mutex::new(OwnedOpsState::new()),
            usage_ledger: Mutex::new(UsageLedger::new()),
            threads: ThreadRuntime::new(),
            projections: Arc::new(ProjectionHub::new()),
            streams: StreamHub::new(),
            shutdown_tx,
            fatal_store_error: Mutex::new(None),
            identity,
            cgroup_available: crate::system_probe::probe_cgroup_v2_available(),
            worker_bridge_socket,
        }))
    }

    #[must_use]
    pub(crate) fn store(&self) -> &dyn Store {
        self.store.as_ref()
    }

    /// Returns the boot-time Linux capability probe, absent on other platforms.
    #[must_use]
    pub(crate) const fn cgroup_available(&self) -> Option<bool> {
        self.cgroup_available
    }

    #[must_use]
    pub(crate) fn active_turn_count(&self) -> u32 {
        self.threads.active_turn_count()
    }

    #[must_use]
    pub(crate) fn subscribe_broadcast(&self) -> broadcast::Receiver<BroadcastEnvelope> {
        self.projections.subscribe()
    }

    #[must_use]
    pub(crate) fn quota_availability(&self, instance_id: &ProviderInstanceId) -> QuotaAvailability {
        self.quotas.availability(instance_id)
    }

    /// Subscribes to live chunks independently of the durable event ring.
    pub(crate) fn subscribe_streams(&self) -> broadcast::Receiver<StreamEnvelope> {
        self.streams.subscribe()
    }

    /// Recovers a slow live receiver without querying storage or locking projections.
    pub(crate) fn snapshot_streams(
        &self,
        filter: Option<&WorkspaceId>,
    ) -> (u64, Vec<ThreadStreamSnapshotNotification>) {
        self.streams.snapshot_for_workspace(filter)
    }

    /// Captures both projections and live turns with their respective sequence cuts.
    pub(crate) async fn snapshot_projections_at_boundary(
        &self,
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
        self.projections
            .snapshot(
                self.store(),
                &self.threads,
                &self.quotas,
                &self.streams,
                workspace_filter,
            )
            .await
    }

    /// Serializes catalog writes through publication and excludes snapshots during that interval.
    pub(crate) async fn lock_catalog_mutation(&self) -> Publication<'_, CatalogOrder<'_>> {
        self.projections.catalog().await
    }

    /// Spawns a side-effecting operation on the daemon runtime so it survives client disconnects
    /// and is drained before sessions close and the store shuts down.
    ///
    /// # Cancel safety
    ///
    /// Cancel-safe: dropping the returned future cancels only the caller's wait on the oneshot
    /// reply while the runtime-owned task finishes to completion.
    pub(crate) async fn run_owned<T, F, Fut>(self: &Arc<Self>, op: F) -> Result<T, RpcErrorObject>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Self>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, RpcErrorObject>> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let runtime = Arc::clone(self);
        self.spawn_owned_background(async move {
            let _ = tx.send(op(runtime).await);
        })?;
        match rx.await {
            Ok(result) => result,
            Err(_) => Err(RpcErrorObject::internal_error(
                "runtime-owned operation aborted unexpectedly",
            )),
        }
    }

    fn spawn_owned_background(
        &self,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), RpcErrorObject> {
        let mut state = self
            .owned_ops
            .lock()
            .expect("owned operations mutex poisoned");
        if state.shutting_down || *self.shutdown_tx.borrow() {
            return Err(RpcErrorObject::internal_error("daemon is shutting down"));
        }
        while state.tasks.try_join_next().is_some() {}
        state.tasks.spawn(task);
        Ok(())
    }

    /// Requests shutdown when the durable state cannot be determined.
    pub(crate) fn shutdown_on_store_error(&self, error: StoreError) {
        let mut fatal = self
            .fatal_store_error
            .lock()
            .expect("fatal shutdown cause must remain available");
        if !*self.shutdown_tx.borrow() {
            *fatal = Some(error);
            self.shutdown_tx.send_replace(true);
        }
    }

    /// Aborts expendable health probes, drains accepted runtime-owned operations, closes every
    /// active [`AgentSession`] concurrently, and drains background turn consumer tasks so the
    /// store can be uniquely reclaimed and flushed.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::OwnedOperationsDrainTimeout`] if runtime-owned operations did not
    /// finish within [`OWNED_OPS_SHUTDOWN_DRAIN_TIMEOUT`], or [`DaemonError::Store`] if a terminal
    /// write failure initiated shutdown.
    pub(crate) async fn shutdown(&self) -> Result<(), DaemonError> {
        self.health_cache.shutdown().await;

        let mut owned_tasks = {
            let mut state = self
                .owned_ops
                .lock()
                .expect("owned operations mutex poisoned");
            state.shutting_down = true;
            std::mem::take(&mut state.tasks)
        };

        let drain_outcome = if owned_tasks.is_empty() {
            Ok(())
        } else {
            let drained = time::timeout(OWNED_OPS_SHUTDOWN_DRAIN_TIMEOUT, async {
                while let Some(res) = owned_tasks.join_next().await {
                    if let Err(err) = res
                        && !err.is_cancelled()
                    {
                        tracing::warn!(
                            error = %err,
                            "runtime-owned operation panicked during shutdown drain"
                        );
                    }
                }
            })
            .await;

            if drained.is_err() {
                let remaining = owned_tasks.len();
                tracing::warn!(
                    remaining,
                    "aborting lingering runtime-owned operations after shutdown drain timeout"
                );
                owned_tasks.abort_all();
                while owned_tasks.join_next().await.is_some() {}
                Err(DaemonError::OwnedOperationsDrainTimeout { remaining })
            } else {
                Ok(())
            }
        };

        self.threads.shutdown().await;
        drain_outcome?;
        match self
            .fatal_store_error
            .lock()
            .expect("fatal shutdown cause must remain available")
            .take()
        {
            Some(error) => Err(DaemonError::Store(error)),
            None => Ok(()),
        }
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DaemonRuntime>();
};

#[cfg(test)]
#[path = "../tests/integration/runtime/persistence/fault_store.rs"]
mod fault_store;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use harn_protocol::{
        AuthStatus, DriverKind, HomeIsolation, ProbeFreshness, ProviderAddInstanceParams,
        ProviderHealthStatus, ProviderInstance, QuotaSnapshot, ThreadCreateParams, ThreadQueue,
        ThreadStatus, TurnCompletedEvent,
    };

    use super::*;
    use crate::ids::{next_turn_id, now_unix_ms};
    use crate::runtime::health_cache::ProbeCacheKey;
    use crate::runtime::quotas::QuotaCommitOrder;
    use crate::runtime::turn::{QueueMutation, TurnTransition};

    struct TestEnvironment {
        root: PathBuf,
        store: Arc<harn_store::TursoStore>,
    }

    async fn runtime_with_provider(
        tag: &str,
    ) -> (TestEnvironment, Arc<DaemonRuntime>, ProviderInstance) {
        let root = std::env::temp_dir().join(format!(
            "harn-rt-{tag}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&root).unwrap();
        let store = Arc::new(
            harn_store::TursoStore::open(root.join("runtime.db"))
                .await
                .unwrap(),
        );
        let env = TestEnvironment {
            root,
            store: Arc::clone(&store),
        };
        store.migrate().await.unwrap();
        let runtime = DaemonRuntime::initialize(
            store,
            DriverRegistry::default_live(),
            Arc::new(harn_vcs::GitVcs::new()),
            AccountHomes::new(env.root.join("accounts")),
            env.root.join("worktrees"),
            watch::channel(false).0,
            crate::server::test_identity(),
            None,
        )
        .await
        .unwrap();

        let inst = runtime
            .provider_add_instance(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                label: tag.to_owned(),
                isolation: HomeIsolation::HostDefault,
            })
            .await
            .unwrap()
            .instance;
        (env, runtime, inst)
    }

    #[tokio::test]
    async fn malformed_shared_configuration_skips_project_mcp_servers() {
        let (env, runtime, _) = runtime_with_provider("malformed-config").await;
        let id = harn_protocol::ProjectId::try_new("prj_malformed").unwrap();
        runtime
            .store
            .create_project_with_root_workspace(
                harn_store::NewProject {
                    id: id.clone(),
                    environment_id: harn_protocol::EnvironmentId::local(),
                    name: "malformed".to_owned(),
                    root_path: env.root.to_string_lossy().into_owned(),
                    default_base_ref: "main".to_owned(),
                    shared_config_json: r#"{"mcp_servers":"invalid"}"#.to_owned(),
                    created_at_ms: 1000,
                },
                harn_store::NewRootWorkspace {
                    id: harn_protocol::WorkspaceId::try_new("ws_root").unwrap(),
                    branch_or_change: "main".into(),
                },
            )
            .await
            .unwrap();
        assert!(runtime.load_project_mcp_servers(&id).await.is_empty());
        close_runtime(env, runtime).await.unwrap();
    }

    async fn close_runtime(
        env: TestEnvironment,
        runtime: Arc<DaemonRuntime>,
    ) -> Result<(), DaemonError> {
        let result = runtime.shutdown().await;
        drop(runtime);
        Arc::try_unwrap(env.store).unwrap().close().await.unwrap();
        fs::remove_dir_all(env.root).unwrap();
        result
    }

    async fn runtime_with_thread(
        tag: &str,
    ) -> (TestEnvironment, Arc<DaemonRuntime>, harn_protocol::Thread) {
        let (env, runtime, provider) = runtime_with_provider(tag).await;
        let path = env.root.to_str().unwrap().to_owned();
        let workspace = runtime
            .project_add(harn_protocol::ProjectAddParams {
                root_path: path.clone(),
                name: None,
                default_base_ref: Some("main".into()),
            })
            .await
            .unwrap()
            .workspace;
        let thread = runtime
            .thread_create(ThreadCreateParams {
                client_request_id: None,
                workspace_id: workspace.id,
                provider_instance_id: provider.id,
                model_id: None,
                permission_mode: None,
                title: None,
            })
            .await
            .unwrap()
            .thread;
        (env, runtime, thread)
    }

    #[tokio::test]
    async fn reconciliation_seals_a_request_waiting_for_the_thread_lock() {
        use harn_protocol::{
            QueuedMessage, ThreadReconcileRequestParams, ThreadReconcileRequestResult,
            ThreadRequestTarget,
        };
        let (env, runtime, thread) = runtime_with_thread("locked-request").await;
        let guard = runtime.threads.lock_thread(&thread.id).await;
        let query = ThreadReconcileRequestParams {
            client_request_id: "delayed".parse().unwrap(),
            target: ThreadRequestTarget::SendMessage {
                thread_id: thread.id.clone(),
            },
        };
        {
            let send = runtime.send_message_inner(
                thread.id.clone(),
                QueuedMessage {
                    text: "blocked".into(),
                    context: None,
                    reasoning_effort: None,
                },
                Some(harn_store::LaunchReceipt::Direct(
                    query.client_request_id.clone(),
                )),
            );
            tokio::pin!(send);
            tokio::select! {
                biased;
                _=&mut send=>panic!("held thread lock must block submission"),
                result=runtime.thread_reconcile_request(query)=>assert_eq!(result.unwrap(),ThreadReconcileRequestResult::NotCommitted),
            }
            drop(guard);
            assert_eq!(
                send.await.unwrap_err().code,
                harn_protocol::RPC_CODE_INVALID_STATE_TRANSITION
            );
        }
        assert_eq!(
            runtime.load_thread(&thread.id).await.unwrap().status,
            ThreadStatus::Idle
        );
        assert!(
            env.store
                .list_thread_events(&thread.id, None, 1)
                .await
                .unwrap()
                .is_empty()
        );
        close_runtime(env, runtime).await.unwrap();
    }

    #[tokio::test]
    async fn failed_wake_confirmation_releases_the_launcher_before_shutdown() {
        let (env, runtime, thread) = runtime_with_thread("wake-failure").await;
        let guard = runtime.threads.lock_thread(&thread.id).await;
        let parent = runtime.load_thread(&thread.id).await.unwrap();
        let turn = next_turn_id();
        let wake = turn::TurnInput::WorkerWake { runs: vec![] };
        // No durable claim exists, so confirmation must fail in the store.
        let count = runtime.threads.claim(&thread.id, &turn, &wake).await;
        runtime
            .record_wake_locked(&parent, &turn, &wake, turn::WakeSubmission::Submitted)
            .await
            .unwrap_err();
        assert!(runtime.threads.ownership(&thread.id, &turn).await.is_none());
        assert!(*runtime.shutdown_tx.borrow());
        drop(count);
        drop(guard);
        assert!(matches!(
            close_runtime(env, runtime).await,
            Err(DaemonError::Store(_))
        ));
    }

    #[tokio::test]
    async fn orphan_cancel_reports_a_failed_terminal_commit() {
        let (env, mut runtime, thread) = runtime_with_thread("cancel").await;
        let running = ThreadStatus::Running {
            turn_id: next_turn_id(),
        };
        env.store
            .transition_thread_status(None, &thread.id, &thread.status, running.clone())
            .await
            .unwrap();
        Arc::get_mut(&mut runtime).unwrap().store = Arc::new(fault_store::FaultInjectingStore {
            inner: Arc::clone(&env.store),
            fault: fault_store::Fault::Outage,
        });

        let err = runtime
            .thread_cancel_turn(harn_protocol::ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: thread.id.clone(),
            })
            .await
            .unwrap_err();
        assert_eq!(
            err,
            map_store_error(&StoreError::Database("injected terminal failure".into()))
        );
        assert_eq!(
            env.store
                .get_thread(&thread.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            running
        );
        assert!(*runtime.shutdown_tx.borrow());
        assert!(
            matches!(close_runtime(env, runtime).await, Err(DaemonError::Store(StoreError::Database(message))) if message == "injected terminal failure")
        );
    }

    #[tokio::test]
    async fn running_to_idle_only_pauses_the_queue_when_requested() {
        let (env, runtime, thread) = runtime_with_thread("queue").await;
        let queue = ThreadQueue {
            revision: 1,
            paused: false,
            items: vec![queue::validated_message("next".into(), None, None).unwrap()],
        };
        runtime
            .store
            .save_thread_queue(None, &thread.id, queue.clone())
            .await
            .unwrap();
        for (mutation, paused, revision) in [
            (QueueMutation::Unchanged, false, 1),
            (QueueMutation::Pause, true, 2),
        ] {
            let turn_id = next_turn_id();
            let running = ThreadStatus::Running {
                turn_id: turn_id.clone(),
            };
            runtime
                .store
                .transition_thread_status(None, &thread.id, &ThreadStatus::Idle, running.clone())
                .await
                .unwrap();
            runtime
                .transition_status_with_event_and_broadcast(
                    &thread.id,
                    &thread.workspace_id,
                    TurnTransition {
                        worker_effect: None,
                        expected: &running,
                        next: ThreadStatus::Idle,
                        turn_id: turn_id.clone(),
                        payload: EventPayload::TurnCompleted(TurnCompletedEvent {
                            turn_id,
                            duration_ms: None,
                        }),
                        queue: mutation,
                    },
                    async {},
                )
                .await
                .unwrap();
            let queues = runtime.store.thread_queues(Some(&thread.id)).await.unwrap();
            assert_eq!(
                queues[&thread.id],
                ThreadQueue {
                    revision,
                    paused,
                    ..queue.clone()
                }
            );
        }
        close_runtime(env, runtime).await.unwrap();
    }

    #[tokio::test]
    async fn invalidated_probe_blocked_on_projection_barrier_cannot_persist_quota() {
        let (env, runtime, inst) = runtime_with_provider("barrier").await;
        let key = ProbeCacheKey {
            instance_id: inst.id.clone(),
            model_id: None,
        };
        let barrier_write = runtime.projections.snapshot_boundary().await;
        let commit_entered = Arc::new(tokio::sync::Notify::new());
        let rt_clone = Arc::clone(&runtime);
        let inst_id = inst.id.clone();
        let entered_clone = Arc::clone(&commit_entered);

        let probe_handle = tokio::spawn(async move {
            let rt_inner = Arc::clone(&rt_clone);
            rt_clone
                .health_cache
                .probe_or_get(key, ProbeFreshness::CachedOrProbe, move |flight| {
                    let rt = Arc::clone(&rt_inner);
                    let id = inst_id.clone();
                    let entered = Arc::clone(&entered_clone);
                    async move {
                        let ticket = rt.quotas.allocate_ticket();
                        entered.notify_waiters();
                        let snapshot = QuotaSnapshot {
                            model_groups: Vec::new(),
                            plan_type: Some("pro".to_owned()),
                            ordinary_usage_allowed: Some(true),
                            buckets: vec![harn_protocol::QuotaBucket {
                                limit_id: "primary".to_owned(),
                                limit_name: Some("Primary".to_owned()),
                                primary: Some(harn_protocol::QuotaWindow {
                                    used_percent: 42,
                                    window_duration_mins: Some(300),
                                    resets_at_ms: None,
                                }),
                                secondary: None,
                                credits: None,
                                spend_control_reached: Some(false),
                                plan_type: Some("pro".to_owned()),
                                rate_limit_reached_type: None,
                            }],
                        };
                        let _ = rt
                            .quotas
                            .record(
                                rt.store(),
                                &rt.projections,
                                &id,
                                DriverKind::Codex,
                                snapshot,
                                QuotaCommitOrder::RequestTicket {
                                    ticket,
                                    flight: Some(&flight),
                                },
                            )
                            .await;
                        ProviderHealthStatus::Healthy {
                            cli_version: Some("1.0".to_owned()),
                            supports_system_prompt_append: None,
                            quota_support:
                                harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                            tier: None,
                            auth: AuthStatus::Unknown,
                            models: Vec::new(),
                            allowed_permission_modes: Vec::new(),
                            default_permission_mode: Some("auto".to_owned()),
                        }
                    }
                })
                .await
        });

        commit_entered.notified().await;
        // Let the probe acquire `quota_update_lock` and block on `projection_barrier.read()`.
        time::sleep(Duration::from_millis(30)).await;
        // Invalidate the flight while it is waiting on `projection_barrier`, then release barrier.
        runtime.health_cache.invalidate_instance(&inst.id);
        drop(barrier_write);

        let _ = probe_handle.await.unwrap();

        let persisted = runtime
            .store
            .get_provider_instance(&inst.id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            persisted.quota_snapshot_json.is_none(),
            "invalidated probe blocked on projection_barrier must not persist quota"
        );
        assert!(
            runtime.quotas.current_snapshot(&inst.id).is_none(),
            "invalidated probe must not populate QuotaTracker"
        );

        close_runtime(env, runtime).await.unwrap();
    }
}
