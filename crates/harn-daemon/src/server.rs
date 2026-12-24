//! Unix domain socket listener, stale-socket recovery, and graceful daemon lifecycle.

use std::fmt;
use std::fs;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::{
    FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use harn_ledger::{AccountHomes, QuotaAvailability};
use harn_protocol::{DaemonIdentity, ProviderInstanceId};
use harn_store::{Store, TursoStore};
use harn_vcs::{GitVcs, WorkspaceVcs};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time;

use crate::config::{DaemonConfig, prepare_daemon_dirs, validate_loopback_ws_addr};
use crate::drivers::DriverRegistry;
use crate::error::DaemonError;
use crate::ids::next_daemon_instance_id;
use crate::logging::{self, LogBridge, LogSink};
use crate::rpc::{serve_connection, serve_ws_connection};
use crate::runtime::DaemonRuntime;

/// Maximum grace window to wait for active client connections to finish during shutdown.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Backoff applied after transient `accept()` errors (such as `EMFILE` or `ECONNABORTED`).
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);

/// Releases a daemon advisory lock even across concurrent forks.
#[derive(Debug)]
struct FileLock(fs::File);

impl Drop for FileLock {
    fn drop(&mut self) {
        // Explicit `LOCK_UN` releases `flock(2)` immediately even if a concurrent thread's
        // `fork()` still holds a pre-`execve` duplicate fd to the same open file description.
        let _ = self.0.unlock();
    }
}

/// Ownership handle for the Unix socket file and exclusive advisory lock bound by this daemon.
struct OwnedSocket {
    path: PathBuf,
    inode: (u64, u64),
    _lock_file: FileLock,
}

impl OwnedSocket {
    fn new(path: PathBuf, lock_file: FileLock) -> Result<Self, DaemonError> {
        let meta = fs::symlink_metadata(&path).map_err(|err| {
            DaemonError::io("inspect bound daemon socket", Some(path.clone()), err)
        })?;
        Ok(Self {
            path,
            inode: (meta.dev(), meta.ino()),
            _lock_file: lock_file,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    async fn cleanup_async(self, data_dir_lock: FileLock) -> Result<(), DaemonError> {
        let Self {
            path,
            inode,
            _lock_file: lock_file,
        } = self;

        tokio::task::spawn_blocking(move || {
            let remove_res = remove_owned_socket(&path, inode);
            drop(data_dir_lock);
            drop(lock_file);
            remove_res
        })
        .await
        .map_err(|join_err| DaemonError::TaskJoin(join_err.to_string()))?
    }
}

fn socket_lock_path(socket_path: &Path) -> PathBuf {
    let mut os = socket_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

fn acquire_socket_lock(socket_path: &Path) -> Result<FileLock, DaemonError> {
    acquire_lock(socket_lock_path(socket_path), || DaemonError::SocketInUse {
        path: socket_path.to_owned(),
    })
}

fn acquire_lock(
    lock_path: PathBuf,
    in_use: impl FnOnce() -> DaemonError,
) -> Result<FileLock, DaemonError> {
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|err| DaemonError::io("open daemon lock", Some(lock_path.clone()), err))?;

    match file.try_lock() {
        Ok(()) => {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|err| {
                    DaemonError::io("set daemon lock permissions", Some(lock_path), err)
                })?;
            Ok(FileLock(file))
        }
        Err(fs::TryLockError::WouldBlock) => Err(in_use()),
        Err(fs::TryLockError::Error(err)) => {
            Err(DaemonError::io("lock daemon file", Some(lock_path), err))
        }
    }
}

fn remove_owned_socket(path: &Path, expected_inode: (u64, u64)) -> Result<(), DaemonError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(DaemonError::io(
                "inspect daemon socket before cleanup",
                Some(path.to_path_buf()),
                err,
            ));
        }
    };

    if !meta.file_type().is_socket() || (meta.dev(), meta.ino()) != expected_inode {
        tracing::warn!(
            path = %path.display(),
            "skipping socket cleanup because path is no longer owned by this daemon"
        );
        return Ok(());
    }

    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(DaemonError::io(
            "remove daemon socket",
            Some(path.to_path_buf()),
            err,
        )),
    }
}

fn socket_exists(path: &Path) -> Result<bool, DaemonError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => Ok(true),
        Ok(_) => Err(DaemonError::SocketPathOccupied {
            path: path.to_owned(),
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(DaemonError::io(
            "inspect existing daemon socket path",
            Some(path.to_owned()),
            err,
        )),
    }
}

