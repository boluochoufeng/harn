//! Typed storage error definitions for `harn-store`.

use harn_protocol::ProtocolError;

/// Typed errors returned by [`crate::Store`] and [`crate::TursoStore`] operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// Reports a stale provider revision.
    #[error("provider settings changed")]
    ProviderConflict {
        /// Supplies the authoritative configuration.
        current: Box<crate::ProviderInstanceRecord>,
    },
    /// Rejects a write based on stale annotation revisions.
    #[error("annotation revisions changed: {annotation_ids:?}")]
    AnnotationConflict {
        /// Identifies the stale notes in request order.
        annotation_ids: Vec<harn_protocol::AnnotationId>,
    },
    /// Referenced entity identifier does not exist in persistent storage.
    #[error("{entity} not found: {id}")]
    NotFound {
        /// Domain entity name (for example, `"thread"` or `"workspace"`).
        entity: &'static str,
        /// Identifier value that was not found.
        id: String,
    },
    /// State transition violated the entity's deterministic state machine or failed CAS.
    #[error("invalid state transition for {entity} {id}: {reason}")]
    InvalidStateTransition {
        /// Domain entity name (for example, `"thread"` or `"annotation"`).
        entity: &'static str,
        /// Target entity identifier.
        id: String,
        /// Explanation of why the transition was rejected.
        reason: String,
    },
    /// Database rejected a write due to a `STRICT`, `CHECK`, `UNIQUE`, or `FOREIGN KEY` constraint.
    #[error("database constraint violation: {message}")]
    ConstraintViolation {
        /// Underlying database engine constraint message.
        message: String,
    },
    /// Persisted database row violated expected domain invariants while decoding.
    #[error("corrupted persisted data in {location}: {detail}")]
    CorruptedData {
        /// Table or column context where corruption was observed.
        location: &'static str,
        /// Description of the violated invariant.
        detail: String,
    },
    /// Store writer actor has shut down and no longer accepts requests.
    #[error("store is closed")]
    Closed,
    /// Protocol identifier validation failed.
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    /// Filesystem I/O or Unix permission setup failed.
    #[error("filesystem i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON payload serialization failed.
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
    /// Underlying database engine operation failed.
    #[error("database error: {0}")]
    Database(String),
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<StoreError>();
};
