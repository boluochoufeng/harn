//! Per-account isolated credential home directories and driver launch specifications.
//!
//! Keeps each [`ProviderInstanceId`] in its own `0o700` directory under `<data_dir>/accounts/`
//! without ever reading or mutating host global directories such as `~/.codex`.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use harn_protocol::{DriverKind, ProviderInstanceId};

use crate::error::LedgerError;

/// Default subdirectory under Harn's data directory holding isolated account homes.
pub const ACCOUNTS_DIR_NAME: &str = "accounts";

/// Environment variable selecting Codex's isolated configuration and credential directory.
pub const ENV_CODEX_HOME: &str = "CODEX_HOME";

/// Defensive Codex `-c` override ensuring isolated accounts store tokens in files instead of
/// sharing a system keychain across accounts.
pub const CODEX_FILE_CREDENTIAL_STORE_OVERRIDE: &str = "cli_auth_credentials_store=\"file\"";

/// Maximum byte length allowed for a single `ProviderInstanceId` directory segment.
const MAX_INSTANCE_SEGMENT_BYTES: usize = 128;

/// Non-secret environment variable injected into a spawned agent subprocess for account isolation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchEnvVar {
    name: String,
    value: OsString,
}

impl LaunchEnvVar {
    /// Creates an environment variable entry.
    #[must_use]
    pub fn new(name: impl Into<String>, value: impl Into<OsString>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }

    /// Returns the environment variable name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the environment variable value.
    #[must_use]
    pub fn value(&self) -> &OsStr {
        &self.value
    }
}

/// Driver-specific environment variables and CLI arguments required to run an isolated account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedLaunchSpec {
    driver: DriverKind,
    home_dir: PathBuf,
    env_vars: Vec<LaunchEnvVar>,
    extra_args: Vec<String>,
}

impl IsolatedLaunchSpec {
    /// Builds the isolation launch descriptor for `driver` backed by `home_dir`.
    ///
    /// For [`DriverKind::Codex`], sets `CODEX_HOME=<home_dir>` and appends
    /// `-c cli_auth_credentials_store="file"`.
    /// For Antigravity, Qwen Code and Cursor Agent, scopes `HOME` and XDG directories to the isolated account.
    #[must_use]
    pub fn for_driver(driver: DriverKind, home_dir: PathBuf) -> Self {
        match driver {
            DriverKind::Codex => {
                let codex_home = home_dir.as_os_str().to_os_string();
                Self {
                    driver,
                    home_dir,
                    env_vars: vec![LaunchEnvVar::new(ENV_CODEX_HOME, codex_home)],
                    extra_args: vec![
                        "-c".to_owned(),
                        CODEX_FILE_CREDENTIAL_STORE_OVERRIDE.to_owned(),
                    ],
                }
            }
            DriverKind::Agy | DriverKind::Qwen | DriverKind::Cursor => Self {
                driver,
                env_vars: vec![
                    LaunchEnvVar::new("HOME", home_dir.as_os_str()),
                    LaunchEnvVar::new("XDG_CONFIG_HOME", home_dir.join(".config")),
                    LaunchEnvVar::new("XDG_DATA_HOME", home_dir.join(".local/share")),
                    LaunchEnvVar::new("XDG_CACHE_HOME", home_dir.join(".cache")),
                    LaunchEnvVar::new("XDG_STATE_HOME", home_dir.join(".local/state")),
                ],
                home_dir,
                extra_args: Vec::new(),
            },
            _ => Self {
                driver,
                home_dir,
                env_vars: Vec::new(),
                extra_args: Vec::new(),
            },
        }
    }

    /// Returns the target driver kind.
    #[must_use]
    pub const fn driver(&self) -> DriverKind {
        self.driver
    }

    /// Returns the isolated home directory path.
    #[must_use]
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    /// Returns child-process environment variables required for account isolation.
    #[must_use]
    pub fn env_vars(&self) -> &[LaunchEnvVar] {
        &self.env_vars
    }

    /// Returns extra CLI arguments required for account isolation.
    #[must_use]
    pub fn extra_args(&self) -> &[String] {
        &self.extra_args
    }
}

/// Manages per-account isolated home directories under a dedicated root directory.
///
/// Enforces single-segment instance IDs, rejects leaf/root symlinks and path escapes, and tightens
/// directory permissions to `0o700` on Unix. Assumes the parent Harn data directory is trusted and
/// controlled by the local user. Callers targeting case-insensitive filesystems (such as default
/// macOS APFS) should generate case-insensitive-unique [`ProviderInstanceId`] values (for example,
/// ULIDs, UUIDs, or lowercase slugs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountHomes {
    accounts_root: PathBuf,
}

impl AccountHomes {
    /// Creates an [`AccountHomes`] rooted directly at `accounts_root`.
    #[must_use]
    pub fn new(accounts_root: impl Into<PathBuf>) -> Self {
        Self {
            accounts_root: accounts_root.into(),
        }
    }

    /// Creates an [`AccountHomes`] anchored at `<data_dir>/accounts`.
    #[must_use]
    pub fn from_data_dir(data_dir: impl AsRef<Path>) -> Self {
        Self {
            accounts_root: data_dir.as_ref().join(ACCOUNTS_DIR_NAME),
        }
    }

    /// Returns the root directory containing per-account isolated home directories.
    #[must_use]
    pub fn accounts_root(&self) -> &Path {
        &self.accounts_root
    }

