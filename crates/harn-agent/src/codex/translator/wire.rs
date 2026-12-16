//! Lenient serde parameter structs for inbound Codex notifications and server requests.

use serde::Deserialize;
use serde_json::Value;

use crate::codex::frame::CodexWireId;
use crate::codex::protocol::{RawFileChangeEntry, RawQuestionItem, RawTokenUsage, RawTurnError};
use crate::event::CommandAction;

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
