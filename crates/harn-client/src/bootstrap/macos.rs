//! Launches macOS daemons through a transient launchd job so they outlive the app coalition.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, thread};

use tokio::task;

use super::{LaunchSpec, SCRUBBED_ENV_KEYS, TEMP_CREATE_ATTEMPTS};

/// Identifies the system launchd control utility used to register transient jobs.
const LAUNCHCTL_PATH: &str = "/bin/launchctl";
/// Identifies the POSIX shell that hosts the short-lived startup supervisor.
const SH_PATH: &str = "/bin/sh";
/// Prefix shared by transient Harn daemon launchd jobs.
const JOB_LABEL_PREFIX: &str = "dev.harn.launch";
/// Extra grace before the launcher exits on its own if the client terminates abruptly.
const WRAPPER_WATCHDOG_MARGIN: Duration = Duration::from_secs(5);
/// Highest shell status code treated as a signal exit (128 + signal 64).
const MAX_SHELL_SIGNAL_STATUS: i32 = 128 + 64;
/// Short-lived supervisor that starts the daemon, records early exits, and exits on bootout.
const WRAPPER_SCRIPT: &str = r#"
status_file="$1"
stderr_file="$2"
watch_secs="$3"
shift 3
unset HARN_WS_LISTEN HARN_SOCKET HARN_HOME
watchdog=""
cleanup() {
    if [ -n "$watchdog" ]; then
        kill "$watchdog" 2>/dev/null || true
    fi
    exit 0
}
trap cleanup TERM INT
"$@" </dev/null >/dev/null 2>>"$stderr_file" &
child=$!
main_pid=$$
(
    sp=""
    trap 'if [ -n "$sp" ]; then kill "$sp" 2>/dev/null || true; fi; exit 0' TERM INT
    /bin/sleep "$watch_secs" &
    sp=$!
    wait "$sp" 2>/dev/null && kill -TERM "$main_pid" 2>/dev/null || true
) </dev/null >/dev/null 2>&1 &
watchdog=$!
wait "$child"
code=$?
if [ -n "$watchdog" ]; then
    kill "$watchdog" 2>/dev/null || true
fi
printf '%s\n' "$code" > "${status_file}.tmp" && /bin/mv -f "${status_file}.tmp" "$status_file"
exit 0
"#;

/// Tracks a transient macOS launchd supervisor until startup completes or fails.
pub(super) struct LaunchdDaemon {
    service_target: Option<String>,
    launch_dir: Option<PathBuf>,
    status_path: PathBuf,
    stderr: Option<File>,
}

impl LaunchdDaemon {
    /// Attempts to start the daemon in a detached `gui/<uid>` launchd job.
    ///
    /// Returns `None` when the launch specification cannot be encoded as a launchd plist or when
    /// the current session cannot bootstrap into the user's GUI launchd domain, allowing the
    /// caller to fall back to a direct process spawn.
    pub(super) async fn try_spawn(spec: &LaunchSpec) -> Option<Self> {
        let env_vars = build_child_env(&spec.env_overrides)?;
        let working_dir = env::current_dir()
            .ok()
            .and_then(|path| path_to_xml_str(&path).map(str::to_owned));
        let daemon_args = spec.command_args();
        let mut executable_and_args = Vec::with_capacity(daemon_args.len() + 1);
        executable_and_args.push(path_to_xml_str(&spec.executable)?.to_owned());
        for arg in &daemon_args {
            executable_and_args.push(os_str_to_xml_str(arg)?.to_owned());
        }
        let watch_secs = spec
            .startup_timeout
            .saturating_add(WRAPPER_WATCHDOG_MARGIN)
            .as_secs()
            .max(1);

        let result = task::spawn_blocking(move || {
            spawn_blocking_job(executable_and_args, env_vars, working_dir, watch_secs)
        })
        .await;
        match result {
            Ok(daemon) => daemon,
            Err(err) => {
                tracing::debug!(
                    "launchd bootstrap task failed; falling back to direct spawn: {err}"
                );
                None
            }
        }
    }

