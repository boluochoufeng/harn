//! Discovers registered command-line agents without opening an account.
use crate::{AgentDriver, io::ProcessGroupChild};
use harn_protocol::{DriverAvailability, DriverDiscovery, DriverKind, driver_descriptors};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

/// Bounds latency when a CLI ignores the version flag.
const VERSION_TIMEOUT: Duration = Duration::from_secs(2);
/// Bounds memory even for a noisy executable.
const VERSION_BYTES: u64 = 4096;

/// Checks registered executables concurrently and returns results in registry order.
pub async fn discover_drivers(
    lookup: impl Fn(DriverKind) -> Option<Arc<dyn AgentDriver>>,
) -> Vec<DriverDiscovery> {
    let mut tasks = tokio::task::JoinSet::new();
    let mut results = Vec::new();
    for descriptor in driver_descriptors() {
        let kind = descriptor.kind;
        if let Some(driver) = lookup(kind) {
            let index = results.len();
            results.push(DriverDiscovery {
                driver_kind: kind,
                availability: DriverAvailability::NotInstalled,
            });
            tasks.spawn(async move { (index, discover(driver.executable()).await) });
        }
    }
    while let Some(result) = tasks.join_next().await {
        let (index, availability) =
            result.expect("discovery tasks have no external cancellation handles");
        results[index].availability = availability;
    }
    results
}

async fn discover(executable: PathBuf) -> DriverAvailability {
    let paths = if executable.is_absolute() {
        vec![executable]
    } else if executable.components().count() == 1 {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .map(|dir| dir.join(&executable))
            .collect()
    } else {
        return DriverAvailability::NotInstalled;
    };
    discover_candidates(paths).await
}

async fn discover_candidates(paths: Vec<PathBuf>) -> DriverAvailability {
    let mut first_error = None;
    for path in paths {
        let meta = match tokio::fs::metadata(&path).await {
            Ok(m) => m,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                continue;
            }
            Err(e) => {
                first_error.get_or_insert((path, e));
                continue;
            }
        };
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return DriverAvailability::Available {
            executable_path: path.display().to_string(),
            version: timeout(VERSION_TIMEOUT, version(&path))
                .await
                .ok()
                .flatten(),
        };
    }
    match first_error {
        Some((path, err)) => DriverAvailability::Error {
            message: format!("{}: {err}", path.display()),
        },
        None => DriverAvailability::NotInstalled,
    }
}

async fn version(path: &Path) -> Option<String> {
    let mut command = Command::new(path);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = ProcessGroupChild::spawn(command).ok()?;
    let mut output = Vec::new();
    child
        .take_stdout()?
        .take(VERSION_BYTES)
        .read_to_end(&mut output)
        .await
        .ok()?;
    if !child
        .terminate_gracefully(&mut None, VERSION_TIMEOUT)
        .await
        .ok()??
        .success()
    {
        return None;
    }
    std::str::from_utf8(&output)
        .ok()?
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(String::from)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn discovery_continues_past_invalid_path_entries() {
        let root = tempfile::tempdir().unwrap();
        let agent = root.path().join("agent");
        std::fs::write(&agent, "#!/bin/sh\necho v1\n").unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let non_directory = agent.join("agent");
        assert_eq!(
            discover_candidates(vec![non_directory.clone()]).await,
            DriverAvailability::NotInstalled
        );

        // A symlink loop produces a metadata error even for privileged test runners.
        let bad_dir = root.path().join("loop");
        std::os::unix::fs::symlink(&bad_dir, &bad_dir).unwrap();
        let bad_path = bad_dir.join("agent");
        assert!(matches!(
            discover_candidates(vec![bad_path.clone(), non_directory.clone()]).await,
            DriverAvailability::Error { message } if message.contains("loop/agent")
        ));
        assert_eq!(
            discover_candidates(vec![non_directory, bad_path, agent.clone()]).await,
            DriverAvailability::Available {
                executable_path: agent.display().to_string(),
                version: Some("v1".into()),
            }
        );
    }

    #[tokio::test]
    async fn executable_discovery_does_not_require_a_successful_version_probe() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("custom-agent");
        assert_eq!(
            discover(path.clone()).await,
            DriverAvailability::NotInstalled
        );
        std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
        assert_eq!(
            discover(path.clone()).await,
            DriverAvailability::NotInstalled
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let available = DriverAvailability::Available {
            executable_path: path.display().to_string(),
            version: None,
        };
        assert_eq!(discover(path.clone()).await, available);
        std::fs::write(&path, "#!/bin/sh\nsleep 30\n").unwrap();
        let timed_out = timeout(VERSION_TIMEOUT * 2, discover(path.clone()))
            .await
            .unwrap();
        assert_eq!(timed_out, available);
        std::fs::write(&path, "#!/bin/sh\necho \"version 1\"\necho extra\n").unwrap();
        assert!(
            matches!(discover(path).await,DriverAvailability::Available{version:Some(v),..} if v=="version 1")
        );
    }
}
