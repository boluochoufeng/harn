//! Cross-driver agent capability, approval, usage, quota, and MCP DTOs.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

/// Native permission mode metadata advertised honestly by an agent driver or session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PermissionModeOption {
    /// Driver-native mode identifier (for example, Codex `"read-only"` / `"workspace-write"` /
    /// `"auto"` / `"full-access"`, or ACP `"auto"` / `"default"`).
    pub id: String,
    /// Human-readable mode label shown in UI selectors.
    pub label: String,
    /// Optional description explaining what actions run automatically vs require approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Advisory hint indicating whether this mode is read-only (`None` when unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_read_only_hint: Option<bool>,
}

/// Provider-reported review of a tool invocation, independent of execution status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "decision", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolAutoReview {
    /// The provider authorized this tool without a user decision.
    Approved {
        /// Identifies the native mode that reviewed the call.
        mode: String,
    },
    /// The provider deferred the decision to the user.
    Escalated {
        /// Identifies the native mode that reviewed the call.
        mode: String,
        /// Names the escalation trigger when the provider gives a reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
        /// Optional provider-supplied explanation for escalating the review.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rationale: Option<String>,
    },
    /// The provider's automatic reviewer rejected this tool without escalating to the user.
    Denied {
        /// Identifies the native mode that reviewed the call.
        mode: String,
        /// Names the denial reason or risk signal when reported by the provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Optional provider-supplied explanation for rejecting the action.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rationale: Option<String>,
    },
}

/// Semantic category of a driver-native approval option for UI grouping and shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalOptionKind {
    /// Approve only the currently requested action.
    AllowOnce,
    /// Approve matching actions for the remainder of the current session.
    AllowSession,
    /// Approve matching actions persistently (may survive across sessions, as in some ACP agents).
    AllowAlways,
    /// Decline the current action while allowing the agent to continue and adapt.
    DenyOnce,
    /// Persistently deny matching actions.
    DenyAlways,
    /// Decline the action and cancel the active turn.
    CancelTurn,
}

/// Driver-native approval option preserved verbatim for honest UI rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ApprovalOption {
    /// Driver-native option identifier (for example, `"accept"`, `"acceptForSession"`,
    /// `"decline"`, or an ACP `optionId` such as `"proceed_always_and_save"`).
    pub option_id: String,
    /// Human-readable option label rendered verbatim in approval cards.
    pub label: String,
    /// Semantic category used for visual grouping and keyboard shortcuts.
    pub kind: ApprovalOptionKind,
}

/// Delivery phase of an assistant message within a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AssistantMessagePhase {
    /// Intermediate progress commentary emitted before or between tool calls.
    Commentary,
    /// Final answer concluding the assistant's response.
    FinalAnswer,
}

/// Accounting scope for token counts inside a [`UsageReport`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UsageScope {
    /// Token counts represent an incremental delta (for example, a single turn or request).
    #[default]
    Incremental,
    /// Token counts represent cumulative totals across the thread/session.
    Cumulative,
}

/// Optional token and context-window usage report from an agent driver.
///
/// Every metric is optional so drivers that omit usage data (or only report context occupancy)
/// never fabricate misleading zeros.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsageReport {
    /// Whether token totals are incremental deltas or cumulative session totals.
    #[serde(default)]
    pub scope: UsageScope,
    /// Input tokens reported for this scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Input tokens served from prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// Input tokens written into prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_input_tokens: Option<u64>,
    /// Output tokens generated by the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Subset of output tokens spent on reasoning / thought summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<u64>,
    /// Total tokens across input and output, when explicitly reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// Latest request token occupancy within the model context window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    /// Maximum context window size of the active model in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u64>,
}

impl UsageReport {
    /// Returns `true` when no token or context-window metrics are populated.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.cached_input_tokens.is_none()
            && self.cache_write_input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.reasoning_output_tokens.is_none()
            && self.total_tokens.is_none()
            && self.context_used_tokens.is_none()
            && self.context_window_tokens.is_none()
    }
}

/// Sliding-window quota utilization snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuotaWindow {
    /// Percentage of the quota window consumed (`0..=100`, or higher if overdrawn).
    pub used_percent: u32,
    /// Window duration in minutes, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u32>,
    /// Unix epoch timestamp in milliseconds when this quota window resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
}

impl QuotaWindow {
    /// Merges a sparse window update without erasing previously known duration or reset times.
    pub fn merge_sparse(&mut self, update: &Self) {
        self.used_percent = update.used_percent;
        if update.window_duration_mins.is_some() {
            self.window_duration_mins = update.window_duration_mins;
        }
        if update.resets_at_ms.is_some() {
            self.resets_at_ms = update.resets_at_ms;
        }
    }
}