async fn remove_stale_socket(path: &Path) -> Result<bool, DaemonError> {
    match UnixStream::connect(path).await {
        Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(DaemonError::io(
                "remove stale daemon socket",
                Some(path.to_owned()),
                err,
            )),
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) if err.kind() != io::ErrorKind::WouldBlock => Err(DaemonError::io(
            "probe existing daemon socket",
            Some(path.to_owned()),
            err,
        )),
        _ => Err(DaemonError::SocketInUse {
            path: path.to_owned(),
        }),
    }
}

struct BoundSocket {
    listener: UnixListener,
    socket: OwnedSocket,
    data_dir_lock: FileLock,
    removed_stale: bool,
}

async fn bind_daemon_socket(config: &DaemonConfig) -> Result<BoundSocket, DaemonError> {
    prepare_daemon_dirs(config)?;
    let socket_path = config.socket_path();
    // Reject occupied paths without leaving a lock file, then recheck under ownership.
    socket_exists(socket_path)?;
    let lock_file = acquire_socket_lock(socket_path)?;
    let data_dir_lock = acquire_lock(config.home().data_dir_lock_path(), || {
        DaemonError::DataDirInUse {
            path: config.data_dir().to_owned(),
        }
    })?;
    let removed_stale = socket_exists(socket_path)? && remove_stale_socket(socket_path).await?;

    let listener = UnixListener::bind(socket_path).map_err(|err| {
        if err.kind() == io::ErrorKind::AddrInUse {
            DaemonError::SocketInUse {
                path: socket_path.to_path_buf(),
            }
        } else {
            DaemonError::io("bind daemon socket", Some(socket_path.to_path_buf()), err)
        }
    })?;

    let owned_socket = OwnedSocket::new(socket_path.to_path_buf(), lock_file)?;

    if let Err(err) = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)) {
        drop(listener);
        let _ = owned_socket.cleanup_async(data_dir_lock).await;
        return Err(DaemonError::io(
            "set daemon socket permissions",
            Some(socket_path.to_path_buf()),
            err,
        ));
    }

    Ok(BoundSocket {
        listener,
        socket: owned_socket,
        data_dir_lock,
        removed_stale,
    })
}

async fn bind_ws_listener(
    ws_listen: Option<SocketAddr>,
) -> Result<Option<(TcpListener, SocketAddr)>, DaemonError> {
    let Some(addr) = ws_listen else {
        return Ok(None);
    };
    validate_loopback_ws_addr(addr)?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| DaemonError::io("bind daemon websocket listener", None, err))?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| DaemonError::io("inspect bound daemon websocket address", None, err))?;
    Ok(Some((listener, local_addr)))
}

/// Non-blocking RAII guard for the background accept loop task.
struct AcceptLoopGuard {
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<Result<UnixListener, DaemonError>>>,
}

impl AcceptLoopGuard {
    fn new(
        shutdown_tx: watch::Sender<bool>,
        task: JoinHandle<Result<UnixListener, DaemonError>>,
    ) -> Self {
        Self {
            shutdown_tx,
            task: Some(task),
        }
    }

    fn signal_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    async fn join_in_place(
        &mut self,
    ) -> Result<Result<UnixListener, DaemonError>, tokio::task::JoinError> {
        let task = self
            .task
            .as_mut()
            .expect("join_in_place is called at most once before AcceptLoopGuard drops");
        let res = task.await;
        self.task = None;
        res
    }
}

