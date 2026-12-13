//! Launch configuration and registry-command resolution for ACP agents.

use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_ledger::IsolatedLaunchSpec;
use harn_protocol::DriverKind;
use tokio::process::Command;

use crate::DriverError;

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
        let command = match id {
            "agy" => "agy acp --disable-telemetry",
            // Qwen exposes the undocumented --acp flag and rejects --experimental-acp.
            "qwen" => "qwen --acp",
            "cursor" | "cursor-agent" => "cursor-agent acp",
            "opencode" => "opencode acp",
            other => other,
        };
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
