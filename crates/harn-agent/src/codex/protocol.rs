//! Codex `app-server` RPC request builders and lenient inbound payload decoders.

use std::collections::BTreeMap;
use std::path::Path;

use harn_protocol::{
    ApprovalDecision, AssistantMessagePhase, FileChangeEntry, FileChangeKind, QuotaBucket,
    QuotaCredits, QuotaSnapshot, QuotaWindow, ReasoningEffortCatalog, ReasoningEffortOption,
    UsageReport, UsageScope,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::codex::frame::{CodexOutboundFrame, CodexWireId};
use crate::codex::permission::{
    CodexConfigRequirements, CodexPermissionMode, CodexPermissionProfileEntry,
    codex_decision_wire_str,
};
use crate::driver::{AuthStatus, ModelInfo};
use crate::error::DriverError;
use crate::event::{QuestionItem, QuestionOption, TurnFailure, TurnFailureKind};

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
/// Server request: structured user question prompt.
pub const SERVER_REQ_USER_INPUT: &str = "item/tool/requestUserInput";

const MILLIS_PER_SECOND: i64 = 1_000;

/// Persistence mode for a newly started Codex thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThreadPersistence {
    /// Persist thread rollout files so it can be resumed across restarts (`ephemeral: false`).
    Persistent,
    /// Ephemeral session without persisted rollout files (`ephemeral: true`).
    Ephemeral,
}

/// Client metadata sent during Codex `initialize`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexClientInfo {
    /// Short client identifier (for example, `"harn"`).
    pub name: String,
    /// Optional display title (for example, `"Harn"`).
    pub title: Option<String>,
    /// Client semantic version string (for example, `"0.1.0"`).
    pub version: String,
}

impl CodexClientInfo {
    /// Returns the default Harn client identity used in `initialize`.
    #[must_use]
    pub fn harn_default() -> Self {
        Self {
            name: "harn".to_owned(),
            title: Some("Harn".to_owned()),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

/// Parameters for building a Codex `thread/start` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexThreadStartParams<'a> {
    /// Workspace working directory path.
    pub cwd: &'a Path,
    /// Optional target model identifier (`None` inherits the user's `~/.codex/config.toml` default).
    pub model: Option<&'a str>,
    /// Harn 4-mode Codex permission mode (`own` omits wire overrides; explicit modes send
    /// `approvalPolicy`, `sandbox`, and when applicable `approvalsReviewer`).
    pub permission_mode: CodexPermissionMode,
    /// Whether Codex should persist rollout state on disk.
    pub persistence: ThreadPersistence,
}

/// Parameters for building a Codex `thread/resume` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexThreadResumeParams<'a> {
    /// Provider-native thread identifier to resume.
    pub provider_thread_id: &'a str,
    /// Workspace working directory path.
    pub cwd: &'a Path,
    /// Optional target model override (`None` keeps the resumed thread's or `config.toml`'s model).
    pub model: Option<&'a str>,
    /// Harn 4-mode Codex permission mode (`own` omits wire overrides to preserve the resumed
    /// thread's or `config.toml`'s policy).
    pub permission_mode: CodexPermissionMode,
}

/// Parameters for building a Codex `turn/start` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTurnStartParams<'a> {
    /// Provider-native thread identifier.
    pub provider_thread_id: &'a str,
    /// User prompt text.
    pub prompt: &'a str,
    /// Optional reasoning effort override (for example, `"low"`, `"medium"`, `"high"`).
    pub effort: Option<&'a str>,
    /// Optional reasoning summary verbosity (for example, `"concise"`, `"detailed"`).
    pub summary: Option<&'a str>,
}

