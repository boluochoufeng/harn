//! Shared filesystem layout and daemon endpoint resolution.

mod executable;
pub use executable::{
    DaemonBinaryError, ENV_HARN_DAEMON_BIN, resolve_daemon_executable,
    resolve_daemon_executable_with_env,
};
use std::env;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Overrides the default data directory under the user's home.
pub const ENV_HARN_HOME: &str = "HARN_HOME";
/// Selects an explicit daemon socket independently of the data directory.
pub const ENV_HARN_SOCKET: &str = "HARN_SOCKET";
/// Reserves the trailing NUL in sockaddr_un.sun_path, leaving 103 bytes on macOS/BSD or 107 on Linux.
pub const MAX_SOCKET_PATH_BYTES: usize = if cfg!(target_os = "linux") { 107 } else { 103 };

/// Reports why a daemon location could not be resolved.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PathResolutionError {
    /// The explicit socket argument was empty.
    #[error("daemon socket path override must not be empty")]
    EmptySocketOverride,
    /// The explicit data directory argument was empty.
    #[error("daemon data directory override must not be empty")]
    EmptyDataDirOverride,
    /// No home directory was available to derive the default layout.
    #[error("cannot resolve harnd data directory without HARN_HOME or HOME")]
    MissingHomeDir,
    /// The process working directory could not be read.
    #[error("cannot resolve current directory: {0}")]
    CurrentDir(#[source] io::Error),
    /// The resolved pathname exceeds the Unix socket address capacity.
    #[error("daemon socket path is {byte_len} bytes (maximum {max_bytes}): {}", path.display())]
    SocketPathTooLong {
        /// Identifies the rejected endpoint.
        path: PathBuf,
        /// Counts pathname bytes excluding the terminating NUL.
        byte_len: usize,
        /// Reports the usable capacity of the host socket address.
        max_bytes: usize,
    },
}

/// Anchors the daemon layout at a non-empty data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnHome {
    data_dir: PathBuf,
    // A home-backed client target borrows its endpoint without allocating.
    socket_path: PathBuf,
}

impl HarnHome {
    /// Defines a layout without accessing the filesystem.
    ///
    /// # Errors
    ///
    /// Returns [`PathResolutionError::EmptyDataDirOverride`] for an empty path.
    pub fn try_new(data_dir: impl Into<PathBuf>) -> Result<Self, PathResolutionError> {
        let data_dir = data_dir.into();
        if data_dir.as_os_str().is_empty() {
            return Err(PathResolutionError::EmptyDataDirOverride);
        }
        let socket_path = data_dir.join("run/harnd.sock");
        Ok(Self {
            data_dir,
            socket_path,
        })
    }

    /// Returns the root of daemon-owned state.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Locates the persistent Turso database.
    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("state.db")
    }

    /// Locates transient daemon endpoints.
    #[must_use]
    pub fn run_dir(&self) -> PathBuf {
        self.data_dir.join("run")
    }

    /// Locates the default Unix endpoint before any socket override.
    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        self.socket_path.clone()
    }

    /// Locates the default diagnostic directory.
    #[must_use]
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// Locates the default active diagnostic file.
    #[must_use]
    pub fn log_file_path(&self) -> PathBuf {
        self.logs_dir().join("harnd.log")
    }

    /// Locates isolated provider credential homes.
    #[must_use]
    pub fn accounts_dir(&self) -> PathBuf {
        self.data_dir.join("accounts")
    }

    /// Locates daemon-managed Git worktrees.
    #[must_use]
    pub fn worktrees_dir(&self) -> PathBuf {
        self.data_dir.join("worktrees")
    }

    /// Locates the lifetime lock protecting persistent state.
    #[must_use]
    pub fn data_dir_lock_path(&self) -> PathBuf {
        self.data_dir.join("harnd.lock")
    }
}

/// Preserves whether a client selected a home or just a socket.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DaemonTarget {
    /// Uses the default socket of a known data directory.
    Home(HarnHome),
    /// Connects to a socket without assuming ownership of any home.
    ExplicitSocket(PathBuf),
}

impl DaemonTarget {
    /// Returns the endpoint selected for connection.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        match self {
            Self::Home(home) => &home.socket_path,
            Self::ExplicitSocket(path) => path,
        }
    }

    /// Returns the known home only for implicit socket selection.
    #[must_use]
    pub fn home(&self) -> Option<&HarnHome> {
        match self {
            Self::Home(home) => Some(home),
            Self::ExplicitSocket(_) => None,
        }
    }
}

/// Pairs a daemon's persistent state with its independently selected endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonPaths {
    home: HarnHome,
    socket_path: PathBuf,
}

