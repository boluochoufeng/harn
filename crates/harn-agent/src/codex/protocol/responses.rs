//! Lenient inbound Codex RPC response structs and health/quota/thread parsers.

use std::collections::BTreeMap;

use harn_protocol::{
    QuotaBucket, QuotaCredits, QuotaSnapshot, QuotaWindow, ReasoningEffortCatalog,
    ReasoningEffortOption,
};
use serde::Deserialize;
use serde_json::Value;

use crate::codex::permission::{CodexConfigRequirements, CodexPermissionProfileEntry};
use crate::driver::{AuthStatus, ModelInfo};
use crate::error::DriverError;

use super::MILLIS_PER_SECOND;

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
    pub fn to_auth_status(&self, home: Option<&std::path::Path>) -> AuthStatus {
        match &self.account {
            Some(acct) => AuthStatus::Authenticated {
                auth_mode: acct.account_type.clone(),
                plan_type: acct.plan_type.clone(),
            },
            None if self.requires_openai_auth.unwrap_or(true) => AuthStatus::Unauthenticated {
                guidance: crate::build_auth_guidance(harn_protocol::DriverKind::Codex, home, None),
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