/// Builds a Codex `initialize` request frame (with `capabilities.experimentalApi = false`).
#[must_use]
pub fn build_initialize_request(
    id: CodexWireId,
    client_info: &CodexClientInfo,
) -> CodexOutboundFrame {
    let mut info = Map::new();
    info.insert("name".to_owned(), Value::String(client_info.name.clone()));
    if let Some(title) = &client_info.title {
        info.insert("title".to_owned(), Value::String(title.clone()));
    }
    info.insert(
        "version".to_owned(),
        Value::String(client_info.version.clone()),
    );

    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_INITIALIZE.to_owned(),
        params: Some(json!({
            "clientInfo": Value::Object(info),
            "capabilities": {
                "experimentalApi": false
            }
        })),
    }
}

/// Builds the Codex `initialized` client notification frame.
#[must_use]
pub fn build_initialized_notification() -> CodexOutboundFrame {
    CodexOutboundFrame::ClientNotification {
        method: METHOD_INITIALIZED.to_owned(),
        params: None,
    }
}

/// Builds a Codex `account/read` request frame (`refreshToken: false`).
#[must_use]
pub fn build_account_read_request(id: CodexWireId) -> CodexOutboundFrame {
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_ACCOUNT_READ.to_owned(),
        params: Some(json!({ "refreshToken": false })),
    }
}

/// Builds a Codex `account/rateLimits/read` request frame.
#[must_use]
pub fn build_account_rate_limits_read_request(id: CodexWireId) -> CodexOutboundFrame {
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_ACCOUNT_RATE_LIMITS_READ.to_owned(),
        params: None,
    }
}

/// Builds a Codex `model/list` request frame (`includeHidden: false`).
#[must_use]
pub fn build_model_list_request(id: CodexWireId, cursor: Option<&str>) -> CodexOutboundFrame {
    let mut params = Map::new();
    params.insert("includeHidden".to_owned(), Value::Bool(false));
    if let Some(cursor) = cursor {
        params.insert("cursor".to_owned(), Value::String(cursor.to_owned()));
    }
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_MODEL_LIST.to_owned(),
        params: Some(Value::Object(params)),
    }
}

/// Builds a Codex `permissionProfile/list` request frame.
#[must_use]
pub fn build_permission_profile_list_request(id: CodexWireId) -> CodexOutboundFrame {
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_PERMISSION_PROFILE_LIST.to_owned(),
        params: Some(json!({})),
    }
}

/// Builds a Codex `configRequirements/read` request frame.
#[must_use]
pub fn build_config_requirements_read_request(id: CodexWireId) -> CodexOutboundFrame {
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_CONFIG_REQUIREMENTS_READ.to_owned(),
        params: None,
    }
}

/// Builds a Codex `thread/start` request frame.
#[must_use]
pub fn build_thread_start_request(
    id: CodexWireId,
    params: &CodexThreadStartParams<'_>,
) -> CodexOutboundFrame {
    let ephemeral = matches!(params.persistence, ThreadPersistence::Ephemeral);
    let mut map = Map::new();
    map.insert(
        "cwd".to_owned(),
        Value::String(params.cwd.to_string_lossy().into_owned()),
    );
    if let Some(model) = params.model {
        map.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if let Some(axes) = params.permission_mode.axes() {
        map.insert(
            "approvalPolicy".to_owned(),
            Value::String(axes.approval_policy.as_str().to_owned()),
        );
        map.insert(
            "sandbox".to_owned(),
            Value::String(axes.sandbox.as_str().to_owned()),
        );
        if let Some(reviewer) = axes.approvals_reviewer {
            map.insert(
                "approvalsReviewer".to_owned(),
                Value::String(reviewer.as_str().to_owned()),
            );
        }
    }
    map.insert("ephemeral".to_owned(), Value::Bool(ephemeral));
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_THREAD_START.to_owned(),
        params: Some(Value::Object(map)),
    }
}

