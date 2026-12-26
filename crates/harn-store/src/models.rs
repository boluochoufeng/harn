//! Domain storage enums, record structs, and thread status encoding.

use std::fmt;
use std::str::FromStr;

use harn_protocol::{
    AnnotationBatchItem, AnnotationBatchReceipt, AnnotationId, AnnotationStatus,
    AnnotationTransitionActor, ApprovalId, ClientRequestId, DiffScope, DiffSide, DispatchOrigin,
    DriverKind, EnvironmentId, EventKind, EventPayload, EventSeq, ParseKindError,
    PendingAnnotationBatch, ProjectId, ProviderInstanceId, ThreadId, ThreadQueue, ThreadStatus,
    TurnId, VcsKind, WorkerBatchId, WorkerBatchSummary, WorkerRunId, WorkerRunOutcome,
    WorkerWakeMode, WorkspaceId,
};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;

/// Execution environment backing a set of projects (`environments.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EnvironmentKind {
    /// Local host running `harnd` directly.
    Local,
    /// Remote host reached over an SSH tunnel.
    Ssh,
}

impl EnvironmentKind {
    /// Returns the canonical `snake_case` value persisted in `environments.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Ssh => "ssh",
        }
    }
}

impl fmt::Display for EnvironmentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EnvironmentKind {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "local" => Ok(Self::Local),
            "ssh" => Ok(Self::Ssh),
            other => Err(ParseKindError::new("EnvironmentKind", other)),
        }
    }
}

/// Persisted execution environment row (`environments`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentRecord {
    /// Stable environment identifier (for example, `"local"`).
    pub id: EnvironmentId,
    /// Environment transport kind.
    pub kind: EnvironmentKind,
    /// Human-readable display label.
    pub label: String,
    /// Optional `~/.ssh/config` host alias for SSH environments.
    pub ssh_alias: Option<String>,
    /// Optional explicit `user@host:port` target for SSH environments.
    pub ssh_target: Option<String>,
    /// Detected remote CPU architecture (`x86_64` or `aarch64`), if known.
    pub remote_arch: Option<String>,
    /// Detected remote `harnd` version string, if known.
    pub harnd_version: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Input specification for inserting a project (`projects`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProject {
    /// Unique project identifier.
    pub id: ProjectId,
    /// Owning execution environment identifier.
    pub environment_id: EnvironmentId,
    /// Display name for the project.
    pub name: String,
    /// Repository root path as valid UTF-8.
    pub root_path: String,
    /// Default base branch or revision reference (for example, `"main"`).
    pub default_base_ref: String,
    /// Shared project configuration serialized as UTF-8 JSON.
    pub shared_config_json: String,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

/// Backing VCS classification for the unique protected root workspace of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RootWorkspaceKind {
    /// Original Git repository checkout (`VcsKind::ProjectFolder`).
    GitRepository,
    /// Plain directory outside any Git working tree (`VcsKind::PlainDirectory`).
    PlainDirectory,
}

impl RootWorkspaceKind {
    /// Converts the root classification into its persisted [`VcsKind`] tag.
    #[must_use]
    pub const fn into_vcs_kind(self) -> VcsKind {
        match self {
            Self::GitRepository => VcsKind::ProjectFolder,
            Self::PlainDirectory => VcsKind::PlainDirectory,
        }
    }
}

/// Input specification for the unique protected root workspace created atomically with a
/// [`NewProject`].
///
/// Fields matching the owning project (`project_id`, `name`, `path`, `base_ref`,
/// `created_at_ms`) and fixed invariants (`parent_workspace_id = None`, `sort_order = 0`)
/// are populated by the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRootWorkspace {
    /// Unique workspace identifier for the project root workspace.
    pub id: WorkspaceId,
    /// Distinguishes a Git repository root from a plain non-Git directory.
    pub kind: RootWorkspaceKind,
    /// Initial detected branch name, `"detached HEAD"`, or `"local"` outside a Git repository.
    pub branch_or_change: String,
}

