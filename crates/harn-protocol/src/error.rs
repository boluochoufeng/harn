//! Structured library errors and JSON-RPC §4.4 application error types.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::ids::{AnnotationId, WorkspaceId};

/// JSON-RPC 2.0 standard error code: invalid JSON received by the server.
pub const RPC_CODE_PARSE_ERROR: i32 = -32700;

/// JSON-RPC 2.0 standard error code: JSON is not a valid request object.
pub const RPC_CODE_INVALID_REQUEST: i32 = -32600;

/// JSON-RPC 2.0 standard error code: requested method does not exist.
pub const RPC_CODE_METHOD_NOT_FOUND: i32 = -32601;

/// JSON-RPC 2.0 standard error code: invalid method parameters.
pub const RPC_CODE_INVALID_PARAMS: i32 = -32602;

/// JSON-RPC 2.0 standard error code: internal server error.
pub const RPC_CODE_INTERNAL_ERROR: i32 = -32603;

/// Harn §4.4 error code: requested entity identifier does not exist.
pub const RPC_CODE_NOT_FOUND: i32 = -32001;

/// Harn §4.4 error code: state transition is not permitted in the current state.
pub const RPC_CODE_INVALID_STATE_TRANSITION: i32 = -32002;

/// Indicates that active turns or operations prevented idle shutdown.
pub const RPC_CODE_DAEMON_BUSY: i32 = -32003;

/// Harn §4.4 error code: safe removal rejected due to uncommitted changes.
pub const RPC_CODE_DIRTY_WORKSPACE: i32 = -32010;

/// Harn §4.4 error code: branch is already checked out in another worktree.
pub const RPC_CODE_BRANCH_IN_USE: i32 = -32011;

/// Harn §4.4 error code: one or more diff annotations are detached and cannot be sent.
pub const RPC_CODE_ANNOTATION_DETACHED: i32 = -32012;

/// Removal snapshot differs from the current set of workspaces.
pub const RPC_CODE_WORKSPACES_CHANGED: i32 = -32013;

/// Reports stale annotation revisions.
pub const RPC_CODE_ANNOTATION_CONFLICT: i32 = -32014;

/// Reports a mismatch between captured code and client evidence.
pub const RPC_CODE_ANCHOR_MISMATCH: i32 = -32015;

/// Reports a stale provider configuration revision.
pub const RPC_CODE_PROVIDER_CONFLICT: i32 = -32016;
/// Requests sign-in to the selected provider account.
pub const RPC_CODE_AUTHENTICATION_REQUIRED: i32 = -32023;
/// Reports a missing driver CLI.
pub const RPC_CODE_DRIVER_UNAVAILABLE: i32 = -32020;

/// Harn §4.4 error code: agent provider triggered rate limiting.
pub const RPC_CODE_RATE_LIMITED: i32 = -32021;

/// Harn §4.4 error code: Linux `cgroups v2` memory limit terminated the process tree.
pub const RPC_CODE_CGROUP_OOM: i32 = -32022;

/// Harn §4.4 error code: SSH handshake, architecture probe, or remote `harnd` bootstrap failed.
pub const RPC_CODE_SSH_BOOTSTRAP_FAILED: i32 = -32030;

/// Error returned when parsing a canonical enum discriminant string fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown {kind}: {value:?}")]
pub struct ParseKindError {
    kind: &'static str,
    value: String,
}

impl ParseKindError {
    /// Creates a parse error for an unrecognized enum discriminant string.
    #[must_use]
    pub fn new(kind: &'static str, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }

    /// Returns the domain enum name that failed to parse.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        self.kind
    }

    /// Returns the unrecognized raw value.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }
}

/// Validation failure reason when constructing a semantic identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidIdReason {
    /// Identifier string was empty.
    #[error("must not be empty")]
    Empty,
    /// Identifier string contained only whitespace characters.
    #[error("must not be whitespace-only")]
    WhitespaceOnly,
    /// Identifier string had leading or trailing whitespace.
    #[error("must not have leading or trailing whitespace")]
    SurroundingWhitespace,
    /// Identifier string contained a Unicode control character.
    #[error("must not contain control characters")]
    ControlCharacter,
}

/// Errors produced by identifier validation and NDJSON JSON-RPC wire framing.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProtocolError {
    /// A semantic identifier failed boundary validation.
    #[error("invalid {kind}: {reason}")]
    InvalidId {
        /// Domain identifier type name (for example, `"ThreadId"`).
        kind: &'static str,
        /// Specific validation failure reason.
        reason: InvalidIdReason,
    },
    /// A wire frame exceeded [`crate::MAX_FRAME_BYTES`].
    #[error("rpc frame size {actual} bytes exceeds maximum {max} bytes")]
    FrameTooLarge {
        /// Observed UTF-8 byte length of the frame payload.
        actual: usize,
        /// Maximum allowed byte length.
        max: usize,
    },
    /// A single NDJSON frame contained an embedded `\n` or `\r` line terminator.
    #[error("rpc frame must be a single line without embedded line terminators")]
    EmbeddedNewline,
    /// The `"jsonrpc"` envelope version field was missing or not `"2.0"`.
    #[error("unsupported jsonrpc version: expected \"2.0\", got {actual:?}")]
    InvalidJsonRpcVersion {
        /// Observed field value, or `None` when omitted.
        actual: Option<String>,
    },
    /// JSON serialization or deserialization failed.
    #[error("invalid json payload: {0}")]
    Json(#[from] serde_json::Error),
    /// A decoded JSON object violated JSON-RPC 2.0 structural invariants.
    #[error("invalid json-rpc frame: {reason}")]
    InvalidFrame {
        /// Explanation of the violated structural invariant.
        reason: &'static str,
    },
}