/// Builds a Codex `thread/resume` request frame.
#[must_use]
pub fn build_thread_resume_request(
    id: CodexWireId,
    params: &CodexThreadResumeParams<'_>,
) -> CodexOutboundFrame {
    let mut map = Map::new();
    map.insert(
        "threadId".to_owned(),
        Value::String(params.provider_thread_id.to_owned()),
    );
    map.insert(
        "cwd".to_owned(),
        Value::String(params.cwd.to_string_lossy().into_owned()),
    );
    if let Some(model) = params.model {
        map.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if let Some(axes) = params.permission_mode.axes() {
        map.insert(
            "approvalPolicy".to_owned(),
            Value::String(axes.approval_policy.as_str().to_owned()),
        );
        map.insert(
            "sandbox".to_owned(),
            Value::String(axes.sandbox.as_str().to_owned()),
        );
        if let Some(reviewer) = axes.approvals_reviewer {
            map.insert(
                "approvalsReviewer".to_owned(),
                Value::String(reviewer.as_str().to_owned()),
            );
        }
    }
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_THREAD_RESUME.to_owned(),
        params: Some(Value::Object(map)),
    }
}

/// Builds a Codex `thread/delete` request frame.
#[must_use]
pub fn build_thread_delete_request(
    id: CodexWireId,
    provider_thread_id: &str,
) -> CodexOutboundFrame {
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_THREAD_DELETE.to_owned(),
        params: Some(json!({ "threadId": provider_thread_id })),
    }
}

/// Builds a Codex `turn/start` request frame.
#[must_use]
pub fn build_turn_start_request(
    id: CodexWireId,
    params: &CodexTurnStartParams<'_>,
) -> CodexOutboundFrame {
    let mut map = Map::new();
    map.insert(
        "threadId".to_owned(),
        Value::String(params.provider_thread_id.to_owned()),
    );
    if let Some(effort) = params.effort {
        map.insert("effort".to_owned(), Value::String(effort.to_owned()));
    }
    if let Some(summary) = params.summary {
        map.insert("summary".to_owned(), Value::String(summary.to_owned()));
    }
    map.insert(
        "input".to_owned(),
        json!([{
            "type": "text",
            "text": params.prompt,
        }]),
    );
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_TURN_START.to_owned(),
        params: Some(Value::Object(map)),
    }
}

/// Builds a Codex `turn/interrupt` request frame.
#[must_use]
pub fn build_turn_interrupt_request(
    id: CodexWireId,
    provider_thread_id: &str,
    provider_turn_id: &str,
) -> CodexOutboundFrame {
    CodexOutboundFrame::ClientRequest {
        id,
        method: METHOD_TURN_INTERRUPT.to_owned(),
        params: Some(json!({
            "threadId": provider_thread_id,
            "turnId": provider_turn_id,
        })),
    }
}

/// Builds a response frame for `item/commandExecution/requestApproval` or
/// `item/fileChange/requestApproval`.
///
/// # Errors
///
/// Returns [`DriverError::InvalidApproval`] if `decision` cannot be represented in Codex wire format.
pub fn build_approval_decision_response(
    server_request_id: CodexWireId,
    approval_id: &str,
    decision: &ApprovalDecision,
) -> Result<CodexOutboundFrame, DriverError> {
    let wire_decision = codex_decision_wire_str(approval_id, decision)?;
    Ok(CodexOutboundFrame::ServerRequestResponse {
        id: server_request_id,
        result: json!({ "decision": wire_decision }),
    })
}

/// Builds a response frame for `item/permissions/requestApproval`.
///
/// # Errors
///
/// Returns [`DriverError::InvalidApproval`] if `decision` cannot be represented for Codex
/// permissions requests.
pub fn build_permissions_approval_response(
    server_request_id: CodexWireId,
    approval_id: &str,
    requested_permissions: &Value,
    decision: &ApprovalDecision,
) -> Result<CodexOutboundFrame, DriverError> {
    let result = match codex_decision_wire_str(approval_id, decision)? {
        "accept" => json!({
            "permissions": requested_permissions,
            "scope": "turn",
        }),
        "acceptForSession" => json!({
            "permissions": requested_permissions,
            "scope": "session",
        }),
        "decline" => json!({
            "permissions": {},
        }),
        _ => unreachable!(
            "codex_decision_wire_str only returns accept, acceptForSession, or decline"
        ),
    };
    Ok(CodexOutboundFrame::ServerRequestResponse {
        id: server_request_id,
        result,
    })
}

