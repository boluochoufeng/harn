//! Normalized events emitted by heterogeneous [`crate::AgentSession`] implementations.

use harn_protocol::{
    AgentActivity, ApprovalAction, ApprovalId, ApprovalOption, AssistantMessagePhase,
    FileChangeEntry, PlanStep, QuotaSnapshot, ToolAutoReview, TurnId, UsageReport,
};
pub use harn_protocol::{QuestionItem, QuestionOption};
use serde::Serialize;
use serde_json::Value;

/// High-level category of an agent tool invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCallKind {
    /// Shell or subprocess command execution.
    CommandExecution,
    /// File creation, modification, move, or deletion.
    FileChange,
    /// File or directory read operation reported by the protocol.
    Read,
    /// Codebase or filesystem search operation reported by the protocol.
    Search,
    /// Network or documentation fetch operation reported by the protocol.
    Fetch,
    /// Dedicated reasoning or planning tool step reported by the protocol.
    Think,
    /// Sub-agent delegation or coordination tool invocation.
    SubAgent,
    /// Image generation tool invocation.
    ImageGeneration,
    /// Generic or MCP tool invocation.
    Generic,
}

/// Structured action classification reported by the agent for a shell command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum CommandAction {
    /// File read operation classified by the provider (`read`).
    Read {
        /// Display filename reported by the provider, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Target file path reported by the provider.
        path: String,
        /// Unwrapped sub-command string, if reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    /// Directory listing operation classified by the provider (`listFiles`).
    ListFiles {
        /// Target directory path reported by the provider, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Unwrapped sub-command string, if reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    /// Code or file search operation classified by the provider (`search`).
    Search {
        /// Search query or pattern reported by the provider, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        /// Target search path reported by the provider, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Unwrapped sub-command string, if reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    /// Unclassified shell command execution (`unknown`).
    Run {
        /// Unwrapped command line reported by the provider.
        command: String,
    },
}

/// Terminal execution outcome of a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCallStatus {
    /// Tool completed successfully.
    Completed,
    /// User declined approval for this tool call.
    Declined,
    /// Tool execution failed.
    Failed,
    /// Tool execution was cancelled or interrupted.
    Cancelled,
}

/// Structured input details captured when a tool call begins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCallInput {
    /// Shell command invocation.
    Command {
        /// Command line proposed or launched by the agent.
        command: String,
        /// Working directory for the command, if reported.
        cwd: Option<String>,
        /// Optional human-readable description reported directly by the agent.
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Structured action breakdown reported directly by the provider (e.g. Codex `commandActions`).
        #[serde(skip_serializing_if = "Vec::is_empty")]
        actions: Vec<CommandAction>,
    },
    /// File-change patch set proposed by the agent.
    FileChange {
        /// File entries and unified diffs included in the tool call.
        changes: Vec<FileChangeEntry>,
    },
    /// Generic structured tool invocation.
    Generic {
        /// Human-readable tool name or title.
        title: String,
        /// Optional raw JSON arguments.
        arguments: Option<Value>,
    },
}

/// Structured outcome captured when a tool call reaches a terminal state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallResult {
    /// Preserves the provider's automatic review independently of the terminal status.
    pub auto_review: Option<ToolAutoReview>,
    /// Refined invocation details when completion supplies richer metadata than start (for example,
    /// a Codex `webSearch` that starts before its query/action is finalized).
    pub final_input: Option<ToolCallInput>,
    /// Terminal execution status.
    pub status: ToolCallStatus,
    /// Aggregated stdout/stderr or textual result output, if reported.
    pub output: Option<String>,
    /// Subprocess exit code for command executions, if reported.
    pub exit_code: Option<i32>,
    /// Execution duration in milliseconds, if reported.
    pub duration_ms: Option<u64>,
    /// Applied file changes for file-change tool calls.
    pub file_changes: Vec<FileChangeEntry>,
}

/// Machine-readable classification of a terminal turn failure.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TurnFailureKind {
    /// Provider rate limit or usage quota exceeded (`usageLimitExceeded` / `rateLimitExceeded`).
    RateLimited {
        /// Optional Unix epoch timestamp in milliseconds when quota is expected to reset.
        reset_at_ms: Option<i64>,
    },
    /// Provider rejected credentials or account is unauthenticated (`unauthorized` / HTTP 401).
    Unauthorized {
        /// Optional HTTP status code reported by the provider.
        http_status_code: Option<u16>,
    },
    /// Conversation or prompt exceeded the model's context window (`contextWindowExceeded`).
    ContextWindowExceeded,
    /// Upstream model server reported overload (`serverOverloaded`).
    ServerOverloaded,
    /// Sandbox execution environment error (`sandboxError`).
    SandboxError,
    /// Upstream network or HTTP transport failure.
    ConnectionFailed {
        /// Optional HTTP status code reported by the provider.
        http_status_code: Option<u16>,
    },
    /// Any other structured or unstructured provider failure.
    Other {
        /// Optional raw provider error code or tag name.
        raw_code: Option<String>,
    },
}

/// Normalized terminal failure details for a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFailure {
    /// Structured failure classification for downstream RPC/UI mapping.
    pub kind: TurnFailureKind,
    /// Human-readable error message.
    pub message: String,
    /// Optional supplementary diagnostic details.
    pub additional_details: Option<String>,
}