impl Drop for AcceptLoopGuard {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn daemon_identity(
    config: &DaemonConfig,
    ws_local_addr: Option<SocketAddr>,
) -> Result<DaemonIdentity, DaemonError> {
    let executable = std::env::current_exe()
        .map_err(|err| DaemonError::io("locate daemon executable", None, err))?;
    Ok(DaemonIdentity {
        instance_id: next_daemon_instance_id(),
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        host_os: std::env::consts::OS.to_owned(),
        host_arch: std::env::consts::ARCH.to_owned(),
        data_dir: config.data_dir().display().to_string(),
        socket_path: config.socket_path().display().to_string(),
        executable_path: executable.display().to_string(),
        ws_listen: ws_local_addr.map(|addr| addr.to_string()),
        launch_origin: config.launch_origin(),
        logging: logging::destination(config),
    })
}

/// Supplies boot metadata to runtime tests without binding a listener.
#[cfg(test)]
pub(crate) fn test_identity() -> DaemonIdentity {
    daemon_identity(&DaemonConfig::from_data_dir("/tmp/h").unwrap(), None).unwrap()
}

struct DaemonFiles {
    log: LogSink,
    data_dir_lock: FileLock,
    socket: OwnedSocket,
}

enum ServerStore {
    Owned(TursoStore),
    Shared(Arc<dyn Store>),
}

/// Running `harnd` Unix socket RPC server with pluggable storage and agent drivers.
///
/// Dropping [`DaemonServer`] signals shutdown, aborts the accept loop, and releases the advisory
/// socket and data directory locks without blocking or performing filesystem I/O. Call [`DaemonServer::shutdown`] or
/// [`DaemonServer::run_until`] for deterministic client draining, active agent session closing,
/// Turso WAL flush, and async socket pathname cleanup.
pub struct DaemonServer {
    // Field drop order is significant: stop accept loop first, release runtime & store next, unlock last.
    accept_loop: AcceptLoopGuard,
    runtime: Arc<DaemonRuntime>,
    store: Option<Arc<TursoStore>>,
    files: DaemonFiles,
    ws_local_addr: Option<SocketAddr>,
}

impl fmt::Debug for DaemonServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonServer")
            .field("socket_path", &self.files.socket.path())
            .field("ws_local_addr", &self.ws_local_addr)
            .field("cgroup_available", &self.cgroup_available())
            .finish_non_exhaustive()
    }
}

impl DaemonServer {
    /// Prepares directories (`0700`), probes/binds the Unix socket (`0600`), opens and migrates
    /// [`TursoStore`], mounts the default live driver registry (`CodexDriver`), and begins
    /// accepting client connections.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::SocketInUse`] if another live `harnd` owns the socket,
    /// [`DaemonError::DataDirInUse`] if another socket owns the same data directory,
    /// [`DaemonError::SocketPathOccupied`] if a non-socket file exists at the socket path,
    /// [`DaemonError::Store`] if opening, migrating, or reconciling Turso fails, or
    /// [`DaemonError::Io`] on filesystem or socket errors.
    pub async fn start(config: &DaemonConfig) -> Result<Self, DaemonError> {
        Self::start_with_drivers(config, DriverRegistry::default_live()).await
    }

    /// Attaches an installed tracing writer to the owned log before migration and reconciliation.
    ///
    /// # Errors
    ///
    /// Reports the same startup errors as [`Self::start`].
    ///
    /// # Cancel safety
    ///
    /// Drive startup to completion to ensure cleanup of a bound socket on failure.
    pub async fn start_with_log_bridge(
        config: &DaemonConfig,
        bridge: LogBridge,
    ) -> Result<Self, DaemonError> {
        Self::start_with_backend(
            config,
            None,
            DriverRegistry::default_live(),
            Arc::new(GitVcs::new()),
            Some(bridge),
        )
        .await
    }

    /// Starts a daemon server backed by `config` with a custom [`DriverRegistry`] and the default
    /// [`GitVcs`] backend (host requires Git >= 2.36).
    ///
    /// Useful for integration tests injecting fake/mock [`harn_agent::AgentDriver`] instances.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`DaemonServer::start`].
    pub async fn start_with_drivers(
        config: &DaemonConfig,
        drivers: DriverRegistry,
    ) -> Result<Self, DaemonError> {
        Self::start_with_drivers_and_vcs(config, drivers, Arc::new(GitVcs::new())).await
    }

    /// Starts a daemon server backed by `config` with a custom [`DriverRegistry`] and
    /// [`WorkspaceVcs`] implementation.
    ///
    /// Useful for integration tests injecting custom VCS backends or fault injectors.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`DaemonServer::start`].
    pub async fn start_with_drivers_and_vcs(
        config: &DaemonConfig,
        drivers: DriverRegistry,
        vcs: Arc<dyn WorkspaceVcs>,
    ) -> Result<Self, DaemonError> {
        Self::start_with_backend(config, None, drivers, vcs, None).await
    }

    /// Starts a daemon server with a pre-opened [`TursoStore`] and the default live driver
    /// registry, binding the configured Unix socket.
    ///
    /// # Errors
    ///
    /// Returns the same socket, directory, and boot-reconciliation errors as
    /// [`DaemonServer::start`].
    pub async fn start_with_store(
        config: &DaemonConfig,
        store: TursoStore,
    ) -> Result<Self, DaemonError> {
        Self::start_with_store_and_drivers(config, store, DriverRegistry::default_live()).await
    }

