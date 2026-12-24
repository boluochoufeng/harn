//! Exercises worker commands against a real daemon and a temporary Git repository.

use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    Thread, ThreadCreateResult, WorkerAccess, WorkerBatchSummary, WorkerCancelReason,
    WorkerCancelResult, WorkerChangeReport, WorkerDispatchResult, WorkerListTargetsResult,
    WorkerRunOutcome, WorkerRunStatus, WorkerRunWorkspace, WorkerStatusResult, WorkerWakeMode,
    WorkerWriteAccess,
};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::time;

use crate::support::*;

async fn setup(temp: &ShortTempDir, access: WorkerAccess) -> (DaemonServer, Thread) {
    let repo = init_git_repo(&temp.root.join("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir())
        .expect("short test home fits the Unix socket limit");
    let drivers = DriverRegistry::empty().with_driver(Arc::new(CliFakeDriver));
    let server = DaemonServer::start_with_drivers(&config, drivers)
        .await
        .expect("temporary data directory has an unused socket and database");
    let sock = server.socket_path();
    let (ws, provider) = setup_cli_project_ws_provider(sock, &repo).await;
    let parent: ThreadCreateResult = run_harn_json(
        sock,
        &[
            "thread",
            "new",
            "--workspace",
            &ws,
            "--provider",
            &provider,
            "--json",
        ],
    )
    .await;
    let _: harn_protocol::ProviderInstance = run_harn_json(
        sock,
        &[
            "provider",
            "update",
            &provider,
            "--worker-access",
            if access == WorkerAccess::Enabled {
                "enabled"
            } else {
                "disabled"
            },
            "--json",
        ],
    )
    .await;
    (server, parent.thread)
}

async fn human(sock: &Path, args: &[&str]) -> String {
    let output = run_harn(sock, args).await;
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("harn emits UTF-8 text")
}

async fn wait_settled(sock: &Path, batch: &WorkerBatchSummary) -> WorkerBatchSummary {
    time::timeout(Duration::from_secs(5), async {
        loop {
            let status: WorkerStatusResult = run_harn_json(
                sock,
                &[
                    "worker",
                    "status",
                    "--parent",
                    batch.parent_thread_id.as_str(),
                    "--batch",
                    batch.batch_id.as_str(),
                    "--json",
                ],
            )
            .await;
            let [current] = status
                .batches
                .try_into()
                .expect("status filtered by a known batch returns exactly one batch");
            assert_eq!(current.batch_id, batch.batch_id);
            assert_eq!(current.runs.len(), batch.runs.len());
            if current
                .runs
                .iter()
                .all(|r| matches!(r.status, WorkerRunStatus::Settled { .. }))
            {
                return current;
            }
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("fake worker turns settle within the test deadline")
}

#[tokio::test]
async fn lists_only_enabled_worker_targets() {
    let temp = ShortTempDir::new("targets");
    let (server, parent) = setup(&temp, WorkerAccess::Disabled).await;
    let sock = server.socket_path();
    let args = ["worker", "list", "--json"];
    let before: WorkerListTargetsResult = run_harn_json(sock, &args).await;
    assert!(before.targets.is_empty());
    assert_eq!(
        human(sock, &args[..2]).await.trim(),
        "No worker targets enabled."
    );

    let _: harn_protocol::ProviderInstance = run_harn_json(
        sock,
        &[
            "provider",
            "update",
            parent.provider_instance_id.as_str(),
            "--worker-access",
            "enabled",
            "--json",
        ],
    )
    .await;
    let after: WorkerListTargetsResult = run_harn_json(sock, &args).await;
    assert_eq!(after.targets.len(), 1);
    let target = &after.targets[0];
    assert_eq!(target.provider_instance_id, parent.provider_instance_id);
    let output = human(sock, &["worker", "ls"]).await;
    assert!(
        output.contains("Fake Codex") && output.contains("models=1"),
        "{output}"
    );
    assert!(
        output.contains(
            &harn_protocol::driver_descriptor(target.driver_kind)
                .worker_protection
                .read_only
        )
    );
    assert!(
        output.contains(
            &harn_protocol::driver_descriptor(target.driver_kind)
                .worker_protection
                .read_write
        )
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn dispatches_replays_and_reuses_an_isolated_worker() {
    let temp = ShortTempDir::new("replay");
    let (server, parent) = setup(&temp, WorkerAccess::Enabled).await;
    let sock = server.socket_path();
    let id = parent.id.as_str();
    let args = [
        "worker",
        "dispatch",
        "--parent",
        id,
        "--provider",
        parent.provider_instance_id.as_str(),
        "--brief",
        "edit",
        "--workspace-mode",
        "new-child",
        "--branch",
        "topic",
        "--path",
        "README.md",
        "--idempotency-key",
        "first",
        "--json",
    ];
    let first: WorkerDispatchResult = run_harn_json(sock, &args).await;
    assert_eq!(first.batch.wake_mode, WorkerWakeMode::Manual);
    let run = &first.batch.runs[0];
    assert_eq!(run.write_access, WorkerWriteAccess::ReadWrite);
    assert!(
        matches!(&run.workspace, WorkerRunWorkspace::Isolated { workspace_id: Some(_), branch_or_change, .. } if branch_or_change == "topic")
    );
    let replay: WorkerDispatchResult = run_harn_json(sock, &args).await;
    assert_eq!(replay.batch.batch_id, first.batch.batch_id);
    assert_eq!(replay.batch.runs[0].run_id, run.run_id);
    let finished = wait_settled(sock, &first.batch).await;
    assert!(
        matches!(
            finished.runs[0].status,
            WorkerRunStatus::Settled {
                outcome: WorkerRunOutcome::Completed {
                    changes: WorkerChangeReport::Summary(_),
                    ..
                },
                ..
            }
        ),
        "{finished:?}"
    );

    let child = run.worker_thread_id.as_ref().unwrap();
    let next: WorkerDispatchResult = run_harn_json(
        sock,
        &[
            "worker",
            "dispatch",
            "--parent",
            id,
            "--worker-thread",
            child.as_str(),
            "--brief",
            "verify",
            "--json",
        ],
    )
    .await;
    let reused = &next.batch.runs[0];
    assert_eq!(reused.worker_thread_id, run.worker_thread_id);
    assert_eq!(reused.workspace, run.workspace);
    assert_ne!(reused.child_turn_id, run.child_turn_id);
    wait_settled(sock, &next.batch).await;
    let all: WorkerStatusResult =
        run_harn_json(sock, &["worker", "status", "--parent", id, "--json"]).await;
    assert_eq!(all.batches.len(), 2);
    let output = human(
        sock,
        &[
            "worker",
            "status",
            "--parent",
            id,
            "--batch",
            first.batch.batch_id.as_str(),
        ],
    )
    .await;
    assert!(
        output.contains("README.md") && output.contains("changes=0 files"),
        "{output}"
    );
    assert!(!output.contains(next.batch.batch_id.as_str()));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn dispatches_mixed_task_arrays_from_file_and_stdin() {
    let temp = ShortTempDir::new("tasks");
    let (server, parent) = setup(&temp, WorkerAccess::Enabled).await;
    let sock = server.socket_path();
    let task = |brief: &str, mode: &str| {
        serde_json::json!({
            "brief": brief,
            "target": {
                "target": "new_thread",
                "provider_instance_id": parent.provider_instance_id,
                "workspace": { "mode": mode },
            },
        })
    };
    let tasks =
        serde_json::json!([task("review", "inherit"), task("edit", "new_child")]).to_string();
    let path = temp.root.join("tasks.json");
    fs::write(&path, &tasks).unwrap();
    let args = [
        "worker",
        "dispatch",
        "--parent",
        parent.id.as_str(),
        "--tasks-file",
    ];
    let WorkerDispatchResult { batch } = run_harn_json(
        sock,
        &[&args[..], &[path.to_str().unwrap(), "--json"]].concat(),
    )
    .await;
    assert_eq!(batch.runs.len(), 2);
    assert_eq!(batch.runs[0].workspace, WorkerRunWorkspace::Inherit);
    assert!(matches!(
        batch.runs[1].workspace,
        WorkerRunWorkspace::Isolated { .. }
    ));
    wait_settled(sock, &batch).await;

    let mut child = Command::new(env!("CARGO_BIN_EXE_harn"))
        .arg("--socket")
        .arg(sock)
        .args(args)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(tasks.as_bytes())
        .await
        .unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    for fragment in [
        "wake_mode=manual origin=explicit runs=2",
        "workspace=inherit",
        "workspace=isolated(",
    ] {
        assert!(text.contains(fragment), "{text}");
    }
    let all: WorkerStatusResult = run_harn_json(
        sock,
        &["worker", "status", "--parent", parent.id.as_str(), "--json"],
    )
    .await;
    let piped = all
        .batches
        .iter()
        .find(|b| b.batch_id != batch.batch_id)
        .unwrap();
    assert!(text.contains(piped.batch_id.as_str()));
    wait_settled(sock, piped).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_missing_or_invalid_task_files_before_connecting() {
    let temp = ShortTempDir::new("bad-tasks");
    let sock = temp.root.join("absent.sock");
    let path = temp.root.join("tasks.json");
    let args = [
        "worker",
        "dispatch",
        "--parent",
        "p",
        "--tasks-file",
        path.to_str().unwrap(),
    ];
    for (data, message) in [
        (None, "failed to read worker tasks"),
        (Some("["), "invalid WorkerTaskSpec JSON array"),
        (
            Some(r#"[{"brief":"flat","provider_instance_id":"a"}]"#),
            "invalid WorkerTaskSpec JSON array",
        ),
    ] {
        if let Some(data) = data {
            fs::write(&path, data).unwrap();
        }
        let output = run_harn(&sock, &args).await;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains(message) && error.contains("tasks.json"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn cancels_an_active_inherited_worker() {
    let temp = ShortTempDir::new("cancel");
    let (server, parent) = setup(&temp, WorkerAccess::Enabled).await;
    let sock = server.socket_path();
    let id = parent.id.as_str();
    let dispatched: WorkerDispatchResult = run_harn_json(
        sock,
        &[
            "worker",
            "dispatch",
            "--parent",
            id,
            "--provider",
            parent.provider_instance_id.as_str(),
            "--brief",
            "wait_cancel",
            "--json",
        ],
    )
    .await;
    let run = &dispatched.batch.runs[0];
    assert_eq!(run.workspace, WorkerRunWorkspace::Inherit);
    assert_eq!(run.write_access, WorkerWriteAccess::ReadOnly);
    assert_eq!(run.status, WorkerRunStatus::Running);
    let cancel: WorkerCancelResult = run_harn_json(
        sock,
        &[
            "worker",
            "cancel",
            "--parent",
            id,
            "--run",
            run.run_id.as_str(),
            "--json",
        ],
    )
    .await;
    assert_eq!(cancel.run.run_id, run.run_id);
    let batch = wait_settled(sock, &dispatched.batch).await;
    assert!(
        matches!(
            batch.runs[0].status,
            WorkerRunStatus::Settled {
                outcome: WorkerRunOutcome::Cancelled {
                    reason: WorkerCancelReason::WorkerCancel
                },
                ..
            }
        ),
        "{batch:?}"
    );
    server.shutdown().await.unwrap();
}
