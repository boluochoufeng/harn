//! Captures a bounded, allowlisted login environment for GUI-initiated local launches.

use std::collections::BTreeMap;
use std::io::{self, IsTerminal};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Mutex;
use uuid::Uuid;

/// Bounds the startup cost of user login profiles.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Caps all profile output, including bytes outside the markers.
const MAX_OUTPUT: u64 = 256 * 1024;
/// Prefers Homebrew tools over platform shims on both macOS architectures.
const BREW_PATH: &str = "/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/local/sbin";
/// Keeps basic system tools available when the launcher supplies no PATH.
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Describes how the latest local launch environment was obtained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LaunchEnvSource {
    /// Uses the desktop process environment unchanged.
    Inherited,
    /// Imports selected variables from a login shell.
    LoginShell { shell: PathBuf },
    /// Supplies a minimal executable search path after a probe failure.
    Fallback { reason: String },
}

/// Carries environment overrides separately from their diagnostic description.
#[derive(Clone, Debug)]
pub(crate) struct LaunchEnvironment {
    /// Contains only variables to overlay on the child.
    pub vars: BTreeMap<String, String>,
    /// Identifies the origin without exposing values.
    pub source: LaunchEnvSource,
}

/// Selects whether a launch needs a GUI login shell probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaunchEnvMode {
    /// Skips discovery for terminals and tests.
    Inherited,
    /// Runs the macOS login shell outside GPUI.
    ProbeLoginShell,
}

impl LaunchEnvMode {
    /// Chooses login probing only for non-terminal macOS launches.
    pub(crate) fn detect() -> Self {
        if cfg!(all(target_os = "macos", not(test)))
            && !io::stdin().is_terminal()
            && !io::stdout().is_terminal()
        {
            Self::ProbeLoginShell
        } else {
            Self::Inherited
        }
    }
}

/// Serializes login shell discovery across workbench windows.
#[derive(Clone, Default)]
pub(crate) struct LaunchEnvCache(Arc<Mutex<Option<LaunchEnvironment>>>);

impl LaunchEnvCache {
    /// Supplies a cached launch environment without changing the test process environment.
    #[cfg(test)]
    pub(crate) fn seeded(env: LaunchEnvironment) -> Self {
        Self(Arc::new(Mutex::new(Some(env))))
    }

    /// Restores the diagnostic source on Dock reopen without waiting on a running probe.
    pub(crate) fn source(&self) -> Option<LaunchEnvSource> {
        self.0
            .try_lock()
            .ok()?
            .as_ref()
            .map(|env| env.source.clone())
    }

    /// Reuses the last GUI result unless a daemon restart requested fresh variables.
    ///
    /// # Cancel safety
    ///
    /// Dropping a pending probe kills its process group and leaves the cache unchanged.
    pub(crate) async fn resolve(
        &self,
        mode: LaunchEnvMode,
        force_refresh: bool,
    ) -> LaunchEnvironment {
        if mode == LaunchEnvMode::Inherited {
            return LaunchEnvironment {
                vars: BTreeMap::new(),
                source: LaunchEnvSource::Inherited,
            };
        }
        let mut cache = self.0.lock().await;
        if !force_refresh && let Some(env) = cache.as_ref() {
            return env.clone();
        }
        let shell = std::env::var_os("SHELL")
            .map(PathBuf::from)
            .into_iter()
            .chain([PathBuf::from("/bin/zsh"), PathBuf::from("/bin/sh")])
            .find(|p| {
                p.is_absolute()
                    && p.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            });
        let env = match shell {
            Some(shell) => probe(shell).await,
            None => fallback("No executable login shell".into()),
        };
        *cache = Some(env.clone());
        env
    }
}