    /// Starts a daemon server with a pre-opened [`TursoStore`] and custom [`DriverRegistry`].
    ///
    /// # Errors
    ///
    /// Returns the same socket, directory, and boot-reconciliation errors as
    /// [`DaemonServer::start`].
    pub async fn start_with_store_and_drivers(
        config: &DaemonConfig,
        store: TursoStore,
        drivers: DriverRegistry,
    ) -> Result<Self, DaemonError> {
        Self::start_with_store_drivers_and_vcs(config, store, drivers, Arc::new(GitVcs::new()))
            .await
    }

    /// Starts a daemon server with a pre-opened [`TursoStore`], custom [`DriverRegistry`], and
    /// custom [`WorkspaceVcs`] implementation.
    ///
    /// # Errors
    ///
    /// Returns the same socket, directory, and boot-reconciliation errors as
    /// [`DaemonServer::start`].
    pub async fn start_with_store_drivers_and_vcs(
        config: &DaemonConfig,
        store: TursoStore,
        drivers: DriverRegistry,
        vcs: Arc<dyn WorkspaceVcs>,
    ) -> Result<Self, DaemonError> {
        Self::start_with_backend(config, Some(ServerStore::Owned(store)), drivers, vcs, None).await
    }

    /// Starts with a migrated shared store whose caller retains responsibility for closing it.
    ///
    /// # Errors
    ///
    /// Returns socket, directory, or boot reconciliation errors from startup.
    pub async fn start_with_shared_store(
        config: &DaemonConfig,
        store: Arc<dyn Store>,
        drivers: DriverRegistry,
    ) -> Result<Self, DaemonError> {
        Self::start_with_backend(
            config,
            Some(ServerStore::Shared(store)),
            drivers,
            Arc::new(GitVcs::new()),
            None,
        )
        .await
    }

    async fn start_with_backend(
        config: &DaemonConfig,
        mut store: Option<ServerStore>,
        drivers: DriverRegistry,
        vcs: Arc<dyn WorkspaceVcs>,
        bridge: Option<LogBridge>,
    ) -> Result<Self, DaemonError> {
        let BoundSocket {
            listener,
            socket,
            data_dir_lock,
            removed_stale,
        } = match bind_daemon_socket(config).await {
            Ok(bound) => bound,
            Err(err) => {
                close_unstarted_store(store).await;
                return Err(err);
            }
        };
        let setup = async {
            let ws_bound = bind_ws_listener(config.ws_listen()).await?;
            let log = LogSink::open(config)?;
            if let Some(bridge) = bridge {
                bridge.attach(&log);
            }
            // Report recovery once both listeners are bound and diagnostics have a destination.
            if removed_stale {
                tracing::info!(path = %socket.path().display(), "removed stale daemon socket with no active listener");
            }
            let store = match store.take() {
                Some(store) => store,
                None => ServerStore::Owned(open_and_migrate_store(&config.db_path()).await?),
            };
            Ok((ws_bound, log, store))
        }
        .await;
        let (ws_bound, log, store) = match setup {
            Ok(bound) => bound,
            Err(err) => {
                close_unstarted_store(store).await;
                drop(listener);
                let _ = socket.cleanup_async(data_dir_lock).await;
                return Err(err);
            }
        };
        let files = DaemonFiles {
            log,
            data_dir_lock,
            socket,
        };
        Self::spawn_with_bound(config, listener, files, ws_bound, store, drivers, vcs).await
    }

    async fn spawn_with_bound(
        config: &DaemonConfig,
        listener: UnixListener,
        files: DaemonFiles,
        ws_bound: Option<(TcpListener, SocketAddr)>,
        store: ServerStore,
        drivers: DriverRegistry,
        vcs: Arc<dyn WorkspaceVcs>,
    ) -> Result<Self, DaemonError> {
        let (ws_listener, ws_local_addr) = match ws_bound {
            Some((tcp, addr)) => (Some(tcp), Some(addr)),
            None => (None, None),
        };
        let (backend, store): (Arc<dyn Store>, _) = match store {
            ServerStore::Owned(store) => {
                let store = Arc::new(store);
                (store.clone(), Some(store))
            }
            ServerStore::Shared(store) => (store, None),
        };
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let account_homes = AccountHomes::new(config.accounts_dir());
        let worktrees_dir = config.worktrees_dir();

        let runtime = match async {
            let identity = daemon_identity(config, ws_local_addr)?;
            DaemonRuntime::initialize(
                backend,
                drivers,
                vcs,
                account_homes,
                worktrees_dir,
                shutdown_tx.clone(),
                identity,
                Some(files.socket.path().to_path_buf()),
            )
            .await
        }
        .await
        {
            Ok(runtime) => runtime,
            Err(err) => {
                drop(ws_listener);
                if let Some(store) = store
                    && let Ok(unwrapped) = Arc::try_unwrap(store)
                {
                    let _ = unwrapped.close().await;
                }
                drop(listener);
                let _ = files.socket.cleanup_async(files.data_dir_lock).await;
                return Err(err);
            }
        };

        let server_task = tokio::spawn(run_accept_loop(
            listener,
            ws_listener,
            Arc::clone(&runtime),
            shutdown_rx,
        ));

        Ok(Self {
            accept_loop: AcceptLoopGuard::new(shutdown_tx, server_task),
            runtime,
            store,
            files,
            ws_local_addr,
        })
    }

