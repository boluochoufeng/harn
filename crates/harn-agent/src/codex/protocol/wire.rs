//! Shared raw Codex error, file-change, token-usage, and question wire types.

use harn_protocol::{
    AssistantMessagePhase, FileChangeEntry, FileChangeKind, UsageReport, UsageScope,
};
use serde::Deserialize;
use serde_json::Value;

use crate::event::{QuestionItem, QuestionOption, TurnFailure, TurnFailureKind};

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