/// Persisted repository project row (`projects`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecord {
    /// Identifies the project folder workspace joined from the catalog.
    pub root_workspace_id: WorkspaceId,
    /// Unique project identifier.
    pub id: ProjectId,
    /// Owning execution environment identifier.
    pub environment_id: EnvironmentId,
    /// Display name for the project.
    pub name: String,
    /// Repository root path as valid UTF-8.
    pub root_path: String,
    /// Default base branch or revision reference.
    pub default_base_ref: String,
    /// Shared project configuration serialized as UTF-8 JSON.
    pub shared_config_json: String,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Input specification for inserting a workspace (`workspaces`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspace {
    /// Unique workspace identifier.
    pub id: WorkspaceId,
    /// Owning project identifier.
    pub project_id: ProjectId,
    /// Optional parent workspace identifier for derived child worktrees.
    pub parent_workspace_id: Option<WorkspaceId>,
    /// Display name for the workspace.
    pub name: String,
    /// Underlying VCS backing mode.
    pub vcs_kind: VcsKind,
    /// Filesystem checkout path as valid UTF-8.
    pub path: String,
    /// Checked-out Git branch name or Jujutsu change identifier.
    pub branch_or_change: String,
    /// Base revision reference used for diff comparisons.
    pub base_ref: String,
    /// Optional preview server port registered for this workspace.
    pub preview_port: Option<u16>,
    /// Optional Linux `cgroups v2` memory limit in MiB.
    pub memory_limit_mb: Option<u32>,
    /// Explicit sidebar sort order within the owning project.
    pub sort_order: i64,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

/// Persisted workspace row (`workspaces`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRecord {
    /// Unique workspace identifier.
    pub id: WorkspaceId,
    /// Owning project identifier.
    pub project_id: ProjectId,
    /// Optional parent workspace identifier for derived child worktrees.
    pub parent_workspace_id: Option<WorkspaceId>,
    /// Display name for the workspace.
    pub name: String,
    /// Underlying VCS backing mode.
    pub vcs_kind: VcsKind,
    /// Filesystem checkout path as valid UTF-8.
    pub path: String,
    /// Checked-out Git branch name or Jujutsu change identifier.
    pub branch_or_change: String,
    /// Base revision reference used for diff comparisons.
    pub base_ref: String,
    /// Optional preview server port registered for this workspace.
    pub preview_port: Option<u16>,
    /// Optional Linux `cgroups v2` memory limit in MiB.
    pub memory_limit_mb: Option<u32>,
    /// Explicit sidebar sort order within the owning project.
    pub sort_order: i64,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Registers a provider account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProviderInstance {
    /// Identifies the account.
    pub id: ProviderInstanceId,
    /// Selects the runtime backend.
    pub driver_kind: DriverKind,
    /// Selects the credential environment.
    pub isolation: harn_protocol::HomeIsolation,
    /// Names the account within the driver.
    pub label: String,
    /// Supplies additional instructions to future sessions.
    pub system_prompt: Option<String>,
    /// Controls eligibility for dispatch.
    pub worker_access: harn_protocol::WorkerAccess,
    /// Records creation in Unix milliseconds.
    pub created_at_ms: i64,
}

/// Stores account configuration independently of quota.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInstanceRecord {
    /// Identifies the account.
    pub id: ProviderInstanceId,
    /// Selects the runtime backend.
    pub driver_kind: DriverKind,
    /// Selects the credential environment.
    pub isolation: harn_protocol::HomeIsolation,
    /// Names the account within the driver.
    pub label: String,
    /// Supplies additional instructions to future sessions.
    pub system_prompt: Option<String>,
    /// Controls eligibility for dispatch.
    pub worker_access: harn_protocol::WorkerAccess,
    /// Records creation in Unix milliseconds.
    pub created_at_ms: i64,
    /// Increases on each settings change.
    pub revision: u64,
    /// Records the last edit in Unix milliseconds.
    pub updated_at_ms: i64,
}

/// Replaces settings at a known revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateProviderInstance {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Guards against concurrent changes.
    pub expected_revision: u64,
    /// Names the account within the driver.
    pub label: String,
    /// Supplies additional instructions to future sessions.
    pub system_prompt: Option<String>,
    /// Controls eligibility for dispatch.
    pub worker_access: harn_protocol::WorkerAccess,
    /// Dates the edit in Unix milliseconds.
    pub updated_at_ms: i64,
}