    /// Returns the bound Unix domain socket path.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.files.socket.path()
    }

    /// Returns the bound loopback WebSocket listener address, if enabled.
    #[must_use]
    pub const fn ws_local_addr(&self) -> Option<SocketAddr> {
        self.ws_local_addr
    }

    /// Returns the cached cgroups v2 probe on Linux and `None` on other hosts.
    #[must_use]
    pub fn cgroup_available(&self) -> Option<bool> {
        self.runtime.cgroup_available()
    }

    /// Borrows the underlying [`Store`] handle while the daemon is running.
    #[must_use]
    pub fn store(&self) -> &dyn Store {
        self.runtime.store()
    }

    /// Evaluates current [`QuotaAvailability`] tracked for `instance_id`.
    #[must_use]
    pub fn quota_availability(&self, instance_id: &ProviderInstanceId) -> QuotaAvailability {
        self.runtime.quota_availability(instance_id)
    }

    /// Runs until the signal completes or the runtime requests shutdown, then drains connections,
    /// closes active sessions and any owned store, and unlinks the bound Unix socket.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::Store`] if persistence forced shutdown. Also reports failures
    /// while joining the accept loop, draining the runtime, closing the store, flushing diagnostics,
    /// or removing the socket.
    ///
    /// # Cancel safety
    ///
    /// Dropping this future aborts the server without completing graceful teardown.
    pub async fn run_until<F>(self, shutdown_signal: F) -> Result<(), DaemonError>
    where
        F: Future<Output = ()>,
    {
        let Self {
            mut accept_loop,
            runtime,
            store,
            files,
            ..
        } = self;

        let early_res = {
            tokio::pin!(shutdown_signal);
            tokio::select! {
                () = &mut shutdown_signal => None,
                res = accept_loop.join_in_place() => Some(res),
            }
        };

        runtime.mark_stopping();
        accept_loop.signal_shutdown();
        let accept_res = match early_res {
            Some(res) => res,
            None => accept_loop.join_in_place().await,
        };

        finish_shutdown(accept_res, runtime, store, files).await
    }

    /// Stops accepting new clients, drains active connections, closes active agent sessions,
    /// flushes and closes any owned [`TursoStore`], and removes the owned Unix socket file.
    ///
    /// # Errors
    ///
    /// Reports the same fatal storage and teardown errors as [`Self::run_until`].
    ///
    /// # Cancel safety
    ///
    /// Drive this future to completion to guarantee store closure and socket cleanup.
    pub async fn shutdown(self) -> Result<(), DaemonError> {
        let Self {
            mut accept_loop,
            runtime,
            store,
            files,
            ..
        } = self;

        runtime.mark_stopping();
        accept_loop.signal_shutdown();
        let accept_res = accept_loop.join_in_place().await;

        finish_shutdown(accept_res, runtime, store, files).await
    }
}

async fn close_unstarted_store(store: Option<ServerStore>) {
    if let Some(ServerStore::Owned(store)) = store
        && let Err(err) = store.close().await
    {
        tracing::warn!(error = %err, "failed to close pre-opened store after startup failure");
    }
}

async fn open_and_migrate_store(db_path: &Path) -> Result<TursoStore, DaemonError> {
    let store = TursoStore::open(db_path).await?;
    if let Err(err) = store.migrate().await {
        let _ = store.close().await;
        return Err(DaemonError::from(err));
    }
    Ok(store)
}

