//! `annotation.*` RPC method constants and diff-review annotation DTOs.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::diff::{DiffScope, DiffSide};
use crate::error::ParseKindError;
use crate::ids::{AnnotationId, ClientRequestId, EventSeq, ThreadId, TurnId, WorkspaceId};

/// JSON-RPC method name for listing (and reconciling) diff annotations for a workspace.
pub const METHOD_ANNOTATION_LIST: &str = "annotation.list";

/// JSON-RPC method name for creating a new diff review annotation.
pub const METHOD_ANNOTATION_CREATE: &str = "annotation.create";

/// JSON-RPC method name for updating an existing diff review annotation.
pub const METHOD_ANNOTATION_UPDATE: &str = "annotation.update";

/// JSON-RPC method name for deleting a diff review annotation.
pub const METHOD_ANNOTATION_DELETE: &str = "annotation.delete";

/// JSON-RPC method name for batch-sending open annotations as a structured prompt to a thread.
pub const METHOD_ANNOTATION_SEND_BATCH: &str = "annotation.send_batch";

/// Lifecycle status of a diff review annotation (`diff_annotations.status`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AnnotationStatus {
    /// Active review note anchored to current code and eligible for batch sending.
    #[default]
    Open,
    /// Review note dispatched to an agent thread via `annotation.send_batch`.
    Sent,
    /// Review note whose anchored file or lines were deleted or rewritten beyond matching.
    Detached,
    /// Review note explicitly resolved or dismissed by the user.
    Resolved,
}

/// Indicates whether an update supplies a new line range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnnotationAnchorChange {
    /// Retains the stored range.
    Unchanged,
    /// Explicitly anchors the annotation to a supplied range.
    Reanchored,
}

/// Identifies the operation requesting an annotation status change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnnotationTransitionActor {
    /// Applies an explicit `annotation.update` request.
    UserUpdate,
    /// Reconciles open annotations against the current workspace.
    Reconcile,
}

/// Describes why an annotation update violates its lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AnnotationTransitionError {
    /// Rejects a user request to enter a daemon-managed status.
    #[error("annotation status `{target}` is managed by the daemon and cannot be set via update")]
    DaemonManagedStatus {
        /// Status reserved for batch delivery or reconciliation.
        target: AnnotationStatus,
    },
    /// Rejects an edge unavailable to the requesting actor.
    #[error("annotation status transition `{from}` -> `{to}` is not permitted")]
    NotPermitted {
        /// Current annotation status.
        from: AnnotationStatus,
        /// Requested annotation status.
        to: AnnotationStatus,
    },
    /// Protects the content and anchor of an already dispatched annotation.
    #[error("annotation has already been sent and its content or range cannot be edited")]
    SentImmutable,
}

impl AnnotationStatus {
    /// Returns the canonical `snake_case` identifier persisted in storage and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Sent => "sent",
            Self::Detached => "detached",
            Self::Resolved => "resolved",
        }
    }

    /// Checks whether the actor may apply a status change to this annotation.
    ///
    /// # Errors
    ///
    /// Returns an [`AnnotationTransitionError`] if the actor cannot enter the requested
    /// status or a detached annotation would reopen without a new range.
    pub const fn validate_transition(
        self,
        next: Self,
        actor: AnnotationTransitionActor,
        anchor_change: AnnotationAnchorChange,
    ) -> Result<(), AnnotationTransitionError> {
        use AnnotationTransitionActor::{Reconcile, UserUpdate};

        match (actor, self, next) {
            (UserUpdate, Self::Open | Self::Resolved, Self::Open)
            | (UserUpdate, Self::Sent, Self::Sent)
            | (UserUpdate, Self::Detached, Self::Detached)
            | (UserUpdate, _, Self::Resolved)
            | (Reconcile, Self::Open, Self::Detached) => Ok(()),
            (UserUpdate, Self::Detached, Self::Open)
                if matches!(anchor_change, AnnotationAnchorChange::Reanchored) =>
            {
                Ok(())
            }
            (UserUpdate, _, Self::Sent | Self::Detached) => {
                Err(AnnotationTransitionError::DaemonManagedStatus { target: next })
            }
            _ => Err(AnnotationTransitionError::NotPermitted {
                from: self,
                to: next,
            }),
        }
    }
}

