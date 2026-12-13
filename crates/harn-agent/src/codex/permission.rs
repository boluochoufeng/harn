//! Harn 4-mode Codex permission model (`own` / `ask` / `auto` / `full-access`) and policy filtering.

use std::fmt;
use std::str::FromStr;

use harn_protocol::{ApprovalDecision, ApprovalOption, ApprovalOptionKind, PermissionModeOption};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::driver::DriverCapabilities;
use crate::error::DriverError;

/// Codex profile identifier controlling read-only sandbox availability.
pub const PROFILE_READ_ONLY: &str = ":read-only";

/// Codex profile identifier controlling workspace-write sandbox availability.
pub const PROFILE_WORKSPACE: &str = ":workspace";

/// Codex profile identifier gating unsandboxed `danger-full-access` mode.
pub const PROFILE_DANGER_FULL_ACCESS: &str = ":danger-full-access";

/// Codex `approvalPolicy` axis values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CodexApprovalPolicy {
    /// Prompt the user before untrusted commands and file edits (`"untrusted"`).
    #[serde(rename = "untrusted")]
    Untrusted,
    /// Run inside sandbox automatically; prompt before escalation (`"on-request"`).
    #[serde(rename = "on-request")]
    OnRequest,
    /// Never prompt for approval (`"never"`).
    #[serde(rename = "never")]
    Never,
}

impl CodexApprovalPolicy {
    /// Returns the wire string sent to Codex `thread/start` and `thread/resume`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::OnRequest => "on-request",
            Self::Never => "never",
        }
    }

    /// Parses a Codex wire `approvalPolicy` string into a [`CodexApprovalPolicy`].
    #[must_use]
    pub fn from_wire_value(wire_value: &str) -> Option<Self> {
        match wire_value {
            "untrusted" => Some(Self::Untrusted),
            "on-request" => Some(Self::OnRequest),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    /// Returns `true` if `wire_value` matches this approval policy.
    #[must_use]
    pub fn matches_wire_value(self, wire_value: &str) -> bool {
        Self::from_wire_value(wire_value) == Some(self)
    }
}

impl fmt::Display for CodexApprovalPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Codex `sandbox` axis values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CodexSandboxMode {
    /// Read-only filesystem sandbox (`"read-only"`).
    #[serde(rename = "read-only")]
    ReadOnly,
    /// Writable within workspace roots (`"workspace-write"`).
    #[serde(rename = "workspace-write")]
    WorkspaceWrite,
    /// Unsandboxed host access (`"danger-full-access"`).
    #[serde(rename = "danger-full-access")]
    DangerFullAccess,
}

impl CodexSandboxMode {
    /// Returns the wire string sent to Codex `thread/start` and `thread/resume`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    /// Parses a Codex wire sandbox string (accepting both kebab-case request spellings and
    /// camelCase response `sandbox.type` spellings).
    #[must_use]
    pub fn from_wire_value(wire_value: &str) -> Option<Self> {
        match wire_value {
            "read-only" | "readOnly" => Some(Self::ReadOnly),
            "workspace-write" | "workspaceWrite" => Some(Self::WorkspaceWrite),
            "danger-full-access" | "dangerFullAccess" => Some(Self::DangerFullAccess),
            _ => None,
        }
    }

    /// Returns `true` if `wire_value` matches this sandbox mode in either kebab-case or camelCase.
    #[must_use]
    pub fn matches_wire_value(self, wire_value: &str) -> bool {
        Self::from_wire_value(wire_value) == Some(self)
    }
}

impl fmt::Display for CodexSandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Codex `approvalsReviewer` routing target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CodexApprovalsReviewer {
    /// Route approval prompts to the human user (`"user"`).
    #[serde(rename = "user")]
    User,
    /// Route approval prompts to Codex's auto-review subagent (`"auto_review"`).
    #[serde(rename = "auto_review")]
    AutoReview,
}

impl CodexApprovalsReviewer {
    /// Returns the wire string sent to Codex `thread/start` and `thread/resume`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::AutoReview => "auto_review",
        }
    }

    /// Parses a Codex wire `approvalsReviewer` string (accepting the legacy
    /// `"guardian_subagent"` alias for [`Self::AutoReview`]).
    #[must_use]
    pub fn from_wire_value(wire_value: &str) -> Option<Self> {
        match wire_value {
            "user" => Some(Self::User),
            "auto_review" | "guardian_subagent" => Some(Self::AutoReview),
            _ => None,
        }
    }

    /// Returns `true` if `wire_value` satisfies this reviewer policy (accepting the legacy
    /// `"guardian_subagent"` alias for [`Self::AutoReview`]).
    #[must_use]
    pub fn matches_wire_value(self, wire_value: &str) -> bool {
        Self::from_wire_value(wire_value) == Some(self)
    }
}

