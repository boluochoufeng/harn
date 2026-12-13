//! Typed library errors returned by `harn-ledger` isolation, pricing, and accounting operations.

use std::io;
use std::path::PathBuf;

/// Structured failure returned by `harn-ledger` operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LedgerError {
    /// A [`harn_protocol::ProviderInstanceId`] cannot be used safely as a single directory name.
    #[error("invalid provider instance id `{instance_id}` for isolated home directory: {reason}")]
    InvalidInstanceId {
        /// Rejected provider instance identifier.
        instance_id: String,
        /// Explanation of the violated path-segment safety rule.
        reason: &'static str,
    },
    /// A target isolated home path is a symlink, escapes its root, or is not a directory.
    #[error("unsafe isolated account path `{}`: {reason}", path.display())]
    UnsafePath {
        /// Rejected filesystem path.
        path: PathBuf,
        /// Explanation of why the path failed safety checks.
        reason: String,
    },
    /// Filesystem I/O failed while preparing or hardening an isolated account directory.
    #[error("failed to {operation} at `{}`: {source}", path.display())]
    Io {
        /// Short description of the filesystem operation.
        operation: &'static str,
        /// Target filesystem path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
    /// Model pricing configuration contains invalid rates or an empty model identifier.
    #[error("invalid pricing configuration for model `{model_id}`: {reason}")]
    InvalidPricing {
        /// Model identifier associated with the invalid pricing entry.
        model_id: String,
        /// Explanation of the violated pricing invariant.
        reason: &'static str,
    },
}

impl LedgerError {
    pub(crate) const fn io(operation: &'static str, path: PathBuf, source: io::Error) -> Self {
        Self::Io {
            operation,
            path,
            source,
        }
    }
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<LedgerError>();
};
