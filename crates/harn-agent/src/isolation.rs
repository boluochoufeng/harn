//! Builds driver-specific subprocess settings for isolated account homes.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use harn_protocol::DriverKind;

/// Environment variable selecting Codex's isolated configuration and credential directory.
pub const ENV_CODEX_HOME: &str = "CODEX_HOME";

/// Forces Codex to store credentials in the isolated home instead of the shared keychain.
pub const CODEX_FILE_CREDENTIAL_STORE_OVERRIDE: &str = "cli_auth_credentials_store=\"file\"";

/// Describes a non-secret environment variable scoped to the agent subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchEnvVar {
    name: String,
    value: OsString,
}

impl LaunchEnvVar {
    /// Creates an environment variable entry.
    #[must_use]
    pub fn new(name: impl Into<String>, value: impl Into<OsString>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }

    /// Returns the environment variable name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the environment variable value.
    #[must_use]
    pub fn value(&self) -> &OsStr {
        &self.value
    }
}

/// Supplies the environment and CLI arguments required to run an isolated account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedLaunchSpec {
    driver: DriverKind,
    home_dir: PathBuf,
    env_vars: Vec<LaunchEnvVar>,
    extra_args: Vec<String>,
}

impl IsolatedLaunchSpec {
    /// Builds the isolation launch descriptor for `driver` backed by `home_dir`.
    ///
    /// For [`DriverKind::Codex`], sets `CODEX_HOME=<home_dir>` and appends
    /// `-c cli_auth_credentials_store="file"`.
    /// For Antigravity, Qwen Code and Cursor Agent, scopes `HOME` and XDG directories to the isolated account.
    #[must_use]
    pub fn for_driver(driver: DriverKind, home_dir: PathBuf) -> Self {
        match harn_protocol::driver_descriptor(driver).isolation {
            harn_protocol::DriverIsolationKind::CodexHome => {
                let codex_home = home_dir.as_os_str().to_os_string();
                Self {
                    driver,
                    home_dir,
                    env_vars: vec![LaunchEnvVar::new(ENV_CODEX_HOME, codex_home)],
                    extra_args: vec![
                        "-c".to_owned(),
                        CODEX_FILE_CREDENTIAL_STORE_OVERRIDE.to_owned(),
                    ],
                }
            }
            harn_protocol::DriverIsolationKind::HomeAndXdg => Self {
                driver,
                env_vars: vec![
                    LaunchEnvVar::new("HOME", home_dir.as_os_str()),
                    LaunchEnvVar::new("XDG_CONFIG_HOME", home_dir.join(".config")),
                    LaunchEnvVar::new("XDG_DATA_HOME", home_dir.join(".local/share")),
                    LaunchEnvVar::new("XDG_CACHE_HOME", home_dir.join(".cache")),
                    LaunchEnvVar::new("XDG_STATE_HOME", home_dir.join(".local/state")),
                ],
                home_dir,
                extra_args: Vec::new(),
            },
            _ => Self {
                driver,
                home_dir,
                env_vars: Vec::new(),
                extra_args: Vec::new(),
            },
        }
    }

    /// Returns the target driver kind.
    #[must_use]
    pub const fn driver(&self) -> DriverKind {
        self.driver
    }

    /// Returns the isolated home directory path.
    #[must_use]
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    /// Returns child-process environment variables required for account isolation.
    #[must_use]
    pub fn env_vars(&self) -> &[LaunchEnvVar] {
        &self.env_vars
    }

