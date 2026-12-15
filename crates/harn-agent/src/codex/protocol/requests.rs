//! Outbound Codex `app-server` parameter structs and JSON-RPC request/response frame builders.

use std::collections::BTreeMap;
use std::path::Path;

use harn_protocol::ApprovalDecision;
use serde_json::{Map, Value, json};

use super::{
    METHOD_ACCOUNT_RATE_LIMITS_READ, METHOD_ACCOUNT_READ, METHOD_CONFIG_REQUIREMENTS_READ,
    METHOD_INITIALIZE, METHOD_INITIALIZED, METHOD_MODEL_LIST, METHOD_PERMISSION_PROFILE_LIST,
    METHOD_THREAD_DELETE, METHOD_THREAD_RESUME, METHOD_THREAD_START, METHOD_TURN_INTERRUPT,
    METHOD_TURN_START,
};
use crate::codex::frame::{CodexOutboundFrame, CodexWireId};
use crate::codex::permission::{CodexPermissionMode, codex_decision_wire_str};
use crate::error::DriverError;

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