impl fmt::Display for CodexApprovalsReviewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Explicit Codex permission override resolved from a non-inherited [`CodexPermissionMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CodexPermissionAxes {
    /// Approval prompt policy axis.
    pub approval_policy: CodexApprovalPolicy,
    /// Filesystem/network sandbox axis.
    pub sandbox: CodexSandboxMode,
    /// Explicit `approvalsReviewer` override (`None` for [`CodexPermissionMode::FullAccess`],
    /// because `approvalPolicy: "never"` asks no one and sending an explicit reviewer can be
    /// rejected by managed enterprise `auto_review` requirements).
    pub approvals_reviewer: Option<CodexApprovalsReviewer>,
}

/// Expected effective permission axes requested on `thread/start` or `thread/resume`.
///
/// Any `Some(...)` field must be honored by Codex's response; `None` fields (all three for
/// [`CodexPermissionMode::Own`], and `approvals_reviewer` for [`CodexPermissionMode::FullAccess`])
/// accept whatever effective value Codex reports and read it back honestly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct CodexExpectedPermissions {
    /// Expected `approvalPolicy` value, when explicitly requested.
    pub approval_policy: Option<CodexApprovalPolicy>,
    /// Expected `sandbox` mode, when explicitly requested.
    pub sandbox: Option<CodexSandboxMode>,
    /// Expected `approvalsReviewer` target, when explicitly requested.
    pub approvals_reviewer: Option<CodexApprovalsReviewer>,
}

impl CodexExpectedPermissions {
    /// Derives the expected response constraints for a [`CodexPermissionMode`].
    #[must_use]
    pub const fn from_mode(mode: CodexPermissionMode) -> Self {
        match mode.axes() {
            None => Self {
                approval_policy: None,
                sandbox: None,
                approvals_reviewer: None,
            },
            Some(axes) => Self {
                approval_policy: Some(axes.approval_policy),
                sandbox: Some(axes.sandbox),
                approvals_reviewer: axes.approvals_reviewer,
            },
        }
    }

    /// Verifies Codex's reported effective permission fields against all explicitly requested axes.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::UnsupportedPermissionMode`] if any explicitly requested axis was
    /// overridden, omitted, or downgraded by Codex or managed enterprise requirements.
    pub fn verify_response(
        self,
        actual_policy: Option<&str>,
        actual_sandbox: Option<&str>,
        actual_reviewer: Option<&str>,
    ) -> Result<(), DriverError> {
        if let Some(expected_policy) = self.approval_policy
            && !actual_policy.is_some_and(|actual| expected_policy.matches_wire_value(actual))
        {
            return Err(DriverError::UnsupportedPermissionMode {
                mode: expected_policy.as_str().to_owned(),
                reason: format!(
                    "requested Codex approvalPolicy `{expected_policy}`, but server enforced `{}`",
                    actual_policy.unwrap_or("<non-string or missing>")
                ),
            });
        }
        if let Some(expected_sandbox) = self.sandbox
            && !actual_sandbox.is_some_and(|actual| expected_sandbox.matches_wire_value(actual))
        {
            return Err(DriverError::UnsupportedPermissionMode {
                mode: expected_sandbox.as_str().to_owned(),
                reason: format!(
                    "requested Codex sandbox `{expected_sandbox}`, but server enforced `{}`",
                    actual_sandbox.unwrap_or("<missing>")
                ),
            });
        }
        if let Some(expected_reviewer) = self.approvals_reviewer
            && !actual_reviewer.is_some_and(|actual| expected_reviewer.matches_wire_value(actual))
        {
            return Err(DriverError::UnsupportedPermissionMode {
                mode: expected_reviewer.as_str().to_owned(),
                reason: format!(
                    "requested Codex approvalsReviewer `{expected_reviewer}`, but server enforced `{}`",
                    actual_reviewer.unwrap_or("<missing>")
                ),
            });
        }
        Ok(())
    }
}