fn fallback(reason: String) -> LaunchEnvironment {
    let inherited = std::env::var("PATH").unwrap_or_default();
    let mut paths = Vec::new();
    for dir in [BREW_PATH, &inherited, SYSTEM_PATH]
        .into_iter()
        .flat_map(|s| s.split(':'))
    {
        if !dir.is_empty() && !paths.contains(&dir) {
            paths.push(dir);
        }
    }
    LaunchEnvironment {
        vars: BTreeMap::from([("PATH".into(), paths.join(":"))]),
        source: LaunchEnvSource::Fallback { reason },
    }
}

async fn probe(shell: PathBuf) -> LaunchEnvironment {
    let id = Uuid::new_v4();
    let start = format!("__HARN_ENV_{id}_START__");
    let end = format!("__HARN_ENV_{id}_END__");
    let script = format!(r"printf '{start}\0'; /usr/bin/env -0 && printf '{end}\0'");
    match capture(Command::new(&shell).args(["-l", "-c", &script]))
        .await
        .and_then(|bytes| parse(&bytes, &start, &end))
    {
        Ok(vars) => LaunchEnvironment {
            vars,
            source: LaunchEnvSource::LoginShell { shell },
        },
        Err(err) => fallback(err.to_string()),
    }
}

struct ProcessGroupGuard {
    group: Option<Pid>,
}

impl ProcessGroupGuard {
    fn terminate(&mut self) -> rustix::io::Result<()> {
        if let Some(group) = self.group.take()
            && let Err(err) = kill_process_group(group, Signal::KILL)
            && err != rustix::io::Errno::SRCH
        {
            return Err(err);
        }
        Ok(())
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Err(err) = self.terminate() {
            tracing::warn!("Failed to terminate login shell group: {err}");
        }
    }
}

async fn capture(command: &mut Command) -> io::Result<Vec<u8>> {
    let mut child = command
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let group = Pid::from_raw(child.id().expect("newly spawned shell is unreaped") as i32)
        .expect("child PIDs are positive");
    let mut guard = ProcessGroupGuard { group: Some(group) };
    let result = tokio::time::timeout(PROBE_TIMEOUT, async {
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .expect("probe stdout was piped")
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() as u64 > MAX_OUTPUT {
            return Err(io::Error::other("Login shell exceeded output limit"));
        }
        let status = child.wait().await?;
        guard.group = None;
        Ok((bytes, status))
    })
    .await
    .map_err(|_| io::Error::other("Login shell timed out"))
    .and_then(|v| v);
    match result {
        Ok((bytes, status)) if status.success() => Ok(bytes),
        Ok((_, status)) => Err(io::Error::other(format!(
            "Login shell exited with {status}"
        ))),
        Err(err) => {
            // Descendants may hold the pipe even after the shell itself exits.
            if let Err(err) = guard.terminate() {
                tracing::warn!("Failed to terminate login shell group: {err}");
                child.start_kill()?;
            }
            child.wait().await?;
            Err(err)
        }
    }
}

fn parse(bytes: &[u8], start: &str, end: &str) -> io::Result<BTreeMap<String, String>> {
    let marker = format!("{start}\0");
    let pos = bytes
        .windows(marker.len())
        .position(|s| s == marker.as_bytes())
        .ok_or_else(|| io::Error::other("Missing login environment start"))?;
    let mut vars = BTreeMap::new();
    for entry in bytes[pos + marker.len()..].split_inclusive(|b| *b == 0) {
        let Some(raw) = entry.strip_suffix(&[0]) else {
            break;
        };
        if raw == end.as_bytes() {
            if vars
                .get("PATH")
                .is_some_and(|v: &String| !v.trim().is_empty())
            {
                return Ok(vars);
            }
            return Err(io::Error::other("Login shell returned an empty PATH"));
        }
        let Ok(pair) = std::str::from_utf8(raw) else {
            continue;
        };
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if matches!(
            key,
            "PATH"
                | "EDITOR"
                | "VISUAL"
                | "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "ALL_PROXY"
                | "NO_PROXY"
                | "http_proxy"
                | "https_proxy"
                | "all_proxy"
                | "no_proxy"
                | "SSL_CERT_FILE"
                | "SSL_CERT_DIR"
                | "CURL_CA_BUNDLE"
                | "REQUESTS_CA_BUNDLE"
                | "NODE_EXTRA_CA_CERTS"
                | "GIT_SSL_CAINFO"
                | "LANG"
                | "LANGUAGE"
                | "LC_ALL"
                | "LC_CTYPE"
                | "LC_COLLATE"
                | "LC_TIME"
                | "LC_NUMERIC"
                | "LC_MONETARY"
                | "LC_MESSAGES"
                | "LC_PAPER"
                | "LC_NAME"
                | "LC_ADDRESS"
                | "LC_TELEPHONE"
                | "LC_MEASUREMENT"
                | "LC_IDENTIFICATION"
        ) {
            vars.insert(key.to_owned(), value.to_owned());
        }
    }
    Err(io::Error::other("Missing login environment end"))
}