    /// Returns extra CLI arguments required for account isolation.
    #[must_use]
    pub fn extra_args(&self) -> &[String] {
        &self.extra_args
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<IsolatedLaunchSpec>();
    assert_send_sync::<LaunchEnvVar>();
};

/// Builds a shell-safe login action using the session credential environment.
#[must_use]
pub fn build_auth_guidance(
    driver: DriverKind,
    isolated_home: Option<&Path>,
    provider_hint: Option<&str>,
) -> harn_protocol::AuthGuidance {
    use harn_protocol::{AuthAction, AuthGuidance, driver_descriptor};
    let descriptor = driver_descriptor(driver);
    let hint = provider_hint.map(str::trim).filter(|s| !s.is_empty());
    let instructions = hint.map_or_else(
        || format!("Sign in to {} and try again.", descriptor.display_name),
        String::from,
    );
    let mut words = Vec::new();
    if let Some(home) = isolated_home {
        let spec = IsolatedLaunchSpec::for_driver(driver, home.into());
        words.push("env".into());
        words.extend(
            spec.env_vars
                .iter()
                .map(|var| format!("{}={}", var.name(), var.value().to_string_lossy())),
        );
        words.push(descriptor.executable);
        words.extend(spec.extra_args);
    } else {
        words.push(descriptor.executable)
    }
    let action = if driver == DriverKind::Codex {
        words.push("login".into());
        AuthAction::RunCommand {
            command: shell_words::join(words),
        }
    } else if isolated_home.is_none() && hint.is_some() {
        AuthAction::FollowProviderInstructions
    } else {
        AuthAction::OpenCli {
            command: shell_words::join(words),
        }
    };
    AuthGuidance {
        instructions,
        action,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_actions_round_trip_the_isolated_launch_environment() {
        use harn_protocol::AuthAction;
        assert_eq!(
            build_auth_guidance(DriverKind::Codex, None, None).action,
            AuthAction::RunCommand {
                command: "codex login".into()
            }
        );
        let home = Path::new("/tmp/owner's $account");
        for descriptor in harn_protocol::driver_descriptors() {
            let kind = descriptor.kind;
            let guidance = build_auth_guidance(kind, Some(home), Some("Sign in."));
            let command = match guidance.action {
                AuthAction::RunCommand { command } | AuthAction::OpenCli { command } => command,
                _ => panic!("managed accounts require the isolated CLI"),
            };
            let args = shell_words::split(&command).expect("shell_words joined valid arguments");
            assert_eq!(args[0], "env");
            let spec = IsolatedLaunchSpec::for_driver(kind, home.into());
            for (index, var) in spec.env_vars().iter().enumerate() {
                assert_eq!(
                    args[index + 1],
                    format!("{}={}", var.name(), var.value().to_string_lossy())
                );
            }
            let executable = spec.env_vars().len() + 1;
            assert_eq!(args[executable], descriptor.executable);
            if kind == DriverKind::Codex {
                assert_eq!(
                    &args[executable + 1..],
                    ["-c", CODEX_FILE_CREDENTIAL_STORE_OVERRIDE, "login"]
                );
            } else {
                assert_eq!(args.len(), executable + 1);
            }
        }
    }

    #[test]
    fn codex_scopes_file_credentials_to_its_home() {
        let spec = IsolatedLaunchSpec::for_driver(DriverKind::Codex, PathBuf::from("/tmp/example"));
        assert_eq!(spec.driver(), DriverKind::Codex);
        assert_eq!(spec.home_dir(), Path::new("/tmp/example"));
        assert_eq!(spec.env_vars().len(), 1);
        assert_eq!(spec.env_vars()[0].name(), ENV_CODEX_HOME);
        assert_eq!(spec.env_vars()[0].value(), spec.home_dir().as_os_str());
        assert_eq!(
            spec.extra_args(),
            &["-c", CODEX_FILE_CREDENTIAL_STORE_OVERRIDE]
        );
    }

    #[test]
    fn acp_scopes_home_and_xdg_directories() {
        for driver in [DriverKind::Agy, DriverKind::Qwen, DriverKind::Cursor] {
            let launch = IsolatedLaunchSpec::for_driver(driver, PathBuf::from("/tmp/example"));
            assert_eq!(launch.driver(), driver);
            let env: Vec<_> = launch
                .env_vars()
                .iter()
                .map(|var| (var.name(), PathBuf::from(var.value())))
                .collect();
            assert_eq!(
                env,
                vec![
                    ("HOME", launch.home_dir().to_path_buf()),
                    ("XDG_CONFIG_HOME", launch.home_dir().join(".config")),
                    ("XDG_DATA_HOME", launch.home_dir().join(".local/share")),
                    ("XDG_CACHE_HOME", launch.home_dir().join(".cache")),
                    ("XDG_STATE_HOME", launch.home_dir().join(".local/state")),
                ]
            );
            assert_eq!(launch.extra_args(), Vec::<String>::new());
        }
    }
}
