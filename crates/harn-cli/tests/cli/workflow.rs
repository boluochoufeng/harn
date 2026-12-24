//! End-to-end project/workspace/provider/thread workflows and path resolution tests.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    AssistantMessageEvent, DriverKind, EventAppendedNotification, EventKind, EventPayload,
    ProjectAddResult, ProviderAddInstanceResult, ThreadCancelTurnResult, ThreadCreateResult,
    ThreadEventsResult, ThreadListResult, ThreadMarkReadResult, ThreadResolveApprovalResult,
    ThreadSendMessageResult, ThreadStatus,
};

use crate::support::*;

#[tokio::test]
async fn harn_cli_project_ws_provider_and_thread_workflow_end_to_end() {
    let temp = ShortTempDir::new("cli-e2e");
    let repo_dir = temp.root.join("demo-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let drivers = DriverRegistry::empty().with_driver(Arc::new(CliFakeDriver));
    let server = DaemonServer::start_with_drivers(&config, drivers)
        .await
        .unwrap();
    let sock = server.socket_path().to_path_buf();

    let (ws_id, provider_id) = setup_cli_project_ws_provider(&sock, &repo_dir).await;

    let thr_created: ThreadCreateResult = run_harn_json(
        &sock,
        &[
            "thread",
            "new",
            "--workspace",
            &ws_id,
            "--provider",
            &provider_id,
            "--model",
            "gpt-5-codex",
            "--mode",
            "read-only",
            "--title",
            "CLI E2E",
            "--json",
        ],
    )
    .await;
    let tid = thr_created.thread.id.as_str();
    let thr_list: ThreadListResult =
        run_harn_json(&sock, &["thread", "ls", "--workspace", &ws_id, "--json"]).await;
    assert_eq!(thr_list.threads.len(), 1);

    // thread send --follow --json (streams NDJSON events until approval_requested)
    let follow_out = run_harn(
        &sock,
        &["thread", "send", tid, "need_approval", "--follow", "--json"],
    )
    .await;
    assert!(
        follow_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&follow_out.stderr)
    );
    let follow_stdout = String::from_utf8(follow_out.stdout).unwrap();
    let streamed_events: Vec<EventAppendedNotification> = follow_stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("follow --json must output valid NDJSON"))
        .collect();
    assert!(
        streamed_events
            .iter()
            .any(|ev| ev.kind() == EventKind::ApprovalRequested),
        "follow output should include ApprovalRequested: {streamed_events:?}"
    );

    // thread approve --allow-once --json
    let approved: ThreadResolveApprovalResult = run_harn_json(
        &sock,
        &[
            "thread",
            "approve",
            tid,
            "apr_cli_1",
            "--allow-once",
            "--json",
        ],
    )
    .await;
    assert!(approved.ok);

    wait_for_cli_thread_status(&sock, &ThreadStatus::Ready).await;

    let read_res: ThreadEventsResult =
        run_harn_json(&sock, &["thread", "read", tid, "--json"]).await;
    assert!(
        read_res.events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::AssistantMessage(AssistantMessageEvent { text, .. })
                if text == "approved and done"
        )),
        "thread read should include completed assistant output"
    );

    assert!(!read_res.has_more);
    let page: ThreadEventsResult = run_harn_json(
        &sock,
        &[
            "thread",
            "read",
            tid,
            "--after",
            &read_res.events[0].seq.to_string(),
            "--limit",
            "1",
            "--json",
        ],
    )
    .await;
    assert_eq!(page.events, read_res.events[1..2]);
    assert!(page.has_more);
    let read_human = run_harn(&sock, &["thread", "read", tid]).await;
    assert!(read_human.status.success());
    assert!(
        String::from_utf8(read_human.stdout)
            .unwrap()
            .contains("approved and done")
    );

    let marked: ThreadMarkReadResult =
        run_harn_json(&sock, &["thread", "mark-read", tid, "--json"]).await;
    assert_eq!(marked.outcome, harn_protocol::MarkReadOutcome::MarkedRead);
    let again = run_harn(&sock, &["thread", "mark-read", tid]).await;
    assert!(again.status.success());
    assert_eq!(again.stdout, b"thread marked read\n");

    let human = run_harn(&sock, &["thread", "send", tid, "hello", "--follow"]).await;
    assert!(human.status.success());
    assert_eq!(human.stdout, b"cli-echo:hello\n");
    let json = run_harn(
        &sock,
        &["thread", "send", tid, "hello", "--follow", "--json"],
    )
    .await;
    assert!(json.status.success());
    let kinds: Vec<_> = String::from_utf8(json.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            serde_json::from_str::<EventAppendedNotification>(line)
                .unwrap()
                .kind()
        })
        .collect();
    assert_eq!(
        kinds,
        [
            EventKind::UserMessage,
            EventKind::TurnStarted,
            EventKind::AssistantMessage,
            EventKind::TurnCompleted
        ]
    );

    let _sent: ThreadSendMessageResult =
        run_harn_json(&sock, &["thread", "send", tid, "wait_cancel", "--json"]).await;
    let busy = run_harn(&sock, &["daemon", "stop", "--json"]).await;
    assert!(!busy.status.success());
    let details = String::from_utf8(busy.stderr).unwrap();
    for field in [
        "-32003",
        "active_turns: 1",
        "active_operations:",
        "retry `harn daemon stop`",
    ] {
        assert!(details.contains(field), "{details}");
    }
    let cancelled: ThreadCancelTurnResult =
        run_harn_json(&sock, &["thread", "cancel", tid, "--json"]).await;
    assert!(cancelled.ok);

    wait_for_cli_thread_status(&sock, &ThreadStatus::Idle).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn harn_cli_resolves_relative_paths_against_cli_cwd_and_fails_nonzero_on_follow_error() {
    let temp = ShortTempDir::new("cli-rel-err");
    let repo_dir = temp.root.join("my-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let canonical_repo = fs::canonicalize(&repo_dir).unwrap();

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(CliFakeDriver)),
    )
    .await
    .unwrap();
    let sock = server.socket_path().to_path_buf();

    // `harn project add .` runs with cwd = repo_dir.
    let add_out = run_harn_in_dir(&sock, &repo_dir, &["project", "add", ".", "--json"]).await;
    assert!(
        add_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let added: ProjectAddResult = serde_json::from_slice(&add_out.stdout).unwrap();
    assert_eq!(PathBuf::from(&added.project.root_path), canonical_repo);

    assert_eq!(added.workspace.id, added.project.root_workspace_id);
    assert_eq!(PathBuf::from(&added.workspace.path), canonical_repo);

    let prov: ProviderAddInstanceResult = run_harn_json(
        &sock,
        &["provider", "add", "codex", "--label", "Fake", "--json"],
    )
    .await;
    let thr: ThreadCreateResult = run_harn_json(
        &sock,
        &[
            "thread",
            "new",
            "--workspace",
            added.workspace.id.as_str(),
            "--provider",
            prov.instance.id.as_str(),
            "--json",
        ],
    )
    .await;

    // `--` allows hyphen-prefixed messages.
    let dash_out = run_harn(
        &sock,
        &[
            "thread",
            "send",
            "--follow",
            "--json",
            "--",
            thr.thread.id.as_str(),
            "- fix lint",
        ],
    )
    .await;
    assert!(
        dash_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dash_out.stderr)
    );
    let dash_stdout = String::from_utf8(dash_out.stdout).unwrap();
    assert!(dash_stdout.contains("cli-echo:- fix lint"));

    // Terminal error on `--follow` prints JSON event AND exits non-zero.
    let fail_out = run_harn(
        &sock,
        &[
            "thread",
            "send",
            thr.thread.id.as_str(),
            "fail_turn",
            "--follow",
            "--json",
        ],
    )
    .await;
    assert!(
        !fail_out.status.success(),
        "follow on failed turn must exit non-zero"
    );
    let fail_stdout = String::from_utf8(fail_out.stdout).unwrap();
    let fail_events: Vec<EventAppendedNotification> = fail_stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid NDJSON event"))
        .collect();
    assert!(fail_events.iter().any(|e| e.kind() == EventKind::Error));

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn harn_cli_rejects_empty_path_and_removed_provider_home() {
    let temp = ShortTempDir::new("cli-home-empty");
    let work_dir = temp.root.join("caller-cwd");
    fs::create_dir_all(&work_dir).unwrap();

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(CliFakeDriver)),
    )
    .await
    .unwrap();
    let sock = server.socket_path().to_path_buf();

    // Empty path must fail cleanly instead of silently resolving to caller cwd.
    let empty_out = run_harn_in_dir(&sock, &work_dir, &["project", "add", ""]).await;
    assert!(!empty_out.status.success(), "empty project path must fail");
    let ws_empty = run_harn_in_dir(&sock, &work_dir, &["ws", "register", "prj_1", "   "]).await;
    assert!(
        !ws_empty.status.success(),
        "removed register command must fail"
    );

    // Removed `--home` flag must fail cleanly.
    let prov_out = run_harn_in_dir(
        &sock,
        &work_dir,
        &[
            "provider",
            "add",
            "codex",
            "--label",
            "Removed Custom",
            "--home",
            "./custom-codex-home",
        ],
    )
    .await;
    assert!(!prov_out.status.success(), "removed --home flag must fail");

    for driver in [DriverKind::Agy, DriverKind::Qwen, DriverKind::Cursor] {
        let added: ProviderAddInstanceResult = run_harn_json(
            &sock,
            &[
                "provider",
                "add",
                driver.as_str(),
                "--label",
                "Work",
                "--json",
            ],
        )
        .await;
        assert_eq!(added.instance.driver_kind, driver);
    }

    // Duplicate label (case-insensitive) and duplicate host-default fail; `provider rm` cleans up.
    let default_codex: ProviderAddInstanceResult = run_harn_json(
        &sock,
        &[
            "provider",
            "add",
            "codex",
            "--label",
            "Main",
            "--host-default",
            "--json",
        ],
    )
    .await;
    let dup_default = run_harn_in_dir(
        &sock,
        &work_dir,
        &[
            "provider",
            "add",
            "codex",
            "--label",
            "Other",
            "--host-default",
        ],
    )
    .await;
    assert!(
        !dup_default.status.success(),
        "duplicate host-default must fail"
    );
    let dup_label = run_harn_in_dir(
        &sock,
        &work_dir,
        &["provider", "add", "codex", "--label", "main"],
    )
    .await;
    assert!(!dup_label.status.success(), "duplicate label must fail");

    let rm_out = run_harn_in_dir(
        &sock,
        &work_dir,
        &["provider", "rm", default_codex.instance.id.as_str()],
    )
    .await;
    assert!(
        rm_out.status.success(),
        "provider rm should succeed: {}",
        String::from_utf8_lossy(&rm_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&rm_out.stdout);
    assert!(stdout.contains(&format!("provider removed: {}", default_codex.instance.id)));

    let rm_missing = run_harn_in_dir(
        &sock,
        &work_dir,
        &["provider", "remove", default_codex.instance.id.as_str()],
    )
    .await;
    assert!(
        !rm_missing.status.success(),
        "removing missing provider must fail"
    );

    server.shutdown().await.unwrap();
}
