//! Starts missing home-backed daemons and waits for accepted shutdowns to release their endpoints.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use std::{env, fs, thread};

use harn_paths::{
    ENV_HARN_DAEMON_BIN, ENV_HARN_HOME, ENV_HARN_SOCKET, HarnHome,
    resolve_daemon_executable_with_env,
};
use harn_protocol::{LaunchOrigin, SystemShutdownResult};
use tokio::{net::UnixStream, time};

use crate::{ClientConfig, ClientError, DaemonClient};

/// Allows cold storage initialization before reporting startup failure.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Limits socket probes while the daemon initializes.
const STARTUP_POLL: Duration = Duration::from_millis(40);
/// Allows a concurrent lock winner to bind after the losing child exits.
const WINNER_GRACE: Duration = Duration::from_millis(1500);

/// Determines whether a missing home endpoint may be started.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ConnectionPolicy {
    /// Requires an existing daemon.
    ConnectOnly,
    /// Permits one launch for a missing or refused home endpoint.
    EnsureRunning(LaunchOptions),
}

/// Describes a local daemon launch without mutating the client environment.
#[derive(Clone, Debug)]
pub struct LaunchOptions {
    launch_origin: LaunchOrigin,
    executable_override: Option<PathBuf>,
    env_overrides: BTreeMap<String, String>,
    startup_timeout: Duration,
}

impl LaunchOptions {
    /// Uses the installed daemon and the default readiness budget.
    #[must_use]
    pub fn new(launch_origin: LaunchOrigin) -> Self {
        Self {
            launch_origin,
            executable_override: None,
            env_overrides: BTreeMap::new(),
            startup_timeout: STARTUP_TIMEOUT,
        }
    }

    /// Selects a specific binary ahead of environment and package discovery.
    #[must_use]
    pub fn with_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.executable_override = Some(executable.into());
        self
    }

    /// Supplies child environment values, including the executable search path.
    #[must_use]
    pub fn with_env_overrides(mut self, vars: BTreeMap<String, String>) -> Self {
        self.env_overrides = vars;
        self
    }

    /// Bounds the wait for a successful post-launch handshake.
    #[must_use]
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }
}

fn unavailable(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::SocketNotFound { .. } | ClientError::ConnectionRefused { .. }
    )
}

impl DaemonClient {
    /// Connects first and starts harnd only when authorized for a missing home endpoint.
    ///
    /// # Errors
    ///
    /// Reports connection failures, invalid installations and launch failures.
    ///
    /// # Cancel safety
    ///
    /// Cancellation leaves any spawned daemon running under its independent reaper.
    pub async fn connect_with_policy(
        config: &ClientConfig,
        policy: &ConnectionPolicy,
    ) -> Result<Self, ClientError> {
        let error = match Self::connect(config).await {
            Err(e) if unavailable(&e) => e,
            result => return result,
        };
        let (ConnectionPolicy::EnsureRunning(options), Some(home)) =
            (policy, config.target().home())
        else {
            return Err(error);
        };
        launch(config, home, options).await
    }

    /// Requests idle shutdown and waits for release of the original listening socket.
    ///
    /// # Errors
    ///
    /// Reports admission, inspection, close and release failures.
    ///
    /// # Cancel safety
    ///
    /// Cancellation cannot revoke shutdown once submitted.
    pub async fn shutdown_and_wait(
        mut self,
        timeout: Duration,
    ) -> Result<SystemShutdownResult, ClientError> {
        self.try_shutdown_and_wait(timeout).await
    }

    /// Preserves the live subscription when harnd rejects an idle shutdown request.
    ///
    /// # Errors
    ///
    /// Reports admission and endpoint failures as in [`Self::shutdown_and_wait`].
    ///
    /// # Cancel safety
    ///
    /// Cancellation after dispatch leaves shutdown uncertain. Discard the session.
    pub async fn try_shutdown_and_wait(
        &mut self,
        timeout: Duration,
    ) -> Result<SystemShutdownResult, ClientError> {
        let path = self.socket_path().to_owned();
        let inspect = |source| ClientError::Connect {
            path: path.clone(),
            source,
        };
        let inode = endpoint_id(&path).map_err(inspect)?;
        let result = self.handle().shutdown().await?;
        self.close_session().await?;
        time::timeout(timeout, wait_for_release(&path, inode))
            .await
            .map_err(|_| ClientError::ShutdownTimeout {
                path: path.clone(),
                timeout,
            })?
            .map_err(inspect)?;
        Ok(result)
    }
}