/// Credit balance metadata attached to a [`QuotaBucket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuotaCredits {
    /// Whether the account has spendable credits.
    pub has_credits: bool,
    /// Whether credit usage is unlimited.
    pub unlimited: bool,
    /// Formatted remaining balance string (for example, `"100.00"`), when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
}

/// Single named quota bucket (for example, `"codex"` or a model-specific bucket).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuotaBucket {
    /// Stable bucket identifier (for example, `"codex"`).
    pub limit_id: String,
    /// Optional human-readable bucket label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_name: Option<String>,
    /// Primary rate-limit window, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<QuotaWindow>,
    /// Secondary rate-limit window, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary: Option<QuotaWindow>,
    /// Optional credits summary for this bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits: Option<QuotaCredits>,
    /// Whether a spend-control cap has been reached, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_control_reached: Option<bool>,
    /// Plan tier associated with this bucket (for example, `"pro"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    /// Provider-reported rate-limit reached classification (for example, `"rate_limit_reached"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_reached_type: Option<String>,
}

impl QuotaBucket {
    /// Merges a sparse push update into this bucket without clobbering previously known metadata.
    pub fn merge_sparse(&mut self, update: Self) {
        if update.limit_name.is_some() {
            self.limit_name = update.limit_name;
        }
        if let Some(incoming_primary) = update.primary {
            match &mut self.primary {
                Some(existing) => existing.merge_sparse(&incoming_primary),
                None => self.primary = Some(incoming_primary),
            }
        }
        if let Some(incoming_secondary) = update.secondary {
            match &mut self.secondary {
                Some(existing) => existing.merge_sparse(&incoming_secondary),
                None => self.secondary = Some(incoming_secondary),
            }
        }
        if update.credits.is_some() {
            self.credits = update.credits;
        }
        if update.spend_control_reached.is_some() {
            self.spend_control_reached = update.spend_control_reached;
        }
        if update.plan_type.is_some() {
            self.plan_type = update.plan_type;
        }
        // `rate_limit_reached_type` is actively reported on push updates (`null` when clear),
        // so applying it directly allows recovery after a quota window resets.
        self.rate_limit_reached_type = update.rate_limit_reached_type;
    }
}

/// One model group's quota window, independent of account-wide availability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ModelQuotaPool {
    /// Stable identifier assigned by the provider.
    pub id: String,
    /// Provider label describing the window.
    pub name: String,
    /// Remaining share in hundredths of a percent. Only an explicit zero means exhausted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_basis_points: Option<u32>,
    /// Unix epoch milliseconds when this pool resets, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
}

/// Quotas shared by a named subset of the provider's models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ModelQuotaGroup {
    /// Provider-supplied display name of the model family.
    pub name: String,
    /// Independent quota windows in provider display order.
    pub pools: Vec<ModelQuotaPool>,
}

/// Multi-bucket account quota snapshot supporting sparse push merges.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuotaSnapshot {
    /// Top-level plan tier when known (for example, `"pro"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    /// Whether ordinary (non-credit) usage is currently permitted, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinary_usage_allowed: Option<bool>,
    /// Model-specific limits for display only, excluded from account-wide rate limiting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_groups: Vec<ModelQuotaGroup>,
    /// Account quota buckets ordered deterministically by `limit_id`.
    #[serde(default)]
    pub buckets: Vec<QuotaBucket>,
}

impl QuotaSnapshot {
    /// Merges a sparse push update onto this snapshot, preserving non-null fields from earlier reads.
    pub fn merge_sparse(&mut self, update: Self) {
        if update.plan_type.is_some() {
            self.plan_type = update.plan_type;
        }
        if update.ordinary_usage_allowed.is_some() {
            self.ordinary_usage_allowed = update.ordinary_usage_allowed;
        }
        if !update.model_groups.is_empty() {
            self.model_groups = update.model_groups;
        }
        for incoming in update.buckets {
            if let Some(existing) = self
                .buckets
                .iter_mut()
                .find(|bucket| bucket.limit_id == incoming.limit_id)
            {
                existing.merge_sparse(incoming);
            } else {
                self.buckets.push(incoming);
            }
        }
        self.buckets.sort_by(|a, b| a.limit_id.cmp(&b.limit_id));
    }

    /// Returns the earliest `resets_at_ms` across all primary/secondary quota windows, if any.
    #[must_use]
    pub fn earliest_reset_at_ms(&self) -> Option<i64> {
        self.buckets
            .iter()
            .flat_map(|bucket| [bucket.primary.as_ref(), bucket.secondary.as_ref()])
            .flatten()
            .filter_map(|window| window.resets_at_ms)
            .min()
    }
}

