//! Strongly-typed canonical thread event payloads and store serialization helpers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::{
    AgentActivity, ApprovalAction, ApprovalOption, AssistantMessagePhase, FileChangeEntry,
    PlanStep, QuestionItem, ToolAutoReview, ToolCallInput, ToolCallKind, ToolCallStatus,
    UsageReport,
};
use crate::domain::{ApprovalDecision, EventKind};
use crate::error::ProtocolError;
use crate::ids::{ApprovalId, TurnId};
use crate::thread::PromptContext;

/// Message authored by the user to start or continue a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UserMessageEvent {
    /// Complete serialized user prompt text submitted to the agent.
    pub text: String,
    /// Original composer content for display, separate from the serialized agent prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub context: Option<PromptContext>,
}

/// Assistant message payload: either an incremental chunk or a completed message item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "stage", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AssistantMessageEvent {
    /// Incremental streaming text chunk for an in-flight assistant message.
    Delta {
        /// Provider-native message item identifier.
        item_id: String,
        /// Incremental text chunk.
        delta: String,
        /// Delivery phase (`commentary` vs `final_answer`), when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        phase: Option<AssistantMessagePhase>,
    },
    /// Completed assistant message item replacing any prior deltas for `item_id`.
    Completed {
        /// Provider-native message item identifier.
        item_id: String,
        /// Full assistant message text.
        text: String,
        /// Delivery phase (`commentary` vs `final_answer`), when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        phase: Option<AssistantMessagePhase>,
    },
}

/// Model reasoning summary payload: either an incremental chunk or completed summary parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "stage", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReasoningEvent {
    /// Incremental reasoning summary chunk for a specific summary section.
    Delta {
        /// Provider-native reasoning item identifier.
        item_id: String,
        /// Zero-based index of the reasoning summary section.
        summary_index: u32,
        /// Incremental summary text chunk.
        delta: String,
    },
    /// Completed reasoning item carrying ordered summary sections.
    Completed {
        /// Provider-native reasoning item identifier.
        item_id: String,
        /// Ordered reasoning summary sections.
        summary_parts: Vec<String>,
    },
}

/// Full replacement snapshot of the structured plan for the active turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PlanUpdatedEvent {
    /// Ordered plan checklist steps in provider order.
    pub steps: Vec<PlanStep>,
    /// Optional provider explanation or standalone Markdown plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub explanation: Option<String>,
}

/// Neutral provider lifecycle activity persisted outside tool invocation counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AgentActivityEvent {
    /// Provider-native or synthetic activity identifier for in-place phase updates.
    pub activity_id: String,
    /// Structured lifecycle activity payload.
    pub activity: AgentActivity,
}

/// Tool invocation started or proposed ahead of approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ToolCallEvent {
    /// Opaque provider-native tool call identifier.
    pub tool_call_id: String,
    /// High-level tool category.
    pub kind: ToolCallKind,
    /// Structured invocation input details.
    pub input: ToolCallInput,
}

/// Tool execution output: either a streaming output chunk or terminal completion metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "stage", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolResultEvent {
    /// Incremental stdout/stderr chunk streamed from an active tool call.
    Delta {
        /// Opaque provider-native tool call identifier.
        tool_call_id: String,
        /// Incremental output text chunk.
        delta: String,
    },
    /// Terminal execution outcome for a tool call.
    Completed {
        /// Opaque provider-native tool call identifier.
        tool_call_id: String,
        /// High-level tool category.
        kind: ToolCallKind,
        /// Terminal execution status.
        status: ToolCallStatus,
        /// Aggregated textual output, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        output: Option<String>,
        /// Subprocess exit code for command executions, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        exit_code: Option<i32>,
        /// Execution duration in milliseconds, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        duration_ms: Option<u64>,
        /// Applied file changes for file-change tool calls.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        file_changes: Vec<FileChangeEntry>,
        /// Refined invocation details when completion supplies richer metadata than start.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        input: Option<Box<ToolCallInput>>,
        /// Provider automatic review recorded independently of execution status.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        auto_review: Option<Box<ToolAutoReview>>,
    },
}