/// Structured Harn application error details carried in JSON-RPC `error.data` (§4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RpcErrorKind {
    /// Referenced entity identifier does not exist (`-32001`).
    NotFound,
    /// Operation is disallowed in the entity's current state (`-32002`).
    InvalidStateTransition,
    /// Rejects shutdown while turns or runtime-owned operations are active (`-32003`).
    DaemonBusy {
        /// Counts active agent turns preventing shutdown.
        active_turns: u32,
        /// Counts runtime-owned side effects preventing shutdown.
        active_operations: u32,
    },
    /// Safe workspace or project removal was blocked by uncommitted or untracked files (`-32010`).
    DirtyWorkspace {
        /// Number of uncommitted modified or untracked files.
        dirty_files: u32,
        /// Managed worktree identifiers containing uncommitted or untracked files, if known.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dirty_workspace_ids: Vec<WorkspaceId>,
    },
    /// `workspace.remove` (`remove_children`) or `project.remove` failed because the workspace
    /// snapshot changed (`-32013`).
    WorkspacesChanged {
        /// Authoritative workspace identifiers expected in the snapshot: descendant IDs in BFS
        /// order for `workspace.remove`, or all project workspace IDs in catalog order for
        /// `project.remove`.
        actual_workspace_ids: Vec<WorkspaceId>,
    },
    /// Target branch is already checked out in another worktree (`-32011`).
    BranchInUse {
        /// Filesystem path of the conflicting worktree.
        conflict_path: String,
    },
    /// One or more diff annotations are detached because their anchored code changed or disappeared (`-32012`).
    AnnotationDetached {
        /// Identifiers of the detached annotations blocking the operation.
        annotation_ids: Vec<AnnotationId>,
    },
    /// Identifies stale revisions that blocked a write.
    AnnotationConflict {
        /// Lists the affected notes in request order.
        annotation_ids: Vec<AnnotationId>,
    },
    /// Indicates that a selection no longer matches the captured code.
    AnchorMismatch,
    /// Reports a concurrent provider edit.
    ProviderConflict {
        /// Supplies the authoritative configuration.
        current: Box<crate::ProviderInstance>,
    },
    /// Requires login before continuing.
    AuthenticationRequired {
        /// Guides login for this account.
        guidance: crate::AuthGuidance,
    },
    /// Required driver CLI is not installed (`-32020`).
    DriverUnavailable {
        /// Optional user-facing installation hint.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        install_hint: Option<String>,
    },
    /// Upstream provider rate-limited the request (`-32021`).
    RateLimited {
        /// Optional Unix epoch timestamp (milliseconds) when quota is expected to reset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_at_ms: Option<i64>,
    },
    /// Linux `cgroups v2` memory limit terminated the workspace process tree (`-32022`).
    CgroupOom {
        /// Configured memory limit in MiB, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_mb: Option<u32>,
    },
    /// SSH connection, architecture detection, or remote `harnd` upload failed (`-32030`).
    SshBootstrapFailed {
        /// Bootstrap stage where failure occurred.
        stage: String,
        /// Captured stderr excerpt from the failing command.
        stderr: String,
    },
}

impl RpcErrorKind {
    /// Returns the canonical JSON-RPC error code paired with this error kind.
    #[must_use]
    pub const fn code(&self) -> i32 {
        match self {
            Self::NotFound => RPC_CODE_NOT_FOUND,
            Self::InvalidStateTransition => RPC_CODE_INVALID_STATE_TRANSITION,
            Self::DaemonBusy { .. } => RPC_CODE_DAEMON_BUSY,
            Self::WorkspacesChanged { .. } => RPC_CODE_WORKSPACES_CHANGED,
            Self::DirtyWorkspace { .. } => RPC_CODE_DIRTY_WORKSPACE,
            Self::BranchInUse { .. } => RPC_CODE_BRANCH_IN_USE,
            Self::AnnotationConflict { .. } => RPC_CODE_ANNOTATION_CONFLICT,
            Self::AnchorMismatch => RPC_CODE_ANCHOR_MISMATCH,
            Self::AnnotationDetached { .. } => RPC_CODE_ANNOTATION_DETACHED,
            Self::ProviderConflict { .. } => RPC_CODE_PROVIDER_CONFLICT,
            Self::AuthenticationRequired { .. } => RPC_CODE_AUTHENTICATION_REQUIRED,
            Self::DriverUnavailable { .. } => RPC_CODE_DRIVER_UNAVAILABLE,
            Self::RateLimited { .. } => RPC_CODE_RATE_LIMITED,
            Self::CgroupOom { .. } => RPC_CODE_CGROUP_OOM,
            Self::SshBootstrapFailed { .. } => RPC_CODE_SSH_BOOTSTRAP_FAILED,
        }
    }
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<ParseKindError>();
    assert_error_bounds::<InvalidIdReason>();
    assert_error_bounds::<ProtocolError>();
    assert_error_bounds::<crate::agent::NonFiniteF64Error>();
};