/// Environment variable assignment for a stdio MCP server.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EnvVar {
    /// Environment variable name.
    pub name: String,
    /// Environment variable value.
    pub value: String,
}

impl fmt::Debug for EnvVar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvVar")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// HTTP header entry for remote HTTP or SSE MCP servers.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HttpHeader {
    /// Header field name.
    pub name: String,
    /// Header field value.
    pub value: String,
}

impl fmt::Debug for HttpHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpHeader")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// Shared MCP server transport specification overlaid onto agent sessions at launch time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "transport", rename_all = "snake_case")]
#[non_exhaustive]
pub enum McpServerSpec {
    /// Local child process communicating over stdin/stdout.
    Stdio {
        /// Logical MCP server name (unique within a session).
        name: String,
        /// Executable path or command name.
        command: String,
        /// Command-line arguments passed to the process.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Additional environment variables set for the MCP server process.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        env: Vec<EnvVar>,
    },
    /// Streamable HTTP MCP endpoint.
    Http {
        /// Logical MCP server name (unique within a session).
        name: String,
        /// Endpoint URL.
        url: String,
        /// Optional HTTP headers attached to requests.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<HttpHeader>,
    },
    /// Server-Sent Events (SSE) MCP endpoint.
    Sse {
        /// Logical MCP server name (unique within a session).
        name: String,
        /// Endpoint URL.
        url: String,
        /// Optional HTTP headers attached to requests.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<HttpHeader>,
    },
}

impl McpServerSpec {
    /// Returns the logical server name regardless of transport kind.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Stdio { name, .. } | Self::Http { name, .. } | Self::Sse { name, .. } => name,
        }
    }
}

/// Kind of filesystem mutation proposed or applied by an agent tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FileChangeKind {
    /// Create a new file.
    Create,
    /// Modify an existing file, optionally moving or renaming it.
    Update {
        /// Destination path when the update includes a rename/move.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        move_path: Option<String>,
    },
    /// Delete an existing file.
    Delete,
    /// Unrecognized forward-compatible change kind reported by a driver.
    Other {
        /// Raw driver-reported change kind identifier.
        raw_kind: String,
    },
}

/// Single file mutation entry attached to file-change events and approval cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FileChangeEntry {
    /// Target file path.
    pub path: String,
    /// Mutation kind (create, update/rename, delete, or other).
    pub change: FileChangeKind,
    /// Unified diff patch for this file, when provided by the driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
}

/// Structured summary of an action awaiting human approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalAction {
    /// Shell or subprocess command execution.
    CommandExecution {
        /// Command line proposed for execution.
        command: String,
        /// Working directory for the command, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Optional human-readable reason for requesting approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// One or more file creation, update, or deletion patches.
    FileChange {
        /// Proposed file changes (including diffs joined from prior file-change items).
        changes: Vec<FileChangeEntry>,
        /// Optional directory root for which write access is requested.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant_root: Option<String>,
        /// Optional human-readable reason for requesting approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Capability or permission-profile elevation request.
    Permissions {
        /// Working directory scope, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Raw driver-specific requested permissions payload.
        requested: Value,
        /// Optional human-readable reason for requesting approval.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Generic tool call permission prompt (for example, ACP `session/request_permission`).
    ToolCall {
        /// Opaque driver-assigned tool call identifier (may contain newlines or arbitrary chars).
        tool_call_id: String,
        /// Human-readable title or summary of the tool call.
        title: String,
        /// Optional raw tool input payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_input: Option<Value>,
    },
}

/// Single reasoning effort level advertised by a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ReasoningEffortOption {
    /// Wire identifier passed in `thread.send_message.reasoning_effort`.
    pub id: String,
    /// Display label supplied by the driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub label: Option<String>,
}

/// Reasoning effort capabilities known for a [`ModelInfo`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReasoningEffortCatalog {
    /// Requires selecting the model in a probe session to discover its options.
    RequiresModelProbe,
    /// Indicates that the model lacks configurable reasoning effort.
    #[default]
    Unsupported,
    /// Offers a choice of reasoning effort levels.
    Supported {
        /// Ordered effort options advertised by the driver.
        options: Vec<ReasoningEffortOption>,
        /// Initial or currently active effort identifier, if advertised.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        default: Option<String>,
    },
}

