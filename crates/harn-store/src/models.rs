//! Domain storage enums, record structs, and thread state-machine rules.

use std::fmt;
use std::str::FromStr;

use harn_protocol::{
    AnnotationId, AnnotationStatus, ApprovalId, DiffScope, DiffSide, DriverKind, EnvironmentId,
    EventKind, EventSeq, ParseKindError, ProjectId, ProviderInstanceId, ThreadId, ThreadStatus,
    TurnId, VcsKind, WorkspaceId,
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

/// Persisted repository project row (`projects`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecord {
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

/// Input specification for inserting a provider account instance (`provider_instances`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProviderInstance {
    /// Unique provider instance identifier.
    pub id: ProviderInstanceId,
    /// Agent runtime driver backend.
    pub driver_kind: DriverKind,
    /// Optional ACP registry identifier or local command name when `driver_kind` is ACP.
    pub acp_registry_id: Option<String>,
    /// Human-readable account label.
    pub label: String,
    /// Optional isolated credential home directory (`None` uses the host default).
    pub isolated_home_dir: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

/// Persisted provider account instance row (`provider_instances`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInstanceRecord {
    /// Unique provider instance identifier.
    pub id: ProviderInstanceId,
    /// Agent runtime driver backend.
    pub driver_kind: DriverKind,
    /// Optional ACP registry identifier or local command name.
    pub acp_registry_id: Option<String>,
    /// Human-readable account label.
    pub label: String,
    /// Optional isolated credential home directory.
    pub isolated_home_dir: Option<String>,
    /// Instructions appended when the next provider session connects.
    pub system_prompt_append: Option<String>,
    /// Latest serialized quota snapshot JSON, if fetched.
    pub quota_snapshot_json: Option<String>,
    /// Timestamp of the latest quota snapshot in Unix epoch milliseconds.
    pub quota_updated_at_ms: Option<i64>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Input specification for inserting a new conversation thread (`threads`).
///
/// Newly created threads always start in [`ThreadStatus::Idle`] with zero accumulated tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThread {
    /// Unique thread identifier.
    pub id: ThreadId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Optional parent thread identifier (for example, hand-off lineage).
    pub parent_thread_id: Option<ThreadId>,
    /// Provider account instance backing this thread.
    pub provider_instance_id: ProviderInstanceId,
    /// Selected model identifier.
    pub model_id: String,
    /// Driver-native permission mode name (for example, `"ask"`).
    pub permission_mode: String,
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
    /// Unique thread identifier.
    pub id: ThreadId,
    /// Owning workspace identifier.
    pub workspace_id: WorkspaceId,
    /// Optional parent thread identifier.
    pub parent_thread_id: Option<ThreadId>,
    /// Provider account instance backing this thread.
    pub provider_instance_id: ProviderInstanceId,
    /// Selected model identifier.
    pub model_id: String,
    /// Driver-native permission mode name.
    pub permission_mode: String,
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

/// Input event to append to the canonical event stream (`events`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// Owning thread identifier.
    pub thread_id: ThreadId,
    /// Optional turn identifier associated with this event.
    pub turn_id: Option<TurnId>,
    /// Canonical event discriminator.
    pub kind: EventKind,
    /// Valid UTF-8 JSON payload persisted in `events.payload_json`.
    pub payload_json: String,
    /// Event creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
}

impl NewEvent {
    /// Constructs a [`NewEvent`] by serializing a typed payload to JSON.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Json`] if `payload` cannot be serialized to JSON.
    pub fn from_payload<T: Serialize>(
        thread_id: ThreadId,
        turn_id: Option<TurnId>,
        kind: EventKind,
        payload: &T,
        created_at_ms: i64,
    ) -> Result<Self, StoreError> {
        let payload_json = serde_json::to_string(payload)?;
        Ok(Self {
            thread_id,
            turn_id,
            kind,
            payload_json,
            created_at_ms,
        })
    }

