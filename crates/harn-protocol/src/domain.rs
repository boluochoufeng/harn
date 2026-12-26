//! Core domain enums and value structs shared across Harn crates and clients.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::ParseKindError;
use crate::ids::{ApprovalId, TurnId};

/// Supported agent runtime driver backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DriverKind {
    /// Native Codex `app-server --stdio` driver.
    Codex,
    /// Antigravity CLI driver.
    Agy,
    /// Qwen Code CLI driver.
    Qwen,
    /// Cursor Agent CLI driver.
    Cursor,
}

impl DriverKind {
    /// Returns the canonical `snake_case` identifier persisted in storage and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Qwen => "qwen",
            Self::Cursor => "cursor",
        }
    }
}

impl fmt::Display for DriverKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DriverKind {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "codex" => Ok(Self::Codex),
            "agy" => Ok(Self::Agy),
            "qwen" => Ok(Self::Qwen),
            "cursor" => Ok(Self::Cursor),
            other => Err(ParseKindError::new("DriverKind", other)),
        }
    }
}

/// Version-control workspace backing mode (`workspaces.vcs_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VcsKind {
    /// Dedicated Git worktree checkout.
    GitWorktree,
    /// Original Git project directory, preserved on removal.
    ProjectFolder,
    /// Original non-Git project directory, preserved on removal.
    PlainDirectory,
    /// Jujutsu (`jj`) workspace.
    JjWorkspace,
}

impl VcsKind {
    /// Returns whether the workspace is the protected project root (Git or plain directory).
    #[must_use]
    pub const fn is_project_folder(self) -> bool {
        matches!(self, Self::ProjectFolder | Self::PlainDirectory)
    }

    /// Returns whether the workspace is a non-Git project root directory.
    #[must_use]
    pub const fn is_plain_directory(self) -> bool {
        matches!(self, Self::PlainDirectory)
    }

    /// Returns `true` when Harn owns and manages this workspace's checkout directory on disk.
    #[must_use]
    pub const fn is_managed_worktree(self) -> bool {
        match self {
            Self::GitWorktree => true,
            Self::ProjectFolder | Self::PlainDirectory | Self::JjWorkspace => false,
        }
    }

    /// Returns the canonical `snake_case` identifier persisted in storage and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitWorktree => "git_worktree",
            Self::ProjectFolder => "project_folder",
            Self::PlainDirectory => "plain_directory",
            Self::JjWorkspace => "jj_workspace",
        }
    }
}

impl fmt::Display for VcsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for VcsKind {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "git_worktree" => Ok(Self::GitWorktree),
            "project_folder" => Ok(Self::ProjectFolder),
            "plain_directory" => Ok(Self::PlainDirectory),
            "jj_workspace" => Ok(Self::JjWorkspace),
            other => Err(ParseKindError::new("VcsKind", other)),
        }
    }
}

/// Canonical append-only event discriminator (`events.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventKind {
    /// Message authored by the user.
    UserMessage,
    /// Message emitted by the assistant.
    AssistantMessage,
    /// Model reasoning trace item.
    Reasoning,
    /// Full replacement of the structured steps for this turn.
    PlanUpdated,
    /// Neutral provider lifecycle activity persisted outside tool invocations.
    AgentActivity,
    /// Tool invocation requested by the model.
    ToolCall,
    /// Tool execution output returned to the model.
    ToolResult,
    /// Driver requested human approval before executing an action.
    ApprovalRequested,
    /// Human resolved a pending approval request.
    ApprovalResolved,
    /// Driver posed an interactive question to the user.
    QuestionAsked,
    /// Human answered a pending interactive question.
    QuestionAnswered,
    /// Agent turn began execution.
    TurnStarted,
    /// Agent turn finished execution.
    TurnCompleted,
    /// Agent turn was cancelled by user action.
    TurnCancelled,
    /// Deterministic hand-off context injected into a target thread.
    HandoffIn,
    /// Records a batch on its parent.
    WorkerDispatched,
    /// Starts an assigned child turn.
    WorkerBrief,
    /// Delivers results to the parent.
    WorkerWake,
    /// Token or cost usage report emitted by a driver.
    UsageReported,
    /// Structured runtime error recorded on the thread.
    Error,
}