/// Model entry discovered during driver health probing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ModelInfo {
    /// Canonical model identifier passed to thread/session configuration.
    pub id: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Whether the provider designates this model as its default selection.
    pub is_default: bool,
    /// Known reasoning effort support for this model.
    #[serde(default)]
    pub reasoning_efforts: ReasoningEffortCatalog,
}

/// Specifies how to sign in to the selected account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuthAction {
    /// Runs a dedicated login command.
    RunCommand {
        /// Includes the account environment.
        command: String,
    },
    /// Opens an interactive CLI for sign-in.
    OpenCli {
        /// Includes the account environment.
        command: String,
    },
    /// Uses instructions supplied by the provider.
    FollowProviderInstructions,
}
/// Guides authentication in the correct credential environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AuthGuidance {
    /// Explains how to authenticate.
    pub instructions: String,
    /// Supplies an action for this account.
    pub action: AuthAction,
}
/// Authentication state observed for a provider instance during health probing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuthStatus {
    /// Provider instance is authenticated and ready to start turns.
    Authenticated {
        /// Authentication mechanism (for example, `"chatgpt"`, `"apiKey"`, `"oauth-personal"`).
        auth_mode: String,
        /// Optional plan tier (for example, `"pro"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_type: Option<String>,
    },
    /// Provider instance requires login before turns can run.
    Unauthenticated {
        /// Guides login for this account.
        guidance: AuthGuidance,
    },
    /// Provider does not expose an explicit authentication probe (for example, local CLI auth).
    Unknown,
}

/// Finite IEEE 754 floating-point bound that supports [`Eq`], [`Ord`], and [`std::hash::Hash`].
///
/// Rejects `NaN` and infinities at construction and deserialization, and normalizes `-0.0` to `0.0`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct FiniteF64(f64);

impl FiniteF64 {
    /// Constructs a [`FiniteF64`] when `value` is finite, normalizing `-0.0` to `0.0`.
    #[must_use]
    pub const fn try_new(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        let normalized = if value.to_bits() == (-0.0_f64).to_bits() {
            0.0
        } else {
            value
        };
        Some(Self(normalized))
    }

    /// Returns the wrapped finite floating-point value.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl PartialEq for FiniteF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for FiniteF64 {}

impl PartialOrd for FiniteF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FiniteF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl std::hash::Hash for FiniteF64 {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl fmt::Display for FiniteF64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// Error returned when constructing [`FiniteF64`] from `NaN` or infinity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("numeric bound must be finite")]
pub struct NonFiniteF64Error;

impl TryFrom<f64> for FiniteF64 {
    type Error = NonFiniteF64Error;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::try_new(value).ok_or(NonFiniteF64Error)
    }
}

impl From<FiniteF64> for f64 {
    fn from(value: FiniteF64) -> Self {
        value.0
    }
}

/// Input-type and bounds hint advertised by a provider for a [`QuestionItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum QuestionConstraint {
    /// Free-text string length bounds measured in Unicode scalar values.
    Text {
        /// Minimum allowed character count, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        min_length: Option<u32>,
        /// Maximum allowed character count, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        max_length: Option<u32>,
    },
    /// Signed integer input with optional inclusive bounds.
    Integer {
        /// Minimum allowed integer value, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        min: Option<i64>,
        /// Maximum allowed integer value, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        max: Option<i64>,
    },
    /// Finite floating-point numeric input with optional inclusive bounds.
    Number {
        /// Minimum allowed finite numeric value, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(as = "Option<f64>", optional)]
        min: Option<FiniteF64>,
        /// Maximum allowed finite numeric value, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(as = "Option<f64>", optional)]
        max: Option<FiniteF64>,
    },
    /// Selection count bounds for multi-select (`allow_multiple`) questions.
    Selection {
        /// Minimum number of selected options, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        min_items: Option<u64>,
        /// Maximum number of selected options, inclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        max_items: Option<u64>,
    },
}

/// Selectable option within a structured user question prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuestionOption {
    /// Option display label.
    pub label: String,
    /// Optional explanatory description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Single structured question presented to the user during a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QuestionItem {
    /// Stable question identifier used to key the user's answer.
    pub id: String,
    /// Optional short header or category label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Question prompt text shown to the user.
    pub question: String,
    /// Predefined selectable choices, if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOption>,
    /// Whether the user may supply a custom free-text response in addition to listed options.
    #[serde(default)]
    pub allow_other: bool,
    /// Permits selecting several options in a single answer.
    #[serde(default)]
    pub allow_multiple: bool,
    /// Whether the user's answer should be masked as secret input.
    #[serde(default)]
    pub is_secret: bool,
    /// Explicit provider requirement (`Some(true)` required, `Some(false)` optional, `None` unspecified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub required: Option<bool>,
    /// Optional input type and range constraint advertised by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub constraint: Option<QuestionConstraint>,
}

