//! Daemon path resolution and Unix directory permission setup.

use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use harn_paths::{DaemonPaths, HarnHome, PathResolutionError, resolve_daemon_paths_with_env};
use harn_protocol::LaunchOrigin;

use crate::error::DaemonError;

/// Environment variable enabling the optional loopback-only WebSocket JSON-RPC listener.
pub const ENV_HARN_WS_LISTEN: &str = "HARN_WS_LISTEN";

/// Collects explicit startup settings before environment resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonOptions {
    /// Overrides the persistent state directory.
    pub data_dir: Option<PathBuf>,
    /// Overrides the Unix listener independently of the state directory.
    pub socket: Option<PathBuf>,
    /// Overrides the loopback address supplied through HARN_WS_LISTEN.
    pub ws_listen: Option<String>,
    /// Identifies the application requesting startup.
    pub launch_origin: LaunchOrigin,
    /// Enables rolling diagnostics at the supplied location.
    pub log_file: Option<PathBuf>,
}

/// Holds resolved startup settings for [`crate::DaemonServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonConfig {
    paths: DaemonPaths,
    ws_listen: Option<SocketAddr>,
    launch_origin: LaunchOrigin,
    log_file: Option<PathBuf>,
}

impl DaemonConfig {
    /// Uses the specified home and default socket without consulting environment variables.
    ///
    /// # Errors
    ///
    /// Reports an empty directory, inaccessible working directory, or oversized socket path.
    pub fn from_data_dir(data_dir: impl Into<PathBuf>) -> Result<Self, DaemonError> {
        Self::resolve_with_env(
            DaemonOptions {
                data_dir: Some(data_dir.into()),
                ..Default::default()
            },
            |_| None,
        )
    }

    /// Selects an independent Unix socket for this home.
    ///
    /// # Errors
    ///
    /// Reports an invalid endpoint or inaccessible working directory.
    pub fn with_socket_path(mut self, socket_path: impl AsRef<Path>) -> Result<Self, DaemonError> {
        self.paths =
            harn_paths::resolve_daemon_paths(Some(self.data_dir()), Some(socket_path.as_ref()))?;
        Ok(self)
    }

    /// Records which application requested this boot.
    #[must_use]
    pub fn with_launch_origin(mut self, origin: LaunchOrigin) -> Self {
        self.launch_origin = origin;
        self
    }

    /// Enables rolling diagnostics at the specified path.
    ///
    /// # Errors
    ///
    /// Reports an empty path or inaccessible working directory.
    pub fn with_log_file(mut self, path: impl AsRef<Path>) -> Result<Self, DaemonError> {
        let cwd = std::env::current_dir().map_err(PathResolutionError::CurrentDir)?;
        self.log_file = Some(resolve_log_file(&cwd, path.as_ref())?);
        Ok(self)
    }

    /// Enables the loopback-only WebSocket JSON-RPC bridge on `addr`.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::NonLoopbackWsListenAddr`] if `addr` is not a loopback IP address.
    pub fn with_ws_listen(mut self, addr: SocketAddr) -> Result<Self, DaemonError> {
        validate_loopback_ws_addr(addr)?;
        self.ws_listen = Some(addr);
        Ok(self)
    }

    /// Applies explicit startup settings before environment defaults.
    ///
    /// # Errors
    ///
    /// Reports invalid paths, malformed addresses, and non-loopback listeners.
    pub fn resolve(options: DaemonOptions) -> Result<Self, DaemonError> {
        Self::resolve_with_env(options, |key| std::env::var_os(key))
    }

    fn resolve_with_env(
        options: DaemonOptions,
        mut get_env: impl FnMut(&str) -> Option<OsString>,
    ) -> Result<Self, DaemonError> {
        let cwd = std::env::current_dir().map_err(PathResolutionError::CurrentDir)?;
        let paths = resolve_daemon_paths_with_env(
            options.data_dir.as_deref(),
            options.socket.as_deref(),
            &cwd,
            &mut get_env,
        )?;
        let ws_listen = options
            .ws_listen
            .map(OsString::from)
            .or_else(|| get_env(ENV_HARN_WS_LISTEN).filter(|raw| !raw.is_empty()))
            .map(|raw| {
                let value = raw
                    .into_string()
                    .map_err(|raw| DaemonError::InvalidWsListenAddr {
                        value: raw.to_string_lossy().into_owned(),
                        reason: "environment variable is not valid UTF-8".into(),
                    })?;
                parse_loopback_ws_addr(&value)
            })
            .transpose()?;
        let log_file = options
            .log_file
            .as_deref()
            .map(|path| resolve_log_file(&cwd, path))
            .transpose()?;
        Ok(Self {
            paths,
            ws_listen,
            launch_origin: options.launch_origin,
            log_file,
        })
    }

    /// Returns the application responsible for this boot.
    #[must_use]
    pub fn launch_origin(&self) -> LaunchOrigin {
        self.launch_origin
    }

    /// Returns the active file path when rolling diagnostics are enabled.
    #[must_use]
    pub fn log_file(&self) -> Option<&Path> {
        self.log_file.as_deref()
    }

    /// Borrows the resolved daemon layout.
    #[must_use]
    pub fn home(&self) -> &HarnHome {
        self.paths.home()
    }

