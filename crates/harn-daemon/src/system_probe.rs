//! Lightweight host memory and Linux `cgroups v2` capability probes.

#[cfg(target_os = "linux")]
use std::env;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Reads the current process resident set size in bytes.
///
/// On Linux this parses `VmRSS` from `/proc/self/status` without spawning subprocesses or using
/// `unsafe`. Returns `None` when unavailable or on unsupported platforms.
#[must_use]
pub(crate) fn read_memory_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| parse_vm_rss_bytes(&status))
    }

    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Probes once at startup whether rootless Linux `cgroups v2` process scoping is likely usable.
///
/// Avoids spawning child processes by checking `/sys/fs/cgroup/cgroup.controllers`, a live user
/// session bus (`DBUS_SESSION_BUS_ADDRESS` or `$XDG_RUNTIME_DIR/bus`), and an executable
/// `systemd-run` binary on `PATH`.
#[must_use]
pub(crate) fn probe_cgroup_v2_available() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let has_memory_controller = fs::read_to_string("/sys/fs/cgroup/cgroup.controllers")
            .is_ok_and(|contents| controllers_support_memory(&contents));

        Some(
            has_memory_controller
                && has_user_session_bus()
                && has_executable_in_path("systemd-run"),
        )
    }

    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_vm_rss_bytes(proc_status: &str) -> Option<u64> {
    for line in proc_status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let mut parts = rest.split_whitespace();
            let value = parts.next()?.parse::<u64>().ok()?;
            let multiplier = match parts.next() {
                None | Some("kB" | "KiB") => 1024_u64,
                Some("B") => 1_u64,
                Some("mB" | "MiB") => 1024_u64 * 1024,
                Some(_) => return None,
            };
            return value.checked_mul(multiplier);
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn controllers_support_memory(controllers: &str) -> bool {
    controllers
        .split_whitespace()
        .any(|controller| controller == "memory")
}

#[cfg(target_os = "linux")]
fn has_user_session_bus() -> bool {
    if env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|val| !val.is_empty()) {
        return true;
    }

    env::var_os("XDG_RUNTIME_DIR")
        .filter(|val| !val.is_empty())
        .is_some_and(|dir| Path::new(&dir).join("bus").exists())
}

#[cfg(target_os = "linux")]
fn has_executable_in_path(binary_name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };

    env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(binary_name);
        fs::metadata(&candidate)
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_status_vm_rss_in_kib() {
        let sample = "Name:\tharnd\nVmSize:\t    6852 kB\nVmRSS:\t    2700 kB\nThreads:\t4\n";
        assert_eq!(parse_vm_rss_bytes(sample), Some(2700 * 1024));
    }

    #[test]
    fn returns_none_when_vm_rss_missing_or_malformed() {
        assert_eq!(parse_vm_rss_bytes("Name:\tharnd\n"), None);
        assert_eq!(parse_vm_rss_bytes("VmRSS:\tnot-a-number kB\n"), None);
        assert_eq!(parse_vm_rss_bytes("VmRSS:\t100 weirdUnit\n"), None);
    }

    #[test]
    fn detects_memory_controller_token_precisely() {
        assert!(controllers_support_memory("cpuset cpu io memory pids\n"));
        assert!(!controllers_support_memory("cpuset cpu io pids\n"));
        assert!(!controllers_support_memory("shared_memory\n"));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn unsupported_probes_report_absence() {
        assert_eq!(read_memory_rss_bytes(), None);
        assert_eq!(probe_cgroup_v2_available(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_reports_probe_results() {
        assert!(probe_cgroup_v2_available().is_some());
        assert!(read_memory_rss_bytes().is_some_and(|bytes| bytes > 0));
    }
}