    /// Constructs a [`NewEvent`] from raw JSON payload bytes, replacing invalid UTF-8 sequences
    /// with `U+FFFD` via [`String::from_utf8_lossy`] and validating that the sanitized text is
    /// syntactically valid JSON.
    ///
    /// For raw non-JSON command output bytes, sanitize with [`String::from_utf8_lossy`] and
    /// serialize into a structured JSON object via [`NewEvent::from_payload`].
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Json`] if the sanitized bytes are not valid JSON.
    pub fn from_lossy_payload(
        thread_id: ThreadId,
        turn_id: Option<TurnId>,
        kind: EventKind,
        raw_payload: &[u8],
        created_at_ms: i64,
    ) -> Result<Self, StoreError> {
        let payload_json = String::from_utf8_lossy(raw_payload).into_owned();
        validate_event_payload_json(&payload_json)?;
        Ok(Self {
            thread_id,
            turn_id,
            kind,
            payload_json,
            created_at_ms,
        })
    }
}

/// Validates that `payload_json` is syntactically valid UTF-8 JSON without allocating a DOM.
pub(crate) fn validate_event_payload_json(payload_json: &str) -> Result<(), StoreError> {
    serde_json::from_str::<serde::de::IgnoredAny>(payload_json)?;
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
    /// Canonical event discriminator.
    pub kind: EventKind,
    /// Valid UTF-8 JSON payload persisted in `events.payload_json`.
    pub payload_json: String,
    /// Event creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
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
    match status {
        ThreadStatus::Idle => Ok(ThreadStatusColumns {
            status: "idle",
            active_turn_id: None,
            pending_approval_id: None,
            error_code: None,
            error_message: None,
        }),
        ThreadStatus::Running { turn_id } => Ok(ThreadStatusColumns {
            status: "running",
            active_turn_id: Some(turn_id.as_str()),
            pending_approval_id: None,
            error_code: None,
            error_message: None,
        }),
        ThreadStatus::NeedsDecision {
            turn_id,
            approval_id,
        } => Ok(ThreadStatusColumns {
            status: "needs_decision",
            active_turn_id: Some(turn_id.as_str()),
            pending_approval_id: Some(approval_id.as_str()),
            error_code: None,
            error_message: None,
        }),
        ThreadStatus::Ready => Ok(ThreadStatusColumns {
            status: "ready",
            active_turn_id: None,
            pending_approval_id: None,
            error_code: None,
            error_message: None,
        }),
        ThreadStatus::Error { code, message } => Ok(ThreadStatusColumns {
            status: "error",
            active_turn_id: None,
            pending_approval_id: None,
            error_code: Some(code.as_str()),
            error_message: Some(message.as_str()),
        }),
        _ => Err(StoreError::Database(format!(
            "unsupported ThreadStatus variant: {status:?}"
        ))),
    }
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

/// Returns a concise label for a [`ThreadStatus`] variant for diagnostics.
pub(crate) fn status_label(status: &ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Idle => "idle",
        ThreadStatus::Running { .. } => "running",
        ThreadStatus::NeedsDecision { .. } => "needs_decision",
        ThreadStatus::Ready => "ready",
        ThreadStatus::Error { .. } => "error",
        _ => "unknown",
    }
}

/// Validates a thread lifecycle transition against the §3.1/§3.2 transition matrix.
pub(crate) fn validate_thread_status_transition(
    thread_id: &ThreadId,
    current: &ThreadStatus,
    next: &ThreadStatus,
) -> Result<(), StoreError> {
    match (current, next) {
        (
            ThreadStatus::Idle | ThreadStatus::Ready | ThreadStatus::Error { .. },
            ThreadStatus::Running { .. },
        )
        | (
            ThreadStatus::Ready | ThreadStatus::Error { .. } | ThreadStatus::NeedsDecision { .. },
            ThreadStatus::Idle,
        )
        | (ThreadStatus::NeedsDecision { .. }, ThreadStatus::Error { .. })
        | (
            ThreadStatus::Running { .. },
            ThreadStatus::Ready | ThreadStatus::Idle | ThreadStatus::Error { .. },
        ) => Ok(()),
        (
            ThreadStatus::Running { turn_id: cur_turn },
            ThreadStatus::NeedsDecision {
                turn_id: next_turn, ..
            },
        )
        | (
            ThreadStatus::NeedsDecision {
                turn_id: cur_turn, ..
            },
            ThreadStatus::Running { turn_id: next_turn },
        ) => {
            if cur_turn == next_turn {
                Ok(())
            } else {
                Err(StoreError::InvalidStateTransition {
                    thread_id: thread_id.clone(),
                    reason: format!(
                        "transition {} -> {} must preserve active turn_id (current={cur_turn}, next={next_turn})",
                        status_label(current),
                        status_label(next)
                    ),
                })
            }
        }
        _ => Err(StoreError::InvalidStateTransition {
            thread_id: thread_id.clone(),
            reason: format!(
                "transition {} -> {} is not permitted",
                status_label(current),
                status_label(next)
            ),
        }),
    }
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
            VcsKind::GitBranch,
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
    fn transition_matrix_enforces_turn_id_continuity() {
        let tid = ThreadId::try_new("thr_1").unwrap();
        let turn1 = TurnId::try_new("trn_1").unwrap();
        let turn2 = TurnId::try_new("trn_2").unwrap();
        let approval = ApprovalId::try_new("apr_1").unwrap();

        let running_t1 = ThreadStatus::Running {
            turn_id: turn1.clone(),
        };
        let needs_t1 = ThreadStatus::NeedsDecision {
            turn_id: turn1,
            approval_id: approval.clone(),
        };
        let needs_t2 = ThreadStatus::NeedsDecision {
            turn_id: turn2.clone(),
            approval_id: approval,
        };
        let running_t2 = ThreadStatus::Running { turn_id: turn2 };

        assert!(validate_thread_status_transition(&tid, &running_t1, &needs_t1).is_ok());
        assert!(validate_thread_status_transition(&tid, &needs_t1, &running_t1).is_ok());
        assert!(validate_thread_status_transition(&tid, &running_t1, &needs_t2).is_err());
        assert!(validate_thread_status_transition(&tid, &needs_t1, &running_t2).is_err());
        assert!(validate_thread_status_transition(&tid, &running_t1, &running_t1).is_err());
        assert!(validate_thread_status_transition(&tid, &running_t1, &running_t2).is_err());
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