impl EventKind {
    /// Returns the canonical `snake_case` identifier persisted in `events.kind` and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserMessage => "user_message",
            Self::AssistantMessage => "assistant_message",
            Self::Reasoning => "reasoning",
            Self::PlanUpdated => "plan_updated",
            Self::AgentActivity => "agent_activity",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
            Self::ApprovalRequested => "approval_requested",
            Self::ApprovalResolved => "approval_resolved",
            Self::QuestionAsked => "question_asked",
            Self::QuestionAnswered => "question_answered",
            Self::TurnStarted => "turn_started",
            Self::TurnCompleted => "turn_completed",
            Self::TurnCancelled => "turn_cancelled",
            Self::HandoffIn => "handoff_in",
            Self::WorkerDispatched => "worker_dispatched",
            Self::WorkerBrief => "worker_brief",
            Self::WorkerWake => "worker_wake",
            Self::UsageReported => "usage_reported",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EventKind {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "user_message" => Ok(Self::UserMessage),
            "assistant_message" => Ok(Self::AssistantMessage),
            "reasoning" => Ok(Self::Reasoning),
            "plan_updated" => Ok(Self::PlanUpdated),
            "agent_activity" => Ok(Self::AgentActivity),
            "tool_call" => Ok(Self::ToolCall),
            "tool_result" => Ok(Self::ToolResult),
            "approval_requested" => Ok(Self::ApprovalRequested),
            "approval_resolved" => Ok(Self::ApprovalResolved),
            "question_asked" => Ok(Self::QuestionAsked),
            "question_answered" => Ok(Self::QuestionAnswered),
            "turn_started" => Ok(Self::TurnStarted),
            "turn_completed" => Ok(Self::TurnCompleted),
            "turn_cancelled" => Ok(Self::TurnCancelled),
            "handoff_in" => Ok(Self::HandoffIn),
            "worker_dispatched" => Ok(Self::WorkerDispatched),
            "worker_brief" => Ok(Self::WorkerBrief),
            "worker_wake" => Ok(Self::WorkerWake),
            "usage_reported" => Ok(Self::UsageReported),
            "error" => Ok(Self::Error),
            other => Err(ParseKindError::new("EventKind", other)),
        }
    }
}

/// Deterministic lifecycle state of a conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ThreadStatus {
    /// No active turn and no unread completion or error.
    Idle,
    /// An agent turn is currently executing.
    Running {
        /// Active turn identifier.
        turn_id: TurnId,
    },
    /// Execution is blocked waiting for human approval or input.
    NeedsDecision {
        /// Active turn identifier.
        turn_id: TurnId,
        /// Pending approval or question identifier.
        approval_id: ApprovalId,
    },
    /// A turn completed while unfocused and is awaiting user review.
    Ready,
    /// The latest turn terminated with a structured error.
    Error {
        /// Structured machine-readable error code.
        code: String,
        /// Human-readable error summary.
        message: String,
    },
}

/// Explains why a proposed thread lifecycle change was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ThreadTransitionError {
    /// Rejects an edge outside the thread lifecycle.
    #[error("transition {from} -> {to} is not permitted")]
    NotPermitted {
        /// Names the starting state.
        from: &'static str,
        /// Names the requested state.
        to: &'static str,
    },
    /// Prevents a decision from switching the active turn.
    #[error(
        "transition {from} -> {to} must preserve active turn_id (current={current}, next={next})"
    )]
    TurnMismatch {
        /// Names the starting state.
        from: &'static str,
        /// Names the requested state.
        to: &'static str,
        /// Identifies the turn that owns the thread.
        current: TurnId,
        /// Identifies the conflicting turn.
        next: TurnId,
    },
}