    /// Validates that `instance_id` is a safe single directory name without touching disk.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::InvalidInstanceId`] if `instance_id` contains path separators,
    /// traversal segments, leading dots, non-portable characters, or exceeds 128 bytes.
    pub fn validate_instance_segment(
        instance_id: &ProviderInstanceId,
    ) -> Result<&str, LedgerError> {
        let raw = instance_id.as_str();
        if raw.len() > MAX_INSTANCE_SEGMENT_BYTES {
            return Err(LedgerError::InvalidInstanceId {
                instance_id: raw.to_owned(),
                reason: "must not exceed 128 bytes",
            });
        }
        if raw == "." || raw == ".." {
            return Err(LedgerError::InvalidInstanceId {
                instance_id: raw.to_owned(),
                reason: "must not be a relative path segment",
            });
        }
        if raw.starts_with('.') {
            return Err(LedgerError::InvalidInstanceId {
                instance_id: raw.to_owned(),
                reason: "must not start with `.`",
            });
        }
        if !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(LedgerError::InvalidInstanceId {
                instance_id: raw.to_owned(),
                reason: "must contain only ASCII alphanumeric characters, `-`, `_`, or `.`",
            });
        }
        Ok(raw)
    }

    /// Resolves the isolated home directory path for `instance_id` without modifying disk.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::UnsafePath`] if `accounts_root` is empty, or
    /// [`LedgerError::InvalidInstanceId`] if `instance_id` is not a safe directory segment.
    pub fn resolve_home_dir(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> Result<PathBuf, LedgerError> {
        if self.accounts_root.as_os_str().is_empty() {
            return Err(LedgerError::UnsafePath {
                path: self.accounts_root.clone(),
                reason: "accounts root path must not be empty".to_owned(),
            });
        }
        let segment = Self::validate_instance_segment(instance_id)?;
        Ok(self.accounts_root.join(segment))
    }

    /// Ensures the isolated home directory for `instance_id` exists, is not a symlink, stays
    /// within `accounts_root`, and has mode `0o700` on Unix.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::InvalidInstanceId`] for unsafe IDs, [`LedgerError::UnsafePath`] if
    /// the root or target path is a symlink, non-directory, or escapes the canonical root, or
    /// [`LedgerError::Io`] on filesystem errors.
    pub fn ensure_home_dir(
        &self,
        instance_id: &ProviderInstanceId,
    ) -> Result<PathBuf, LedgerError> {
        let target_dir = self.resolve_home_dir(instance_id)?;
        ensure_private_directory(&self.accounts_root, true, "accounts root")?;
        ensure_private_directory(&target_dir, false, "isolated account home")?;

        let canon_root = fs::canonicalize(&self.accounts_root).map_err(|err| {
            LedgerError::io(
                "canonicalize accounts root",
                self.accounts_root.clone(),
                err,
            )
        })?;
        let canon_target = fs::canonicalize(&target_dir).map_err(|err| {
            LedgerError::io(
                "canonicalize isolated account home",
                target_dir.clone(),
                err,
            )
        })?;

        if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
            return Err(LedgerError::UnsafePath {
                path: target_dir,
                reason: "resolved isolated account directory escapes accounts root".to_owned(),
            });
        }

        Ok(target_dir)
    }

    /// Prepares the isolated home directory on disk and builds its [`IsolatedLaunchSpec`].
    ///
    /// # Errors
    ///
    /// Returns any [`LedgerError`] produced by [`Self::ensure_home_dir`].
    pub fn prepare_launch(
        &self,
        driver: DriverKind,
        instance_id: &ProviderInstanceId,
    ) -> Result<IsolatedLaunchSpec, LedgerError> {
        let home_dir = self.ensure_home_dir(instance_id)?;
        Ok(IsolatedLaunchSpec::for_driver(driver, home_dir))
    }
}

fn ensure_private_directory(
    path: &Path,
    recursive: bool,
    label: &'static str,
) -> Result<(), LedgerError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(LedgerError::UnsafePath {
                    path: path.to_path_buf(),
                    reason: format!("{label} must not be a symlink"),
                });
            }
            if !meta.is_dir() {
                return Err(LedgerError::UnsafePath {
                    path: path.to_path_buf(),
                    reason: format!("{label} exists and is not a directory"),
                });
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(recursive);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            if let Err(create_err) = builder.create(path)
                && create_err.kind() != ErrorKind::AlreadyExists
            {
                return Err(LedgerError::io(
                    "create isolated directory",
                    path.to_path_buf(),
                    create_err,
                ));
            }

            let meta = fs::symlink_metadata(path).map_err(|meta_err| {
                LedgerError::io("inspect isolated directory", path.to_path_buf(), meta_err)
            })?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(LedgerError::UnsafePath {
                    path: path.to_path_buf(),
                    reason: format!("{label} must be a real directory"),
                });
            }
        }
        Err(err) => {
            return Err(LedgerError::io(
                "inspect isolated directory",
                path.to_path_buf(),
                err,
            ));
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|err| {
            LedgerError::io(
                "set isolated directory permissions",
                path.to_path_buf(),
                err,
            )
        })?;
    }

    Ok(())
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AccountHomes>();
    assert_send_sync::<IsolatedLaunchSpec>();
    assert_send_sync::<LaunchEnvVar>();
};
