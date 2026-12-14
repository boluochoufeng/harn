//! Daemon path resolution and Unix directory permission setup.

use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::error::DaemonError;

/// Environment variable overriding the default `~/.harn` data directory.
pub const ENV_HARN_HOME: &str = "HARN_HOME";

/// Environment variable overriding the default `<data_dir>/run/harnd.sock` socket path.
pub const ENV_HARN_SOCKET: &str = "HARN_SOCKET";

/// Environment variable enabling the optional loopback-only WebSocket JSON-RPC listener.
pub const ENV_HARN_WS_LISTEN: &str = "HARN_WS_LISTEN";

const DEFAULT_HOME_DIR_NAME: &str = ".harn";
const DEFAULT_DB_FILENAME: &str = "state.db";
const DEFAULT_RUN_DIR_NAME: &str = "run";
const DEFAULT_SOCKET_FILENAME: &str = "harnd.sock";
const DEFAULT_WORKTREES_DIR_NAME: &str = "worktrees";

/// Resolved filesystem paths and optional loopback listener settings used by [`crate::DaemonServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonConfig {
    data_dir: PathBuf,
    db_path: PathBuf,
    socket_path: PathBuf,
    ws_listen: Option<SocketAddr>,
}

impl DaemonConfig {
    /// Builds a configuration anchored at `data_dir`, using `<data_dir>/state.db` and
    /// `<data_dir>/run/harnd.sock`, with the optional WebSocket bridge disabled.
    #[must_use]
    pub fn from_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        let db_path = data_dir.join(DEFAULT_DB_FILENAME);
        let socket_path = data_dir
            .join(DEFAULT_RUN_DIR_NAME)
            .join(DEFAULT_SOCKET_FILENAME);
        Self {
            data_dir,
            db_path,
            socket_path,
            ws_listen: None,
        }
    }

    /// Overrides the Unix socket path while keeping `data_dir` and `db_path`.
    ///
    /// Custom socket paths should be placed inside a private (`0700`) directory so other local
    /// users cannot traverse to the socket path.
    #[must_use]
    pub fn with_socket_path(mut self, socket_path: impl Into<PathBuf>) -> Self {
        self.socket_path = socket_path.into();
        self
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

    /// Resolves daemon paths and optional WebSocket listener settings from CLI overrides,
    /// environment variables (`HARN_HOME`, `HARN_SOCKET`, `HARN_WS_LISTEN`), and `$HOME/.harn`.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::MissingHomeDir`] if no data directory override is provided and
    /// neither `HARN_HOME` nor `HOME` is set, [`DaemonError::InvalidWsListenAddr`] if the
    /// WebSocket address cannot be parsed, or [`DaemonError::NonLoopbackWsListenAddr`] if it does
    /// not resolve to a loopback IP address.
    pub fn resolve(
        data_dir_override: Option<PathBuf>,
        socket_override: Option<PathBuf>,
        ws_listen_override: Option<String>,
    ) -> Result<Self, DaemonError> {
        Self::resolve_with_env(
            data_dir_override,
            socket_override,
            ws_listen_override,
            |key| std::env::var_os(key),
        )
    }

    fn resolve_with_env(
        data_dir_override: Option<PathBuf>,
        socket_override: Option<PathBuf>,
        ws_listen_override: Option<String>,
        get_env: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, DaemonError> {
        let data_dir = if let Some(dir) = data_dir_override {
            dir
        } else if let Some(harn_home) = non_empty_env(&get_env, ENV_HARN_HOME) {
            PathBuf::from(harn_home)
        } else if let Some(home) = non_empty_env(&get_env, "HOME") {
            PathBuf::from(home).join(DEFAULT_HOME_DIR_NAME)
        } else {
            return Err(DaemonError::MissingHomeDir);
        };

        let mut config = Self::from_data_dir(data_dir);
        if let Some(socket_path) = socket_override {
            config.socket_path = socket_path;
        } else if let Some(env_socket) = non_empty_env(&get_env, ENV_HARN_SOCKET) {
            config.socket_path = PathBuf::from(env_socket);
        }

        if let Some(raw_ws) = ws_listen_override {
            let addr = parse_loopback_ws_addr(&raw_ws)?;
            config.ws_listen = Some(addr);
        } else if let Some(env_ws) = non_empty_env(&get_env, ENV_HARN_WS_LISTEN) {
            let raw_ws = env_ws
                .into_string()
                .map_err(|raw| DaemonError::InvalidWsListenAddr {
                    value: raw.to_string_lossy().into_owned(),
                    reason: "environment variable is not valid UTF-8".to_owned(),
                })?;
            let addr = parse_loopback_ws_addr(&raw_ws)?;
            config.ws_listen = Some(addr);
        }

        Ok(config)
    }

    /// Returns the daemon data directory (default `~/.harn`).
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Returns the embedded Turso database file path (`<data_dir>/state.db`).
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Returns the Unix domain socket path (default `<data_dir>/run/harnd.sock`).
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the optional loopback WebSocket JSON-RPC bind address, if enabled.
    #[must_use]
    pub const fn ws_listen(&self) -> Option<SocketAddr> {
        self.ws_listen
    }

    /// Returns the directory holding per-account isolated credential homes (`<data_dir>/accounts`).
    #[must_use]
    pub fn accounts_dir(&self) -> PathBuf {
        self.data_dir.join(harn_ledger::ACCOUNTS_DIR_NAME)
    }

    /// Returns the directory holding daemon-managed linked Git worktrees (`<data_dir>/worktrees`).
    #[must_use]
    pub fn worktrees_dir(&self) -> PathBuf {
        self.data_dir.join(DEFAULT_WORKTREES_DIR_NAME)
    }
}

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

fn non_empty_env(get_env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<OsString> {
    get_env(key).filter(|val| !val.is_empty())
}

/// Ensures `data_dir` and the socket parent directory exist with mode `0o700` on Unix.
///
/// Newly created directories inherit mode `0o700` from `DirBuilder`. Explicit `chmod 0700`
/// hardening is applied only to `data_dir` and socket parent directories whose canonicalized path
/// lies within canonicalized `data_dir`, leaving external shared directories (such as `/tmp`,
/// `<data_dir>/../shared`, or `<data_dir>/missing/../../shared`) untouched.
pub(crate) fn prepare_daemon_dirs(config: &DaemonConfig) -> Result<(), DaemonError> {
    create_private_dir(config.data_dir())?;
    #[cfg(unix)]
    harden_dir_permissions(config.data_dir())?;

    if let Some(socket_parent) = config.socket_path().parent()
        && !socket_parent.as_os_str().is_empty()
    {
        create_private_dir(socket_parent)?;

        #[cfg(unix)]
        if is_within_canonical_dir(socket_parent, config.data_dir())? {
            harden_dir_permissions(socket_parent)?;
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
            "canonicalize socket parent directory",
            Some(candidate.to_path_buf()),
            err,
        )
    })?;
    Ok(canon_candidate.starts_with(&canon_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_default_paths_from_home() {
        let cfg = DaemonConfig::resolve_with_env(None, None, None, |key| match key {
            "HOME" => Some(OsString::from("/home/tester")),
            _ => None,
        })
        .unwrap();

        assert_eq!(cfg.data_dir(), Path::new("/home/tester/.harn"));
        assert_eq!(cfg.db_path(), Path::new("/home/tester/.harn/state.db"));
        assert_eq!(
            cfg.socket_path(),
            Path::new("/home/tester/.harn/run/harnd.sock")
        );
        assert_eq!(cfg.ws_listen(), None);
    }

    #[test]
    fn env_and_cli_overrides_follow_precedence() {
        let cfg =
            DaemonConfig::resolve_with_env(Some(PathBuf::from("/cli/data")), None, None, |key| {
                match key {
                    "HOME" => Some(OsString::from("/home/tester")),
                    ENV_HARN_HOME => Some(OsString::from("/env/harn")),
                    ENV_HARN_SOCKET => Some(OsString::from("/env/custom.sock")),
                    ENV_HARN_WS_LISTEN => Some(OsString::from("127.0.0.1:4869")),
                    _ => None,
                }
            })
            .unwrap();

        assert_eq!(cfg.data_dir(), Path::new("/cli/data"));
        assert_eq!(cfg.db_path(), Path::new("/cli/data/state.db"));
        assert_eq!(cfg.socket_path(), Path::new("/env/custom.sock"));
        assert_eq!(cfg.ws_listen(), Some("127.0.0.1:4869".parse().unwrap()));

        let cfg_cli_overrides = DaemonConfig::resolve_with_env(
            None,
            Some(PathBuf::from("/cli/override.sock")),
            Some("[::1]:4870".to_owned()),
            |key| match key {
                ENV_HARN_HOME => Some(OsString::from("/env/harn")),
                ENV_HARN_SOCKET => Some(OsString::from("/env/custom.sock")),
                ENV_HARN_WS_LISTEN => Some(OsString::from("127.0.0.1:4869")),
                _ => None,
            },
        )
        .unwrap();

        assert_eq!(cfg_cli_overrides.data_dir(), Path::new("/env/harn"));
        assert_eq!(
            cfg_cli_overrides.socket_path(),
            Path::new("/cli/override.sock")
        );
        assert_eq!(
            cfg_cli_overrides.ws_listen(),
            Some("[::1]:4870".parse().unwrap())
        );
    }

    #[test]
    fn empty_env_vars_fall_back_and_missing_home_errors() {
        let err = DaemonConfig::resolve_with_env(None, None, None, |key| match key {
            ENV_HARN_HOME | "HOME" => Some(OsString::new()),
            _ => None,
        })
        .unwrap_err();

        assert!(matches!(err, DaemonError::MissingHomeDir));
    }

    #[test]
    fn rejects_non_loopback_and_malformed_ws_listen_addresses() {
        for bad in ["0.0.0.0:4869", "[::]:4869", "192.168.1.5:4869"] {
            let err = DaemonConfig::resolve_with_env(
                Some(PathBuf::from("/tmp/h")),
                None,
                Some(bad.to_owned()),
                |_| None,
            )
            .unwrap_err();
            assert!(
                matches!(err, DaemonError::NonLoopbackWsListenAddr { .. }),
                "expected NonLoopbackWsListenAddr for {bad}, got {err:?}"
            );
        }

        let err = DaemonConfig::from_data_dir("/tmp/h")
            .with_ws_listen("0.0.0.0:4869".parse().unwrap())
            .unwrap_err();
        assert!(matches!(err, DaemonError::NonLoopbackWsListenAddr { .. }));

        let bad_syntax = DaemonConfig::resolve_with_env(
            Some(PathBuf::from("/tmp/h")),
            None,
            Some("localhost:4869".to_owned()),
            |_| None,
        )
        .unwrap_err();
        assert!(matches!(
            bad_syntax,
            DaemonError::InvalidWsListenAddr { .. }
        ));
    }
}