/// Canonical 4-mode Harn Codex permission model (`own` / `ask` / `auto` / `full-access`).
///
/// - [`Self::Own`] omits `approvalPolicy`, `sandbox`, and `approvalsReviewer` on the wire so
///   Codex inherits the user's `~/.codex/config.toml` directly.
/// - [`Self::Ask`], [`Self::Auto`], and [`Self::FullAccess`] explicitly override per-thread
///   permissions on `thread/start` and `thread/resume`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodexPermissionMode {
    /// Inherit approval policy, sandbox, and reviewer from the user's `~/.codex/config.toml`.
    #[default]
    Own,
    /// Read-only sandbox with explicit human review (`on-request` × `read-only` × `user`).
    Ask,
    /// Workspace-write sandbox with Codex auto-review (`on-request` × `workspace-write` × `auto_review`).
    Auto,
    /// Unsandboxed execution without prompts (`never` × `danger-full-access`, reviewer omitted).
    FullAccess,
}

impl CodexPermissionMode {
    /// All canonical Codex modes in deterministic UI display order.
    pub const ALL: [Self; 4] = [Self::Own, Self::Ask, Self::Auto, Self::FullAccess];

    /// Conservative baseline modes advertised before probing instance permission profiles.
    pub const SAFE_BASELINE: [Self; 3] = [Self::Own, Self::Ask, Self::Auto];