impl ThreadStatus {
    /// Returns the canonical state tag used on the wire and in storage.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running { .. } => "running",
            Self::NeedsDecision { .. } => "needs_decision",
            Self::Ready => "ready",
            Self::Error { .. } => "error",
        }
    }

    /// Returns whether a new turn can claim this thread.
    #[must_use]
    pub const fn is_launchable(&self) -> bool {
        self.active_turn_id().is_none()
    }

    /// Identifies the executing turn, including while awaiting a decision.
    #[must_use]
    pub const fn active_turn_id(&self) -> Option<&TurnId> {
        match self {
            Self::Running { turn_id } | Self::NeedsDecision { turn_id, .. } => Some(turn_id),
            Self::Idle | Self::Ready | Self::Error { .. } => None,
        }
    }

    /// Checks a lifecycle transition, including turn identity across decisions.
    ///
    /// # Errors
    ///
    /// Returns the rejection reason for an illegal edge or a changed active turn.
    pub fn validate_transition(&self, next: &Self) -> Result<(), ThreadTransitionError> {
        match (self, next) {
            (_, Self::Running { .. }) if self.is_launchable() => Ok(()),
            (Self::Ready | Self::Error { .. }, Self::Idle)
            | (
                Self::Running { .. } | Self::NeedsDecision { .. },
                Self::Ready | Self::Idle | Self::Error { .. },
            ) => Ok(()),
            (Self::Running { turn_id: current }, Self::NeedsDecision { turn_id, .. })
            | (
                Self::NeedsDecision {
                    turn_id: current, ..
                },
                Self::Running { turn_id },
            ) => {
                if current == turn_id {
                    Ok(())
                } else {
                    Err(ThreadTransitionError::TurnMismatch {
                        from: self.as_str(),
                        to: next.as_str(),
                        current: current.clone(),
                        next: turn_id.clone(),
                    })
                }
            }
            _ => Err(ThreadTransitionError::NotPermitted {
                from: self.as_str(),
                to: next.as_str(),
            }),
        }
    }
}

/// User decision resolving a pending agent approval or confirmation request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "decision", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalDecision {
    /// Approve only the current action.
    AllowOnce,
    /// Approve this action class for the remainder of the session.
    AllowSession,
    /// Select a driver-native [`crate::ApprovalOption::option_id`] verbatim (for example,
    /// ACP `"proceed_always_and_save"` or Codex `"accept"`).
    SelectOption {
        /// Driver-native option identifier from the pending [`crate::ApprovalOption`] list.
        option_id: String,
    },
    /// Reject the action, optionally recording a human explanation.
    Deny {
        /// Optional explanation persisted in the canonical event stream.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Workspace removal safety policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RemoveMode {
    /// Reject removal of dirty, locked or submodule-bearing worktrees.
    #[default]
    Safe,
    /// Discard uncommitted changes and force removal.
    Force,
}

/// Aggregated counts of threads requiring attention in the Focus Bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FocusCounts {
    /// Threads blocked on human approval or input.
    pub needs_decision: u32,
    /// Threads with an unread completed turn.
    pub ready: u32,
    /// Threads currently in an error state.
    pub error: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_matrix_enforces_turn_id_continuity() {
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

        assert!(running_t1.validate_transition(&needs_t1).is_ok());
        assert!(needs_t1.validate_transition(&running_t1).is_ok());
        assert!(needs_t1.validate_transition(&ThreadStatus::Ready).is_ok());
        assert!(matches!(
            running_t1.validate_transition(&needs_t2),
            Err(ThreadTransitionError::TurnMismatch { .. })
        ));
        assert!(needs_t1.validate_transition(&running_t2).is_err());
        assert!(running_t1.validate_transition(&running_t1).is_err());
        assert!(matches!(
            running_t1.validate_transition(&running_t2),
            Err(ThreadTransitionError::NotPermitted { .. })
        ));
    }
}