/// Builds a response frame for `item/tool/requestUserInput` matching `ToolRequestUserInputResponse`.
#[must_use]
pub fn build_user_input_response(
    server_request_id: CodexWireId,
    answers: &BTreeMap<String, Vec<String>>,
) -> CodexOutboundFrame {
    let mut encoded = Map::new();
    for (question_id, values) in answers {
        encoded.insert(question_id.clone(), json!({ "answers": values }));
    }
    CodexOutboundFrame::ServerRequestResponse {
        id: server_request_id,
        result: json!({ "answers": Value::Object(encoded) }),
    }
}

// ---------------------------------------------------------------------------
// Lenient inbound response & notification payloads (never deny_unknown_fields)
// ---------------------------------------------------------------------------

/// Decoded `initialize` response payload from `codex app-server`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexInitializeResult {
    /// Server user-agent string (includes CLI version).
    #[serde(default)]
    pub user_agent: Option<String>,
    /// Active `CODEX_HOME` path resolved by `codex app-server`.
    #[serde(default)]
    pub codex_home: Option<String>,
    /// Host platform family (for example, `"unix"`).
    #[serde(default)]
    pub platform_family: Option<String>,
    /// Host OS name (for example, `"linux"`).
    #[serde(default)]
    pub platform_os: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCodexAccount {
    #[serde(rename = "type")]
    account_type: String,
    #[serde(default)]
    plan_type: Option<String>,
}

/// Decoded `account/read` response payload.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAccountReadResult {
    #[serde(default)]
    account: Option<RawCodexAccount>,
    #[serde(default)]
    requires_openai_auth: Option<bool>,
}

