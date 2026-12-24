//! Object-safe [`AgentDriver`] and [`AgentSession`] traits and session configuration types.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use harn_protocol::{
    ApprovalDecision, ApprovalId, DriverKind, McpServerSpec, PermissionModeOption, QuotaSnapshot,
    ThreadId, TurnId,
};
pub use harn_protocol::{AuthStatus, ModelInfo};

use crate::error::DriverError;
use crate::event::DriverEvent;

/// Heap-allocated `Send` future returned by object-safe [`AgentDriver`] and [`AgentSession`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Heap-allocated `Send` stream of normalized [`DriverEvent`] items for an active turn.
pub type EventStream =
    Pin<Box<dyn futures_core::Stream<Item = Result<DriverEvent, DriverError>> + Send>>;

/// Process-isolation launch policy applied when spawning an agent runtime.
///
/// Sub-Slice `A1.1` defines [`SandboxLaunchPolicy::Direct`]; Linux `cgroups v2` scoping variants
/// are added in `A2.4`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SandboxLaunchPolicy {
    /// Launch the agent runtime directly without additional cgroup wrapping.
    #[default]
    Direct,
}

/// Describes instance behavior available before launching the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverInstanceProfile {
    /// Indicates whether this instance accepts saved additional instructions.
    pub accepts_system_prompt_append: bool,
    /// Requires a fresh runtime before resuming an interrupted session.
    pub restart_session_after_interrupt: bool,
    /// Indicates whether a probe may select a specific model.
    pub supports_model_scoped_probe: bool,
    /// Supplies the default permission mode when no runtime discovery is needed.
    pub static_default_permission_mode: Option<&'static str>,
}

/// Instance-specific configuration for a health probe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverProbeSpec {
    /// Optional isolated account home.
    pub isolated_home_dir: Option<PathBuf>,
    /// Selects a model during an ACP probe without modifying a live session.
    pub model_id: Option<String>,
}

/// Instance-specific health, version, auth, model, and permission probe result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverHealth {
    /// Driver backend kind.
    pub kind: DriverKind,
    /// Resolved agent name, if available.
    pub agent_name: Option<String>,
    /// Resolved CLI or runtime version string, if reported.
    pub cli_version: Option<String>,
    /// Reports CLI support for appended session instructions when applicable.
    pub supports_system_prompt_append: Option<bool>,
    /// Describes how the instance refreshes account quota.
    pub quota_support: harn_protocol::ProviderQuotaSupport,
    /// Subscription metadata independent of authentication and quota.
    pub tier: Option<harn_protocol::SubscriptionTier>,
    /// Probed authentication state for the target account / isolated home.
    pub auth: AuthStatus,
    /// Models available to this provider instance.
    pub models: Vec<ModelInfo>,
    /// Effective native permission modes allowed for this provider instance.
    pub allowed_permission_modes: Vec<PermissionModeOption>,
    /// Driver-recommended default permission mode when a new thread omits `permission_mode`.
    ///
    /// Drivers must prefer their native guarded auto-approval tier (for example, Codex `"auto"`,
    /// ACP `"auto"` / `"acceptEdits"` / `"autoEdit"`, or Cursor `"agent"`), falling back to an
    /// explicit interactive mode rather than silently selecting unrestricted bypass modes such as
    /// `"full-access"` or `"yolo"`.
    pub default_permission_mode: Option<String>,
    /// Latest account quota snapshot if available during health probing.
    pub quota: Option<QuotaSnapshot>,
}

/// Identifies the daemon's stdio worker bridge in provider MCP configurations.
pub const WORKER_BRIDGE_SERVER_NAME: &str = "harn_workers";

/// Passes the one-shot bootstrap credential to the worker bridge outside its arguments.
pub const WORKER_BRIDGE_BOOTSTRAP_ENV: &str = "HARN_WORKER_BOOTSTRAP";

/// Launches the daemon's worker bridge for a single agent session.
#[derive(Clone, PartialEq, Eq)]
pub struct WorkerBridgeSpec {
    /// Points to the executable hosting the stdio bridge.
    pub command: PathBuf,
    /// Selects the bridge subcommand and daemon socket.
    pub args: Vec<String>,
    /// Authenticates the bridge at startup via [`WORKER_BRIDGE_BOOTSTRAP_ENV`].
    pub bootstrap_token: String,
}

impl fmt::Debug for WorkerBridgeSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerBridgeSpec")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("bootstrap_token", &"[REDACTED]")
            .finish()
    }
}

/// Configuration required to start or resume an [`AgentSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStartSpec {
    /// Canonical Harn thread identifier.
    pub thread_id: ThreadId,
    /// Workspace root directory passed as the agent's working directory.
    pub workspace_path: PathBuf,
    /// Optional target model identifier (`None` inherits the provider's configured default model).
    pub model_id: Option<String>,
    /// Driver-native permission mode identifier (for example, Codex `"read-only"` /
    /// `"workspace-write"` / `"auto"` / `"full-access"`, or ACP `"auto"` / `"default"`).
    pub permission_mode: Option<String>,
    /// Optional isolated home directory for multi-account credential separation.
    pub isolated_home_dir: Option<PathBuf>,
    /// Additional system instructions for the provider's session handshake.
    pub system_prompt_append: Option<String>,
    /// Optional provider-native session/thread identifier to resume across restarts.
    pub existing_session_id: Option<String>,
    /// Shared MCP servers overlaid at launch time without mutating host global config.
    pub shared_mcp_servers: Vec<McpServerSpec>,
    /// Enables worker dispatch through a session-specific stdio MCP server.
    pub worker_bridge: Option<WorkerBridgeSpec>,
    /// Process isolation policy for the spawned runtime.
    pub sandbox_scope: SandboxLaunchPolicy,
}

