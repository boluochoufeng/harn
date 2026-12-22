//! Socket path resolution and connection timeout configuration for [`crate::DaemonClient`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_protocol::ClientKind;

use crate::error::{ClientError, SocketPathError};

/// Environment variable overriding the default `harnd` Unix socket path.
pub const ENV_HARN_SOCKET: &str = "HARN_SOCKET";

/// Environment variable overriding the default `~/.harn` data directory.
pub const ENV_HARN_HOME: &str = "HARN_HOME";

/// Default total timeout covering Unix socket connect and the `system.hello` handshake.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default timeout for fast local control-plane RPCs, matching the CLI client budget.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// Allows time for VCS, driver operations, and subscription replay before acknowledgment.
pub const DEFAULT_EXTENDED_RPC_TIMEOUT: Duration = Duration::from_secs(60);

const DEFAULT_HOME_DIR_NAME: &str = ".harn";
const DEFAULT_RUN_DIR_NAME: &str = "run";
const DEFAULT_SOCKET_FILENAME: &str = "harnd.sock";

/// Resolves the `harnd` Unix socket path from an optional override and process environment.
///
/// Precedence is `socket_override`, `HARN_SOCKET`, `$HARN_HOME/run/harnd.sock`, and
/// `$HOME/.harn/run/harnd.sock`. Empty environment variables are treated as unset.
///
/// # Errors
///
/// Returns [`SocketPathError::EmptyOverride`] if `socket_override` is explicitly empty, or
/// [`SocketPathError::Unresolved`] if neither `HARN_SOCKET`, `HARN_HOME`, nor `HOME` provides a
/// non-empty value.
pub fn resolve_socket_path(socket_override: Option<&Path>) -> Result<PathBuf, SocketPathError> {
    resolve_socket_path_with_env(socket_override, |key| std::env::var_os(key))
}

/// Resolves the `harnd` Unix socket path using a caller-supplied environment lookup function.
///
/// Precedence is `socket_override`, `HARN_SOCKET`, `$HARN_HOME/run/harnd.sock`, and
/// `$HOME/.harn/run/harnd.sock`. Empty environment variables are treated as unset.
///
/// # Errors
///
/// Returns [`SocketPathError::EmptyOverride`] if `socket_override` is explicitly empty, or
/// [`SocketPathError::Unresolved`] if no source provides a usable socket path.
pub fn resolve_socket_path_with_env<F>(
    socket_override: Option<&Path>,
    mut get_env: F,
) -> Result<PathBuf, SocketPathError>
where
    F: FnMut(&str) -> Option<OsString>,
{
    if let Some(socket) = socket_override {
        if socket.as_os_str().is_empty() {
            return Err(SocketPathError::EmptyOverride);
        }
        return Ok(socket.to_path_buf());
    }

    if let Some(env_socket) = non_empty_env(&mut get_env, ENV_HARN_SOCKET) {
        return Ok(PathBuf::from(env_socket));
    }

    let harn_home = if let Some(dir) = non_empty_env(&mut get_env, ENV_HARN_HOME) {
        PathBuf::from(dir)
    } else if let Some(home) = non_empty_env(&mut get_env, "HOME") {
        PathBuf::from(home).join(DEFAULT_HOME_DIR_NAME)
    } else {
        return Err(SocketPathError::Unresolved);
    };

    Ok(harn_home
        .join(DEFAULT_RUN_DIR_NAME)
        .join(DEFAULT_SOCKET_FILENAME))
}

fn non_empty_env(
    get_env: &mut impl FnMut(&str) -> Option<OsString>,
    key: &str,
) -> Option<OsString> {
    get_env(key).filter(|value| !value.is_empty())
}

/// Connection parameters for establishing a [`crate::DaemonClient`] session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConfig {
    socket_path: PathBuf,
    client_kind: ClientKind,
    connect_timeout: Duration,
    rpc_timeout: Duration,
    extended_rpc_timeout: Duration,
}

impl ClientConfig {
    /// Creates a configuration targeting `socket_path` with default timeouts.
    #[must_use]
    pub fn new(socket_path: impl Into<PathBuf>, client_kind: ClientKind) -> Self {
        Self {
            socket_path: socket_path.into(),
            client_kind,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            extended_rpc_timeout: DEFAULT_EXTENDED_RPC_TIMEOUT,
        }
    }

    /// Resolves the socket path via [`resolve_socket_path`] and constructs a configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::SocketPath`] if the socket path cannot be resolved or the explicit
    /// override is empty.
    pub fn resolve(
        socket_override: Option<&Path>,
        client_kind: ClientKind,
    ) -> Result<Self, ClientError> {
        let socket_path = resolve_socket_path(socket_override)?;
        Ok(Self::new(socket_path, client_kind))
    }

