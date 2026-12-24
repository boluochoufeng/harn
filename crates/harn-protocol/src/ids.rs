//! Semantic newtype identifiers and monotonic event sequence numbers.

use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ts_rs::TS;

use crate::error::{InvalidIdReason, ProtocolError};

/// Validates a domain identifier string at construction or deserialization boundaries.
fn validate_id(kind: &'static str, raw: &str) -> Result<(), ProtocolError> {
    if raw.is_empty() {
        return Err(ProtocolError::InvalidId {
            kind,
            reason: InvalidIdReason::Empty,
        });
    }
    if raw.chars().any(char::is_control) {
        return Err(ProtocolError::InvalidId {
            kind,
            reason: InvalidIdReason::ControlCharacter,
        });
    }
    if raw.trim().is_empty() {
        return Err(ProtocolError::InvalidId {
            kind,
            reason: InvalidIdReason::WhitespaceOnly,
        });
    }
    if raw.trim() != raw {
        return Err(ProtocolError::InvalidId {
            kind,
            reason: InvalidIdReason::SurroundingWhitespace,
        });
    }
    Ok(())
}

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, TS)]
        pub struct $name(String);

        impl $name {
            /// Constructs a validated identifier.
            ///
            /// # Errors
            ///
            /// Returns [`ProtocolError::InvalidId`] if `value` is empty, whitespace-only,
            /// has leading or trailing whitespace, or contains control characters.
            pub fn try_new(value: impl Into<String>) -> Result<Self, ProtocolError> {
                let raw = value.into();
                validate_id(stringify!($name), &raw)?;
                Ok(Self(raw))
            }

            /// Returns the underlying identifier string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Consumes the identifier and returns the owned inner `String`.
            #[must_use]
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ProtocolError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::try_new(value)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = ProtocolError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::try_new(value)
            }
        }

        impl FromStr for $name {
            type Err = ProtocolError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::try_new(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                self.0.serialize(serializer)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::try_new(raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

define_id!(
    /// Identifies a single daemon boot across client connections.
    DaemonInstanceId
);
define_id!(
    /// Unique identifier for a local or SSH execution environment.
    EnvironmentId
);
define_id!(
    /// Unique identifier for a registered repository project.
    ProjectId
);
define_id!(
    /// Unique identifier for a workspace (worktree, branch, or VCS workspace).
    WorkspaceId
);
define_id!(
    /// Unique identifier for a configured agent provider account instance.
    ProviderInstanceId
);
define_id!(
    /// Identifies one client write across lost responses and reconnects.
    ClientRequestId
);
define_id!(
    /// Unique identifier for a conversation thread within a workspace.
    ThreadId
);
define_id!(
    /// Unique identifier for a single agent turn within a thread.
    TurnId
);
define_id!(
    /// Identifies one dispatch and its ordered set of assignments.
    WorkerBatchId
);
define_id!(
    /// Identifies one assignment across settlement and delivery.
    WorkerRunId
);
define_id!(
    /// Unique identifier for a pending approval or confirmation request.
    ApprovalId
);
define_id!(
    /// Unique identifier for a diff review annotation.
    AnnotationId
);
define_id!(
    /// Unique identifier for a lightweight VCS checkpoint.
    CheckpointId
);
define_id!(
    /// Unique identifier for a persisted artifact or handoff snapshot.
    ArtifactId
);

impl EnvironmentId {
    /// Canonical identifier of the local host environment (`"local"`).
    #[must_use]
    pub fn local() -> Self {
        Self(String::from("local"))
    }
}

/// Monotonically increasing canonical event sequence cursor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, TS)]
pub struct EventSeq(pub i64);

impl EventSeq {
    /// Initial cursor before any canonical event has been persisted.
    pub const ZERO: Self = Self(0);

    /// Creates an `EventSeq` from a raw `i64` sequence number.
    #[must_use]
    pub const fn new(seq: i64) -> Self {
        Self(seq)
    }

    /// Returns the raw `i64` sequence number.
    #[must_use]
    pub const fn as_i64(self) -> i64 {
        self.0
    }
}

impl fmt::Display for EventSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<i64> for EventSeq {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

impl From<EventSeq> for i64 {
    fn from(value: EventSeq) -> Self {
        value.0
    }
}

impl Serialize for EventSeq {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for EventSeq {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        i64::deserialize(deserializer).map(Self)
    }
}
