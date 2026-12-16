//! Codex `app-server` RPC method constants, request builders, and lenient inbound payload decoders.

mod requests;
mod responses;
mod wire;

pub use requests::{
    CodexClientInfo, CodexThreadResumeParams, CodexThreadStartParams, CodexTurnStartParams,
    ThreadPersistence, build_account_rate_limits_read_request, build_account_read_request,
    build_approval_decision_response, build_config_requirements_read_request,
    build_initialize_request, build_initialized_notification, build_model_list_request,
    build_permission_profile_list_request, build_permissions_approval_response,
    build_thread_delete_request, build_thread_resume_request, build_thread_start_request,
    build_turn_interrupt_request, build_turn_start_request, build_user_input_response,
};
pub use responses::{
    CodexAccountReadResult, CodexInitializeResult, CodexModelListResult, CodexThreadEnvelopeResult,
    parse_config_requirements, parse_permission_profile_list, parse_quota_snapshot,
    parse_thread_envelope_result, parse_turn_start_result,
};
pub(crate) use wire::{
    RawFileChangeEntry, RawQuestionItem, RawTokenUsage, RawTurnError, parse_message_phase,
};

/// RPC method for protocol handshake initialization.
pub const METHOD_INITIALIZE: &str = "initialize";
/// Client notification completing the handshake.
pub const METHOD_INITIALIZED: &str = "initialized";
/// RPC method probing authenticated account state.
pub const METHOD_ACCOUNT_READ: &str = "account/read";
/// RPC method reading quota / rate-limit buckets.
pub const METHOD_ACCOUNT_RATE_LIMITS_READ: &str = "account/rateLimits/read";
/// RPC method listing available models.
pub const METHOD_MODEL_LIST: &str = "model/list";
/// RPC method listing permitted sandbox permission profiles.
pub const METHOD_PERMISSION_PROFILE_LIST: &str = "permissionProfile/list";
/// RPC method reading managed/enterprise policy constraints.
pub const METHOD_CONFIG_REQUIREMENTS_READ: &str = "configRequirements/read";
/// RPC method starting a new Codex thread.
pub const METHOD_THREAD_START: &str = "thread/start";
/// RPC method resuming a persisted Codex thread across restarts.
pub const METHOD_THREAD_RESUME: &str = "thread/resume";
/// RPC method deleting a persisted Codex thread.
pub const METHOD_THREAD_DELETE: &str = "thread/delete";
/// RPC method starting a new turn on a Codex thread.
pub const METHOD_TURN_START: &str = "turn/start";
/// RPC method interrupting an in-progress turn.
pub const METHOD_TURN_INTERRUPT: &str = "turn/interrupt";

/// Server notification: thread lifecycle created.
pub const NOTIF_THREAD_STARTED: &str = "thread/started";
/// Server notification: thread status changed (`active`, `idle`, `systemError`, `notLoaded`).
pub const NOTIF_THREAD_STATUS_CHANGED: &str = "thread/status/changed";
/// Server notification: turn execution started.
pub const NOTIF_TURN_STARTED: &str = "turn/started";
/// Server notification: authoritative turn terminal boundary.
pub const NOTIF_TURN_COMPLETED: &str = "turn/completed";
/// Reports a replacement checklist for the active Codex turn.
pub const NOTIF_TURN_PLAN_UPDATED: &str = "turn/plan/updated";
/// Server notification: turn-level unified diff updated.
pub const NOTIF_TURN_DIFF_UPDATED: &str = "turn/diff/updated";
/// Server notification: streaming item started.
pub const NOTIF_ITEM_STARTED: &str = "item/started";
/// Server notification: streaming item completed.
pub const NOTIF_ITEM_COMPLETED: &str = "item/completed";
/// Server notification: incremental assistant text chunk.
pub const NOTIF_AGENT_MESSAGE_DELTA: &str = "item/agentMessage/delta";
/// Server notification: reasoning summary section added.
pub const NOTIF_REASONING_SUMMARY_PART_ADDED: &str = "item/reasoning/summaryPartAdded";
/// Server notification: incremental reasoning summary text chunk.
pub const NOTIF_REASONING_SUMMARY_TEXT_DELTA: &str = "item/reasoning/summaryTextDelta";
/// Server notification: incremental command stdout/stderr chunk.
pub const NOTIF_COMMAND_OUTPUT_DELTA: &str = "item/commandExecution/outputDelta";
/// Server notification: incremental progress line emitted during an MCP tool call.
pub const NOTIF_MCP_TOOL_CALL_PROGRESS: &str = "item/mcpToolCall/progress";
/// Server notification: deprecated context-compaction marker (superseded by `contextCompaction` items).
pub const NOTIF_THREAD_COMPACTED: &str = "thread/compacted";
/// Server notification: Codex guardian automatic approval review started.
pub const NOTIF_AUTO_APPROVAL_REVIEW_STARTED: &str = "item/autoApprovalReview/started";
/// Server notification: Codex guardian automatic approval review completed.
pub const NOTIF_AUTO_APPROVAL_REVIEW_COMPLETED: &str = "item/autoApprovalReview/completed";
/// Server notification: token usage updated after a model call.
pub const NOTIF_TOKEN_USAGE_UPDATED: &str = "thread/tokenUsage/updated";
/// Server notification: sparse quota / rate-limit push update.
pub const NOTIF_RATE_LIMITS_UPDATED: &str = "account/rateLimits/updated";
/// Server notification: previously issued server request resolved.
pub const NOTIF_SERVER_REQUEST_RESOLVED: &str = "serverRequest/resolved";
/// Server notification: retryable or terminal turn error.
pub const NOTIF_ERROR: &str = "error";

/// Server request: shell command execution approval prompt.
pub const SERVER_REQ_COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
/// Server request: file-change patch approval prompt (joins changes by `itemId`).
pub const SERVER_REQ_FILE_CHANGE_APPROVAL: &str = "item/fileChange/requestApproval";
/// Server request: elevated permissions approval prompt.
pub const SERVER_REQ_PERMISSIONS_APPROVAL: &str = "item/permissions/requestApproval";
/// Requests an MCP form or URL elicitation, including tool-call approvals.
pub const SERVER_REQ_MCP_ELICITATION: &str = "mcpServer/elicitation/request";
/// Server request: structured user question prompt.
pub const SERVER_REQ_USER_INPUT: &str = "item/tool/requestUserInput";

const MILLIS_PER_SECOND: i64 = 1_000;