/// Human approval requested before executing a proposed action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ApprovalRequestedEvent {
    /// Correlation identifier passed back to `thread.resolve_approval`.
    pub approval_id: ApprovalId,
    /// Associated tool call identifier, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tool_call_id: Option<String>,
    /// Structured summary of the action awaiting approval.
    pub action: ApprovalAction,
    /// Driver-native approval options preserved verbatim for UI rendering.
    pub options: Vec<ApprovalOption>,
    /// Provider automatic review that escalated to this prompt, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub auto_review: Option<ToolAutoReview>,
}

/// Actor and outcome that resolved a pending approval request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "by", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalResolution {
    /// Resolved explicitly by a user decision via `thread.resolve_approval`.
    User {
        /// User decision delivered back to the agent driver.
        decision: ApprovalDecision,
    },
    /// Resolved autonomously or cancelled on the provider side.
    Provider,
}

/// Resolution record for a previously pending approval prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ApprovalResolvedEvent {
    /// Identifier of the resolved approval request.
    pub approval_id: ApprovalId,
    /// Actor and outcome that resolved the approval.
    pub resolution: ApprovalResolution,
}

/// Structured user-input questions posed during a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuestionAskedEvent {
    /// Correlation identifier passed back to `thread.answer_question`.
    pub approval_id: ApprovalId,
    /// Associated tool call identifier, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tool_call_id: Option<String>,
    /// Whether turn execution is blocked awaiting answers.
    pub is_blocking: bool,
    /// Ordered structured questions presented to the user.
    pub questions: Vec<QuestionItem>,
}

/// User answers submitted for a previously asked question prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuestionAnsweredEvent {
    /// Identifier of the answered question prompt.
    pub approval_id: ApprovalId,
    /// Map of `QuestionItem.id` to selected or entered answer strings (secret answers redacted).
    pub answers: BTreeMap<String, Vec<String>>,
}

/// Turn execution began on the agent session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TurnStartedEvent {
    /// Canonical turn identifier.
    pub turn_id: TurnId,
}

/// Turn completed execution cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TurnCompletedEvent {
    /// Canonical turn identifier.
    pub turn_id: TurnId,
    /// Turn execution duration in milliseconds, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duration_ms: Option<u64>,
}

/// Turn was cancelled by user action or driver interruption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TurnCancelledEvent {
    /// Canonical turn identifier.
    pub turn_id: TurnId,
    /// Turn execution duration in milliseconds before cancellation, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duration_ms: Option<u64>,
}

/// Deterministic hand-off context injected into a target thread.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HandoffInEvent {
    /// Title of the originating thread, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub source_thread_title: Option<String>,
    /// Filesystem path to the captured hand-off snapshot, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snapshot_path: Option<String>,
    /// Permission mode downgraded during hand-off, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub downgraded_permission_mode: Option<String>,
    /// Human-readable summary of handed-off context, if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub summary: Option<String>,
}

/// Token and context-window usage report recorded for a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsageReportedEvent {
    /// Provider-native session identifier used when rehydrating cumulative usage ledgers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub provider_session_id: Option<String>,
    /// Structured token and context-window metrics.
    pub usage: UsageReport,
    /// Incremental input token delta accounted to this event.
    pub delta_input_tokens: u64,
    /// Incremental output token delta accounted to this event.
    pub delta_output_tokens: u64,
}