    /// Parses a Harn permission mode identifier strictly into a [`CodexPermissionMode`].
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::UnsupportedPermissionMode`] if `mode_id` is unrecognized.
    pub fn from_mode_id(mode_id: &str) -> Result<Self, DriverError> {
        match mode_id {
            "own" => Ok(Self::Own),
            "ask" => Ok(Self::Ask),
            "auto" => Ok(Self::Auto),
            "full-access" => Ok(Self::FullAccess),
            _ => Err(DriverError::UnsupportedPermissionMode {
                mode: mode_id.to_owned(),
                reason: "expected one of `own`, `ask`, `auto`, `full-access`".to_owned(),
            }),
        }
    }

    /// Resolves a session launch permission mode following Harn's safe-fallback rule:
    ///
    /// - `None` (no explicit selection) uses [`Self::Own`] to inherit `~/.codex/config.toml`.
    /// - Recognized mode IDs (`"own"`, `"ask"`, `"auto"`, `"full-access"`) map directly.
    /// - Any unrecognized mode ID (for example, `"yolo"` or an unknown cross-driver ID) degrades
    ///   safely to [`Self::Ask`] (`on-request` × `read-only` × `user`).
    #[must_use]
    pub fn resolve_for_session(mode_id: Option<&str>) -> Self {
        let Some(raw) = mode_id else {
            return Self::Own;
        };
        if let Ok(mode) = Self::from_mode_id(raw) {
            mode
        } else {
            tracing::warn!(
                requested_mode = raw,
                fallback_mode = Self::Ask.mode_id(),
                "unrecognized Codex permission mode; falling back to ask"
            );
            Self::Ask
        }
    }

    /// Returns the canonical Harn mode identifier.
    #[must_use]
    pub const fn mode_id(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }

    /// Returns explicit Codex wire overrides, or `None` for [`Self::Own`] (inherit `config.toml`).
    #[must_use]
    pub const fn axes(self) -> Option<CodexPermissionAxes> {
        match self {
            Self::Own => None,
            Self::Ask => Some(CodexPermissionAxes {
                approval_policy: CodexApprovalPolicy::OnRequest,
                sandbox: CodexSandboxMode::ReadOnly,
                approvals_reviewer: Some(CodexApprovalsReviewer::User),
            }),
            Self::Auto => Some(CodexPermissionAxes {
                approval_policy: CodexApprovalPolicy::OnRequest,
                sandbox: CodexSandboxMode::WorkspaceWrite,
                approvals_reviewer: Some(CodexApprovalsReviewer::AutoReview),
            }),
            Self::FullAccess => Some(CodexPermissionAxes {
                approval_policy: CodexApprovalPolicy::Never,
                sandbox: CodexSandboxMode::DangerFullAccess,
                approvals_reviewer: None,
            }),
        }
    }

    /// Returns the [`PermissionModeOption`] metadata presented in UIs and health probes.
    #[must_use]
    pub fn to_option(self) -> PermissionModeOption {
        match self {
            Self::Own => PermissionModeOption {
                id: self.mode_id().to_owned(),
                label: "Use Codex's own settings".to_owned(),
                description: Some(
                    "Inherits approval policy, sandbox, and reviewer from your Codex config.toml."
                        .to_owned(),
                ),
                is_read_only_hint: None,
            },
            Self::Ask => PermissionModeOption {
                id: self.mode_id().to_owned(),
                label: "Ask for approval".to_owned(),
                description: Some(
                    "Read-only sandbox; asks the user before running escalated commands or editing files."
                        .to_owned(),
                ),
                is_read_only_hint: Some(true),
            },
            Self::Auto => PermissionModeOption {
                id: self.mode_id().to_owned(),
                label: "Approve for me".to_owned(),
                description: Some(
                    "Workspace-write sandbox with Codex auto-review screening escalated actions."
                        .to_owned(),
                ),
                is_read_only_hint: Some(false),
            },
            Self::FullAccess => PermissionModeOption {
                id: self.mode_id().to_owned(),
                label: "Full access".to_owned(),
                description: Some(
                    "Unsandboxed host execution without approval prompts.".to_owned(),
                ),
                is_read_only_hint: Some(false),
            },
        }
    }

    /// Returns the `permissionProfile/list` profile ID governing this mode's sandbox axis.
    #[must_use]
    const fn required_profile_id(self) -> Option<&'static str> {
        match self {
            Self::Own => None,
            Self::Ask => Some(PROFILE_READ_ONLY),
            Self::Auto => Some(PROFILE_WORKSPACE),
            Self::FullAccess => Some(PROFILE_DANGER_FULL_ACCESS),
        }
    }
}

impl fmt::Display for CodexPermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.mode_id())
    }
}

impl FromStr for CodexPermissionMode {
    type Err = DriverError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_mode_id(s)
    }
}

/// Honestly classifies Codex's effective `(approvalPolicy, sandbox, approvalsReviewer)` readback
/// into a [`CodexPermissionMode`], or `None` when custom `config.toml` settings do not exactly
/// match a named Harn mode (for example, `workspaceWrite` + `user`).
#[must_use]
pub fn reported_codex_permission_mode(
    approval_policy: Option<&str>,
    sandbox_type: Option<&str>,
    approvals_reviewer: Option<&str>,
) -> Option<CodexPermissionMode> {
    let policy = approval_policy.and_then(CodexApprovalPolicy::from_wire_value);
    let sandbox = sandbox_type.and_then(CodexSandboxMode::from_wire_value);
    let reviewer = approvals_reviewer.and_then(CodexApprovalsReviewer::from_wire_value);
    match (policy, sandbox, reviewer) {
        (Some(CodexApprovalPolicy::Never), Some(CodexSandboxMode::DangerFullAccess), _) => {
            Some(CodexPermissionMode::FullAccess)
        }
        (
            Some(CodexApprovalPolicy::OnRequest),
            Some(CodexSandboxMode::ReadOnly),
            Some(CodexApprovalsReviewer::User) | None,
        ) => Some(CodexPermissionMode::Ask),
        (
            Some(CodexApprovalPolicy::OnRequest),
            Some(CodexSandboxMode::WorkspaceWrite),
            Some(CodexApprovalsReviewer::AutoReview),
        ) => Some(CodexPermissionMode::Auto),
        _ => None,
    }
}

/// Entry decoded from Codex `permissionProfile/list`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CodexPermissionProfileEntry {
    /// Profile identifier (for example, `":read-only"`, `":workspace"`, `":danger-full-access"`).
    #[serde(alias = "profileId", alias = "name")]
    pub id: String,
    /// Whether this profile is permitted for the probed account / organization.
    pub allowed: bool,
}

/// Single `AskForApproval` entry inside `configRequirements/read.allowedApprovalPolicies`.
///
/// Codex 0.173.0 permits both string policies (`"untrusted"`, `"on-request"`, `"never"`) and
/// structured `{"granular": {...}}` objects inside `allowedApprovalPolicies`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum CodexAllowedApprovalPolicy {
    /// Named wire policy string.
    Named(String),
    /// Structured granular or forward-compatible policy object.
    Structured(Value),
}

impl CodexAllowedApprovalPolicy {
    /// Returns the policy string if this entry is [`Self::Named`].
    #[must_use]
    pub fn as_named(&self) -> Option<&str> {
        match self {
            Self::Named(name) => Some(name.as_str()),
            Self::Structured(_) => None,
        }
    }
}

/// Managed auto-review constraints decoded from `configRequirements/read.autoReview`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAutoReviewRequirements {
    /// Model identifiers for which Codex enforces `auto_review` (overriding `user` review and
    /// reducing `danger-full-access` to `workspaceWrite`).
    #[serde(default)]
    pub required_on_models: Option<Vec<String>>,
}

/// Enterprise/managed policy constraints decoded from Codex `configRequirements/read`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexConfigRequirements {
    /// Restrictive allow-list of `AskForApproval` values, when configured by enterprise policy.
    #[serde(default)]
    pub allowed_approval_policies: Option<Vec<CodexAllowedApprovalPolicy>>,
    /// Restrictive allow-list of `sandbox` values, when configured by enterprise policy.
    #[serde(default)]
    pub allowed_sandbox_modes: Option<Vec<String>>,
    /// Managed auto-review requirements (including per-model mandatory auto-review lists).
    #[serde(default)]
    pub auto_review: Option<CodexAutoReviewRequirements>,
}

impl CodexConfigRequirements {
    /// Returns `true` if `model` is subject to mandatory Codex `auto_review`.
    ///
    /// Matches both exact entries and single-namespace provider aliases (for example,
    /// `"openai/gpt-6.2-managed"` matching `"gpt-6.2-managed"`), leaving malformed aliases
    /// unmatched.
    #[must_use]
    pub fn requires_auto_review_for_model(&self, model: &str) -> bool {
        let bare_alias = strip_codex_model_provider(model);
        self.auto_review
            .as_ref()
            .and_then(|ar| ar.required_on_models.as_deref())
            .is_some_and(|models| {
                models
                    .iter()
                    .any(|entry| entry == model || bare_alias == Some(entry.as_str()))
            })
    }
}

/// Strips a single valid `<provider>/` namespace prefix (`[A-Za-z0-9_-]+`) from a Codex model
/// alias, matching Codex's model-requirement matching semantics while leaving malformed aliases
/// (empty prefix/slug, invalid characters, or extra `/`) unmatched.
fn strip_codex_model_provider(model: &str) -> Option<&str> {
    let (provider, slug) = model.split_once('/')?;
    if provider.is_empty()
        || slug.is_empty()
        || slug.contains('/')
        || !provider
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(slug)
}

/// Returns static baseline capabilities for native Codex under the stable non-experimental handshake.
///
/// Under `capabilities.experimentalApi = false`, `supports_plan_mode` is truthfully `false`, and
/// `full-access` is omitted until verified via `permissionProfile/list` in [`crate::DriverHealth`].
#[must_use]
pub fn codex_baseline_capabilities() -> DriverCapabilities {
    DriverCapabilities {
        native_permission_modes: CodexPermissionMode::SAFE_BASELINE
            .into_iter()
            .map(CodexPermissionMode::to_option)
            .collect(),
        supports_plan_mode: false,
        supports_reasoning_stream: true,
        supports_usage_reporting: true,
    }
}

/// Computes effective instance-level allowed Codex permission modes from `permissionProfile/list`
/// and optional `configRequirements/read` enterprise constraints.
///
/// - `own` is always available because it defers to Codex's own `config.toml` and managed policy.
/// - `full-access` is exposed **only** when `:danger-full-access` is explicitly present with
///   `allowed == true` and permitted by `requirements`.
/// - Model-specific `autoReview.requiredOnModels` restrictions are **not** applied here because
///   instance-level probes cover multiple models; call
///   [`resolve_allowed_permission_modes_for_model`] once a target model is known.
#[must_use]
pub fn resolve_allowed_permission_modes(
    profiles: &[CodexPermissionProfileEntry],
    requirements: Option<&CodexConfigRequirements>,
) -> Vec<PermissionModeOption> {
    resolve_allowed_permission_modes_for_model(profiles, requirements, None)
}

/// Computes effective allowed Codex permission modes for an optional target `model`.
///
/// When `model` is listed in `requirements.auto_review.required_on_models`, `ask` (which requires
/// `user` review) and `full-access` (whose `danger-full-access` sandbox is reduced to
/// `workspaceWrite`) are omitted so callers do not advertise modes Codex will override.
#[must_use]
pub fn resolve_allowed_permission_modes_for_model(
    profiles: &[CodexPermissionProfileEntry],
    requirements: Option<&CodexConfigRequirements>,
    model: Option<&str>,
) -> Vec<PermissionModeOption> {
    CodexPermissionMode::ALL
        .into_iter()
        .filter(|&mode| is_mode_allowed(mode, profiles, requirements, model))
        .map(CodexPermissionMode::to_option)
        .collect()
}

fn is_mode_allowed(
    mode: CodexPermissionMode,
    profiles: &[CodexPermissionProfileEntry],
    requirements: Option<&CodexConfigRequirements>,
    model: Option<&str>,
) -> bool {
    let Some(axes) = mode.axes() else {
        return true;
    };

    if let Some(required_profile) = mode.required_profile_id() {
        let profile_entry = profiles.iter().find(|entry| entry.id == required_profile);
        match mode {
            CodexPermissionMode::FullAccess => {
                if !profile_entry.is_some_and(|entry| entry.allowed) {
                    return false;
                }
            }
            CodexPermissionMode::Ask | CodexPermissionMode::Auto => {
                if profile_entry.is_some_and(|entry| !entry.allowed) {
                    return false;
                }
            }
            CodexPermissionMode::Own => {}
        }
    }

    if let Some(reqs) = requirements {
        if let Some(allowed_policies) = &reqs.allowed_approval_policies
            && !allowed_policies
                .iter()
                .any(|p| p.as_named() == Some(axes.approval_policy.as_str()))
        {
            return false;
        }
        if let Some(allowed_sandboxes) = &reqs.allowed_sandbox_modes
            && !allowed_sandboxes.iter().any(|s| s == axes.sandbox.as_str())
        {
            return false;
        }
        if let Some(target_model) = model
            && reqs.requires_auto_review_for_model(target_model)
            && matches!(
                mode,
                CodexPermissionMode::Ask | CodexPermissionMode::FullAccess
            )
        {
            return false;
        }
    }

    true
}

/// Standard approval options exposed for Codex command and file-change approval prompts.
#[must_use]
pub fn codex_approval_options() -> Vec<ApprovalOption> {
    vec![
        ApprovalOption {
            option_id: "accept".to_owned(),
            label: "Allow once".to_owned(),
            kind: ApprovalOptionKind::AllowOnce,
        },
        ApprovalOption {
            option_id: "acceptForSession".to_owned(),
            label: "Allow for session".to_owned(),
            kind: ApprovalOptionKind::AllowSession,
        },
        ApprovalOption {
            option_id: "decline".to_owned(),
            label: "Decline".to_owned(),
            kind: ApprovalOptionKind::DenyOnce,
        },
    ]
}

/// Maps a Harn [`ApprovalDecision`] to the Codex wire `"decision"` string.
///
/// Note: Codex wire schemas for command and file-change approvals do not accept a free-text
/// `reason` field on `"decline"`; callers persist `reason` in Harn's canonical event stream.
///
/// # Errors
///
/// Returns [`DriverError::InvalidApproval`] for unrecognized option IDs or unsupported variants.
pub fn codex_decision_wire_str(
    approval_id: &str,
    decision: &ApprovalDecision,
) -> Result<&'static str, DriverError> {
    match decision {
        ApprovalDecision::AllowOnce => Ok("accept"),
        ApprovalDecision::AllowSession => Ok("acceptForSession"),
        ApprovalDecision::Deny { .. } => Ok("decline"),
        ApprovalDecision::SelectOption { option_id } => match option_id.as_str() {
            "accept" => Ok("accept"),
            "acceptForSession" => Ok("acceptForSession"),
            "decline" => Ok("decline"),
            other => Err(DriverError::InvalidApproval {
                approval_id: approval_id.to_owned(),
                reason: format!(
                    "unsupported Codex approval option_id `{other}`; expected `accept`, `acceptForSession`, or `decline`"
                ),
            }),
        },
        other => Err(DriverError::InvalidApproval {
            approval_id: approval_id.to_owned(),
            reason: format!("unsupported approval decision variant for Codex: {other:?}"),
        }),
    }
}
