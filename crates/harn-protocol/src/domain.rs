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
    /// Generic Agent Client Protocol (ACP) driver.
    Acp,
}

impl DriverKind {
    /// Returns the canonical `snake_case` identifier persisted in storage and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Acp => "acp",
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
            "acp" => Ok(Self::Acp),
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
    /// Existing Git branch or local directory workspace.
    GitBranch,
    /// Jujutsu (`jj`) workspace.
    JjWorkspace,
}

impl VcsKind {
    /// Returns the canonical `snake_case` identifier persisted in storage and wire frames.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitWorktree => "git_worktree",
            Self::GitBranch => "git_branch",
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
            "git_branch" => Ok(Self::GitBranch),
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
    /// Message emitted by the assistant (streaming delta or completed item).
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
    /// Reject removal when uncommitted changes or child workspaces exist.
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