/// Configuration for submitting a single user turn on an [`AgentSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRequest {
    /// Canonical Harn turn identifier.
    pub turn_id: TurnId,
    /// User prompt text submitted to the agent.
    pub prompt: String,
    /// Optional per-turn reasoning effort override (ignored by drivers without effort controls).
    pub reasoning_effort: Option<String>,
}

impl TurnRequest {
    /// Creates a turn request using the driver's default reasoning effort.
    #[must_use]
    pub fn new(turn_id: TurnId, prompt: impl Into<String>) -> Self {
        Self {
            turn_id,
            prompt: prompt.into(),
            reasoning_effort: None,
        }
    }

    /// Attaches an optional per-turn reasoning effort override.
    #[must_use]
    pub fn with_reasoning_effort(mut self, effort: Option<String>) -> Self {
        self.reasoning_effort = effort;
        self
    }
}

/// Object-safe runtime boundary implemented by heterogeneous agent drivers.
pub trait AgentDriver: Send + Sync {
    /// Returns the driver backend kind.
    fn kind(&self) -> DriverKind;

    /// Returns the command or absolute override used for local discovery.
    fn executable(&self) -> std::path::PathBuf {
        harn_protocol::driver_descriptor(self.kind())
            .executable
            .into()
    }
    /// Describes the configured instance without starting a subprocess.
    fn instance_profile(&self) -> DriverInstanceProfile;

    /// Probes CLI availability, version, authentication state, models, and allowed permission modes.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::CliNotInstalled`] if the agent executable cannot be launched, or
    /// [`DriverError::Protocol`] / [`DriverError::Runtime`] if the probe handshake fails.
    fn probe_health(
        &self,
        spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<DriverHealth, DriverError>>;

    /// Fetches the instance's quota independently when its CLI supports a dedicated query.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the quota query or underlying health probe fails.
    fn refresh_quota(
        &self,
        spec: DriverProbeSpec,
    ) -> BoxFuture<'_, Result<Option<QuotaSnapshot>, DriverError>> {
        Box::pin(async move { Ok(self.probe_health(spec).await?.quota) })
    }

    /// Starts a new provider session or resumes an existing one according to `spec`.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if the permission mode is disallowed, authentication is missing, or
    /// session initialization fails.
    fn start_session(
        &self,
        spec: SessionStartSpec,
    ) -> BoxFuture<'_, Result<Box<dyn AgentSession>, DriverError>>;
}

/// Single active agent session handle.
///
/// Implementations must keep `Drop` non-blocking and infallible; graceful teardown is performed
/// explicitly via [`AgentSession::close`].
pub trait AgentSession: Send + Sync {
    /// Returns the provider-native session or thread identifier once established.
    fn provider_session_id(&self) -> Option<&str>;

    /// Observes the active model and its session-specific reasoning options.
    fn model_updates(&self) -> Option<tokio::sync::watch::Receiver<Option<ModelInfo>>> {
        None
    }

    /// Submits a user turn according to `request` and returns its normalized [`EventStream`].
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::SessionClosed`] if the session has terminated,
    /// [`DriverError::TurnAlreadyActive`] if another turn is still active, or another
    /// [`DriverError`] if starting the turn fails.
    fn send_turn(
        &mut self,
        request: TurnRequest,
    ) -> BoxFuture<'_, Result<EventStream, DriverError>>;

    /// Resolves a pending approval prompt identified by `approval_id`.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidApproval`] if `approval_id` is unknown or already resolved,
    /// or [`DriverError::SessionClosed`] if the session is closed.
    fn resolve_approval(
        &self,
        approval_id: &ApprovalId,
        decision: ApprovalDecision,
    ) -> BoxFuture<'_, Result<(), DriverError>>;

    /// Submits structured answers to a pending user-input question prompt (`QuestionAsked`).
    ///
    /// Drivers that do not support structured user-input prompts return
    /// [`DriverError::InvalidApproval`] by default.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::InvalidApproval`] if `approval_id` is unknown, already answered, or
    /// unsupported by this driver, or [`DriverError::SessionClosed`] if the session is closed.
    fn answer_question(
        &self,
        approval_id: &ApprovalId,
        _answers: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<(), DriverError>> {
        let approval_id = approval_id.as_str().to_owned();
        Box::pin(async move {
            Err(DriverError::InvalidApproval {
                approval_id,
                reason: "driver session does not support structured user-input answers".to_owned(),
            })
        })
    }

    /// Requests interruption/cancellation of the active turn identified by `turn_id`.
    ///
    /// Drivers may return once the interrupt signal has been accepted for delivery; the turn's
    /// [`EventStream`] (`TurnInterrupted` or `TurnCompleted`) remains the authoritative boundary.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::UnknownTurn`] if `turn_id` is not active, or
    /// [`DriverError::SessionClosed`] if the session is closed.
    fn cancel_turn(&self, turn_id: &TurnId) -> BoxFuture<'_, Result<(), DriverError>>;

    /// Gracefully closes the underlying agent session and releases runtime resources.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if graceful shutdown fails.
    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), DriverError>>;
}

const _: () = {
    const fn assert_object_safe_send_sync<T: ?Sized + Send + Sync>() {}
    assert_object_safe_send_sync::<dyn AgentDriver>();
    assert_object_safe_send_sync::<Arc<dyn AgentDriver>>();
    assert_object_safe_send_sync::<dyn AgentSession>();
    assert_object_safe_send_sync::<Box<dyn AgentSession>>();
};
