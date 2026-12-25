//! Starts missing home-backed daemons and waits for accepted shutdowns to release their endpoints.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::{FileExt as _, MetadataExt, OpenOptionsExt as _};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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
/// Limits startup diagnostics included in client errors, including the truncation marker.
const MAX_LAUNCH_STDERR_BYTES: usize = 1024;
/// Bounds retries for temporary names left occupied by another process.
const STDERR_CREATE_ATTEMPTS: usize = 8;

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
    let (stderr, child_stderr) = launch_stderr().map_or_else(
        || (None, Stdio::null()),
        |(file, child)| (Some(file), Stdio::from(child)),
    );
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
        .stderr(child_stderr)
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
    let (code, mut detail) = match exited {
        Some(status) => (status.code(), format!("daemon exited early ({status})")),
        None => (
            None,
            format!("startup timed out after {:?}", options.startup_timeout),
        ),
    };
    if let Some(message) = stderr.and_then(read_launch_stderr) {
        detail.push_str(": ");
        detail.push_str(&message);
    }
    Err(failed(code, detail))
}

fn launch_stderr() -> Option<(File, File)> {
    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);
    let dir = env::temp_dir();
    let pid = std::process::id();
    for _ in 0..STDERR_CREATE_ATTEMPTS {
        let seq = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("harn-launch-{pid}-{seq}"));
        let file = match File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        };
        // The child may outlive the client and must retain a writable stderr.
        fs::remove_file(path).ok()?;
        let child = file.try_clone().ok()?;
        return Some((file, child));
    }
    None
}

fn read_launch_stderr(file: File) -> Option<String> {
    // The child may still be writing at timeout and shares the cloned descriptor's offset.
    let mut bytes = [0; MAX_LAUNCH_STDERR_BYTES + 1];
    let mut len = 0;
    while len < bytes.len() {
        match file.read_at(&mut bytes[len..], len as u64) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let truncated = len > MAX_LAUNCH_STDERR_BYTES;
    let bytes = &bytes[..len.min(MAX_LAUNCH_STDERR_BYTES)];
    let mut text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    if truncated && text.ends_with(char::REPLACEMENT_CHARACTER) {
        text.pop();
    }
    text.retain(|c| matches!(c, '\n' | '\t') || !c.is_control());
    let mut message = text
        .trim()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if message.is_empty() {
        return None;
    }
    if truncated || message.len() > MAX_LAUNCH_STDERR_BYTES {
        message.truncate(message.floor_char_boundary(MAX_LAUNCH_STDERR_BYTES - '…'.len_utf8()));
        message.push('…');
    }
    Some(message)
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
    //! Checks launch diagnostics and release detection for replaced endpoints and stale sockets.
    use super::*;

    #[test]
    fn bounded_stderr_read_preserves_the_child_write_offset() {
        use std::io::Write as _;

        let (file, mut child) = launch_stderr().unwrap();
        let prefix = [b'x'; MAX_LAUNCH_STDERR_BYTES + 2];
        child.write_all(&prefix).unwrap();
        assert!(read_launch_stderr(file).unwrap().ends_with('…'));
        child.write_all(b"!").unwrap();
        assert_eq!(child.metadata().unwrap().len(), (prefix.len() + 1) as u64);
    }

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
