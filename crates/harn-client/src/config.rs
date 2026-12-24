//! Socket path resolution and connection timeout configuration for [`crate::DaemonClient`].

use std::path::Path;
use std::time::Duration;

use harn_paths::{DaemonTarget, resolve_client_target};
use harn_protocol::ClientKind;

use crate::error::ClientError;

/// Default total timeout covering Unix socket connect and the `system.hello` handshake.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default timeout for fast local control-plane RPCs, matching the CLI client budget.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// Allows time for VCS, driver operations, and subscription replay before acknowledgment.
pub const DEFAULT_EXTENDED_RPC_TIMEOUT: Duration = Duration::from_secs(60);

/// Connection parameters for establishing a [`crate::DaemonClient`] session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConfig {
    target: DaemonTarget,
    client_kind: ClientKind,
    connect_timeout: Duration,
    rpc_timeout: Duration,
    extended_rpc_timeout: Duration,
}

impl ClientConfig {
    /// Resolves a daemon target and applies the default timeout budgets.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::SocketPath`] if the endpoint cannot be resolved.
    pub fn resolve(
        socket_override: Option<&Path>,
        client_kind: ClientKind,
    ) -> Result<Self, ClientError> {
        Self::from_target(resolve_client_target(socket_override)?, client_kind)
    }

    /// Builds a session configuration from a known target without reading the environment.
    ///
    /// # Errors
    ///
    /// Rejects endpoint paths exceeding the Unix socket limit.
    pub fn from_target(target: DaemonTarget, client_kind: ClientKind) -> Result<Self, ClientError> {
        harn_paths::validate_socket_path_len(target.socket_path())?;
        Ok(Self {
            target,
            client_kind,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            extended_rpc_timeout: DEFAULT_EXTENDED_RPC_TIMEOUT,
        })
    }

    /// Returns the endpoint and its selection provenance.
    #[must_use]
    pub fn target(&self) -> &DaemonTarget {
        &self.target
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
        self.target.socket_path()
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
    fn supplied_targets_obey_the_unix_socket_limit() {
        let path = std::path::PathBuf::from("x".repeat(harn_paths::MAX_SOCKET_PATH_BYTES + 1));
        for target in [
            DaemonTarget::Home(harn_paths::HarnHome::try_new(&path).unwrap()),
            DaemonTarget::ExplicitSocket(path),
        ] {
            assert!(matches!(
                ClientConfig::from_target(target, ClientKind::Desktop),
                Err(ClientError::SocketPath(
                    harn_paths::PathResolutionError::SocketPathTooLong { .. }
                ))
            ));
        }
    }

    #[test]
    fn client_config_applies_defaults_and_overrides() {
        let cfg =
            ClientConfig::resolve(Some(Path::new("/tmp/harnd.sock")), ClientKind::Desktop).unwrap();
        assert!(cfg.target().home().is_none());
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