    /// Returns the daemon data directory (default `~/.harn`).
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        self.home().data_dir()
    }

    /// Returns the embedded Turso database file path (`<data_dir>/state.db`).
    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.home().db_path()
    }

    /// Returns the Unix domain socket path (default `<data_dir>/run/harnd.sock`).
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.paths.socket_path()
    }

    /// Returns the optional loopback WebSocket JSON-RPC bind address, if enabled.
    #[must_use]
    pub const fn ws_listen(&self) -> Option<SocketAddr> {
        self.ws_listen
    }

    /// Returns the directory holding per-account isolated credential homes (`<data_dir>/accounts`).
    #[must_use]
    pub fn accounts_dir(&self) -> PathBuf {
        self.home().accounts_dir()
    }

    /// Returns the directory holding daemon-managed linked Git worktrees (`<data_dir>/worktrees`).
    #[must_use]
    pub fn worktrees_dir(&self) -> PathBuf {
        self.home().worktrees_dir()
    }
}

fn resolve_log_file(cwd: &Path, path: &Path) -> Result<PathBuf, DaemonError> {
    if path.to_str().is_some_and(|value| value.trim().is_empty()) {
        return Err(DaemonError::io(
            "resolve log file",
            Some(path.to_owned()),
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "blank log file path"),
        ));
    }
    Ok(cwd.join(path))
}

/// Restricts the unauthenticated WebSocket bridge to loopback.
///
/// # Errors
///
/// Returns [`DaemonError::NonLoopbackWsListenAddr`] for a non-loopback IP.
pub(crate) fn validate_loopback_ws_addr(addr: SocketAddr) -> Result<(), DaemonError> {
    if !addr.ip().is_loopback() {
        return Err(DaemonError::NonLoopbackWsListenAddr { addr });
    }
    Ok(())
}

fn parse_loopback_ws_addr(raw: &str) -> Result<SocketAddr, DaemonError> {
    let trimmed = raw.trim();
    let addr: SocketAddr = trimmed
        .parse()
        .map_err(|err| DaemonError::InvalidWsListenAddr {
            value: raw.to_owned(),
            reason: format!("expected <loopback-ip>:<port> ({err})"),
        })?;
    validate_loopback_ws_addr(addr)?;
    Ok(addr)
}

/// Ensures `data_dir` and the socket parent directory exist with mode `0o700` on Unix.
///
/// Newly created directories inherit mode `0o700` from `DirBuilder`. Explicit `chmod 0700`
/// hardening is applied only to `data_dir` and socket parent directories whose canonicalized path
/// lies within canonicalized `data_dir`, leaving external shared directories (such as `/tmp`,
/// `<data_dir>/../shared`, or `<data_dir>/missing/../../shared`) untouched.
///
/// # Errors
///
/// Reports directory creation, canonicalization, or permission failures.
pub(crate) fn prepare_daemon_dirs(config: &DaemonConfig) -> Result<(), DaemonError> {
    create_private_dir(config.data_dir())?;
    #[cfg(unix)]
    harden_dir_permissions(config.data_dir())?;

    prepare_parent(config.socket_path(), config.data_dir())
}

/// Creates a private parent and hardens existing directories only within the daemon home.
///
/// # Errors
///
/// Reports directory creation, canonicalization, or permission errors.
pub(crate) fn prepare_parent(path: &Path, data_dir: &Path) -> Result<(), DaemonError> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
        #[cfg(unix)]
        if is_within_canonical_dir(parent, data_dir)? {
            harden_dir_permissions(parent)?;
        }
    }
    Ok(())
}

/// Creates missing daemon directory components with owner-only access on Unix.
///
/// # Errors
///
/// Returns the underlying directory creation error.
pub(crate) fn create_private_dir(path: &Path) -> Result<(), DaemonError> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|err| DaemonError::io("create daemon directory", Some(path.to_path_buf()), err))
}

/// Restricts an existing daemon-owned directory to its owner.
///
/// # Errors
///
/// Returns the underlying permission update error.
#[cfg(unix)]
pub(crate) fn harden_dir_permissions(path: &Path) -> Result<(), DaemonError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|err| {
        DaemonError::io(
            "set daemon directory permissions",
            Some(path.to_path_buf()),
            err,
        )
    })
}

#[cfg(unix)]
fn is_within_canonical_dir(candidate: &Path, root: &Path) -> Result<bool, DaemonError> {
    let canon_root = fs::canonicalize(root).map_err(|err| {
        DaemonError::io(
            "canonicalize daemon data directory",
            Some(root.to_path_buf()),
            err,
        )
    })?;
    let canon_candidate = fs::canonicalize(candidate).map_err(|err| {
        DaemonError::io(
            "canonicalize daemon file parent directory",
            Some(candidate.to_path_buf()),
            err,
        )
    })?;
    Ok(canon_candidate.starts_with(&canon_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_ws(addr: Option<&str>) -> Result<DaemonConfig, DaemonError> {
        DaemonConfig::resolve_with_env(
            DaemonOptions {
                data_dir: Some("/tmp/h".into()),
                ws_listen: addr.map(str::to_owned),
                ..Default::default()
            },
            |key| (key == ENV_HARN_WS_LISTEN).then(|| "127.0.0.1:4869".into()),
        )
    }

    #[test]
    fn ws_override_precedes_environment() {
        assert_eq!(
            resolve_ws(None).unwrap().ws_listen(),
            Some("127.0.0.1:4869".parse().unwrap())
        );
        assert_eq!(
            resolve_ws(Some("[::1]:4870")).unwrap().ws_listen(),
            Some("[::1]:4870".parse().unwrap())
        );
    }

    #[test]
    fn rejects_non_loopback_and_malformed_ws_listen_addresses() {
        for bad in ["0.0.0.0:4869", "[::]:4869", "192.168.1.5:4869"] {
            assert!(matches!(
                resolve_ws(Some(bad)),
                Err(DaemonError::NonLoopbackWsListenAddr { .. })
            ));
        }
        assert!(matches!(
            resolve_ws(Some("localhost:4869")),
            Err(DaemonError::InvalidWsListenAddr { .. })
        ));
    }
}