impl fmt::Display for AnnotationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AnnotationStatus {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(Self::Open),
            "sent" => Ok(Self::Sent),
            "detached" => Ok(Self::Detached),
            "resolved" => Ok(Self::Resolved),
            other => Err(ParseKindError::new("AnnotationStatus", other)),
        }
    }
}

/// Anchored code lines and surrounding context captured for diff navigation and staleness checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationAnchorSnapshot {
    /// Exact anchored code lines on the annotation's side.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_lines: Vec<String>,
    /// Up to two surrounding lines immediately before `target_lines` for disambiguation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before_context: Vec<String>,
    /// Up to two surrounding lines immediately after `target_lines` for disambiguation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_context: Vec<String>,
}

/// Persisted line-range review annotation anchored to a workspace diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DiffAnnotation {
    /// Counts semantic changes starting at one, excluding automatic coordinate shifts.
    pub revision: u64,
    /// Unique annotation identifier.
    pub id: AnnotationId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Repository-relative file path (for [`DiffSide::Old`] annotations on renamed files,
    /// normalized to the baseline `old_path`).
    pub file_path: String,
    /// Diff side targeted by this annotation (`old` for deleted lines, `new` for current lines).
    pub side: DiffSide,
    /// Diff comparison scope recorded when this annotation was created.
    pub scope: DiffScope,
    /// 1-based inclusive starting line number on `side`.
    pub start_line: u32,
    /// 1-based inclusive ending line number on `side` (`>= start_line`).
    pub end_line: u32,
    /// Deterministic hunk fingerprint associated with the anchored code.
    pub hunk_fingerprint: String,
    /// Markdown review comment authored by the user.
    pub body_md: String,
    /// Lifecycle status (`open`, `sent`, `detached`, or `resolved`).
    pub status: AnnotationStatus,
    /// Target thread identifier that received this annotation via `annotation.send_batch`, if sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_thread_id: Option<ThreadId>,
    /// Target turn identifier inside `sent_thread_id` that received this annotation via
    /// `annotation.send_batch`, if sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_turn_id: Option<TurnId>,
    /// Captured anchored lines and surrounding context for staleness checks and diff navigation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<AnnotationAnchorSnapshot>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Reconciliation policy applied by `annotation.list`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AnnotationReconcileMode {
    /// Reconcile `open` annotations against live workspace files and diffs before returning.
    #[default]
    Live,
    /// Return persisted annotations directly from storage without filesystem or VCS inspection.
    Skip,
}

/// Parameters for `annotation.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationListParams {
    /// Workspace whose annotations should be reconciled and returned.
    pub workspace_id: WorkspaceId,
    /// Optional status filter (`None` returns all statuses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AnnotationStatus>,
    /// Optional repository-relative file path filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// Live reconciliation policy (defaults to [`AnnotationReconcileMode::Live`]).
    #[serde(default)]
    pub reconcile: AnnotationReconcileMode,
}

/// Result returned by `annotation.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationListResult {
    /// Lists outstanding deliveries for the workspace in the same snapshot.
    pub pending_batches: Vec<PendingAnnotationBatch>,
    /// Matching annotations ordered deterministically by file path, line, and creation time.
    pub annotations: Vec<DiffAnnotation>,
}