impl CodexAccountReadResult {
    /// Converts the raw account probe response into a normalized [`AuthStatus`].
    #[must_use]
    pub fn to_auth_status(&self) -> AuthStatus {
        match &self.account {
            Some(acct) => AuthStatus::Authenticated {
                auth_mode: acct.account_type.clone(),
                plan_type: acct.plan_type.clone(),
            },
            None if self.requires_openai_auth.unwrap_or(true) => AuthStatus::Unauthenticated {
                login_hint: Some("Run `codex login` or configure an OpenAI API key.".to_owned()),
            },
            None => AuthStatus::Unknown,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawModelEntry {
    id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    default_reasoning_effort: Option<String>,
    #[serde(default)]
    supported_reasoning_efforts: Vec<Value>,
}

/// Decoded `model/list` response payload.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexModelListResult {
    #[serde(default)]
    data: Vec<RawModelEntry>,
    /// Pagination cursor for fetching additional model pages, if present.
    #[serde(default)]
    pub next_cursor: Option<String>,
}

impl CodexModelListResult {
    /// Converts discovered model entries into normalized [`ModelInfo`] values.
    #[must_use]
    pub fn to_model_infos(&self) -> Vec<ModelInfo> {
        self.data
            .iter()
            .map(|entry| {
                let id = entry.model.as_deref().unwrap_or(&entry.id).to_owned();
                let display_name = entry.display_name.clone().unwrap_or_else(|| id.clone());
                let options: Vec<_> = entry
                    .supported_reasoning_efforts
                    .iter()
                    .filter_map(|val| {
                        val.as_str()
                            .or_else(|| val.get("reasoningEffort").and_then(Value::as_str))
                            .or_else(|| val.get("effort").and_then(Value::as_str))
                            .map(|id| ReasoningEffortOption {
                                id: id.to_owned(),
                                label: None,
                            })
                    })
                    .collect();
                ModelInfo {
                    id,
                    display_name,
                    is_default: entry.is_default,
                    reasoning_efforts: if options.is_empty() {
                        ReasoningEffortCatalog::Unsupported
                    } else {
                        ReasoningEffortCatalog::Supported {
                            options,
                            default: entry.default_reasoning_effort.clone(),
                        }
                    },
                }
            })
            .collect()
    }
}

/// Parses a `permissionProfile/list` response payload tolerantly across array/object wrappers.
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if the payload cannot be decoded as permission profiles.
pub fn parse_permission_profile_list(
    value: Value,
) -> Result<Vec<CodexPermissionProfileEntry>, DriverError> {
    match value {
        Value::Array(items) => serde_json::from_value(Value::Array(items)).map_err(|err| {
            DriverError::protocol_json("failed to decode permissionProfile/list array", err)
        }),
        Value::Object(mut map) => {
            let list = map
                .remove("profiles")
                .or_else(|| map.remove("data"))
                .or_else(|| map.remove("permissionProfiles"))
                .unwrap_or_else(|| Value::Array(Vec::new()));
            serde_json::from_value(list).map_err(|err| {
                DriverError::protocol_json("failed to decode permissionProfile/list object", err)
            })
        }
        _ => Err(DriverError::protocol(
            "permissionProfile/list result must be a JSON array or object",
        )),
    }
}

/// Parses a `configRequirements/read` response payload into optional [`CodexConfigRequirements`].
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if the payload is malformed.
pub fn parse_config_requirements(
    value: Value,
) -> Result<Option<CodexConfigRequirements>, DriverError> {
    match value {
        Value::Null => Ok(None),
        Value::Object(mut map) => {
            if let Some(inner) = map.remove("requirements") {
                if inner.is_null() {
                    return Ok(None);
                }
                let parsed: CodexConfigRequirements =
                    serde_json::from_value(inner).map_err(|err| {
                        DriverError::protocol_json(
                            "failed to decode configRequirements/read `requirements`",
                            err,
                        )
                    })?;
                return Ok(Some(parsed));
            }
            let parsed: CodexConfigRequirements = serde_json::from_value(Value::Object(map))
                .map_err(|err| {
                    DriverError::protocol_json("failed to decode configRequirements/read", err)
                })?;
            Ok(Some(parsed))
        }
        _ => Err(DriverError::protocol(
            "configRequirements/read result must be a JSON object or null",
        )),
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQuotaWindow {
    used_percent: u32,
    #[serde(default)]
    window_duration_mins: Option<u32>,
    #[serde(default)]
    resets_at: Option<i64>,
}

impl RawQuotaWindow {
    fn into_quota_window(self) -> QuotaWindow {
        QuotaWindow {
            used_percent: self.used_percent,
            window_duration_mins: self.window_duration_mins,
            resets_at_ms: self
                .resets_at
                .and_then(|secs| secs.checked_mul(MILLIS_PER_SECOND)),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQuotaCredits {
    has_credits: bool,
    unlimited: bool,
    #[serde(default)]
    balance: Option<String>,
}

impl RawQuotaCredits {
    fn into_quota_credits(self) -> QuotaCredits {
        QuotaCredits {
            has_credits: self.has_credits,
            unlimited: self.unlimited,
            balance: self.balance,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRateLimitsBucket {
    #[serde(default)]
    limit_id: Option<String>,
    #[serde(default)]
    limit_name: Option<String>,
    #[serde(default)]
    primary: Option<RawQuotaWindow>,
    #[serde(default)]
    secondary: Option<RawQuotaWindow>,
    #[serde(default)]
    credits: Option<RawQuotaCredits>,
    #[serde(default)]
    spend_control_reached: Option<bool>,
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    rate_limit_reached_type: Option<String>,
}

impl RawRateLimitsBucket {
    fn into_quota_bucket(self, fallback_id: Option<&str>) -> QuotaBucket {
        let limit_id = self
            .limit_id
            .or_else(|| fallback_id.map(str::to_owned))
            .unwrap_or_else(|| "default".to_owned());
        QuotaBucket {
            limit_id,
            limit_name: self.limit_name,
            primary: self.primary.map(RawQuotaWindow::into_quota_window),
            secondary: self.secondary.map(RawQuotaWindow::into_quota_window),
            credits: self.credits.map(RawQuotaCredits::into_quota_credits),
            spend_control_reached: self.spend_control_reached,
            plan_type: self.plan_type,
            rate_limit_reached_type: self.rate_limit_reached_type,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRateLimitsPayload {
    #[serde(default)]
    ordinary_usage_allowed: Option<bool>,
    #[serde(default)]
    rate_limits: Option<RawRateLimitsBucket>,
    #[serde(default)]
    rate_limits_by_limit_id: Option<BTreeMap<String, RawRateLimitsBucket>>,
}

/// Decodes either an `account/rateLimits/read` result or an `account/rateLimits/updated` params
/// object into a [`QuotaSnapshot`], converting `resetsAt` Unix seconds to milliseconds.
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if the JSON structure does not match Codex rate-limit payloads.
pub fn parse_quota_snapshot(value: Value) -> Result<QuotaSnapshot, DriverError> {
    let raw: RawRateLimitsPayload = serde_json::from_value(value)
        .map_err(|err| DriverError::protocol_json("failed to decode codex rateLimits", err))?;

    let mut buckets_by_id: BTreeMap<String, QuotaBucket> = BTreeMap::new();
    let mut plan_type = None;

    for (key, raw_bucket) in raw.rate_limits_by_limit_id.unwrap_or_default() {
        if plan_type.is_none() {
            plan_type.clone_from(&raw_bucket.plan_type);
        }
        let bucket = raw_bucket.into_quota_bucket(Some(&key));
        buckets_by_id.insert(bucket.limit_id.clone(), bucket);
    }

    if let Some(primary_bucket) = raw.rate_limits {
        if plan_type.is_none() {
            plan_type.clone_from(&primary_bucket.plan_type);
        }
        let bucket = primary_bucket.into_quota_bucket(None);
        buckets_by_id
            .entry(bucket.limit_id.clone())
            .or_insert(bucket);
    }

    Ok(QuotaSnapshot {
        model_groups: Vec::new(),
        plan_type,
        ordinary_usage_allowed: raw.ordinary_usage_allowed,
        buckets: buckets_by_id.into_values().collect(),
    })
}

/// Decoded `thread/start` or `thread/resume` result metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexThreadEnvelopeResult {
    /// Provider-native thread identifier.
    pub thread_id: String,
    /// Effective `approvalPolicy` string reported by Codex (`None` for granular/omitted policies).
    pub approval_policy: Option<String>,
    /// Effective sandbox type reported by Codex (for example, `"readOnly"`, `"workspaceWrite"`,
    /// or `"dangerFullAccess"`).
    pub sandbox_type: Option<String>,
    /// Active `approvalsReviewer` reported by Codex, if present.
    pub approvals_reviewer: Option<String>,
    /// Number of hydrated historical turns returned on `thread/resume`.
    pub hydrated_turn_count: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThreadRecord {
    id: String,
    #[serde(default)]
    turns: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThreadResponse {
    thread: RawThreadRecord,
    #[serde(default)]
    approval_policy: Option<Value>,
    #[serde(default)]
    sandbox: Option<Value>,
    #[serde(default)]
    approvals_reviewer: Option<String>,
}

/// Parses a `thread/start` or `thread/resume` result payload.
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if `thread.id` is missing or malformed.
pub fn parse_thread_envelope_result(
    value: Value,
) -> Result<CodexThreadEnvelopeResult, DriverError> {
    let raw: RawThreadResponse = serde_json::from_value(value).map_err(|err| {
        DriverError::protocol_json("failed to decode codex thread response payload", err)
    })?;
    let approval_policy = raw
        .approval_policy
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned);
    let sandbox_type = raw.sandbox.as_ref().and_then(|val| {
        val.as_str()
            .or_else(|| val.get("type").and_then(Value::as_str))
            .map(str::to_owned)
    });
    Ok(CodexThreadEnvelopeResult {
        thread_id: raw.thread.id,
        approval_policy,
        sandbox_type,
        approvals_reviewer: raw.approvals_reviewer,
        hydrated_turn_count: raw.thread.turns.len(),
    })
}

#[derive(Debug, Deserialize)]
struct RawTurnIdRecord {
    id: String,
}

#[derive(Debug, Deserialize)]
struct RawTurnStartResponse {
    turn: RawTurnIdRecord,
}

/// Parses a `turn/start` result payload and returns Codex's provider-native turn ID.
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if `turn.id` is missing or malformed.
pub fn parse_turn_start_result(value: Value) -> Result<String, DriverError> {
    let raw: RawTurnStartResponse = serde_json::from_value(value).map_err(|err| {
        DriverError::protocol_json("failed to decode codex turn/start response", err)
    })?;
    Ok(raw.turn.id)
}

// ---------------------------------------------------------------------------
// Internal helpers shared with `translator.rs`
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawTurnError {
    pub(crate) message: String,
    #[serde(default)]
    pub(crate) codex_error_info: Option<Value>,
    #[serde(default)]
    pub(crate) additional_details: Option<String>,
}

impl RawTurnError {
    pub(crate) fn into_turn_failure(self, cached_reset_at_ms: Option<i64>) -> TurnFailure {
        let kind = classify_codex_error_info(self.codex_error_info.as_ref(), cached_reset_at_ms);
        TurnFailure {
            kind,
            message: self.message,
            additional_details: self.additional_details,
        }
    }
}

fn classify_codex_error_info(
    info: Option<&Value>,
    cached_reset_at_ms: Option<i64>,
) -> TurnFailureKind {
    match info {
        None | Some(Value::Null) => TurnFailureKind::Other { raw_code: None },
        Some(Value::String(tag)) => match tag.as_str() {
            "usageLimitExceeded" | "rateLimitExceeded" => TurnFailureKind::RateLimited {
                reset_at_ms: cached_reset_at_ms,
            },
            "unauthorized" => TurnFailureKind::Unauthorized {
                http_status_code: None,
            },
            "contextWindowExceeded" => TurnFailureKind::ContextWindowExceeded,
            "serverOverloaded" => TurnFailureKind::ServerOverloaded,
            "sandboxError" => TurnFailureKind::SandboxError,
            other => TurnFailureKind::Other {
                raw_code: Some(other.to_owned()),
            },
        },
        Some(Value::Object(map)) => {
            if let Some((tag, detail)) = map.iter().next() {
                let status_code = detail
                    .get("httpStatusCode")
                    .and_then(Value::as_u64)
                    .and_then(|code| u16::try_from(code).ok());

                match tag.as_str() {
                    "httpConnectionFailed" | "responseStreamDisconnected" => match status_code {
                        Some(401 | 403) => TurnFailureKind::Unauthorized {
                            http_status_code: status_code,
                        },
                        Some(429) => TurnFailureKind::RateLimited {
                            reset_at_ms: cached_reset_at_ms,
                        },
                        _ => TurnFailureKind::ConnectionFailed {
                            http_status_code: status_code,
                        },
                    },
                    "usageLimitExceeded" | "rateLimitExceeded" => TurnFailureKind::RateLimited {
                        reset_at_ms: cached_reset_at_ms,
                    },
                    "unauthorized" => TurnFailureKind::Unauthorized {
                        http_status_code: status_code,
                    },
                    "contextWindowExceeded" => TurnFailureKind::ContextWindowExceeded,
                    "serverOverloaded" => TurnFailureKind::ServerOverloaded,
                    "sandboxError" => TurnFailureKind::SandboxError,
                    other => TurnFailureKind::Other {
                        raw_code: Some(other.to_owned()),
                    },
                }
            } else {
                TurnFailureKind::Other { raw_code: None }
            }
        }
        Some(other) => TurnFailureKind::Other {
            raw_code: Some(other.to_string()),
        },
    }
}

pub(crate) fn parse_message_phase(raw: Option<&str>) -> Option<AssistantMessagePhase> {
    match raw {
        Some("commentary") => Some(AssistantMessagePhase::Commentary),
        Some("final_answer") => Some(AssistantMessagePhase::FinalAnswer),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct RawFileChangeKind {
    #[serde(rename = "type")]
    kind_type: String,
    #[serde(default)]
    move_path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RawFileChangeEntry {
    path: String,
    kind: RawFileChangeKind,
    #[serde(default)]
    diff: Option<String>,
}

impl RawFileChangeEntry {
    pub(crate) fn into_entry(self) -> FileChangeEntry {
        let change = match self.kind.kind_type.as_str() {
            "add" | "create" => FileChangeKind::Create,
            "update" => FileChangeKind::Update {
                move_path: self.kind.move_path,
            },
            "delete" => FileChangeKind::Delete,
            other => FileChangeKind::Other {
                raw_kind: other.to_owned(),
            },
        };
        FileChangeEntry {
            path: self.path,
            change,
            diff: self.diff,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawTokenTotals {
    #[serde(default, rename = "totalTokens")]
    total: Option<u64>,
    #[serde(default, rename = "inputTokens")]
    input: Option<u64>,
    #[serde(default, rename = "cachedInputTokens")]
    cached_input: Option<u64>,
    #[serde(default, rename = "cacheWriteInputTokens")]
    cache_write_input: Option<u64>,
    #[serde(default, rename = "outputTokens")]
    output: Option<u64>,
    #[serde(default, rename = "reasoningOutputTokens")]
    reasoning_output: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawTokenUsage {
    #[serde(default)]
    total: Option<RawTokenTotals>,
    #[serde(default)]
    last: Option<RawTokenTotals>,
    #[serde(default)]
    model_context_window: Option<u64>,
}

impl RawTokenUsage {
    pub(crate) fn into_usage_report(self) -> UsageReport {
        let total = self.total;
        let last = self.last;
        let context_used_tokens = last.as_ref().and_then(|l| l.total.or(l.input));
        UsageReport {
            scope: UsageScope::Cumulative,
            input_tokens: total.as_ref().and_then(|t| t.input),
            cached_input_tokens: total.as_ref().and_then(|t| t.cached_input),
            cache_write_input_tokens: total.as_ref().and_then(|t| t.cache_write_input),
            output_tokens: total.as_ref().and_then(|t| t.output),
            reasoning_output_tokens: total.as_ref().and_then(|t| t.reasoning_output),
            total_tokens: total.as_ref().and_then(|t| t.total),
            context_used_tokens,
            context_window_tokens: self.model_context_window,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawQuestionOption {
    label: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawQuestionItem {
    id: String,
    #[serde(default)]
    header: Option<String>,
    question: String,
    #[serde(default)]
    options: Option<Vec<RawQuestionOption>>,
    #[serde(default)]
    is_other: bool,
    #[serde(default)]
    is_secret: bool,
}

impl RawQuestionItem {
    pub(crate) fn into_question_item(self) -> QuestionItem {
        QuestionItem {
            id: self.id,
            header: self.header,
            question: self.question,
            options: self
                .options
                .unwrap_or_default()
                .into_iter()
                .map(|opt| QuestionOption {
                    label: opt.label,
                    description: opt.description,
                })
                .collect(),
            allow_other: self.is_other,
            is_secret: self.is_secret,
        }
    }
}
