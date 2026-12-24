//! Launch commands and capabilities for supported ACP agents.

use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_protocol::{DriverKind, ProviderQuotaSupport};
use tokio::process::Command;

use super::transport::PromptAccounting;
use crate::DriverError;
use crate::isolation::IsolatedLaunchSpec;

/// Identifies an agent supported by the shared ACP transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AcpAgent {
    /// Runs Antigravity with telemetry disabled.
    Agy,
    /// Runs Qwen Code in ACP mode.
    Qwen,
    /// Runs Cursor Agent in ACP mode.
    Cursor,
}

impl AcpAgent {
    /// Returns the provider identity used by the daemon and account ledger.
    #[must_use]
    pub const fn driver_kind(self) -> DriverKind {
        match self {
            Self::Agy => DriverKind::Agy,
            Self::Qwen => DriverKind::Qwen,
            Self::Cursor => DriverKind::Cursor,
        }
    }
}

/// Selects vendor-specific behavior beyond standard ACP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AcpDialect {
    /// Closes streamed output at nonempty usage boundaries.
    pub(super) usage_ends_model_step: bool,
    /// Recognizes the native delegation tool.
    pub(super) classify_invoke_subagent: bool,
    /// Hides child tool notifications forwarded to the parent.
    pub(super) filter_forwarded_child_tools: bool,
    /// Discards the runtime after an interrupted prompt.
    pub(super) restart_runtime_after_interrupt: bool,
}

/// Associates an agent's launch command with its ACP extensions.
pub(super) struct AcpVendorPreset {
    /// Selects how the session translates this vendor’s events.
    pub(super) dialect: AcpDialect,
    /// Names the agent CLI on PATH.
    executable: String,
    /// Enables ACP over stdio.
    args: &'static [&'static str],
    /// Identifies agents that omit implementation metadata during initialization.
    pub(super) display_name: String,
    /// Defines the scope of token counters reported by the agent.
    pub(super) prompt_accounting: PromptAccounting,
    /// Allows saved instructions to be applied if the CLI advertises support.
    pub(super) accepts_system_prompt_append: bool,
    /// Identifies the available account quota query.
    pub(super) quota_support: ProviderQuotaSupport,
    /// Enables model probes even when the default model has no effort selector.
    pub(super) eager_per_model_effort_probe: bool,
    /// Ordered native default permission modes for new threads (guarded auto-approval first,
    /// followed by safer interactive fallbacks; never unrestricted bypass modes).
    pub(super) preferred_default_modes: &'static [&'static str],
}

impl AcpVendorPreset {
    /// Returns the fixed launch command and capabilities for an adapted agent.
    pub(super) fn for_agent(agent: AcpAgent) -> Self {
        let descriptor = harn_protocol::driver_descriptor(agent.driver_kind());
        let standard = AcpDialect {
            usage_ends_model_step: false,
            classify_invoke_subagent: false,
            filter_forwarded_child_tools: false,
            restart_runtime_after_interrupt: false,
        };
        match agent {
            AcpAgent::Agy => Self {
                dialect: AcpDialect {
                    usage_ends_model_step: true,
                    classify_invoke_subagent: true,
                    filter_forwarded_child_tools: true,
                    restart_runtime_after_interrupt: true,
                },
                executable: descriptor.executable,
                args: &["acp", "--disable-telemetry"],
                display_name: descriptor.display_name,
                prompt_accounting: PromptAccounting::AgyTurn,
                accepts_system_prompt_append: descriptor.system_prompt
                    == harn_protocol::SystemPromptSupport::RequiresAgentAdvertisement,
                quota_support: descriptor.quota_support,
                eager_per_model_effort_probe: true,
                preferred_default_modes: &["auto", "accept-edits", "default"],
            },
            AcpAgent::Qwen => Self {
                executable: descriptor.executable,
                args: &["--acp"],
                display_name: descriptor.display_name,
                dialect: standard,
                prompt_accounting: PromptAccounting::Session,
                accepts_system_prompt_append: descriptor.system_prompt
                    == harn_protocol::SystemPromptSupport::RequiresAgentAdvertisement,
                quota_support: descriptor.quota_support,
                eager_per_model_effort_probe: false,
                preferred_default_modes: &["auto", "acceptEdits", "default"],
            },
            AcpAgent::Cursor => Self {
                executable: descriptor.executable,
                args: &["acp"],
                display_name: descriptor.display_name,
                dialect: standard,
                prompt_accounting: PromptAccounting::Session,
                accepts_system_prompt_append: descriptor.system_prompt
                    == harn_protocol::SystemPromptSupport::RequiresAgentAdvertisement,
                quota_support: descriptor.quota_support,
                eager_per_model_effort_probe: false,
                preferred_default_modes: &["agent"],
            },
        }
    }
}

/// Executable and arguments for an ACP stdio agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpLaunch {
    /// Executable path or command name resolved on PATH.
    pub executable: PathBuf,
    /// Arguments passed directly to the executable.
    pub args: Vec<String>,
}

impl AcpLaunch {
    /// Applies the same account environment to ACP sessions and CLI queries.
    pub(super) fn command(&self, driver: DriverKind, isolated_home: Option<&Path>) -> Command {
        let mut command = Command::new(&self.executable);
        command.kill_on_drop(true);
        if let Some(home) = isolated_home {
            let isolation = IsolatedLaunchSpec::for_driver(driver, home.to_path_buf());
            command.envs(
                isolation
                    .env_vars()
                    .iter()
                    .map(|var| (var.name(), var.value())),
            );
        }
        command
    }
}

/// Launch override and timeouts for ACP subprocesses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpDriverConfig {
    /// Overrides the built-in command, for example for an embedded test agent.
    pub launch_override: Option<AcpLaunch>,
    /// Bound initialization and session setup.
    pub handshake_timeout: Duration,
    /// Bound writes to the subprocess.
    pub write_timeout: Duration,
    /// Grace period for session close and process shutdown.
    pub shutdown_timeout: Duration,
}

impl Default for AcpDriverConfig {
    fn default() -> Self {
        Self {
            launch_override: None,
            handshake_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(10),
            shutdown_timeout: Duration::from_secs(5),
        }
    }
}

impl AcpDriverConfig {
    /// Selects the launch override or the built-in agent command.
    pub(super) fn resolve(&self, agent: AcpAgent) -> AcpLaunch {
        if let Some(launch) = &self.launch_override {
            return launch.clone();
        }
        let preset = AcpVendorPreset::for_agent(agent);
        AcpLaunch {
            executable: preset.executable.into(),
            args: preset.args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }
}

/// Reports a missing executable for the selected agent.
pub(super) fn unavailable(driver: DriverKind, detail: String) -> DriverError {
    DriverError::CliNotInstalled {
        driver,
        detail,
        install_hint: Some(harn_protocol::driver_descriptor(driver).install.summary),
    }
}

#[cfg(test)]
mod tests {
    //! Verifies the native commands used without a test launch override.

    use super::*;

    #[test]
    fn built_in_commands_use_the_agent_cli_and_its_acp_flags() {
        let config = AcpDriverConfig::default();
        for (agent, executable, args) in [
            (AcpAgent::Agy, "agy", &["acp", "--disable-telemetry"][..]),
            (AcpAgent::Qwen, "qwen", &["--acp"][..]),
            (AcpAgent::Cursor, "cursor-agent", &["acp"][..]),
        ] {
            let launch = config.resolve(agent);
            assert_eq!(launch.executable, Path::new(executable));
            assert_eq!(launch.args, args);
        }
    }
}
