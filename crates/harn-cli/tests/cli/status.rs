//! CLI status, offline error reporting, help, version, and argument validation tests.

use std::process::Command;

use harn_daemon::{DaemonConfig, DaemonServer};
use harn_protocol::{FocusCounts, SystemStatusResult};

use crate::support::*;

#[tokio::test]
async fn harn_status_human_and_json_end_to_end() {
    let temp = ShortTempDir::new("e2e");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    seed_focus_state(server.store()).await;

    let harn_bin = env!("CARGO_BIN_EXE_harn");
    let socket_path = server.socket_path().to_path_buf();
    let data_dir = config.data_dir().to_path_buf();

    // 1. `harn status --json --socket <path>`
    let sock_for_json = socket_path.clone();
    let json_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--json", "--socket"])
            .arg(&sock_for_json)
            .output()
            .expect("harn status --json should execute")
    })
    .await
    .unwrap();

    assert!(
        json_output.status.success(),
        "expected exit 0; stderr: {}",
        String::from_utf8_lossy(&json_output.stderr)
    );
    assert_eq!(json_output.stderr, b"");

    let report: serde_json::Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert_eq!(report["daemon"]["pid"], std::process::id());
    assert_eq!(
        report["daemon"]["socket_path"],
        socket_path.to_str().unwrap()
    );
    assert_eq!(report["latest_event_seq"], 3);
    let parsed: SystemStatusResult = serde_json::from_value(report["status"].clone()).unwrap();
    assert_eq!(
        parsed.focus_counts,
        FocusCounts {
            needs_decision: 1,
            ready: 2,
            error: 1,
        }
    );
    assert_eq!(parsed.active_turns, 0);
    assert_eq!(parsed.cgroup_available, server.cgroup_available());
    #[cfg(target_os = "linux")]
    assert!(parsed.memory_rss_bytes.is_some_and(|bytes| bytes > 0));

    // 2. `harn status --socket <path>` (human-readable)
    let sock_for_human = socket_path.clone();
    let human_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--socket"])
            .arg(&sock_for_human)
            .output()
            .expect("harn status should execute")
    })
    .await
    .unwrap();

    assert!(
        human_output.status.success(),
        "expected exit 0; stderr: {}",
        String::from_utf8_lossy(&human_output.stderr)
    );
    let human_stdout = String::from_utf8(human_output.stdout).unwrap();
    assert!(human_stdout.contains(&format!("harnd v{}", env!("CARGO_PKG_VERSION"))));
    assert!(human_stdout.contains("events: seq 3"));
    assert!(human_stdout.contains("focus: needs_decision=1 ready=2 error=1"));
    assert!(human_stdout.contains("active_turns: 0"));
    assert!(human_stdout.contains("memory_rss:"));
    assert!(human_stdout.contains("cgroup_v2:"));

    // 3. `HARN_HOME` env discovery (without `--socket` or `HARN_SOCKET`)
    let env_home_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--json"])
            .env("HARN_HOME", &data_dir)
            .env_remove("HARN_SOCKET")
            .output()
            .expect("harn status via HARN_HOME should execute")
    })
    .await
    .unwrap();
    assert!(
        env_home_output.status.success(),
        "HARN_HOME discovery failed: {}",
        String::from_utf8_lossy(&env_home_output.stderr)
    );
    let env_home_parsed: serde_json::Value =
        serde_json::from_slice(&env_home_output.stdout).unwrap();
    assert_eq!(env_home_parsed["daemon"], report["daemon"]);
    assert_eq!(
        env_home_parsed["status"]["focus_counts"],
        report["status"]["focus_counts"]
    );

    // 4. `HARN_SOCKET` env discovery
    let env_sock_output = tokio::task::spawn_blocking(move || {
        Command::new(harn_bin)
            .args(["status", "--json"])
            .env("HARN_SOCKET", &socket_path)
            .output()
            .expect("harn status via HARN_SOCKET should execute")
    })
    .await
    .unwrap();
    assert!(env_sock_output.status.success());

    let socket_path = server.socket_path().to_owned();
    let task = tokio::spawn(server.run_until(std::future::pending()));
    let stopped: harn_protocol::SystemShutdownResult =
        run_harn_json(&socket_path, &["daemon", "stop", "--json"]).await;
    assert_eq!(stopped.pid, std::process::id());
    assert_eq!(
        stopped.instance_id.as_str(),
        report["daemon"]["instance_id"]
    );
    assert!(!socket_path.exists());
    task.await.unwrap().unwrap();
}

#[test]
fn harn_status_fails_cleanly_when_daemon_is_not_running() {
    let temp = ShortTempDir::new("down");
    let missing_socket = temp.root.join("missing.sock");
    let harn_bin = env!("CARGO_BIN_EXE_harn");

    let output = Command::new(harn_bin)
        .args(["status", "--socket"])
        .arg(&missing_socket)
        .output()
        .expect("harn binary should execute");

    assert!(!output.status.success(), "expected non-zero exit status");
    assert!(
        output.stdout.is_empty(),
        "stdout must stay empty on connection error"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("harnd"),
        "stderr should mention harnd: {stderr}"
    );
    assert!(
        stderr.contains(&missing_socket.display().to_string()),
        "stderr should include target socket path: {stderr}"
    );
}

#[test]
fn harn_help_version_and_invalid_args() {
    let harn_bin = env!("CARGO_BIN_EXE_harn");

    let help = Command::new(harn_bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: harn"));

    let status_help = Command::new(harn_bin)
        .args(["status", "--help"])
        .output()
        .unwrap();
    assert!(status_help.status.success());
    assert!(String::from_utf8_lossy(&status_help.stdout).contains("Usage: harn status"));

    let provider_help = Command::new(harn_bin)
        .args(["provider", "add", "--help"])
        .output()
        .unwrap();
    assert!(provider_help.status.success());
    let help_text = String::from_utf8_lossy(&provider_help.stdout);
    assert!(help_text.contains("codex|agy|qwen|cursor"));
    assert!(!help_text.contains("--acp-id"));

    let version = Command::new(harn_bin).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(
        String::from_utf8_lossy(&version.stdout)
            .contains(&format!("harn {}", env!("CARGO_PKG_VERSION")))
    );

    let missing_cmd = Command::new(harn_bin).output().unwrap();
    assert!(!missing_cmd.status.success());
    assert_ne!(missing_cmd.stderr, b"");
}