async fn launch(
    config: &ClientConfig,
    home: &HarnHome,
    options: &LaunchOptions,
) -> Result<DaemonClient, ClientError> {
    let executable = resolve_daemon_executable_with_env(env::current_exe, |key| {
        if key == ENV_HARN_DAEMON_BIN
            && let Some(path) = &options.executable_override
        {
            return Some(path.as_os_str().to_owned());
        }
        options
            .env_overrides
            .get(key)
            .map(Into::into)
            .or_else(|| env::var_os(key))
    })?;
    let log_path = home.log_file_path();
    let failed = |exit_status, detail| ClientError::DaemonLaunch {
        executable: executable.clone(),
        log_path: log_path.clone(),
        exit_status,
        detail,
    };
    let spawn_error = |e: std::io::Error| failed(None, e.to_string());
    // Reserve a reaper before spawning so thread creation failure cannot orphan a child.
    let (handoff, child_rx) = mpsc::channel::<Child>();
    let (exit, status) = mpsc::channel();
    thread::Builder::new()
        .name("harn-daemon-reaper".into())
        .spawn(move || {
            if let Ok(mut child) = child_rx.recv() {
                let _ = exit.send(child.wait());
            }
        })
        .map_err(spawn_error)?;
    let child = Command::new(&executable)
        .process_group(0)
        .arg("--data-dir")
        .arg(home.data_dir())
        .arg("--socket")
        .arg(config.socket_path())
        .arg("--log-file")
        .arg(&log_path)
        .arg("--launch-origin")
        .arg(options.launch_origin.to_string())
        .envs(&options.env_overrides)
        .env_remove("HARN_WS_LISTEN")
        .env_remove(ENV_HARN_SOCKET)
        .env_remove(ENV_HARN_HOME)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(spawn_error)?;
    handoff
        .send(child)
        .expect("the reaper holds its receiver until handoff");

    let mut deadline = time::Instant::now() + options.startup_timeout;
    let mut exited = None;
    loop {
        if exited.is_none()
            && let Ok(result) = status.try_recv()
        {
            exited = Some(result.map_err(spawn_error)?);
            deadline = deadline.min(time::Instant::now() + WINNER_GRACE);
        }
        if time::Instant::now() >= deadline {
            break;
        }
        match time::timeout_at(deadline, DaemonClient::connect(config)).await {
            Ok(Err(e)) if unavailable(&e) => {
                time::sleep_until(deadline.min(time::Instant::now() + STARTUP_POLL)).await
            }
            Ok(result) => return result,
            Err(_) => break,
        }
    }
    Err(match exited {
        Some(status) => failed(status.code(), format!("daemon exited early ({status})")),
        None => failed(
            None,
            format!("startup timed out after {:?}", options.startup_timeout),
        ),
    })
}

/// Limits filesystem checks while harnd drains connections and closes storage.
const STOP_POLL: Duration = Duration::from_millis(25);
/// Allows normal socket removal before probing for a stale listener.
const STOP_CONNECT_GRACE: Duration = Duration::from_millis(100);
/// Keeps fallback probes below the listener backlog while harnd drains without accepting.
const STOP_CONNECT_PROBE_INTERVAL: Duration = Duration::from_millis(250);

fn endpoint_id(path: &Path) -> std::io::Result<(u64, u64)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

async fn wait_for_release(path: &Path, inode: (u64, u64)) -> std::io::Result<()> {
    let mut next_probe = time::Instant::now() + STOP_CONNECT_GRACE;
    loop {
        match endpoint_id(path) {
            Ok(current) if current != inode => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
            Ok(_) => {}
        }
        if time::Instant::now() >= next_probe {
            match UnixStream::connect(path).await {
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::NotFound | ErrorKind::ConnectionRefused
                    ) =>
                {
                    return Ok(());
                }
                Err(err)
                    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(err) => return Err(err),
                Ok(_) => {}
            }
            next_probe = time::Instant::now() + STOP_CONNECT_PROBE_INTERVAL;
        }
        time::sleep(STOP_POLL).await;
    }
}

#[cfg(test)]
mod tests {
    //! Checks release detection for replaced endpoints and stale sockets.
    use super::*;
    struct SocketDir(PathBuf);

    impl Drop for SocketDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn endpoint_wait_distinguishes_a_live_listener_a_replacement_and_a_stale_socket() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = PathBuf::from(format!("/tmp/harn-stop-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = SocketDir(root);
        let path = dir.0.join("daemon.sock");
        let link = dir.0.join("alias.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let original = endpoint_id(&path).unwrap();
        assert_eq!(endpoint_id(&link).unwrap(), original);
        assert!(
            time::timeout(
                STOP_CONNECT_GRACE + STOP_POLL * 2,
                wait_for_release(&path, original)
            )
            .await
            .is_err()
        );
        fs::rename(&path, dir.0.join("original.sock")).unwrap();
        time::timeout(STOP_POLL, wait_for_release(&link, original))
            .await
            .unwrap()
            .unwrap();
        let replacement = tokio::net::UnixListener::bind(&path).unwrap();
        time::timeout(STOP_CONNECT_GRACE, wait_for_release(&path, original))
            .await
            .unwrap()
            .unwrap();
        let current = endpoint_id(&path).unwrap();
        drop((listener, replacement));
        time::timeout(Duration::from_secs(2), wait_for_release(&path, current))
            .await
            .unwrap()
            .unwrap();
        fs::remove_file(&path).unwrap();
        wait_for_release(&path, current).await.unwrap();
    }
}
