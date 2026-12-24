//! `provider.*` RPC method constants and DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::{AuthStatus, ModelInfo, PermissionModeOption, QuotaSnapshot};
use crate::domain::DriverKind;
use crate::ids::ProviderInstanceId;
use crate::rpc::RpcErrorObject;
use crate::{ProjectId, ThreadId, ThreadRole, ThreadStatus, WorkerAccess, WorkspaceId};

/// JSON-RPC method name for listing configured provider account instances.
pub const METHOD_PROVIDER_LIST_INSTANCES: &str = "provider.list_instances";

/// JSON-RPC method name for creating a new provider account instance.
pub const METHOD_PROVIDER_ADD_INSTANCE: &str = "provider.add_instance";

/// JSON-RPC method name for removing an unused provider account instance.
pub const METHOD_PROVIDER_REMOVE_INSTANCE: &str = "provider.remove_instance";

/// Routes `provider.update_instance` requests.
pub const METHOD_PROVIDER_UPDATE_INSTANCE: &str = "provider.update_instance";
/// Routes `provider.removal_impact` requests.
pub const METHOD_PROVIDER_REMOVAL_IMPACT: &str = "provider.removal_impact";
/// Routes `provider.discover_drivers` requests.
pub const METHOD_PROVIDER_DISCOVER_DRIVERS: &str = "provider.discover_drivers";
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
pub enum QuotaDisplayState {
    /// The driver lacks a quota API.
    Unsupported,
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

impl QuotaDisplayState {
    /// Returns `true` when this status represents an actively rate-limited account.
    #[must_use]
    pub const fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }
}

/// Reports the effective credential location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProviderIsolation {
    /// Uses the signed-in host account.
    HostDefault,
    /// Uses private credentials.
    Managed {
        /// Locates the private credential root.
        home_dir: String,
    },
}

/// Groups settings replaced together on each edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderSettings {
    /// Names the account within its driver.
    pub label: String,
    /// Supplies additional instructions for future sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub system_prompt: Option<String>,
    /// Controls eligibility for new worker assignments.
    #[serde(default)]
    pub worker_access: WorkerAccess,
}

/// Describes one configured provider account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderInstance {
    /// Identifies the account.
    pub id: ProviderInstanceId,
    /// Selects the runtime backend.
    pub driver_kind: DriverKind,
    /// Reports the effective login location.
    pub isolation: ProviderIsolation,
    /// Contains the current editable configuration.
    pub settings: ProviderSettings,
    /// Increases on each configuration change.
    pub revision: u64,
    /// Records creation in Unix milliseconds.
    pub created_at_ms: i64,
    /// Records the last edit in Unix milliseconds.
    pub updated_at_ms: i64,
}

/// Registers a new account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderAddInstanceParams {
    /// Selects the runtime backend.
    pub driver_kind: DriverKind,
    /// Defaults to private credentials.
    #[serde(default)]
    pub isolation: HomeIsolation,
    /// Supplies the initial configuration.
    pub settings: ProviderSettings,
}

/// Replaces settings at a known revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderUpdateInstanceParams {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Guards against concurrent edits.
    pub expected_revision: u64,
    /// Supplies all editable fields.
    pub settings: ProviderSettings,
}

/// Requests a removal preflight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRemovalImpactParams {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
}

/// Reports removal blockers and retained credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRemovalImpact {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Records the observed configuration revision.
    pub revision: u64,
    /// Locates managed credentials preserved on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retained_home: Option<String>,
    /// Lists threads blocking deletion.
    pub referencing_threads: Vec<ProviderReferencingThread>,
}

/// Locates a thread blocking account removal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderReferencingThread {
    /// Identifies the referencing thread.
    pub thread_id: ThreadId,
    /// Selects its workspace.
    pub workspace_id: WorkspaceId,
    /// Names its workspace.
    pub workspace_name: String,
    /// Selects its project.
    pub project_id: ProjectId,
    /// Names its project.
    pub project_name: String,
    /// Names the thread.
    pub title: String,
    /// Reports its current activity.
    pub status: ThreadStatus,
    /// Distinguishes root and worker conversations.
    pub role: ThreadRole,
}

/// Removes an unused account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRemoveInstanceParams {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Guards against concurrent edits.
    pub expected_revision: u64,
}

/// Reports the removed account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRemoveInstanceResult {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Locates managed credentials preserved on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retained_home: Option<String>,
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

/// Probes one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderProbeHealthParams {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Selects a model in a temporary session to discover its reasoning options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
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
    /// Structured health outcome.
    pub health: ProviderHealthStatus,
}

/// Refreshes one account from its driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRefreshQuotaParams {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
}

/// Projects current quota independently of configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderQuota {
    /// Identifies the account.
    pub instance_id: ProviderInstanceId,
    /// Reports availability evaluated by the daemon.
    pub state: QuotaDisplayState,
    /// Contains the most recent merged driver report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snapshot: Option<QuotaSnapshot>,
    /// Dates the report in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snapshot_at_ms: Option<i64>,
    /// Dates a runtime rate limit in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub limited_at_ms: Option<i64>,
    /// Dates its known reset in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub limit_reset_at_ms: Option<i64>,
}

/// Requests local CLI discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
pub struct ProviderDiscoverDriversParams {}
/// Reports one local CLI check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DriverDiscovery {
    /// Identifies the checked driver.
    pub driver_kind: DriverKind,
    /// Reports executable discovery and version.
    pub availability: DriverAvailability,
}

/// Describes local executable availability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DriverAvailability {
    /// Found a runnable file.
    Available {
        /// Identifies the resolved executable.
        executable_path: String,
        /// Reports the first version line if the command succeeded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        version: Option<String>,
    },
    /// Found no executable on the search path.
    NotInstalled,
    /// Could not complete discovery.
    Error {
        /// Explains the discovery failure.
        message: String,
    },
}
