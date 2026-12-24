//! Defines the ordered built-in driver registry and static capabilities.
use crate::{DriverKind, ProviderQuotaSupport, WorkerProtectionNotes};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Selects the credential environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DriverIsolationKind {
    /// Sets only CODEX_HOME.
    CodexHome,
    /// Sets HOME and the XDG directories.
    HomeAndXdg,
}

/// Describes appended instruction support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SystemPromptSupport {
    /// Rejects saved instructions.
    Unsupported,
    /// Requires an explicit capability during handshake.
    RequiresAgentAdvertisement,
}

/// Selects when reasoning effort takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReasoningEffortScope {
    /// Applies to each prompt.
    Turn,
    /// Applies to the entire session.
    Session,
}

/// Describes model-specific health probing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ModelProbeSupport {
    /// Probes account defaults only.
    None,
    /// Can inspect an individual model.
    PerModel,
}

/// Describes how to install a missing CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DriverInstallGuidance {
    /// Explains the installation requirement.
    pub summary: String,
    /// Provides a copyable install command when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub command: Option<String>,
}

/// Defines capabilities shared by all accounts of a driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DriverDescriptor {
    /// Identifies the backend.
    pub kind: DriverKind,
    /// Names the driver in account pickers.
    pub display_name: String,
    /// Summarizes its integration.
    pub description: String,
    /// Names the default executable on PATH.
    pub executable: String,
    /// Guides setup when missing.
    pub install: DriverInstallGuidance,
    /// Selects the managed environment.
    pub isolation: DriverIsolationKind,
    /// Describes quota retrieval.
    pub quota_support: ProviderQuotaSupport,
    /// Governs saved instructions.
    pub system_prompt: SystemPromptSupport,
    /// Determines how effort changes apply.
    pub effort_scope: ReasoningEffortScope,
    /// Controls model-specific discovery.
    pub model_probe: ModelProbeSupport,
    /// Explains worker permission guarantees.
    pub worker_protection: WorkerProtectionNotes,
}

/// Lists drivers in user-facing order.
#[must_use]
pub fn driver_descriptors() -> Vec<DriverDescriptor> {
    [
        DriverKind::Codex,
        DriverKind::Agy,
        DriverKind::Qwen,
        DriverKind::Cursor,
    ]
    .into_iter()
    .map(driver_descriptor)
    .collect()
}

/// Describes the selected driver independently of local installation.
#[must_use]
pub fn driver_descriptor(kind: DriverKind) -> DriverDescriptor {
    let (name, description, executable, command, quota_support) = match kind {
        DriverKind::Codex => (
            "Codex",
            "OpenAI Codex app-server with quota tracking",
            "codex",
            Some("npm install -g @openai/codex"),
            ProviderQuotaSupport::IncludedInHealthProbe,
        ),
        DriverKind::Agy => (
            "Antigravity",
            "Antigravity CLI with quota tracking",
            "agy",
            None,
            ProviderQuotaSupport::Independent,
        ),
        DriverKind::Qwen => (
            "Qwen Code",
            "Qwen Code CLI",
            "qwen",
            Some("npm install -g @qwen-code/qwen-code"),
            ProviderQuotaSupport::None,
        ),
        DriverKind::Cursor => (
            "Cursor Agent",
            "Cursor Agent CLI (cursor-agent)",
            "cursor-agent",
            None,
            ProviderQuotaSupport::None,
        ),
    };
    let codex = kind == DriverKind::Codex;
    DriverDescriptor {
        kind,
        display_name: name.into(),
        description: description.into(),
        executable: executable.into(),
        install: DriverInstallGuidance {
            summary: format!("Install {name} CLI and ensure `{executable}` is on PATH."),
            command: command.map(String::from),
        },
        quota_support,
        isolation: if codex {
            DriverIsolationKind::CodexHome
        } else {
            DriverIsolationKind::HomeAndXdg
        },
        effort_scope: if codex {
            ReasoningEffortScope::Turn
        } else {
            ReasoningEffortScope::Session
        },
        system_prompt: if kind == DriverKind::Agy {
            SystemPromptSupport::RequiresAgentAdvertisement
        } else {
            SystemPromptSupport::Unsupported
        },
        model_probe: if codex {
            ModelProbeSupport::None
        } else {
            ModelProbeSupport::PerModel
        },
        worker_protection: protection_notes(kind),
    }
}

/// Describes provider protections for both worker access policies.
fn protection_notes(kind: DriverKind) -> WorkerProtectionNotes {
    let (read_only, read_write) = match kind {
        DriverKind::Codex => (
            "Sandboxed read-only (prompts on escalation)",
            "Workspace-write sandbox (auto-review on escalation)",
        ),
        DriverKind::Qwen => (
            "Blocks writes & shell (subject to saved Qwen rules)",
            "Default edit mode (auto / acceptEdits / default by advertised support; no OS sandbox)",
        ),
        DriverKind::Agy => (
            "Prompts before edits & commands",
            "Default edit mode (auto / accept-edits / default by advertised support; no OS sandbox)",
        ),
        DriverKind::Cursor => (
            "Advisory read-only (no runtime shell block)",
            "Agent mode (no OS/shell sandbox from worktree)",
        ),
    };
    WorkerProtectionNotes {
        read_only: read_only.into(),
        read_write: read_write.into(),
    }
}
