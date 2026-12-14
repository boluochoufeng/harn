//! Launch configuration and registry-command resolution for ACP agents.

use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_ledger::IsolatedLaunchSpec;
use harn_protocol::{DriverKind, ProviderQuotaSupport};
use tokio::process::Command;

use super::transport::PromptAccounting;
use crate::DriverError;

/// Associates a registry launch command with its ACP extensions.
pub(super) struct AcpVendorPreset {
    /// Supplies the built-in command when the registry ID names a known agent.
    pub(super) command: Option<&'static str>,
    /// Defines the scope of token counters reported by the agent.
    pub(super) prompt_accounting: PromptAccounting,
    /// Allows saved instructions to be applied if the CLI advertises support.
    pub(super) accepts_system_prompt_append: bool,
    /// Identifies the available account quota query.
    pub(super) quota_support: ProviderQuotaSupport,
    /// Enables model probes even when the default model has no effort selector.
    pub(super) eager_per_model_effort_probe: bool,
}

impl AcpVendorPreset {
    /// Resolves known IDs and treats custom commands as standard ACP agents.
    pub(super) fn lookup(registry_id: Option<&str>) -> Self {
        let command = match registry_id.map(str::trim) {
            Some("agy") => {
                return Self {
                    command: Some("agy acp --disable-telemetry"),
                    prompt_accounting: PromptAccounting::AgyTurn,
                    accepts_system_prompt_append: true,
                    quota_support: ProviderQuotaSupport::Independent,
                    eager_per_model_effort_probe: true,
                };
            }
            // Qwen rejects --experimental-acp.
            Some("qwen") => Some("qwen --acp"),
            Some("cursor" | "cursor-agent") => Some("cursor-agent acp"),
            Some("opencode") => Some("opencode acp"),
            _ => None,
        };
        Self {
            command,
            prompt_accounting: PromptAccounting::Session,
            accepts_system_prompt_append: false,
            quota_support: ProviderQuotaSupport::None,
            eager_per_model_effort_probe: false,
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
    pub(super) fn command(&self, isolated_home: Option<&Path>) -> Command {
        let mut command = Command::new(&self.executable);
        command.kill_on_drop(true);
        if let Some(home) = isolated_home {
            let isolation = IsolatedLaunchSpec::for_driver(DriverKind::Acp, home.to_path_buf());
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
    /// Override the registry command, for example for an embedded test agent.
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
    pub(super) fn resolve(&self, registry_id: Option<&str>) -> Result<AcpLaunch, DriverError> {
        let id = registry_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| unavailable("no ACP registry identifier configured".to_owned()))?;
        if let Some(launch) = &self.launch_override {
            return Ok(launch.clone());
        }
        let command = AcpVendorPreset::lookup(Some(id)).command.unwrap_or(id);
        let mut words = shell_words::split(command)
            .map_err(|_| unavailable("invalid ACP command string".to_owned()))?
            .into_iter();
        let executable = words
            .next()
            .filter(|word| !word.is_empty())
            .ok_or_else(|| unavailable("empty ACP command".to_owned()))?;
        Ok(AcpLaunch {
            executable: PathBuf::from(executable),
            args: words.collect(),
        })
    }
}

pub(super) fn unavailable(detail: String) -> DriverError {
    DriverError::CliNotInstalled {
        driver: DriverKind::Acp,
        detail,
        install_hint: Some(
            "Install the configured ACP agent CLI and ensure its executable is on PATH.".to_owned(),
        ),
    }
}
