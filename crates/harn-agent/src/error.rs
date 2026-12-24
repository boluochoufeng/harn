//! Typed library errors returned by [`crate::AgentDriver`], [`crate::AgentSession`], and wire codecs.

use harn_protocol::{DriverKind, TurnId};

/// Structured failure returned by agent driver, session, and wire-codec operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DriverError {
    /// Required agent CLI executable is not installed or could not be launched.
    #[error("agent driver {driver} CLI is unavailable: {detail}")]
    CliNotInstalled {
        /// Driver backend whose executable could not be found or spawned.
        driver: DriverKind,
        /// Diagnostic failure description.
        detail: String,
        /// Optional user-facing installation hint.
        install_hint: Option<String>,
    },
    /// Provider account instance is not authenticated or credentials were rejected.
    #[error("agent driver {driver} requires authentication: {detail}")]
    Unauthenticated {
        /// Driver backend requiring authentication.
        driver: DriverKind,
        /// Diagnostic message reported by the provider.
        detail: String,
        /// Guides login to the selected account.
        guidance: harn_protocol::AuthGuidance,
    },
    /// Upstream provider rate limit or usage quota was exceeded.
    #[error("agent provider rate limit exceeded: {message}")]
    RateLimited {
        /// Human-readable message from the provider.
        message: String,
        /// Optional Unix epoch timestamp in milliseconds when quota resets.
        reset_at_ms: Option<i64>,
    },
    /// Prompt or session history exceeded the active model's context window.
    #[error("model context window exceeded: {message}")]
    ContextWindowExceeded {
        /// Human-readable message from the provider.
        message: String,
    },
    /// Requested permission mode is unknown or disallowed by provider instance policy.
    #[error("unsupported or disallowed permission mode `{mode}`: {reason}")]
    UnsupportedPermissionMode {
        /// Requested permission mode identifier.
        mode: String,
        /// Explanation of why the permission mode cannot be applied.
        reason: String,
    },
    /// Approval resolution failed due to an unknown ID, already-resolved request, or invalid action.
    #[error("invalid approval operation for `{approval_id}`: {reason}")]
    InvalidApproval {
        /// Approval identifier involved in the invalid operation.
        approval_id: String,
        /// Reason the approval operation was rejected.
        reason: String,
    },
    /// A new prompt arrived before the active turn finished delivering events.
    #[error("session already has an active turn")]
    TurnAlreadyActive,
    /// Referenced turn identifier is unknown or no longer active in the session.
    #[error("unknown or inactive turn `{turn_id}`")]
    UnknownTurn {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
    },
    /// Wire protocol frame encoding, decoding, or structural validation failed.
    #[error("driver protocol error: {message}")]
    Protocol {
        /// Description of the violated wire contract.
        message: String,
        /// Underlying JSON parsing or serialization error, if applicable.
        #[source]
        source: Option<serde_json::Error>,
    },
    /// Provider returned an explicit JSON-RPC error response to a client request.
    #[error("provider RPC error {code}: {message}")]
    ProviderRpc {
        /// Numeric provider JSON-RPC error code.
        code: i32,
        /// Provider error message.
        message: String,
    },
    /// Underlying agent session has already been closed or terminated.
    #[error("agent session is closed")]
    SessionClosed,
    /// Process-level or sandbox execution failure.
    #[error("driver runtime error: {message}")]
    Runtime {
        /// Description of the runtime failure.
        message: String,
    },
}

impl DriverError {
    /// Constructs a [`DriverError::Protocol`] with a descriptive message and no underlying JSON error.
    #[must_use]
    pub fn protocol(message: impl Into<String>) -> Self {
        Self::Protocol {
            message: message.into(),
            source: None,
        }
    }

    /// Constructs a [`DriverError::Protocol`] wrapping a [`serde_json::Error`].
    #[must_use]
    pub fn protocol_json(message: impl Into<String>, source: serde_json::Error) -> Self {
        Self::Protocol {
            message: message.into(),
            source: Some(source),
        }
    }
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<DriverError>();
};