    /// Returns the daemon's early exit status once recorded by the launchd supervisor.
    pub(super) fn poll_exit(&self) -> io::Result<Option<ExitStatus>> {
        match fs::read_to_string(&self.status_path) {
            Ok(raw) => {
                let code = raw.trim().parse::<i32>().map_err(|err| {
                    io::Error::new(
                        ErrorKind::InvalidData,
                        format!("invalid daemon exit code {raw:?}: {err}"),
                    )
                })?;
                Ok(Some(exit_status_from_shell_code(code)))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Releases the open diagnostic stderr handle for bounded reading.
    pub(super) fn take_stderr(&mut self) -> Option<File> {
        self.stderr.take()
    }

    /// Unloads the transient supervisor job without stopping the daemon and removes temp files.
    pub(super) async fn finish(mut self) {
        let Some((service_target, launch_dir)) = self.take_cleanup() else {
            return;
        };
        let _ = task::spawn_blocking(move || teardown(&service_target, &launch_dir)).await;
    }

    fn take_cleanup(&mut self) -> Option<(String, PathBuf)> {
        Some((self.service_target.take()?, self.launch_dir.take()?))
    }
}

impl Drop for LaunchdDaemon {
    fn drop(&mut self) {
        let Some((service_target, launch_dir)) = self.take_cleanup() else {
            return;
        };
        // Keep Drop non-blocking on future cancellation; the wrapper also has a watchdog timeout.
        let _ = thread::Builder::new()
            .name("harn-launchd-cleanup".into())
            .spawn(move || teardown(&service_target, &launch_dir));
    }
}

fn spawn_blocking_job(
    executable_and_args: Vec<String>,
    env_vars: BTreeMap<String, String>,
    working_dir: Option<String>,
    watch_secs: u64,
) -> Option<LaunchdDaemon> {
    let (launch_dir, seq) = create_launch_dir().ok()?;
    let cleanup_dir = || {
        let _ = fs::remove_dir_all(&launch_dir);
    };
    let uid = match fs::metadata(&launch_dir) {
        Ok(meta) => meta.uid(),
        Err(err) => {
            tracing::debug!("failed to inspect launchd temp dir: {err}");
            cleanup_dir();
            return None;
        }
    };
    let stderr_path = launch_dir.join("stderr");
    let status_path = launch_dir.join("status");
    let plist_path = launch_dir.join("job.plist");
    let (Some(status_str), Some(stderr_str)) = (
        path_to_xml_str(&status_path).map(str::to_owned),
        path_to_xml_str(&stderr_path).map(str::to_owned),
    ) else {
        cleanup_dir();
        return None;
    };
    let stderr_file = match File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&stderr_path)
    {
        Ok(file) => file,
        Err(err) => {
            tracing::debug!("failed to create launchd stderr file: {err}");
            cleanup_dir();
            return None;
        }
    };

    let label = unique_job_label(seq);
    let mut program_args = Vec::with_capacity(executable_and_args.len() + 7);
    program_args.push(SH_PATH.to_owned());
    program_args.push("-c".to_owned());
    program_args.push(WRAPPER_SCRIPT.to_owned());
    program_args.push("harn-launcher".to_owned());
    program_args.push(status_str);
    program_args.push(stderr_str);
    program_args.push(watch_secs.to_string());
    program_args.extend(executable_and_args);

    let plist = render_plist(&label, &program_args, &env_vars, working_dir.as_deref());
    let write_result = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&plist_path)
        .and_then(|mut file| file.write_all(plist.as_bytes()));
    if let Err(err) = write_result {
        tracing::debug!("failed to write launchd plist: {err}");
        cleanup_dir();
        return None;
    }

    let domain = format!("gui/{uid}");
    let output = Command::new(LAUNCHCTL_PATH)
        .arg("bootstrap")
        .arg(&domain)
        .arg(&plist_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    // launchd parses the plist synchronously during bootstrap, so unlink it immediately.
    let _ = fs::remove_file(&plist_path);

    match output {
        Ok(out) if out.status.success() => Some(LaunchdDaemon {
            service_target: Some(format!("{domain}/{label}")),
            launch_dir: Some(launch_dir),
            status_path,
            stderr: Some(stderr_file),
        }),
        Ok(out) => {
            let detail = String::from_utf8_lossy(&out.stderr);
            tracing::debug!(
                status = %out.status,
                stderr = detail.trim(),
                "launchctl bootstrap failed; falling back to direct spawn"
            );
            cleanup_dir();
            None
        }
        Err(err) => {
            tracing::debug!(
                "failed to run launchctl bootstrap; falling back to direct spawn: {err}"
            );
            cleanup_dir();
            None
        }
    }
}

fn teardown(service_target: &str, launch_dir: &Path) {
    let _ = Command::new(LAUNCHCTL_PATH)
        .arg("bootout")
        .arg(service_target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_dir_all(launch_dir);
}

fn create_launch_dir() -> io::Result<(PathBuf, u64)> {
    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
    let base = env::temp_dir();
    let pid = std::process::id();
    for _ in 0..TEMP_CREATE_ATTEMPTS {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("harn-launch-{pid}-{seq}"));
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok((path, seq)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "exhausted temporary launchd directory attempts",
    ))
}

fn unique_job_label(seq: u64) -> String {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{JOB_LABEL_PREFIX}.{pid}.{nanos}.{seq}")
}

fn build_child_env(overrides: &BTreeMap<String, String>) -> Option<BTreeMap<String, String>> {
    let mut vars = BTreeMap::new();
    for (key, value) in env::vars_os() {
        let (Some(key), Some(value)) = (os_str_to_xml_str(&key), os_str_to_xml_str(&value)) else {
            continue;
        };
        if SCRUBBED_ENV_KEYS.contains(&key) {
            continue;
        }
        vars.insert(key.to_owned(), value.to_owned());
    }
    for (key, value) in overrides {
        if SCRUBBED_ENV_KEYS.contains(&key.as_str()) {
            continue;
        }
        if !is_valid_xml_text(key) || !is_valid_xml_text(value) {
            return None;
        }
        vars.insert(key.clone(), value.clone());
    }
    Some(vars)
}

fn exit_status_from_shell_code(code: i32) -> ExitStatus {
    if (129..=MAX_SHELL_SIGNAL_STATUS).contains(&code) {
        ExitStatus::from_raw(code - 128)
    } else {
        ExitStatus::from_raw((code & 0xff) << 8)
    }
}

fn path_to_xml_str(path: &Path) -> Option<&str> {
    os_str_to_xml_str(path.as_os_str())
}

fn os_str_to_xml_str(value: &std::ffi::OsStr) -> Option<&str> {
    value.to_str().filter(|text| is_valid_xml_text(text))
}

fn is_valid_xml_text(text: &str) -> bool {
    text.chars().all(|c| {
        matches!(
            c,
            '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}'
        )
    })
}

fn write_xml_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(ch),
        }
    }
}