/// Preserves the latest quota report and runtime limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderQuotaRecord {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Stores the serialized snapshot.
    pub snapshot_json: Option<String>,
    /// Dates the report in Unix milliseconds.
    pub snapshot_at_ms: Option<i64>,
    /// Dates the runtime limit in Unix milliseconds.
    pub limited_at_ms: Option<i64>,
    /// Dates its reset in Unix milliseconds.
    pub limit_reset_at_ms: Option<i64>,
}

/// Input specification for inserting a new conversation thread (`threads`).
///
/// Standalone thread creation starts in [`ThreadStatus::Idle`] with zero accumulated tokens.
/// Dispatch reserves the initial child turn in the same transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThread {
    /// Distinguishes worker lineage from hand-offs.
    pub role: harn_protocol::ThreadRole,
    /// Unique thread identifier.
    pub id: ThreadId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Optional parent thread identifier (for example, hand-off lineage).
    pub parent_thread_id: Option<ThreadId>,
    /// Provider account instance backing this thread.
    pub provider_instance_id: ProviderInstanceId,
    /// Selected model identifier.
    pub model_id: Option<String>,
    /// Driver-native permission mode name (for example, `"auto"` or `"read-only"`).
    pub permission_mode: Option<String>,
    /// Optional provider-native session identifier decoupled from `id`.
    pub provider_session_id: Option<String>,
    /// Thread title displayed in workspace tabs.
    pub title: String,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

/// Persisted conversation thread row (`threads`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRecord {
    /// Distinguishes worker lineage from hand-offs.
    pub role: harn_protocol::ThreadRole,
    /// Suspends automatic delivery of worker results.
    pub hold_auto_wake: bool,
    /// Unique thread identifier.
    pub id: ThreadId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Optional parent thread identifier.
    pub parent_thread_id: Option<ThreadId>,
    /// Provider account instance backing this thread.
    pub provider_instance_id: ProviderInstanceId,
    /// Selected model identifier.
    pub model_id: Option<String>,
    /// Driver-native permission mode name.
    pub permission_mode: Option<String>,
    /// Optional provider-native session identifier.
    pub provider_session_id: Option<String>,
    /// Thread title displayed in workspace tabs.
    pub title: String,
    /// Deterministic lifecycle state decoded from the 5 status columns.
    pub status: ThreadStatus,
    /// Cumulative input token count reported across turns.
    pub total_input_tokens: u64,
    /// Cumulative output token count reported across turns.
    pub total_output_tokens: u64,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Commits a status change, its canonical event and an optional queue revision atomically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadTransitionCommit {
    /// Identifies the thread whose status is checked.
    pub thread_id: ThreadId,
    /// Requires an exact match with the persisted state.
    pub expected: ThreadStatus,
    /// Replaces the persisted state after transition validation.
    pub next: ThreadStatus,
    /// Records the change in the same thread's event stream.
    pub event: NewEvent,
    /// Replaces the queue when present and leaves it untouched otherwise.
    pub queue: Option<ThreadQueue>,
    /// Couples a wake claim or child settlement to this transition.
    pub worker_effect: Option<WorkerCommitEffect>,
}