/// Parameters for `annotation.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationCreateParams {
    /// Captures the selection observed by the author.
    pub expected_anchor: ExpectedAnchor,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Repository-relative file path within the workspace.
    pub file_path: String,
    /// Diff side targeted by the annotation (defaults to [`DiffSide::New`]).
    #[serde(default)]
    pub side: DiffSide,
    /// Diff comparison scope active when creating the annotation (defaults to
    /// [`DiffScope::WorkingTree`]; authoritative for [`DiffSide::Old`] line lookup and re-anchoring).
    #[serde(default)]
    pub scope: DiffScope,
    /// 1-based inclusive starting line number on `side`.
    pub start_line: u32,
    /// 1-based inclusive ending line number on `side` (`>= start_line`).
    pub end_line: u32,
    /// Optional hunk fingerprint from `workspace.diff` (computed from anchored code when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_fingerprint: Option<String>,
    /// Non-empty Markdown review comment body.
    pub body_md: String,
}

/// Result returned by `annotation.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationCreateResult {
    /// Newly created annotation initialized in [`AnnotationStatus::Open`].
    pub annotation: DiffAnnotation,
}

/// Parameters for `annotation.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationUpdateParams {
    /// Identifier of the annotation to update.
    pub annotation_id: AnnotationId,
    /// Optional updated Markdown body (must not be blank when present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_md: Option<String>,
    /// Optional updated status (`open` or `resolved`; `sent` and `detached` are managed by the daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AnnotationStatus>,
    /// Identifies the revision observed before editing.
    pub expected_revision: u64,
    /// Supplies a complete replacement range and observed code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reanchor: Option<AnnotationReanchor>,
}

/// Result returned by `annotation.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationUpdateResult {
    /// Updated annotation record.
    pub annotation: DiffAnnotation,
}

/// Parameters for `annotation.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationDeleteParams {
    /// Identifies the revision confirmed for deletion.
    pub expected_revision: u64,
    /// Identifier of the annotation to delete.
    pub annotation_id: AnnotationId,
}

/// Result returned by `annotation.delete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationDeleteResult {
    /// Confirms the annotation was deleted.
    pub ok: bool,
}

/// Parameters for `annotation.send_batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationSendBatchParams {
    /// Owning workspace identifier (must match all annotations and `target_thread_id`).
    pub workspace_id: WorkspaceId,
    /// Identifies this delivery attempt across disconnects.
    pub client_request_id: ClientRequestId,
    /// Lists distinct open annotations in prompt order.
    pub items: Vec<AnnotationBatchItem>,
    /// Target conversation thread within `workspace_id` that will receive the assembled prompt.
    pub target_thread_id: ThreadId,
    /// Optional extra instruction prepended to the assembled review prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_note: Option<String>,
}

/// Result returned by `annotation.send_batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationSendBatchResult {
    /// Canonical turn identifier allocated by `thread.send_message`.
    pub turn_id: TurnId,
    /// Global canonical event sequence assigned to the dispatched `user_message` event.
    pub event_seq: EventSeq,
    /// Number of annotations sent and marked [`AnnotationStatus::Sent`].
    pub sent_count: u32,
    /// Updated annotation records in caller-requested order.
    pub annotations: Vec<DiffAnnotation>,
}

/// Names the RPC that looks up or seals a delivery attempt.
pub const METHOD_ANNOTATION_RECONCILE_BATCH: &str = "annotation.reconcile_batch";

/// Names the RPC for resolving uncertain delivery.
pub const METHOD_ANNOTATION_SETTLE_BATCH: &str = "annotation.settle_batch";

/// Describes the delivery phase protecting a set of annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PendingBatchState {
    /// Reserves the turn before its message is durable.
    Launching,
    /// Records the message while awaiting provider acceptance.
    Persisted,
    /// Requires a user decision about delivery.
    Uncertain,
}

/// Specifies how the user resolved an uncertain delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BatchSettlement {
    /// Acknowledges delivery.
    MarkSent,
    /// Unlocks unchanged open notes.
    ReleaseToOpen,
}