async fn finish_shutdown(
    accept_res: Result<Result<UnixListener, DaemonError>, tokio::task::JoinError>,
    runtime: Arc<DaemonRuntime>,
    store: Option<Arc<TursoStore>>,
    files: DaemonFiles,
) -> Result<(), DaemonError> {
    let (listener, accept_outcome) = match accept_res {
        Ok(Ok(listener)) => (Some(listener), Ok(())),
        Ok(Err(err)) => (None, Err(err)),
        Err(join_err) => (None, Err(DaemonError::TaskJoin(join_err.to_string()))),
    };

    // Drain runtime-owned operations, close active agent sessions concurrently, and drain turn
    // tasks before releasing the store.
    let runtime_res = runtime.shutdown().await;
    drop(runtime);

    let store_res = match store.map(Arc::try_unwrap) {
        None => Ok(()),
        Some(Ok(store)) => store.close().await.map_err(DaemonError::from),
        Some(Err(still_shared)) => Err(DaemonError::StoreShutdownPending {
            active_refs: Arc::strong_count(&still_shared),
        }),
    };

    tracing::info!("harnd stopped serving");
    let log_res = files.log.flush();
    drop(files.log);
    drop(listener);
    let socket_res = files.socket.cleanup_async(files.data_dir_lock).await;

    accept_outcome?;
    runtime_res?;
    store_res?;
    log_res?;
    socket_res
}

async fn accept_optional_ws(listener: Option<&TcpListener>) -> io::Result<(TcpStream, SocketAddr)> {
    match listener {
        Some(tcp) => tcp.accept().await,
        None => std::future::pending().await,
    }
}

async fn run_accept_loop(
    listener: UnixListener,
    ws_listener: Option<TcpListener>,
    runtime: Arc<DaemonRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<UnixListener, DaemonError> {
    let mut connections: JoinSet<()> = JoinSet::new();

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let conn_runtime = Arc::clone(&runtime);
                        let conn_shutdown = shutdown_rx.clone();
                        connections.spawn(async move {
                            let (reader, writer) = stream.into_split();
                            serve_connection(reader, writer, conn_runtime, conn_shutdown).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "transient unix socket accept error");
                        tokio::select! {
                            () = time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                            _ = shutdown_rx.changed() => break,
                        }
                    }
                }
            }
            ws_res = accept_optional_ws(ws_listener.as_ref()) => {
                match ws_res {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nodelay(true);
                        let conn_runtime = Arc::clone(&runtime);
                        let conn_shutdown = shutdown_rx.clone();
                        connections.spawn(async move {
                            serve_ws_connection(stream, conn_runtime, conn_shutdown).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "transient websocket tcp accept error");
                        tokio::select! {
                            () = time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                            _ = shutdown_rx.changed() => break,
                        }
                    }
                }
            }
            Some(join_res) = connections.join_next(), if !connections.is_empty() => {
                if let Err(err) = join_res {
                    tracing::warn!(error = %err, "client connection task exited abnormally");
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    drop(ws_listener);
    drain_connections(&mut connections).await;
    drop(runtime);
    Ok(listener)
}

async fn drain_connections(connections: &mut JoinSet<()>) {
    if connections.is_empty() {
        return;
    }

    let drained = time::timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
        while let Some(res) = connections.join_next().await {
            if let Err(err) = res {
                tracing::warn!(error = %err, "client connection task failed while draining");
            }
        }
    })
    .await;

    if drained.is_err() {
        tracing::warn!(
            remaining = connections.len(),
            "aborting lingering client connections after shutdown timeout"
        );
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<DaemonServer>();
};

#[cfg(test)]
mod tests {
    use super::*;

    struct TempLockDir(PathBuf);

    impl Drop for TempLockDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn socket_lock_drop_unlocks_even_while_cloned_fd_remains_open() {
        let dir = TempLockDir(
            std::env::temp_dir().join(format!("harn-sock-lock-test-{}", std::process::id())),
        );
        fs::create_dir_all(&dir.0).unwrap();
        let sock_path = dir.0.join("harnd.sock");

        let lock = acquire_socket_lock(&sock_path).unwrap();
        assert!(matches!(
            acquire_socket_lock(&sock_path),
            Err(DaemonError::SocketInUse { .. })
        ));

        // Simulate a concurrent `fork()` holding a duplicate fd to the same open file description.
        let cloned_fd = lock.0.try_clone().unwrap();
        drop(lock);

        // Explicit `LOCK_UN` in `FileLock::drop` must allow immediate reacquisition while the
        // duplicate fd is still open.
        let reacquired = acquire_socket_lock(&sock_path);
        assert!(
            reacquired.is_ok(),
            "reacquiring socket lock while cloned fd stays open failed: {reacquired:?}"
        );
        drop(reacquired);
        drop(cloned_fd);
    }
}
