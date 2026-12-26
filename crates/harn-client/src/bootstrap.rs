//! Starts missing home-backed daemons and waits for accepted shutdowns to release their endpoints.

#[cfg(target_os = "macos")]
mod macos;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::{FileExt as _, MetadataExt, OpenOptionsExt as _};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use std::{env, fs, io, thread};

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
const TEMP_CREATE_ATTEMPTS: usize = 8;
/// Environment variables stripped from spawned daemons so CLI flags remain authoritative.
const SCRUBBED_ENV_KEYS: [&str; 3] = ["HARN_WS_LISTEN", ENV_HARN_SOCKET, ENV_HARN_HOME];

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

struct LaunchSpec {
    executable: PathBuf,
    data_dir: PathBuf,
    socket_path: PathBuf,
    log_path: PathBuf,
    launch_origin: LaunchOrigin,
    env_overrides: BTreeMap<String, String>,
    startup_timeout: Duration,
}

impl LaunchSpec {
    fn command_args(&self) -> [OsString; 8] {
        [
            OsString::from("--data-dir"),
            self.data_dir.as_os_str().to_owned(),
            OsString::from("--socket"),
            self.socket_path.as_os_str().to_owned(),
            OsString::from("--log-file"),
            self.log_path.as_os_str().to_owned(),
            OsString::from("--launch-origin"),
            OsString::from(self.launch_origin.to_string()),
        ]
    }
}

struct DirectDaemon {
    status: mpsc::Receiver<io::Result<ExitStatus>>,
    stderr: Option<File>,
}

impl DirectDaemon {
    fn spawn(spec: &LaunchSpec) -> io::Result<Self> {
        // Reserve a reaper before spawning so thread creation failure cannot orphan a child.
        let (handoff, child_rx) = mpsc::channel::<Child>();
        let (exit, status) = mpsc::channel();
        thread::Builder::new()
            .name("harn-daemon-reaper".into())
            .spawn(move || {
                if let Ok(mut child) = child_rx.recv() {
                    let _ = exit.send(child.wait());
                }
            })?;
        let (stderr, child_stderr) = launch_stderr().map_or_else(
            || (None, Stdio::null()),
            |(file, child)| (Some(file), Stdio::from(child)),
        );
        let mut command = Command::new(&spec.executable);
        command
            .process_group(0)
            .args(spec.command_args())
            .envs(&spec.env_overrides);
        for key in SCRUBBED_ENV_KEYS {
            command.env_remove(key);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(child_stderr)
            .spawn()?;
        handoff
            .send(child)
            .expect("the reaper holds its receiver until handoff");
        Ok(Self { status, stderr })
    }

    fn poll_exit(&self) -> io::Result<Option<ExitStatus>> {
        match self.status.try_recv() {
            Ok(result) => result.map(Some),
            Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => Ok(None),
        }
    }

    fn take_stderr(&mut self) -> Option<File> {
        self.stderr.take()
    }
}

enum SpawnedDaemon {
    Direct(DirectDaemon),
    #[cfg(target_os = "macos")]
    Launchd(macos::LaunchdDaemon),
}

impl SpawnedDaemon {
    async fn spawn(spec: &LaunchSpec) -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        if let Some(daemon) = macos::LaunchdDaemon::try_spawn(spec).await {
            return Ok(Self::Launchd(daemon));
        }
        DirectDaemon::spawn(spec).map(Self::Direct)
    }

    fn poll_exit(&self) -> io::Result<Option<ExitStatus>> {
        match self {
            Self::Direct(daemon) => daemon.poll_exit(),
            #[cfg(target_os = "macos")]
            Self::Launchd(daemon) => daemon.poll_exit(),
        }
    }

    fn take_stderr(&mut self) -> Option<File> {
        match self {
            Self::Direct(daemon) => daemon.take_stderr(),
            #[cfg(target_os = "macos")]
            Self::Launchd(daemon) => daemon.take_stderr(),
        }
    }

    async fn finish(self) {
        match self {
            Self::Direct(_) => {}
            #[cfg(target_os = "macos")]
            Self::Launchd(daemon) => daemon.finish().await,
        }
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
    let spawn_error = |e: io::Error| failed(None, e.to_string());
    let spec = LaunchSpec {
        executable: executable.clone(),
        data_dir: home.data_dir().to_owned(),
        socket_path: config.socket_path().to_owned(),
        log_path: log_path.clone(),
        launch_origin: options.launch_origin,
        env_overrides: options.env_overrides.clone(),
        startup_timeout: options.startup_timeout,
    };
    let mut spawned = SpawnedDaemon::spawn(&spec).await.map_err(spawn_error)?;

    let mut deadline = time::Instant::now() + options.startup_timeout;
    let mut exited = None;
    loop {
        if exited.is_none()
            && let Some(status) = spawned.poll_exit().map_err(spawn_error)?
        {
            exited = Some(status);
            deadline = deadline.min(time::Instant::now() + WINNER_GRACE);
        }
        if time::Instant::now() >= deadline {
            break;
        }
        match time::timeout_at(deadline, DaemonClient::connect(config)).await {
            Ok(Err(e)) if unavailable(&e) => {
                time::sleep_until(deadline.min(time::Instant::now() + STARTUP_POLL)).await
            }
            Ok(result) => {
                spawned.finish().await;
                return result;
            }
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
    let message = spawned.take_stderr().and_then(read_launch_stderr);
    spawned.finish().await;
    if let Some(message) = message {
        detail.push_str(": ");
        detail.push_str(&message);
    }
    Err(failed(code, detail))
}

fn launch_stderr() -> Option<(File, File)> {
    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);
    let dir = env::temp_dir();
    let pid = std::process::id();
    for _ in 0..TEMP_CREATE_ATTEMPTS {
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