/// Structured runtime or turn error persisted in the canonical event stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ErrorEvent {
    /// Machine-readable error code (for example, `"rate_limited"`, `"transient_error"`).
    pub code: String,
    /// Human-readable error summary.
    pub message: String,
    /// Whether the error is retryable and non-terminal (`false` ends the turn in `error`).
    pub transient: bool,
    /// Optional supplementary diagnostic details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub additional_details: Option<String>,
    /// Optional Unix epoch timestamp in milliseconds when a rate-limit window resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reset_at_ms: Option<i64>,
    /// Optional configured memory limit in MiB for `cgroup_oom` failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub limit_mb: Option<u64>,
    /// Optional user-facing install or login hint for `driver_unavailable` failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub install_hint: Option<String>,
}

/// Strongly-typed canonical event discriminator and payload shared across storage, RPC, CLI, and Web.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventPayload {
    /// Message authored by the user.
    UserMessage(UserMessageEvent),
    /// Message emitted by the assistant (streaming delta or completed item).
    AssistantMessage(AssistantMessageEvent),
    /// Model reasoning summary item (streaming delta or completed summary parts).
    Reasoning(ReasoningEvent),
    /// Full replacement of the structured plan for the active turn.
    PlanUpdated(PlanUpdatedEvent),
    /// Neutral provider lifecycle activity persisted outside tool invocations.
    AgentActivity(AgentActivityEvent),
    /// Tool invocation started or proposed by the model.
    ToolCall(ToolCallEvent),
    /// Tool execution output (streaming delta or terminal result).
    ToolResult(ToolResultEvent),
    /// Driver requested human approval before executing an action.
    ApprovalRequested(ApprovalRequestedEvent),
    /// Pending approval was resolved by the user or provider.
    ApprovalResolved(ApprovalResolvedEvent),
    /// Driver posed structured interactive questions to the user.
    QuestionAsked(QuestionAskedEvent),
    /// User answered a pending interactive question prompt.
    QuestionAnswered(QuestionAnsweredEvent),
    /// Agent turn began execution.
    TurnStarted(TurnStartedEvent),
    /// Agent turn completed execution cleanly.
    TurnCompleted(TurnCompletedEvent),
    /// Agent turn was cancelled by user action or interruption.
    TurnCancelled(TurnCancelledEvent),
    /// Deterministic hand-off context injected into a target thread.
    HandoffIn(HandoffInEvent),
    /// Token or context-window usage report recorded for the thread.
    UsageReported(UsageReportedEvent),
    /// Structured runtime or turn error recorded on the thread.
    Error(ErrorEvent),
}

impl EventPayload {
    /// Returns the canonical [`EventKind`] discriminator matching this variant.
    #[must_use]
    pub const fn kind(&self) -> EventKind {
        match self {
            Self::UserMessage(_) => EventKind::UserMessage,
            Self::AssistantMessage(_) => EventKind::AssistantMessage,
            Self::Reasoning(_) => EventKind::Reasoning,
            Self::PlanUpdated(_) => EventKind::PlanUpdated,
            Self::AgentActivity(_) => EventKind::AgentActivity,
            Self::ToolCall(_) => EventKind::ToolCall,
            Self::ToolResult(_) => EventKind::ToolResult,
            Self::ApprovalRequested(_) => EventKind::ApprovalRequested,
            Self::ApprovalResolved(_) => EventKind::ApprovalResolved,
            Self::QuestionAsked(_) => EventKind::QuestionAsked,
            Self::QuestionAnswered(_) => EventKind::QuestionAnswered,
            Self::TurnStarted(_) => EventKind::TurnStarted,
            Self::TurnCompleted(_) => EventKind::TurnCompleted,
            Self::TurnCancelled(_) => EventKind::TurnCancelled,
            Self::HandoffIn(_) => EventKind::HandoffIn,
            Self::UsageReported(_) => EventKind::UsageReported,
            Self::Error(_) => EventKind::Error,
        }
    }

    /// Returns `true` when this event carries an incremental streaming delta chunk.
    #[must_use]
    pub const fn is_delta(&self) -> bool {
        matches!(
            self,
            Self::AssistantMessage(AssistantMessageEvent::Delta { .. })
                | Self::Reasoning(ReasoningEvent::Delta { .. })
                | Self::ToolResult(ToolResultEvent::Delta { .. })
        )
    }

