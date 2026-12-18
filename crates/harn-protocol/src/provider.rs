//! `provider.*` RPC method constants and DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::{AuthStatus, ModelInfo, PermissionModeOption, QuotaSnapshot};
use crate::domain::DriverKind;
use crate::ids::ProviderInstanceId;
use crate::rpc::RpcErrorObject;

/// JSON-RPC method name for listing configured provider account instances.
pub const METHOD_PROVIDER_LIST_INSTANCES: &str = "provider.list_instances";

/// JSON-RPC method name for creating a new provider account instance.
pub const METHOD_PROVIDER_ADD_INSTANCE: &str = "provider.add_instance";

/// JSON-RPC method name for removing an unused provider account instance.
pub const METHOD_PROVIDER_REMOVE_INSTANCE: &str = "provider.remove_instance";

/// Replaces the optional system instructions for future provider sessions.
pub const METHOD_PROVIDER_SET_SYSTEM_PROMPT: &str = "provider.set_system_prompt";

/// JSON-RPC method name for probing provider CLI health, auth, models, and permission modes.
pub const METHOD_PROVIDER_PROBE_HEALTH: &str = "provider.probe_health";

/// JSON-RPC method name for refreshing account quota snapshots from the backing driver.
pub const METHOD_PROVIDER_REFRESH_QUOTA: &str = "provider.refresh_quota";

/// Credential home directory isolation policy for a newly created provider account instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[non_exhaustive]
pub enum HomeIsolation {
    /// Allocate a private `0700` directory under `<data_dir>/accounts/<instance_id>`.
    #[default]
    Managed,
    /// Inherit the host user's default provider configuration directory (for example, `~/.codex`).
    HostDefault,
}

/// Current quota availability status of a registered provider account at a given timestamp.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum QuotaAvailability {
    /// No quota snapshot or rate-limit signal has been observed for this account yet.
    #[default]
    Unknown,
    /// Account is not currently rate-limited.
    Available,
    /// Account has exhausted its quota window, reached a spend cap, or reported a rate-limit error.
    RateLimited {
        /// Earliest known future reset timestamp in Unix epoch milliseconds among the actively
        /// limiting windows or runtime marks, or `None` when the blocking limit has no known reset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        earliest_reset_at_ms: Option<i64>,
    },
}

impl QuotaAvailability {
    /// Returns `true` when this status represents an actively rate-limited account.
    #[must_use]
    pub const fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }
}

/// Persisted provider account instance metadata returned over RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderInstance {
    /// Indicates whether the account accepts worker assignments.
    pub allow_as_worker: bool,
    /// Unique provider instance identifier.
    pub id: ProviderInstanceId,
    /// Agent runtime driver backend kind.
    pub driver_kind: DriverKind,
    /// Human-readable account display label.
    pub label: String,
    /// Optional isolated credential home directory (`None` inherits the host default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolated_home_dir: Option<String>,
    /// Supplies additional instructions when opening a supported session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    /// Reports account availability evaluated by the daemon.
    #[serde(default)]
    pub quota_availability: QuotaAvailability,
    /// Latest persisted quota snapshot, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_snapshot: Option<QuotaSnapshot>,
    /// Timestamp of `quota_snapshot` in Unix epoch milliseconds, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_updated_at_ms: Option<i64>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Result returned by `provider.list_instances`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderListInstancesResult {
    /// Configured provider account instances in deterministic order.
    pub instances: Vec<ProviderInstance>,
}

/// Parameters for `provider.add_instance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderAddInstanceParams {
    /// Agent runtime driver backend kind.
    pub driver_kind: DriverKind,
    /// Human-readable account label.
    pub label: String,
    /// Credential home directory isolation policy (defaults to [`HomeIsolation::Managed`]).
    #[serde(default)]
    pub isolation: HomeIsolation,
}

/// Result returned by `provider.add_instance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderAddInstanceResult {
    /// Newly created provider account instance.
    pub instance: ProviderInstance,
}

/// Parameters for `provider.remove_instance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRemoveInstanceParams {
    /// Identifier of the provider account instance to remove.
    pub instance_id: ProviderInstanceId,
}

/// Result returned by `provider.remove_instance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRemoveInstanceResult {
    /// Identifier of the removed provider account instance.
    pub instance_id: ProviderInstanceId,
}