/// Limits which settled results a parent wake may claim.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WakeClaimMode {
    /// Claims only results awaiting their first delivery or released before submission.
    PendingOnly,
    /// Also permits replay of an explicitly confirmed uncertain attempt.
    RetryUncertain {
        /// Identifies the previous parent turn authorized for replay.
        attempt_turn_id: TurnId,
    },
}

/// Binds a worker mutation to a successful thread status comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerCommitEffect {
    /// Reserves settled results for the new parent turn.
    ClaimWake {
        /// Selects the eligible delivery states for this attempt.
        mode: WakeClaimMode,
        /// Identifies the results included in the wake.
        run_ids: Vec<WorkerRunId>,
    },
    /// Settles the assignment owned by the terminating child turn.
    SettleRun {
        /// Identifies the reserved assignment.
        run_id: WorkerRunId,
        /// Prevents a stale completion from settling another turn.
        expected_child_turn_id: TurnId,
        /// Records the terminal result.
        outcome: WorkerRunOutcome,
        /// Records settlement in Unix milliseconds.
        settled_at_ms: i64,
    },
}

/// Reserves a fresh thread or reuses an existing child.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerThreadTarget {
    /// Creates a child in the selected workspace.
    NewThread {
        /// Identifies the workspace reserved for this child.
        workspace_id: WorkspaceId,
        /// Supplies the preallocated conversation identifier.
        thread_id: ThreadId,
        /// Selects the account backing the new conversation.
        provider_instance_id: ProviderInstanceId,
        /// Overrides the provider's default model.
        model_id: Option<String>,
        /// Selects the driver-native permissions.
        permission_mode: Option<String>,
        /// Names the new conversation.
        title: String,
    },
    /// Launches another turn on a previously dispatched child.
    ExistingWorker(ThreadId),
}

/// Supplies one prepared assignment for atomic dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkerRun {
    /// Identifies the assignment across retries.
    pub run_id: WorkerRunId,
    /// Reserves a specific turn before launch.
    pub child_turn_id: TurnId,
    /// Selects the conversation to reserve.
    pub target: WorkerThreadTarget,
    /// Supplies the full child instructions.
    pub brief: String,
    /// Supplies the bounded parent event text.
    pub brief_preview: String,
    /// Lists paths included in the briefing.
    pub paths: Vec<String>,
    /// Preserves the original placement.
    pub workspace: harn_protocol::WorkerRunWorkspace,
    /// Records the requested access policy.
    pub write_access: harn_protocol::WorkerWriteAccess,
}

/// Carries a prepared batch into the writer's idempotency boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkerBatch {
    /// Identifies the proposed batch on a cache miss.
    pub batch_id: WorkerBatchId,
    /// Owns the dispatch and its idempotency namespace.
    pub parent_thread_id: ThreadId,
    /// Scopes retries to the initiating turn or explicit caller.
    pub origin: DispatchOrigin,
    /// Selects when the parent receives results.
    pub wake_mode: WorkerWakeMode,
    /// Identifies repeated requests within the origin.
    pub request_key: String,
    /// Detects different normalized parameters under the same key.
    pub request_hash: String,
    /// Registers isolated worktrees atomically with their threads.
    pub new_workspaces: Vec<NewWorkspace>,
    /// Orders the assignments for storage and event publication.
    pub runs: Vec<NewWorkerRun>,
    /// Records dispatch in Unix milliseconds.
    pub created_at_ms: i64,
}

/// Distinguishes fresh reservations from retries that must never launch again.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerDispatch {
    /// Returns newly reserved turns and their canonical events in sequence order.
    Created {
        /// Reports the committed assignments.
        batch: WorkerBatchSummary,
        /// Lists workspaces registered by this reservation.
        created_workspaces: Vec<WorkspaceRecord>,
        /// Lists newly created children in assignment order.
        created_threads: Vec<ThreadRecord>,
        /// Lists previously existing children after reservation in assignment order.
        reused_threads: Vec<ThreadRecord>,
        /// Supplies the child briefs followed by the parent dispatch.
        events: Vec<StoredEvent>,
    },
    /// Returns the current projection of an earlier matching request.
    Replayed(WorkerBatchSummary),
}

