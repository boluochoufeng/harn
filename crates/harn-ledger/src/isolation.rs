//! Prepares private managed account home directories.

use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use harn_protocol::ProviderInstanceId;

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

    /// Allocates a new private home, rejecting pre-existing credentials.
    ///
    /// # Errors
    ///
    /// Rejects unsafe paths and reports directory creation errors.
    pub fn create_home_dir(&self, id: &ProviderInstanceId) -> Result<PathBuf, LedgerError> {
        let path = self.resolve_home_dir(id)?;
        ensure_private_root(&self.accounts_root)?;
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder
            .create(&path)
            .map_err(|err| LedgerError::io("allocate account home", path.clone(), err))?;
        Ok(path)
    }
}

fn ensure_private_root(path: &Path) -> Result<(), LedgerError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(LedgerError::UnsafePath {
                    path: path.to_path_buf(),
                    reason: "accounts root must not be a symlink".to_owned(),
                });
            }
            if !meta.is_dir() {
                return Err(LedgerError::UnsafePath {
                    path: path.to_path_buf(),
                    reason: "accounts root exists and is not a directory".to_owned(),
                });
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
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
                    reason: "accounts root must be a real directory".to_owned(),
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
                reason: "accounts root must be a real directory".to_owned(),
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
