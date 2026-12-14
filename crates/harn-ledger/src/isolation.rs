//! Prepares private managed and custom account home directories.

use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use harn_protocol::{HomeIsolation, ProviderInstanceId};

use crate::error::LedgerError;

/// Default subdirectory under Harn's data directory holding isolated account homes.
pub const ACCOUNTS_DIR_NAME: &str = "accounts";

/// Maximum byte length allowed for a single `ProviderInstanceId` directory segment.
const MAX_INSTANCE_SEGMENT_BYTES: usize = 128;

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

    /// Prepares the requested account home, leaving host defaults untouched.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError`] for invalid managed IDs, unsafe paths, unsupported modes,
    /// or filesystem failures while preparing the directory.
    pub fn prepare_isolation(
        &self,
        isolation: &HomeIsolation,
        instance_id: &ProviderInstanceId,
    ) -> Result<Option<PathBuf>, LedgerError> {
        match isolation {
            HomeIsolation::HostDefault => Ok(None),
            HomeIsolation::Managed => self.ensure_home_dir(instance_id).map(Some),
            HomeIsolation::Custom { path } => {
                // A trailing slash would force the OS to follow a leaf symlink even with NOFOLLOW.
                let path: PathBuf = Path::new(path.trim()).components().collect();
                if !path.is_absolute() {
                    return Err(LedgerError::UnsafePath {
                        path,
                        reason: "custom isolated home path must be non-empty and absolute"
                            .to_owned(),
                    });
                }
                ensure_private_directory(&path, true, "custom isolated home")?;
                fs::canonicalize(&path)
                    .map(Some)
                    .map_err(|err| LedgerError::io("canonicalize custom isolated home", path, err))
            }
            _ => Err(LedgerError::UnsafePath {
                path: PathBuf::new(),
                reason: "unsupported home isolation mode".to_owned(),
            }),
        }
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
        use rustix::fs::{Mode, OFlags, fchmod, open};
        use rustix::io::Errno;
        // Pin the directory so a leaf replacement cannot redirect chmod to a symlink target.
        let dir_fd = open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| match err {
            Errno::LOOP | Errno::NOTDIR => LedgerError::UnsafePath {
                path: path.to_path_buf(),
                reason: format!("{label} must be a real directory"),
            },
            _ => LedgerError::io("open isolated directory", path.to_path_buf(), err.into()),
        })?;
        fchmod(&dir_fd, Mode::RWXU).map_err(|err| {
            LedgerError::io(
                "set isolated directory permissions",
                path.to_path_buf(),
                err.into(),
            )
        })?;
    }

    Ok(())
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AccountHomes>();
};