/// Reports all changes made during boot reconciliation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconciledBoot {
    /// Lists interrupted threads moved to error.
    pub threads: Vec<ReconciledThread>,
    /// Counts orphaned assignments failed on restart.
    pub failed_runs: u64,
    /// Counts abandoned claims moved to uncertain delivery.
    pub uncertain_deliveries: u64,
    /// Counts parents newly suspended for explicit review.
    pub held_parents: u64,
}

/// Input event to append to the canonical event stream (`events`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// Owning thread identifier.
    pub thread_id: ThreadId,
    /// Optional turn identifier associated with this event.
    pub turn_id: Option<TurnId>,
    /// Strongly-typed canonical event discriminator and payload.
    pub payload: EventPayload,
    /// Event creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

impl NewEvent {
    /// Returns the canonical [`EventKind`] discriminator for this event.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        self.payload.kind()
    }
}

/// Validates that `json` is syntactically valid UTF-8 JSON without allocating a DOM.
pub(crate) fn validate_event_payload_json(json: &str) -> Result<(), StoreError> {
    serde_json::from_str::<serde::de::IgnoredAny>(json)?;
    Ok(())
}

/// Persisted canonical event row (`events`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    /// Strictly monotonic global event sequence number.
    pub seq: EventSeq,
    /// Owning thread identifier.
    pub thread_id: ThreadId,
    /// Optional turn identifier associated with this event.
    pub turn_id: Option<TurnId>,
    /// Strongly-typed canonical event discriminator and payload decoded from storage.
    pub payload: EventPayload,
    /// Event creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

impl StoredEvent {
    /// Returns the canonical [`EventKind`] discriminator for this event.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        self.payload.kind()
    }
}

/// Persisted canonical event joined with its owning [`WorkspaceId`] for subscription replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredWorkspaceEvent {
    /// Canonical persisted event row.
    pub event: StoredEvent,
    /// Workspace owning `event.thread_id`.
    pub workspace_id: WorkspaceId,
}

/// Summary of an interrupted thread reconciled to [`ThreadStatus::Error`] during daemon boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciledThread {
    /// Thread identifier reconciled from `running` or `needs_decision` to `error`.
    pub thread_id: ThreadId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Canonical `error` event sequence recorded for this recovery.
    pub error_event_seq: EventSeq,
}

/// Input specification for inserting a diff review annotation (`diff_annotations`).
///
/// Newly created annotations always start in [`AnnotationStatus::Open`] with `sent_thread_id = None`
/// and `sent_turn_id = None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAnnotation {
    /// Unique annotation identifier.
    pub id: AnnotationId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Repository-relative file path.
    pub file_path: String,
    /// Diff side targeted by the annotation (`old` or `new`).
    pub side: DiffSide,
    /// Diff comparison scope active when creating the annotation (`working_tree` or `against_base`).
    pub scope: DiffScope,
    /// 1-based inclusive starting line number on `side`.
    pub start_line: u32,
    /// 1-based inclusive ending line number on `side` (`>= start_line`).
    pub end_line: u32,
    /// Deterministic hunk fingerprint associated with the anchored lines.
    pub hunk_fingerprint: String,
    /// Valid UTF-8 JSON anchor payload used for Exception #6 re-anchoring and prompt rendering.
    pub anchor_json: String,
    /// Markdown review body authored by the user.
    pub body_md: String,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