fn render_plist(
    label: &str,
    program_args: &[String],
    env_vars: &BTreeMap<String, String>,
    working_dir: Option<&str>,
) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n",
    );
    out.push_str("  <key>Label</key>\n  <string>");
    write_xml_text(&mut out, label);
    out.push_str("</string>\n");

    out.push_str("  <key>ProgramArguments</key>\n  <array>\n");
    for arg in program_args {
        out.push_str("    <string>");
        write_xml_text(&mut out, arg);
        out.push_str("</string>\n");
    }
    out.push_str("  </array>\n");

    if let Some(dir) = working_dir {
        out.push_str("  <key>WorkingDirectory</key>\n  <string>");
        write_xml_text(&mut out, dir);
        out.push_str("</string>\n");
    }

    if !env_vars.is_empty() {
        out.push_str("  <key>EnvironmentVariables</key>\n  <dict>\n");
        for (key, value) in env_vars {
            out.push_str("    <key>");
            write_xml_text(&mut out, key);
            out.push_str("</key>\n    <string>");
            write_xml_text(&mut out, value);
            out.push_str("</string>\n");
        }
        out.push_str("  </dict>\n");
    }

    // Run once, keep native app scheduling priority, and leave the spawned daemon running on bootout.
    let _ = writeln!(
        out,
        "  <key>RunAtLoad</key>\n  <true/>\n\
         \x20 <key>KeepAlive</key>\n  <false/>\n\
         \x20 <key>LaunchOnlyOnce</key>\n  <true/>\n\
         \x20 <key>AbandonProcessGroup</key>\n  <true/>\n\
         \x20 <key>ProcessType</key>\n  <string>Interactive</string>\n\
         </dict>\n\
         </plist>"
    );
    out
}