impl DaemonPaths {
    /// Returns the layout used for persistent state.
    #[must_use]
    pub fn home(&self) -> &HarnHome {
        &self.home
    }

    /// Returns the validated endpoint to bind.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

/// Checks the pathname against the host Unix socket capacity.
///
/// # Errors
///
/// Returns [`PathResolutionError::SocketPathTooLong`] when the pathname cannot fit.
pub fn validate_socket_path_len(path: &Path) -> Result<(), PathResolutionError> {
    let byte_len = path.as_os_str().len();
    if byte_len > MAX_SOCKET_PATH_BYTES {
        return Err(PathResolutionError::SocketPathTooLong {
            path: path.to_owned(),
            byte_len,
            max_bytes: MAX_SOCKET_PATH_BYTES,
        });
    }
    Ok(())
}

fn resolve_home(
    data_dir: Option<&Path>,
    cwd: &Path,
    get_env: &mut impl FnMut(&str) -> Option<OsString>,
) -> Result<HarnHome, PathResolutionError> {
    let dir = match data_dir {
        Some(path) if path.as_os_str().is_empty() => {
            return Err(PathResolutionError::EmptyDataDirOverride);
        }
        Some(path) => cwd.join(path),
        None => match get_env(ENV_HARN_HOME).filter(|v| !v.is_empty()) {
            Some(path) => cwd.join(path),
            None => cwd
                .join(
                    get_env("HOME")
                        .filter(|v| !v.is_empty())
                        .ok_or(PathResolutionError::MissingHomeDir)?,
                )
                .join(".harn"),
        },
    };
    HarnHome::try_new(dir)
}

fn explicit_socket(
    socket: Option<&Path>,
    cwd: &Path,
    get_env: &mut impl FnMut(&str) -> Option<OsString>,
) -> Result<Option<PathBuf>, PathResolutionError> {
    match socket {
        Some(path) if path.as_os_str().is_empty() => Err(PathResolutionError::EmptySocketOverride),
        Some(path) => Ok(Some(cwd.join(path))),
        None => Ok(get_env(ENV_HARN_SOCKET)
            .filter(|v| !v.is_empty())
            .map(|path| cwd.join(path))),
    }
}

/// Resolves the client endpoint using the process environment and working directory.
///
/// # Errors
///
/// Reports an inaccessible working directory or errors from [`resolve_client_target_with_env`].
pub fn resolve_client_target(
    socket_override: Option<&Path>,
) -> Result<DaemonTarget, PathResolutionError> {
    resolve_client_target_with_env(
        socket_override,
        &env::current_dir().map_err(PathResolutionError::CurrentDir)?,
        |key| env::var_os(key),
    )
}

/// Selects an explicit socket from the argument or HARN_SOCKET before consulting HARN_HOME or HOME.
///
/// # Errors
///
/// Reports an empty override, missing required home, or oversized endpoint.
pub fn resolve_client_target_with_env(
    socket_override: Option<&Path>,
    cwd: &Path,
    mut get_env: impl FnMut(&str) -> Option<OsString>,
) -> Result<DaemonTarget, PathResolutionError> {
    let target = match explicit_socket(socket_override, cwd, &mut get_env)? {
        Some(socket) => DaemonTarget::ExplicitSocket(socket),
        None => DaemonTarget::Home(resolve_home(None, cwd, &mut get_env)?),
    };
    validate_socket_path_len(target.socket_path())?;
    Ok(target)
}

/// Resolves daemon paths using the process environment and working directory.
///
/// # Errors
///
/// Reports an inaccessible working directory or errors from [`resolve_daemon_paths_with_env`].
pub fn resolve_daemon_paths(
    data_dir_override: Option<&Path>,
    socket_override: Option<&Path>,
) -> Result<DaemonPaths, PathResolutionError> {
    resolve_daemon_paths_with_env(
        data_dir_override,
        socket_override,
        &env::current_dir().map_err(PathResolutionError::CurrentDir)?,
        |key| env::var_os(key),
    )
}

/// Resolves home and socket independently, preferring arguments over nonempty environment values.
///
/// # Errors
///
/// Reports an empty override, missing home, or oversized selected endpoint.
pub fn resolve_daemon_paths_with_env(
    data_dir_override: Option<&Path>,
    socket_override: Option<&Path>,
    cwd: &Path,
    mut get_env: impl FnMut(&str) -> Option<OsString>,
) -> Result<DaemonPaths, PathResolutionError> {
    let home = resolve_home(data_dir_override, cwd, &mut get_env)?;
    let socket_path =
        explicit_socket(socket_override, cwd, &mut get_env)?.unwrap_or_else(|| home.socket_path());
    validate_socket_path_len(&socket_path)?;
    Ok(DaemonPaths { home, socket_path })
}

#[cfg(test)]
mod tests;
