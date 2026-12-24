//! Resolves the daemon binary without bypassing a broken explicit or bundled installation.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

/// Overrides the packaged daemon executable for local launches.
pub const ENV_HARN_DAEMON_BIN: &str = "HARN_DAEMON_BIN";

/// Explains why no trusted daemon executable was selected.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DaemonBinaryError {
    /// Identifies an invalid user-specified binary.
    #[error("HARN_DAEMON_BIN must name an executable regular file, got {0:?}")]
    InvalidOverride(PathBuf),
    /// Identifies a broken bundled installation.
    #[error("packaged harnd is not an executable regular file: {0}")]
    InvalidSibling(PathBuf),
    /// Reports failure to locate the calling program.
    #[error("cannot determine current executable: {0}")]
    CurrentExe(#[source] io::Error),
    /// Reports exhaustion of the package and absolute search paths.
    #[error("harnd not found beside this executable or on PATH (set HARN_DAEMON_BIN)")]
    NotFound,
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Selects the configured, bundled, or installed harnd in precedence order.
///
/// # Errors
///
/// Reports a broken override, broken package, or missing executable.
pub fn resolve_daemon_executable() -> Result<PathBuf, DaemonBinaryError> {
    resolve_daemon_executable_with_env(env::current_exe, |key| env::var_os(key))
}

/// Resolves harnd using the supplied program location and launch environment.
///
/// # Errors
///
/// Rejects invalid overrides and packaged binaries before searching absolute PATH entries.
pub fn resolve_daemon_executable_with_env(
    current_exe: impl FnOnce() -> io::Result<PathBuf>,
    mut get_env: impl FnMut(&str) -> Option<OsString>,
) -> Result<PathBuf, DaemonBinaryError> {
    if let Some(value) = get_env(ENV_HARN_DAEMON_BIN) {
        let path = PathBuf::from(value);
        if !executable(&path) || path.to_str().is_some_and(|v| v.trim().is_empty()) {
            return Err(DaemonBinaryError::InvalidOverride(path));
        }
        // Even a bare override must execute the file we checked, bypassing execvp search.
        return std::path::absolute(&path).map_err(|_| DaemonBinaryError::InvalidOverride(path));
    }
    let sibling = current_exe()
        .map_err(DaemonBinaryError::CurrentExe)?
        .with_file_name("harnd");
    match sibling.symlink_metadata() {
        Ok(_) if executable(&sibling) => return Ok(sibling),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(DaemonBinaryError::InvalidSibling(sibling)),
    }
    env::split_paths(&get_env("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("harnd"))
        .find(|candidate| executable(candidate))
        .ok_or(DaemonBinaryError::NotFound)
}