    /// Splits this payload into its canonical [`EventKind`] and inner JSON payload string for
    /// storage in `events(kind, payload_json)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::Json`] if the inner payload cannot be serialized to JSON.
    pub fn to_kind_and_json(&self) -> Result<(EventKind, String), ProtocolError> {
        let json = match self {
            Self::UserMessage(p) => serde_json::to_string(p)?,
            Self::AssistantMessage(p) => serde_json::to_string(p)?,
            Self::Reasoning(p) => serde_json::to_string(p)?,
            Self::PlanUpdated(p) => serde_json::to_string(p)?,
            Self::AgentActivity(p) => serde_json::to_string(p)?,
            Self::ToolCall(p) => serde_json::to_string(p)?,
            Self::ToolResult(p) => serde_json::to_string(p)?,
            Self::ApprovalRequested(p) => serde_json::to_string(p)?,
            Self::ApprovalResolved(p) => serde_json::to_string(p)?,
            Self::QuestionAsked(p) => serde_json::to_string(p)?,
            Self::QuestionAnswered(p) => serde_json::to_string(p)?,
            Self::TurnStarted(p) => serde_json::to_string(p)?,
            Self::TurnCompleted(p) => serde_json::to_string(p)?,
            Self::TurnCancelled(p) => serde_json::to_string(p)?,
            Self::HandoffIn(p) => serde_json::to_string(p)?,
            Self::UsageReported(p) => serde_json::to_string(p)?,
            Self::Error(p) => serde_json::to_string(p)?,
        };
        Ok((self.kind(), json))
    }

    /// Reconstructs a validated [`EventPayload`] from persisted `events.kind` and `events.payload_json`.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::Json`] if `payload_json` is malformed or violates the schema
    /// required for `kind`.
    pub fn from_kind_and_json(kind: EventKind, payload_json: &str) -> Result<Self, ProtocolError> {
        let payload = match kind {
            EventKind::UserMessage => Self::UserMessage(serde_json::from_str(payload_json)?),
            EventKind::AssistantMessage => {
                Self::AssistantMessage(serde_json::from_str(payload_json)?)
            }
            EventKind::Reasoning => Self::Reasoning(serde_json::from_str(payload_json)?),
            EventKind::PlanUpdated => Self::PlanUpdated(serde_json::from_str(payload_json)?),
            EventKind::AgentActivity => Self::AgentActivity(serde_json::from_str(payload_json)?),
            EventKind::ToolCall => Self::ToolCall(serde_json::from_str(payload_json)?),
            EventKind::ToolResult => Self::ToolResult(serde_json::from_str(payload_json)?),
            EventKind::ApprovalRequested => {
                Self::ApprovalRequested(serde_json::from_str(payload_json)?)
            }
            EventKind::ApprovalResolved => {
                Self::ApprovalResolved(serde_json::from_str(payload_json)?)
            }
            EventKind::QuestionAsked => Self::QuestionAsked(serde_json::from_str(payload_json)?),
            EventKind::QuestionAnswered => {
                Self::QuestionAnswered(serde_json::from_str(payload_json)?)
            }
            EventKind::TurnStarted => Self::TurnStarted(serde_json::from_str(payload_json)?),
            EventKind::TurnCompleted => Self::TurnCompleted(serde_json::from_str(payload_json)?),
            EventKind::TurnCancelled => Self::TurnCancelled(serde_json::from_str(payload_json)?),
            EventKind::HandoffIn => Self::HandoffIn(serde_json::from_str(payload_json)?),
            EventKind::UsageReported => Self::UsageReported(serde_json::from_str(payload_json)?),
            EventKind::Error => Self::Error(serde_json::from_str(payload_json)?),
        };
        Ok(payload)
    }
}