#[cfg(test)]
mod tests {
    //! Exercises the probe boundary with noisy profiles and real subprocesses.
    use super::*;

    #[test]
    fn filters_only_marked_values() {
        let id = Uuid::new_v4().to_string();
        let end = format!("{id}_end");
        let data = format!(
            "PATH=bad\0noise{id}\0PATH=/bin\0EDITOR=a=b\0LC_TIME=fr\0HTTP_PROXY=p\0HARN_SOCKET=x\0HOME=x\0CODEX_HOME=x\0DYLD_INSERT_LIBRARIES=x\0API_KEY=x\0LC_TOKEN=x\0NODE_OPTIONS=x\0{end}\0PATH=bad\0"
        );
        let vars = parse(data.as_bytes(), &id, &end).unwrap();
        assert_eq!(vars.len(), 4);
        assert_eq!(vars["PATH"], "/bin");
        assert_eq!(vars["EDITOR"], "a=b");
        for invalid in [
            b"x\0PATH=\0y\0".as_slice(),
            b"x\0PATH=/bin\0y",
            b"PATH=/bin\0y\0",
        ] {
            assert!(parse(invalid, "x", "y").is_err());
        }
    }

    async fn assert_descendant_killed(pid_file: PathBuf) {
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        std::fs::remove_file(pid_file).unwrap();
        let pid = Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
        for _ in 0..50 {
            if rustix::process::test_kill_process(pid).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(rustix::process::test_kill_process(pid).is_err());
    }

    #[tokio::test]
    async fn cancelling_probe_kills_hung_descendants() {
        let pid_file = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", r#"sleep 30 & echo $! > "$1"; wait"#, "sh"])
            .arg(&pid_file);
        tokio::select! {
            result = capture(&mut command) => panic!("probe ended before cancellation: {result:?}"),
            () = async {
                while !std::fs::read_to_string(&pid_file).is_ok_and(|s| s.ends_with('\n')) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {}
        }
        assert_descendant_killed(pid_file).await;
    }

    #[tokio::test]
    async fn bounds_profile_output_and_kills_hung_descendants() {
        let err = capture(Command::new("/bin/sh").args(["-c", "yes x"]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("output limit"));
        let pid_file = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let start = std::time::Instant::now();
        let err = capture(
            Command::new("/bin/sh")
                .args(["-c", r#"sleep 30 & echo $! > "$1"; wait"#, "sh"])
                .arg(&pid_file),
        )
        .await
        .unwrap_err();
        assert!(start.elapsed() >= PROBE_TIMEOUT && start.elapsed() < Duration::from_secs(4));
        assert!(err.to_string().contains("timed out"));
        assert_descendant_killed(pid_file).await;
        let env = fallback(err.to_string());
        assert!(env.vars["PATH"].starts_with(BREW_PATH));
        assert!(matches!(env.source, LaunchEnvSource::Fallback { .. }));
    }
}