/// Normalized event emitted during agent session execution.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DriverEvent {
    /// A turn started executing on the provider.
    TurnStarted {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Provider-native turn identifier, when distinct or reported.
        provider_turn_id: Option<String>,
    },
    /// Incremental assistant text chunk.
    AssistantMessageDelta {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Provider-native message item identifier.
        item_id: String,
        /// Incremental text delta.
        delta: String,
        /// Message delivery phase (`commentary` vs `final_answer`), when known.
        phase: Option<AssistantMessagePhase>,
    },
    /// Completed assistant message item.
    AssistantMessageCompleted {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Provider-native message item identifier.
        item_id: String,
        /// Full message text.
        text: String,
        /// Message delivery phase (`commentary` vs `final_answer`), when known.
        phase: Option<AssistantMessagePhase>,
    },
    /// Incremental reasoning / thought summary chunk.
    ReasoningDelta {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Provider-native reasoning item identifier.
        item_id: String,
        /// Zero-based index of the reasoning summary part.
        summary_index: u32,
        /// Incremental reasoning summary text.
        delta: String,
    },
    /// Completed reasoning / thought item.
    ReasoningCompleted {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Provider-native reasoning item identifier.
        item_id: String,
        /// Ordered reasoning summary sections.
        summary_parts: Vec<String>,
    },
    /// A tool call started executing or was proposed ahead of approval.
    ToolCallStarted {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Opaque provider-native tool call identifier (may contain newlines in ACP).
        tool_call_id: String,
        /// High-level tool category.
        kind: ToolCallKind,
        /// Structured invocation details.
        input: ToolCallInput,
    },
    /// Incremental output chunk streamed from an active tool call.
    ToolCallOutputDelta {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Opaque provider-native tool call identifier.
        tool_call_id: String,
        /// Incremental output text.
        delta: String,
    },
    /// A tool call reached a terminal state.
    ToolCallCompleted {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Opaque provider-native tool call identifier.
        tool_call_id: String,
        /// High-level tool category.
        kind: ToolCallKind,
        /// Terminal outcome and captured output or file changes.
        result: ToolCallResult,
    },
    /// Replaces the visible plan for this turn. An empty snapshot clears it.
    PlanUpdated {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Ordered checklist, when supplied by the provider.
        steps: Vec<PlanStep>,
        /// Provider explanation or standalone Markdown plan.
        explanation: Option<String>,
    },
    /// Neutral lifecycle activity persisted outside tool execution counts.
    AgentActivity {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Provider-native or synthetic activity identifier for in-place phase updates.
        activity_id: String,
        /// Structured lifecycle activity payload.
        activity: AgentActivity,
    },
    /// Unified workspace diff snapshot updated during a turn.
    TurnDiffUpdated {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Unified git diff across modified files in this turn.
        diff: String,
    },
    /// Execution paused waiting for human approval on a proposed action.
    ApprovalRequested {
        /// Reports the review that led to this prompt when supplied by the provider.
        auto_review: Option<ToolAutoReview>,
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Correlation identifier passed back to [`crate::AgentSession::resolve_approval`].
        approval_id: ApprovalId,
        /// Associated tool call identifier, if reported.
        tool_call_id: Option<String>,
        /// Structured summary of the action awaiting approval (with joined file diffs).
        action: ApprovalAction,
        /// Driver-native approval options preserved verbatim for UI rendering.
        options: Vec<ApprovalOption>,
    },
    /// A previously pending approval or user-input request was resolved on the provider.
    ApprovalResolved {
        /// Canonical Harn turn identifier, when known.
        turn_id: Option<TurnId>,
        /// Resolved approval or question identifier.
        approval_id: ApprovalId,
    },
    /// Structured questions presented to the user during a turn (blocks execution when
    /// `is_blocking` is `true`).
    QuestionAsked {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Correlation identifier for answering this question prompt.
        approval_id: ApprovalId,
        /// Associated tool call identifier, if reported.
        tool_call_id: Option<String>,
        /// Whether the turn is blocked waiting for answers.
        is_blocking: bool,
        /// Structured questions to present to the user.
        questions: Vec<QuestionItem>,
    },
    /// Token and/or context-window usage report.
    UsageReported {
        /// Canonical Harn turn identifier, or `None` when rehydrated outside an active turn.
        turn_id: Option<TurnId>,
        /// Optional token and context-window usage metrics.
        usage: UsageReport,
    },
    /// Account quota / rate-limit snapshot (already sparse-merged with prior state).
    QuotaUpdated {
        /// Latest merged quota snapshot.
        snapshot: QuotaSnapshot,
    },
    /// Retryable non-terminal error notification (must not transition thread state to `error`).
    TransientError {
        /// Canonical Harn turn identifier, when known.
        turn_id: Option<TurnId>,
        /// Human-readable retry or reconnect status message.
        message: String,
        /// Optional supplementary diagnostic details.
        additional_details: Option<String>,
    },
    /// Authoritative turn completion boundary (`status == "completed"`).
    TurnCompleted {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Turn execution duration in milliseconds, if reported.
        duration_ms: Option<u64>,
    },
    /// Authoritative turn interruption boundary (`status == "interrupted"`).
    TurnInterrupted {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Turn execution duration in milliseconds, if reported.
        duration_ms: Option<u64>,
    },
    /// Authoritative deduplicated terminal turn failure (`status == "failed"`).
    TurnFailed {
        /// Canonical Harn turn identifier.
        turn_id: TurnId,
        /// Structured failure classification and message.
        failure: TurnFailure,
        /// Turn execution duration in milliseconds, if reported.
        duration_ms: Option<u64>,
    },
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DriverEvent>();
};