/// Progress reported by a provider for a single plan step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlanStepStatus {
    /// Work has not yet started.
    Pending,
    /// The agent is currently working on the step.
    InProgress,
    /// The agent explicitly reported the step as finished.
    Completed,
}

/// Read-only plan entry in provider order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PlanStep {
    /// Describes the task in the provider's words.
    pub step: String,
    /// Records progress without inferring it from tool activity.
    pub status: PlanStepStatus,
}

/// Lifecycle phase of a model context-compaction activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContextCompactionPhase {
    /// Context compaction is actively running.
    Active,
    /// Context compaction finished.
    Completed,
    /// Context compaction was interrupted before completion.
    Interrupted,
}

/// Lifecycle transition reported for a sub-agent activity marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SubAgentActivityKind {
    /// Sub-agent started executing.
    Started,
    /// Parent interacted with an existing sub-agent.
    Interacted,
    /// Sub-agent execution was interrupted.
    Interrupted,
    /// Sub-agent completed executing.
    Completed,
}

/// Neutral provider lifecycle activity persisted outside tool invocation counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AgentActivity {
    /// Model context-window compaction lifecycle transition.
    ContextCompaction {
        /// Current compaction phase.
        phase: ContextCompactionPhase,
    },
    /// Sub-agent lifecycle marker emitted independently of tool calls.
    SubAgent {
        /// Provider-reported sub-agent path or role label.
        agent_path: String,
        /// Provider-native sub-agent thread identifier, when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_thread_id: Option<String>,
        /// Lifecycle transition observed for this sub-agent.
        activity: SubAgentActivityKind,
        /// Resolved sub-agent model identifier, when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Resolved sub-agent reasoning effort, when reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_effort: Option<String>,
    },
}

/// High-level category of an agent tool invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCallKind {
    /// Shell or subprocess command execution.
    CommandExecution,
    /// File creation, modification, move, or deletion.
    FileChange,
    /// File or directory read operation reported by the protocol.
    Read,
    /// Codebase or filesystem search operation reported by the protocol.
    Search,
    /// Network or documentation fetch operation reported by the protocol.
    Fetch,
    /// Dedicated reasoning or planning tool step reported by the protocol.
    Think,
    /// Sub-agent delegation or coordination tool invocation.
    SubAgent,
    /// Image generation tool invocation.
    ImageGeneration,
    /// Generic or MCP tool invocation.
    Generic,
}

/// Structured action classification reported by the agent for a shell command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum CommandAction {
    /// File read operation classified by the provider (`read`).
    Read {
        /// Display filename reported by the provider, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        name: Option<String>,
        /// Target file path reported by the provider.
        path: String,
        /// Unwrapped sub-command string, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        command: Option<String>,
    },
    /// Directory listing operation classified by the provider (`listFiles`).
    ListFiles {
        /// Target directory path reported by the provider, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path: Option<String>,
        /// Unwrapped sub-command string, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        command: Option<String>,
    },
    /// Code or file search operation classified by the provider (`search`).
    Search {
        /// Search query or pattern reported by the provider, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        query: Option<String>,
        /// Target search path reported by the provider, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path: Option<String>,
        /// Unwrapped sub-command string, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        command: Option<String>,
    },
    /// Unclassified shell command execution (`unknown`).
    Run {
        /// Unwrapped command line reported by the provider.
        command: String,
    },
}

/// Terminal execution outcome of a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCallStatus {
    /// Tool completed successfully.
    Completed,
    /// User declined approval for this tool call.
    Declined,
    /// Tool execution failed.
    Failed,
    /// Tool execution was cancelled or interrupted.
    Cancelled,
}

/// Structured input details captured when a tool call begins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCallInput {
    /// Shell command invocation.
    Command {
        /// Command line proposed or launched by the agent.
        command: String,
        /// Working directory for the command, if reported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        cwd: Option<String>,
        /// Optional human-readable description reported directly by the agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        description: Option<String>,
        /// Structured action breakdown reported directly by the provider (e.g. Codex `commandActions`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        actions: Vec<CommandAction>,
    },
    /// File-change patch set proposed by the agent.
    FileChange {
        /// File entries and unified diffs included in the tool call.
        changes: Vec<FileChangeEntry>,
    },
    /// Generic structured tool invocation.
    Generic {
        /// Human-readable tool name or title.
        title: String,
        /// Optional raw JSON arguments.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        arguments: Option<Value>,
    },
}
