//! Lenient serde parameter structs for inbound Codex notifications and server requests.

use harn_protocol::{
    AssistantMessagePhase, FileChangeEntry, FileChangeKind, UsageReport, UsageScope,
};
use serde::Deserialize;
use serde_json::Value;

use crate::codex::frame::CodexWireId;
use crate::event::{CommandAction, QuestionItem, QuestionOption, TurnFailure, TurnFailureKind};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawThreadStatus {
    #[serde(rename = "type")]
    pub(super) status_type: String,
    #[serde(default)]
    pub(super) active_flags: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawThreadStatusChangedParams {
    pub(super) status: RawThreadStatus,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawTurnStartedInner {
    pub(super) id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawTurnStartedParams {
    #[serde(default)]
    pub(super) thread_id: Option<String>,
    pub(super) turn: RawTurnStartedInner,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawTurnCompletedInner {
    pub(super) id: String,
    pub(super) status: String,
    #[serde(default)]
    pub(super) error: Option<RawTurnError>,
    #[serde(default)]
    pub(super) duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawTurnCompletedParams {
    pub(super) turn: RawTurnCompletedInner,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawItemNotificationParams {
    pub(super) turn_id: String,
    pub(super) item: Value,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawAgentMessageItem {
    pub(super) id: String,
    #[serde(default)]
    pub(super) text: String,
    #[serde(default)]
    pub(super) phase: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawReasoningItem {
    pub(super) id: String,
    #[serde(default)]
    pub(super) summary: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(super) enum RawCommandAction {
    Read {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        command: Option<String>,
    },
    ListFiles {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        command: Option<String>,
    },
    Search {
        #[serde(default)]
        query: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        command: Option<String>,
    },
    Unknown {
        #[serde(default)]
        command: Option<String>,
    },
    #[serde(other)]
    Other,
}

impl RawCommandAction {
    pub(super) fn into_command_action(self) -> Option<CommandAction> {
        match self {
            Self::Read {
                name,
                path,
                command,
            } => Some(CommandAction::Read {
                name,
                path: path.unwrap_or_default(),
                command,
            }),
            Self::ListFiles { path, command } => Some(CommandAction::ListFiles { path, command }),
            Self::Search {
                query,
                path,
                command,
            } => Some(CommandAction::Search {
                query,
                path,
                command,
            }),
            Self::Unknown { command } => {
                let command = command?.trim().to_owned();
                if command.is_empty() {
                    return None;
                }
                Some(CommandAction::Run { command })
            }
            Self::Other => None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawCommandExecutionItem {
    pub(super) id: String,
    #[serde(default)]
    pub(super) command: String,
    #[serde(default)]
    pub(super) cwd: Option<String>,
    #[serde(default)]
    pub(super) command_actions: Vec<RawCommandAction>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) aggregated_output: Option<String>,
    #[serde(default)]
    pub(super) exit_code: Option<i32>,
    #[serde(default)]
    pub(super) duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawFileChangeItem {
    pub(super) id: String,
    #[serde(default)]
    pub(super) changes: Vec<RawFileChangeEntry>,
    #[serde(default)]
    pub(super) status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawItemDeltaParams {
    pub(super) turn_id: String,
    pub(super) item_id: String,
    pub(super) delta: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawMcpToolCallProgressParams {
    pub(super) turn_id: String,
    pub(super) item_id: String,
    #[serde(default)]
    pub(super) message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawThreadCompactedParams {
    pub(super) turn_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawAutoApprovalReviewAction {
    #[serde(rename = "type")]
    pub(super) action_type: String,
    #[serde(default)]
    pub(super) approval_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawGuardianApprovalReview {
    pub(super) status: String,
    #[serde(default)]
    pub(super) risk_level: Option<String>,
    #[serde(default)]
    pub(super) rationale: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawAutoApprovalReviewParams {
    #[serde(default)]
    pub(super) turn_id: Option<String>,
    #[serde(default)]
    pub(super) target_item_id: Option<String>,
    #[serde(default)]
    pub(super) action: Option<RawAutoApprovalReviewAction>,
    pub(super) review: RawGuardianApprovalReview,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawReasoningDeltaParams {
    pub(super) turn_id: String,
    pub(super) item_id: String,
    #[serde(default)]
    pub(super) summary_index: u32,
    pub(super) delta: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawTurnPlan {
    pub(super) turn_id: String,
    pub(super) plan: Vec<RawPlanStep>,
    pub(super) explanation: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawPlanStep {
    pub(super) step: String,
    pub(super) status: RawPlanStatus,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum RawPlanStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawTurnDiffUpdatedParams {
    pub(super) turn_id: String,
    pub(super) diff: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawTokenUsageUpdatedParams {
    #[serde(default)]
    pub(super) turn_id: Option<String>,
    pub(super) token_usage: RawTokenUsage,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawServerRequestResolvedParams {
    pub(super) request_id: CodexWireId,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawErrorNotificationParams {
    pub(super) error: RawTurnError,
    #[serde(default)]
    pub(super) will_retry: bool,
    #[serde(default)]
    pub(super) turn_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawCommandApprovalParams {
    pub(super) turn_id: String,
    pub(super) item_id: String,
    #[serde(default)]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) approval_id: Option<String>,
    #[serde(default)]
    pub(super) command: Option<String>,
    #[serde(default)]
    pub(super) command_actions: Option<Vec<Value>>,
    #[serde(default)]
    pub(super) network_approval_context: Option<Value>,
    #[serde(default)]
    pub(super) cwd: Option<String>,
    #[serde(default)]
    pub(super) reason: Option<String>,
}

impl RawCommandApprovalParams {
    pub(super) fn display_command(&self) -> String {
        if let Some(cmd) = self.command.as_deref()
            && !cmd.is_empty()
        {
            return cmd.to_owned();
        }
        if let Some(actions) = &self.command_actions
            && let Some(cmd) = actions
                .iter()
                .filter_map(|action| action.get("command").and_then(Value::as_str))
                .find(|cmd| !cmd.is_empty())
        {
            return cmd.to_owned();
        }
        if let Some(net) = &self.network_approval_context {
            if let Some(host) = net.get("host").and_then(Value::as_str)
                && !host.is_empty()
            {
                return format!("network access: {host}");
            }
            return "managed network access".to_owned();
        }
        if let Some(reason) = self.reason.as_deref()
            && !reason.is_empty()
        {
            return reason.to_owned();
        }
        "(command approval request)".to_owned()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawMcpElicitationParams {
    pub(super) turn_id: Option<String>,
    pub(super) server_name: String,
    pub(super) message: String,
    #[serde(rename = "_meta")]
    pub(super) meta: RawMcpApprovalMeta,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawMcpApprovalMeta {
    pub(super) tool_name: String,
    pub(super) tool_params: Option<Value>,
    #[serde(default)]
    pub(super) persist: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawFileChangeApprovalParams {
    pub(super) turn_id: String,
    pub(super) item_id: String,
    #[serde(default)]
    pub(super) reason: Option<String>,
    #[serde(default)]
    pub(super) grant_root: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawPermissionsApprovalParams {
    pub(super) turn_id: String,
    #[serde(default)]
    pub(super) item_id: Option<String>,
    #[serde(default)]
    pub(super) cwd: Option<String>,
    #[serde(default)]
    pub(super) permissions: Value,
    #[serde(default)]
    pub(super) reason: Option<String>,
}

pub(super) const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawUserInputParams {
    pub(super) turn_id: String,
    #[serde(default)]
    pub(super) item_id: Option<String>,
    #[serde(default = "default_true")]
    pub(super) is_blocking: bool,
    #[serde(default)]
    pub(super) questions: Vec<RawQuestionItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawTurnError {
    pub(super) message: String,
    #[serde(default)]
    codex_error_info: Option<Value>,
    #[serde(default)]
    pub(super) additional_details: Option<String>,
}

impl RawTurnError {
    /// Classifies the terminal error using the current account and quota reset.
    pub(super) fn into_turn_failure(
        self,
        cached_reset_at_ms: Option<i64>,
        home: Option<&std::path::Path>,
    ) -> TurnFailure {
        let kind = classify_codex_error_info(
            self.codex_error_info.as_ref(),
            cached_reset_at_ms,
            home,
            &self.message,
        );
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
    home: Option<&std::path::Path>,
    message: &str,
) -> TurnFailureKind {
    match info {
        None | Some(Value::Null) => TurnFailureKind::Other { raw_code: None },
        Some(Value::String(tag)) => match tag.as_str() {
            "usageLimitExceeded" | "rateLimitExceeded" => TurnFailureKind::RateLimited {
                reset_at_ms: cached_reset_at_ms,
            },
            "unauthorized" => TurnFailureKind::Unauthorized {
                guidance: crate::build_auth_guidance(
                    harn_protocol::DriverKind::Codex,
                    home,
                    Some(message),
                ),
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
                            guidance: crate::build_auth_guidance(
                                harn_protocol::DriverKind::Codex,
                                home,
                                Some(message),
                            ),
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
                        guidance: crate::build_auth_guidance(
                            harn_protocol::DriverKind::Codex,
                            home,
                            Some(message),
                        ),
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

pub(super) fn parse_message_phase(raw: Option<&str>) -> Option<AssistantMessagePhase> {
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
pub(super) struct RawFileChangeEntry {
    path: String,
    kind: RawFileChangeKind,
    #[serde(default)]
    diff: Option<String>,
}

impl RawFileChangeEntry {
    pub(super) fn into_entry(self) -> FileChangeEntry {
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
pub(super) struct RawTokenUsage {
    #[serde(default)]
    total: Option<RawTokenTotals>,
    #[serde(default)]
    last: Option<RawTokenTotals>,
    #[serde(default)]
    model_context_window: Option<u64>,
}

impl RawTokenUsage {
    pub(super) fn into_usage_report(self) -> UsageReport {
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
pub(super) struct RawQuestionItem {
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
    pub(super) fn into_question_item(self) -> QuestionItem {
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
            allow_multiple: false,
            is_secret: self.is_secret,
            required: None,
            constraint: None,
        }
    }
}