/// Persisted diff review annotation row (`diff_annotations`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationRecord {
    /// Counts semantic edits independently of automatic coordinate shifts.
    pub revision: u64,
    /// Unique annotation identifier.
    pub id: AnnotationId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Repository-relative file path.
    pub file_path: String,
    /// Diff side targeted by the annotation (`old` or `new`).
    pub side: DiffSide,
    /// Diff comparison scope recorded when this annotation was created.
    pub scope: DiffScope,
    /// 1-based inclusive starting line number on `side`.
    pub start_line: u32,
    /// 1-based inclusive ending line number on `side` (`>= start_line`).
    pub end_line: u32,
    /// Deterministic hunk fingerprint associated with the anchored lines.
    pub hunk_fingerprint: String,
    /// Valid UTF-8 JSON anchor payload persisted in `diff_annotations.anchor_json`.
    pub anchor_json: String,
    /// Markdown review body authored by the user.
    pub body_md: String,
    /// Current lifecycle status (`open`, `sent`, `detached`, or `resolved`).
    pub status: AnnotationStatus,
    /// Thread that received this annotation via `annotation.send_batch`, if sent.
    pub sent_thread_id: Option<ThreadId>,
    /// Turn within `sent_thread_id` that received this annotation via `annotation.send_batch`, if sent.
    pub sent_turn_id: Option<TurnId>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Partial field update applied atomically by [`crate::Store::update_annotation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationPatch {
    /// Specifies the revision observed by the writer.
    pub expected_revision: u64,
    /// Selects user update or open-only reconciliation rules for the persisted annotation.
    pub actor: AnnotationTransitionActor,
    /// Updated 1-based inclusive starting line number.
    pub start_line: Option<u32>,
    /// Updated 1-based inclusive ending line number.
    pub end_line: Option<u32>,
    /// Updated hunk fingerprint.
    pub hunk_fingerprint: Option<String>,
    /// Updated valid UTF-8 JSON anchor payload.
    pub anchor_json: Option<String>,
    /// Updated Markdown review body.
    pub body_md: Option<String>,
    /// Updated annotation status.
    pub status: Option<AnnotationStatus>,
    /// Modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Five-column database projection for [`ThreadStatus`].
pub(crate) struct ThreadStatusColumns<'a> {
    pub(crate) status: &'static str,
    pub(crate) active_turn_id: Option<&'a str>,
    pub(crate) pending_approval_id: Option<&'a str>,
    pub(crate) error_code: Option<&'a str>,
    pub(crate) error_message: Option<&'a str>,
}

/// Maps a [`ThreadStatus`] into its five `threads` columns, clearing stale columns explicitly.
pub(crate) fn encode_thread_status(
    status: &ThreadStatus,
) -> Result<ThreadStatusColumns<'_>, StoreError> {
    let mut columns = ThreadStatusColumns {
        status: status.as_str(),
        active_turn_id: status.active_turn_id().map(TurnId::as_str),
        pending_approval_id: None,
        error_code: None,
        error_message: None,
    };
    match status {
        ThreadStatus::Idle | ThreadStatus::Ready | ThreadStatus::Running { .. } => {}
        ThreadStatus::NeedsDecision { approval_id, .. } => {
            columns.pending_approval_id = Some(approval_id.as_str());
        }
        ThreadStatus::Error { code, message } => {
            columns.error_code = Some(code);
            columns.error_message = Some(message);
        }
        _ => {
            return Err(StoreError::Database(format!(
                "unsupported ThreadStatus variant: {status:?}"
            )));
        }
    }
    Ok(columns)
}

/// Reconstructs a [`ThreadStatus`] from the five `threads` status columns.
pub(crate) fn decode_thread_status(
    status: &str,
    active_turn_id: Option<String>,
    pending_approval_id: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
) -> Result<ThreadStatus, StoreError> {
    match status {
        "idle" => {
            ensure_no_extra_status_columns(
                "idle",
                active_turn_id.as_deref(),
                pending_approval_id.as_deref(),
                error_code.as_deref(),
                error_message.as_deref(),
            )?;
            Ok(ThreadStatus::Idle)
        }
        "running" => {
            ensure_no_extra_status_columns(
                "running",
                None,
                pending_approval_id.as_deref(),
                error_code.as_deref(),
                error_message.as_deref(),
            )?;
            let raw_turn = active_turn_id.ok_or_else(|| StoreError::CorruptedData {
                location: "threads.active_turn_id",
                detail: "status='running' requires non-null active_turn_id".to_owned(),
            })?;
            let turn_id = TurnId::try_new(raw_turn).map_err(|err| StoreError::CorruptedData {
                location: "threads.active_turn_id",
                detail: err.to_string(),
            })?;
            Ok(ThreadStatus::Running { turn_id })
        }
        "needs_decision" => {
            ensure_no_extra_status_columns(
                "needs_decision",
                None,
                None,
                error_code.as_deref(),
                error_message.as_deref(),
            )?;
            let raw_turn = active_turn_id.ok_or_else(|| StoreError::CorruptedData {
                location: "threads.active_turn_id",
                detail: "status='needs_decision' requires non-null active_turn_id".to_owned(),
            })?;
            let raw_approval = pending_approval_id.ok_or_else(|| StoreError::CorruptedData {
                location: "threads.pending_approval_id",
                detail: "status='needs_decision' requires non-null pending_approval_id".to_owned(),
            })?;
            let turn_id = TurnId::try_new(raw_turn).map_err(|err| StoreError::CorruptedData {
                location: "threads.active_turn_id",
                detail: err.to_string(),
            })?;
            let approval_id =
                ApprovalId::try_new(raw_approval).map_err(|err| StoreError::CorruptedData {
                    location: "threads.pending_approval_id",
                    detail: err.to_string(),
                })?;
            Ok(ThreadStatus::NeedsDecision {
                turn_id,
                approval_id,
            })
        }
        "ready" => {
            ensure_no_extra_status_columns(
                "ready",
                active_turn_id.as_deref(),
                pending_approval_id.as_deref(),
                error_code.as_deref(),
                error_message.as_deref(),
            )?;
            Ok(ThreadStatus::Ready)
        }
        "error" => {
            ensure_no_extra_status_columns(
                "error",
                active_turn_id.as_deref(),
                pending_approval_id.as_deref(),
                None,
                None,
            )?;
            let code = error_code.ok_or_else(|| StoreError::CorruptedData {
                location: "threads.error_code",
                detail: "status='error' requires non-null error_code".to_owned(),
            })?;
            let message = error_message.ok_or_else(|| StoreError::CorruptedData {
                location: "threads.error_message",
                detail: "status='error' requires non-null error_message".to_owned(),
            })?;
            Ok(ThreadStatus::Error { code, message })
        }
        other => Err(StoreError::CorruptedData {
            location: "threads.status",
            detail: format!("unknown thread status: {other:?}"),
        }),
    }
}

fn ensure_no_extra_status_columns(
    status: &'static str,
    active_turn_id: Option<&str>,
    pending_approval_id: Option<&str>,
    error_code: Option<&str>,
    error_message: Option<&str>,
) -> Result<(), StoreError> {
    if active_turn_id.is_some()
        || pending_approval_id.is_some()
        || error_code.is_some()
        || error_message.is_some()
    {
        return Err(StoreError::CorruptedData {
            location: "threads",
            detail: format!("status='{status}' has unexpected non-null companion columns"),
        });
    }
    Ok(())
}

/// Committed side effects captured atomically when deleting an idle thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedThread {
    /// Workspace that owned the deleted thread.
    pub workspace_id: WorkspaceId,
    /// Surviving child threads whose `parent_thread_id` was cleared by `ON DELETE SET NULL`.
    pub detached_child_ids: Vec<ThreadId>,
    /// Surviving parent worker batches whose `worker_thread_id` references were cleared, reloaded post-delete.
    pub affected_worker_batches: Vec<WorkerBatchSummary>,
}

/// Binds the launch to a single durable request namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LaunchReceipt {
    /// Tracks a direct thread submission.
    Direct(ClientRequestId),
    /// Reserves the reviewed notes until delivery is resolved.
    AnnotationBatch(AnnotationBatchClaim),
}

impl LaunchReceipt {
    /// Returns the correlation key recorded on the user message.
    #[must_use]
    pub fn id(&self) -> &ClientRequestId {
        match self {
            Self::Direct(id) => id,
            Self::AnnotationBatch(batch) => &batch.client_request_id,
        }
    }
}

/// Describes the notes reserved atomically with a running turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationBatchClaim {
    /// Identifies the single-use submission.
    pub client_request_id: ClientRequestId,
    /// Scopes all selected notes to the destination workspace.
    pub workspace_id: WorkspaceId,
    /// Records the identity of the submitted payload.
    pub request_fingerprint: String,
    /// Specifies the versions of notes included in the prompt.
    pub items: Vec<AnnotationBatchItem>,
}

/// Pairs filtered notes with all outstanding deliveries from one read transaction.
#[derive(Debug)]
pub struct AnnotationSnapshot {
    /// Lists records matching the filters.
    pub annotations: Vec<AnnotationRecord>,
    /// Lists outstanding deliveries throughout the workspace.
    pub pending_batches: Vec<PendingAnnotationBatch>,
}

/// Returns the receipt and affected rows from a committed settlement.
#[derive(Debug)]
pub struct SettledBatch {
    /// Describes the final decision.
    pub receipt: AnnotationBatchReceipt,
    /// Lists affected records in request order.
    pub annotations: Vec<AnnotationRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_str_round_trips() {
        for kind in [EnvironmentKind::Local, EnvironmentKind::Ssh] {
            let parsed: EnvironmentKind = kind.as_str().parse().unwrap();
            assert_eq!(parsed, kind);
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert!("invalid".parse::<EnvironmentKind>().is_err());

        for kind in [
            VcsKind::GitWorktree,
            VcsKind::ProjectFolder,
            VcsKind::JjWorkspace,
        ] {
            let parsed: VcsKind = kind.as_str().parse().unwrap();
            assert_eq!(parsed, kind);
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert!("hg".parse::<VcsKind>().is_err());

        let all_events = [
            EventKind::UserMessage,
            EventKind::AssistantMessage,
            EventKind::Reasoning,
            EventKind::PlanUpdated,
            EventKind::AgentActivity,
            EventKind::ToolCall,
            EventKind::ToolResult,
            EventKind::ApprovalRequested,
            EventKind::ApprovalResolved,
            EventKind::QuestionAsked,
            EventKind::QuestionAnswered,
            EventKind::TurnStarted,
            EventKind::TurnCompleted,
            EventKind::TurnCancelled,
            EventKind::HandoffIn,
            EventKind::UsageReported,
            EventKind::Error,
        ];
        assert_eq!(all_events.len(), 17);
        for kind in all_events {
            let parsed: EventKind = kind.as_str().parse().unwrap();
            assert_eq!(parsed, kind);
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert!("unknown_event".parse::<EventKind>().is_err());
    }

    #[test]
    fn decode_thread_status_rejects_inconsistent_columns() {
        let missing_turn = decode_thread_status("running", None, None, None, None);
        assert!(matches!(
            missing_turn,
            Err(StoreError::CorruptedData { .. })
        ));

        let stale_error = decode_thread_status(
            "idle",
            None,
            None,
            Some("rate_limited".to_owned()),
            Some("slow down".to_owned()),
        );
        assert!(matches!(stale_error, Err(StoreError::CorruptedData { .. })));

        let missing_approval =
            decode_thread_status("needs_decision", Some("trn_1".to_owned()), None, None, None);
        assert!(matches!(
            missing_approval,
            Err(StoreError::CorruptedData { .. })
        ));
    }
}