    /// Sets the combined timeout for Unix socket connect and the `system.hello` handshake.
    ///
    /// If the duration overflows the monotonic clock's representable range, connection and
    /// handshake proceed without a deadline (matching `tokio::time::timeout`).
    #[must_use]
    pub const fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Sets the per-request timeout for standard control-plane calls.
    ///
    /// If the duration overflows the monotonic clock's representable range, the request proceeds
    /// without a deadline (matching `tokio::time::timeout`).
    #[must_use]
    pub const fn with_rpc_timeout(mut self, timeout: Duration) -> Self {
        self.rpc_timeout = timeout;
        self
    }

    /// Sets the budget for VCS, driver, and subscription setup calls, excluding stream idle time.
    #[must_use]
    pub const fn with_extended_rpc_timeout(mut self, timeout: Duration) -> Self {
        self.extended_rpc_timeout = timeout;
        self
    }

    /// Returns the budget for extended operations including subscription setup.
    #[must_use]
    pub const fn extended_rpc_timeout(&self) -> Duration {
        self.extended_rpc_timeout
    }

    /// Returns the configured `harnd` Unix socket path.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the client identity announced during `system.hello`.
    #[must_use]
    pub const fn client_kind(&self) -> ClientKind {
        self.client_kind
    }

    /// Returns the combined timeout for connect and `system.hello`.
    #[must_use]
    pub const fn connect_timeout(&self) -> Duration {
        self.connect_timeout
    }

    /// Returns the per-request timeout for standard control-plane calls.
    #[must_use]
    pub const fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_socket_path_precedence_and_fallthrough() {
        let from_home = resolve_socket_path_with_env(None, |key| match key {
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        })
        .unwrap();
        assert_eq!(from_home, PathBuf::from("/home/alice/.harn/run/harnd.sock"));

        let from_harn_home = resolve_socket_path_with_env(None, |key| match key {
            "HOME" => Some(OsString::from("/home/alice")),
            ENV_HARN_HOME => Some(OsString::from("/var/harn")),
            ENV_HARN_SOCKET => Some(OsString::new()),
            _ => None,
        })
        .unwrap();
        assert_eq!(from_harn_home, PathBuf::from("/var/harn/run/harnd.sock"));

        let from_home_after_empty = resolve_socket_path_with_env(None, |key| match key {
            "HOME" => Some(OsString::from("/home/alice")),
            ENV_HARN_HOME => Some(OsString::new()),
            ENV_HARN_SOCKET => Some(OsString::new()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            from_home_after_empty,
            PathBuf::from("/home/alice/.harn/run/harnd.sock")
        );

        let from_env_socket = resolve_socket_path_with_env(None, |key| match key {
            ENV_HARN_HOME => Some(OsString::from("/var/harn")),
            ENV_HARN_SOCKET => Some(OsString::from("/run/custom.sock")),
            _ => None,
        })
        .unwrap();
        assert_eq!(from_env_socket, PathBuf::from("/run/custom.sock"));

        let from_override =
            resolve_socket_path_with_env(Some(Path::new("/override.sock")), |key| match key {
                ENV_HARN_SOCKET => Some(OsString::from("/run/custom.sock")),
                _ => None,
            })
            .unwrap();
        assert_eq!(from_override, PathBuf::from("/override.sock"));
    }

    #[test]
    fn rejects_empty_override_and_missing_env() {
        let empty = resolve_socket_path_with_env(Some(Path::new("")), |key| match key {
            ENV_HARN_SOCKET => Some(OsString::from("/run/custom.sock")),
            _ => None,
        });
        assert_eq!(empty, Err(SocketPathError::EmptyOverride));

        let unresolved = resolve_socket_path_with_env(None, |_| None);
        assert_eq!(unresolved, Err(SocketPathError::Unresolved));
    }

    #[test]
    fn client_config_applies_defaults_and_overrides() {
        let cfg = ClientConfig::new("/tmp/harnd.sock", ClientKind::Desktop);
        assert_eq!(cfg.socket_path(), Path::new("/tmp/harnd.sock"));
        assert_eq!(cfg.client_kind(), ClientKind::Desktop);
        assert_eq!(cfg.connect_timeout(), DEFAULT_CONNECT_TIMEOUT);
        assert_eq!(cfg.rpc_timeout(), DEFAULT_RPC_TIMEOUT);

        assert_eq!(cfg.extended_rpc_timeout(), Duration::from_secs(60));
        let custom = cfg
            .with_extended_rpc_timeout(Duration::from_secs(30))
            .with_connect_timeout(Duration::from_secs(3))
            .with_rpc_timeout(Duration::from_secs(7));
        assert_eq!(custom.extended_rpc_timeout(), Duration::from_secs(30));
        assert_eq!(custom.connect_timeout(), Duration::from_secs(3));
        assert_eq!(custom.rpc_timeout(), Duration::from_secs(7));
    }
}
