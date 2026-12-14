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
        match driver {
            DriverKind::Codex => {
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
            DriverKind::Agy | DriverKind::Qwen | DriverKind::Cursor => Self {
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

#[cfg(test)]
mod tests {
    use super::*;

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