#[cfg(test)]
mod tests {
    //! Checks XML plist generation, escaping, and shell status decoding on macOS.
    use super::*;

    #[test]
    fn xml_plist_escapes_special_characters_and_passes_plutil_lint() {
        let args = vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo \"a & b < c > d\"".into(),
        ];
        let env = BTreeMap::from([
            ("PLAIN".into(), "value".into()),
            ("SPECIAL".into(), "x&y<z>w\r\n".into()),
        ]);
        let plist = render_plist("dev.harn.launch.test", &args, &env, Some("/tmp/a & b"));
        assert!(plist.contains("echo \"a &amp; b &lt; c &gt; d\""));
        assert!(plist.contains("x&amp;y&lt;z&gt;w&#13;\n"));
        assert!(plist.contains("<key>AbandonProcessGroup</key>\n  <true/>"));
        assert!(plist.contains("<key>LaunchOnlyOnce</key>\n  <true/>"));
        assert!(plist.contains("<key>ProcessType</key>\n  <string>Interactive</string>"));

        let (dir, _) = create_launch_dir().unwrap();
        let path = dir.join("lint.plist");
        fs::write(&path, &plist).unwrap();
        let status = Command::new("plutil")
            .args(["-lint", "-s"])
            .arg(&path)
            .status()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            status.success(),
            "plutil rejected generated plist:\n{plist}"
        );
    }

    #[test]
    fn rejects_xml_illegal_control_characters_in_explicit_env_overrides() {
        assert!(!is_valid_xml_text("esc\u{1b}[31m"));
        assert!(!is_valid_xml_text("bell\u{07}"));
        assert!(is_valid_xml_text("ok\tline\nbreak\r"));

        let bad = BTreeMap::from([("BAD".into(), "a\u{1b}b".into())]);
        assert!(build_child_env(&bad).is_none());

        let scrubbed = BTreeMap::from([
            ("HARN_HOME".into(), "/bad\u{07}".into()),
            ("HARN_SOCKET".into(), "/tmp/s".into()),
            ("HARN_WS_LISTEN".into(), "127.0.0.1:4869".into()),
            ("KEEP".into(), "yes".into()),
        ]);
        let env = build_child_env(&scrubbed).unwrap();
        assert!(!env.contains_key("HARN_HOME"));
        assert!(!env.contains_key("HARN_SOCKET"));
        assert!(!env.contains_key("HARN_WS_LISTEN"));
        assert_eq!(env.get("KEEP").map(String::as_str), Some("yes"));
    }

    #[test]
    fn decodes_shell_exit_and_signal_codes_into_unix_exit_status() {
        let ok = exit_status_from_shell_code(0);
        assert_eq!(ok.code(), Some(0));
        assert_eq!(ok.signal(), None);

        let err = exit_status_from_shell_code(42);
        assert_eq!(err.code(), Some(42));
        assert_eq!(err.signal(), None);
        assert_eq!(err.to_string(), "exit status: 42");

        let killed = exit_status_from_shell_code(128 + 9);
        assert_eq!(killed.code(), None);
        assert_eq!(killed.signal(), Some(9));
        assert!(killed.to_string().contains("signal: 9"), "{killed}");

        let edge = exit_status_from_shell_code(255);
        assert_eq!(edge.code(), Some(255));
        assert_eq!(edge.signal(), None);
    }
}