/// Identifies an outstanding delivery and its protected notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PendingAnnotationBatch {
    /// Identifies the original delivery attempt.
    pub client_request_id: ClientRequestId,
    /// Identifies the original destination thread.
    pub target_thread_id: ThreadId,
    /// Identifies the reserved turn.
    pub turn_id: TurnId,
    /// Locates the user message once persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<EventSeq>,
    /// Indicates whether settlement is available.
    pub state: PendingBatchState,
    /// Lists the original notes in request order.
    pub annotation_ids: Vec<AnnotationId>,
    /// Records the claim time in Unix milliseconds.
    pub created_at_ms: i64,
}

/// Describes the code observed by the author.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ExpectedAnchor {
    /// Contains one entry per selected line.
    pub target_lines: Vec<String>,
    /// Records visible lines immediately before the selection.
    pub before_context: Vec<String>,
    /// Records visible lines immediately after the selection.
    pub after_context: Vec<String>,
}

/// Moves a note within its original file, side and scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationReanchor {
    /// Specifies the first selected line, counting from one.
    pub start_line: u32,
    /// Specifies the last selected line, inclusive.
    pub end_line: u32,
    /// Identifies the observed hunk, required for baseline selections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_fingerprint: Option<String>,
    /// Supplies evidence for the new selection.
    pub expected_anchor: ExpectedAnchor,
}

/// Binds a delivery to the reviewed version of one note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationBatchItem {
    /// Identifies the selected note.
    pub id: AnnotationId,
    /// Specifies the revision confirmed for delivery.
    pub expected_revision: u64,
}

/// Requests a receipt and permanently seals an unseen attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationReconcileBatchParams {
    /// Identifies the original delivery attempt.
    pub client_request_id: ClientRequestId,
    /// Identifies the workspace owning the notes.
    pub workspace_id: WorkspaceId,
    /// Identifies the original destination thread.
    pub target_thread_id: ThreadId,
}

/// Resolves an uncertain delivery exactly once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationSettleBatchParams {
    /// Identifies the original delivery attempt.
    pub client_request_id: ClientRequestId,
    /// Identifies the workspace owning the notes.
    pub workspace_id: WorkspaceId,
    /// Specifies the user's decision.
    pub resolution: BatchSettlement,
}

/// Returns the outcome of the settlement transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AnnotationSettleBatchResult {
    /// Records the winning decision.
    pub receipt: AnnotationBatchReceipt,
    /// Returns updated notes in request order.
    pub annotations: Vec<DiffAnnotation>,
}

/// Describes the durable outcome of a delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AnnotationBatchReceipt {
    /// Guarantees that no message committed or can commit for this attempt.
    NotCommitted,
    /// Reserves the turn before message persistence.
    Launching {
        /// Identifies the reserved turn.
        turn_id: TurnId,
    },
    /// Awaits provider acceptance after message persistence.
    Persisted {
        /// Identifies the reserved turn.
        turn_id: TurnId,
        /// Locates the persisted user message.
        event_seq: EventSeq,
    },
    /// Confirms delivery or manual acknowledgement.
    Sent {
        /// Identifies the reserved turn.
        turn_id: TurnId,
        /// Locates the persisted user message.
        event_seq: EventSeq,
        /// Lists the original notes in request order.
        annotation_ids: Vec<AnnotationId>,
    },
    /// Requires manual settlement after possible delivery.
    Uncertain {
        /// Identifies the reserved turn.
        turn_id: TurnId,
        /// Locates the persisted user message.
        event_seq: EventSeq,
        /// Lists the original notes in request order.
        annotation_ids: Vec<AnnotationId>,
    },
    /// Records a manual decision to unlock the notes.
    Released {
        /// Identifies the reserved turn.
        turn_id: TurnId,
        /// Locates the persisted user message.
        event_seq: EventSeq,
        /// Lists the original notes in request order.
        annotation_ids: Vec<AnnotationId>,
    },
}
