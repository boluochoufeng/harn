//! Antigravity's optional ACP extensions and independent CLI quota query.

use std::process::Stdio;
use std::time::Duration;

use agent_client_protocol::v1::schema as acp;
use harn_protocol::{
    ModelQuotaGroup, ModelQuotaPool, QuotaSnapshot, SubscriptionTier, ToolAutoReview,
};
use serde::Deserialize;
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::process::Command;
use tokio::time::timeout;

use super::transport::runtime;
use crate::DriverError;

/// Matches the native Agy tool name used when no role metadata is available.
const INVOKE_SUBAGENT: &str = "invoke_subagent";
/// Limits child prefixes to the canonical hyphenated UUID representation.
const UUID_LEN: usize = 36;

/// Identifies Agy's native delegation tool and resolves its display name.
pub(super) fn subagent_title(call: &acp::ToolCall) -> Option<&str> {
    if call.kind != acp::ToolKind::Other
        || !matches!(call.title.as_str(), "Run invoke_subagent" | INVOKE_SUBAGENT)
    {
        return None;
    }
    Some(
        ["Role", "TypeName"]
            .into_iter()
            .find_map(|key| {
                call.raw_input
                    .as_ref()?
                    .get(key)?
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(INVOKE_SUBAGENT),
    )
}

/// Recognizes Agy's child UUID prefix without interpreting opaque tool IDs.
pub(super) fn forwarded_child(id: &acp::ToolCallId) -> bool {
    let Some((prefix, _)) = id.0.split_once(':') else {
        return false;
    };
    prefix.len() == UUID_LEN
        && prefix.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Keeps only explicit decisions and the trigger type, never raw policy details.
pub(super) fn auto_review(meta: Option<&acp::Meta>) -> Option<ToolAutoReview> {
    let review = meta?.get("antigravity")?.get("autoReview")?;
    let mode = review.get("mode")?.as_str()?.to_owned();
    match review.get("decision")?.as_str()? {
        "approved" => Some(ToolAutoReview::Approved { mode }),
        "escalated" => Some(ToolAutoReview::Escalated {
            mode,
            trigger: review
                .pointer("/trigger/type")
                .and_then(Value::as_str)
                .map(str::to_owned),
            rationale: None,
        }),
        _ => None,
    }
}

/// Reads Agy's private append capability independently of standard ACP system prompts.
pub(super) fn supports_append(capabilities: &acp::AgentCapabilities) -> bool {
    capabilities
        .meta
        .as_ref()
        .and_then(|meta| meta.get("antigravity"))
        .and_then(|agy| agy.pointer("/systemPrompt/append"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// Builds the session-only extension without changing the agent's base instructions.
pub(super) fn session_meta(
    spec: &crate::SessionStartSpec,
    capabilities: &acp::AgentCapabilities,
    accepts_system_prompt_append: bool,
) -> Option<acp::Meta> {
    let append = spec.system_prompt_append.as_deref()?;
    if !accepts_system_prompt_append || append.trim().is_empty() {
        return None;
    }
    if !supports_append(capabilities) {
        tracing::warn!(
            "Agy does not advertise systemPrompt.append; saved instructions were not applied"
        );
        return None;
    }
    Some(acp::Meta::from_iter([(
        "antigravity".to_owned(),
        serde_json::json!({"systemPrompt": {"append": append}}),
    )]))
}

/// Reads the advertised tier without treating session creation as proof of authentication.
pub(super) fn tier(
    capabilities: &acp::AgentCapabilities,
    meta: Option<&acp::Meta>,
) -> Option<SubscriptionTier> {
    if capabilities
        .meta
        .as_ref()?
        .get("antigravity")?
        .get("tier")?
        .as_bool()?
    {
        let tier = meta?.get("antigravity")?.get("tier")?;
        return Some(SubscriptionTier {
            id: tier.get("id")?.as_str()?.to_owned(),
            name: tier.get("name")?.as_str()?.to_owned(),
        });
    }
    None
}

#[derive(Deserialize)]
struct Group {
    name: String,
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
struct Bucket {
    id: String,
    name: String,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

/// Queries the account using the same executable and isolated home as the ACP agent.
pub(super) async fn usage(
    mut command: Command,
    deadline: Duration,
) -> Result<QuotaSnapshot, DriverError> {
    let output = timeout(
        deadline,
        command
            .args(["usage", "--json"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| runtime("agy usage timed out"))?
    .map_err(|err| runtime(format!("could not run agy usage: {err}")))?;
    if !output.status.success() {
        return Err(runtime(format!("agy usage failed ({})", output.status)));
    }
    parse_usage(&output.stdout)
}

fn parse_usage(bytes: &[u8]) -> Result<QuotaSnapshot, DriverError> {
    let mut response: Value = serde_json::from_slice(bytes)
        .map_err(|_| DriverError::protocol("agy usage returned invalid JSON"))?;
    let groups: Vec<Group> = serde_json::from_value(
        response
            .pointer_mut("/command/data/groups")
            .ok_or_else(|| DriverError::protocol("agy usage returned no quota groups"))?
            .take(),
    )
    .map_err(|_| DriverError::protocol("agy usage returned invalid quota groups"))?;
    let mut snapshot = QuotaSnapshot::default();
    for group in groups {
        let mut pools = Vec::with_capacity(group.buckets.len());
        for bucket in group.buckets {
            let remaining_basis_points = match bucket.remaining_fraction {
                None => None,
                Some(0.0) => Some(0),
                // A small positive balance must never round to exhausted.
                Some(f) if (0.0..=1.0).contains(&f) => {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "f is validated in 0.0..=1.0 so (f * 10_000.0).round() fits in 0..=10_000"
                    )]
                    let bp = (f * 10_000.0).round() as u32;
                    Some(bp.max(1))
                }
                Some(_) => return Err(DriverError::protocol("invalid agy remaining_fraction")),
            };
            let resets_at_ms = bucket
                .reset_time
                .map(|s| {
                    OffsetDateTime::parse(&s, &Rfc3339)
                        .map(|dt| dt.unix_timestamp() * 1000 + i64::from(dt.millisecond()))
                        .map_err(|_| DriverError::protocol("invalid agy reset_time"))
                })
                .transpose()?;
            pools.push(ModelQuotaPool {
                id: bucket.id,
                name: bucket.name,
                remaining_basis_points,
                resets_at_ms,
            });
        }
        snapshot.model_groups.push(ModelQuotaGroup {
            name: group.name,
            pools,
        });
    }
    if snapshot
        .model_groups
        .iter()
        .all(|group| group.pools.is_empty())
    {
        return Err(DriverError::protocol("agy usage returned no quota pools"));
    }
    Ok(snapshot)
}