/// Parameters for `provider.set_system_prompt`, returning the updated [`ProviderInstance`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderSetSystemPromptParams {
    /// Identifies the provider account whose instructions change.
    pub instance_id: ProviderInstanceId,
    /// Replaces the appended instructions. Empty or whitespace-only text clears them.
    pub system_prompt_append: String,
}

/// Freshness policy controlling whether `provider.probe_health` may serve cached results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProbeFreshness {
    /// Return a fresh in-memory cached probe result when available, or run a live probe on miss.
    #[default]
    CachedOrProbe,
    /// Bypass any cached health snapshot and execute a fresh live CLI probe.
    ForceRefresh,
}

/// Parameters for `provider.probe_health`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderProbeHealthParams {
    /// Optional target provider instance (`None` probes all registered instances).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<ProviderInstanceId>,
    /// Selects a model in a temporary session to discover its reasoning options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Cache freshness policy (defaults to [`ProbeFreshness::CachedOrProbe`]).
    #[serde(default)]
    pub freshness: ProbeFreshness,
}

/// Subscription metadata reported independently of login and quota checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubscriptionTier {
    /// Stable provider plan identifier.
    pub id: String,
    /// Display name as advertised by the provider.
    pub name: String,
}

/// Describes how an instance refreshes its quota snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderQuotaSupport {
    /// Provides no quota information.
    #[default]
    None,
    /// Returns quota during a health probe.
    IncludedInHealthProbe,
    /// Requires a separate quota request.
    Independent,
}

/// Health probe outcome for a single provider account instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderHealthStatus {
    /// Driver responded cleanly with runtime metadata.
    Healthy {
        /// Resolved CLI or runtime version string, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cli_version: Option<String>,
        /// Reports CLI support for appended instructions when applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supports_system_prompt_append: Option<bool>,
        /// Identifies how to refresh quota for this account.
        #[serde(default)]
        quota_support: ProviderQuotaSupport,
        /// Subscription reported by the session handshake, when available.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<SubscriptionTier>,
        /// Probed authentication state for the target account.
        auth: AuthStatus,
        /// Models available to this provider instance.
        #[serde(default)]
        models: Vec<ModelInfo>,
        /// Effective native permission modes allowed for this provider instance.
        #[serde(default)]
        allowed_permission_modes: Vec<PermissionModeOption>,
        /// Driver-recommended default permission mode when thread creation omits one, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_permission_mode: Option<String>,
    },
    /// Driver CLI is missing, unregistered, or failed health probing.
    Unavailable {
        /// Structured JSON-RPC error explaining why the instance is unavailable.
        error: RpcErrorObject,
    },
}

/// Per-instance health report entry returned by `provider.probe_health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderInstanceHealth {
    /// Probed provider instance identifier.
    pub instance_id: ProviderInstanceId,
    /// Driver backend kind.
    pub driver_kind: DriverKind,
    /// Account display label.
    pub label: String,
    /// Structured health outcome.
    pub health: ProviderHealthStatus,
}

/// Result returned by `provider.probe_health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderProbeHealthResult {
    /// Health probe reports in deterministic instance order.
    pub instances: Vec<ProviderInstanceHealth>,
}

/// Parameters for `provider.refresh_quota`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRefreshQuotaParams {
    /// Optional target provider instance (`None` refreshes all registered instances).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<ProviderInstanceId>,
}

/// Refreshed quota snapshot entry returned by `provider.refresh_quota`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderQuotaEntry {
    /// Explains why a bulk refresh returned cached data for this instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
    /// Provider instance identifier.
    pub instance_id: ProviderInstanceId,
    /// Driver backend kind.
    pub driver_kind: DriverKind,
    /// Reports account availability evaluated by the daemon.
    #[serde(default)]
    pub quota_availability: QuotaAvailability,
    /// Latest quota snapshot, if the driver reported quota data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_snapshot: Option<QuotaSnapshot>,
    /// Timestamp of `quota_snapshot` in Unix epoch milliseconds, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

/// Result returned by `provider.refresh_quota`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRefreshQuotaResult {
    /// Refreshed quota entries in deterministic instance order.
    pub quotas: Vec<ProviderQuotaEntry>,
}
