//! Workspace diff scopes, annotation CRUD, reanchoring, and summary/skip-reconcile tests.

use super::harness::{baseline_fingerprint, expected, items};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    AnnotationCreateParams, AnnotationCreateResult, AnnotationDeleteParams, AnnotationDeleteResult,
    AnnotationListParams, AnnotationListResult, AnnotationReconcileMode, AnnotationSendBatchParams,
    AnnotationSendBatchResult, AnnotationStatus, AnnotationUpdateParams, AnnotationUpdateResult,
    DiffDetail, DiffLineKind, DiffScope, DiffSide, DriverKind, HomeIsolation,
    METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE, METHOD_ANNOTATION_LIST,
    METHOD_ANNOTATION_SEND_BATCH, METHOD_ANNOTATION_UPDATE, METHOD_PROJECT_ADD,
    METHOD_PROVIDER_ADD_INSTANCE, METHOD_THREAD_CREATE, METHOD_WORKSPACE_CREATE,
    METHOD_WORKSPACE_DIFF, METHOD_WORKSPACE_REMOVE, ProjectAddParams, ProjectAddResult,
    ProviderAddInstanceParams, RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_NOT_FOUND, RemoveMode, RpcErrorKind,
    ThreadCreateParams, ThreadCreateResult, WorkspaceChildPolicy, WorkspaceCreateMode,
    WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceDiffParams, WorkspaceDiffResult,
    WorkspaceRemoveParams, WorkspaceRemoveResult,
};
use harn_vcs::{GitVcs, WorkspaceVcs};
use tokio::sync::Notify;
use tokio::time;

use super::harness::{
    CapturingDriverState, DiffFaultMode, FaultInjectableGitVcs, init_git_repo, start_daemon,
};
use crate::common::{RpcClient, ShortTempDir, git_in};

#[tokio::test]
async fn workspace_diff_working_tree_against_base_and_non_git_errors() {
    let dir = ShortTempDir::new("diff");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, driver_state, Arc::new(GitVcs::new())).await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("diff-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let diff_project_id = added.project.id.clone();

    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: diff_project_id.clone(),
                name: Some("feat-diff".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/diff".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Advance `main` independently so we verify `AgainstBase` uses merge-base, not moving `main`.
    fs::write(repo.join("main_only.txt"), "from main\n").expect("main_only should write");
    git_in(&repo, &["add", "main_only.txt"]);
    git_in(&repo, &["commit", "-m", "advance main"]);

    // Commit one change in the worktree, then leave an uncommitted edit + untracked file.
    fs::write(wt_path.join("committed.rs"), "pub fn ok() -> u32 { 1 }\n").unwrap();
    git_in(&wt_path, &["add", "committed.rs"]);
    git_in(&wt_path, &["commit", "-m", "add committed.rs"]);

    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let replaced = 99;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    fs::write(wt_path.join("notes.txt"), "untracked line\n").unwrap();

    // WorkingTree diff sees uncommitted `src.rs` + untracked `notes.txt`, not `committed.rs`.
    let wt_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: created.workspace.id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(wt_diff.scope, DiffScope::WorkingTree);
    assert_eq!(wt_diff.base_ref, "main");
    assert!(!wt_diff.is_truncated);
    let wt_paths: Vec<&str> = wt_diff
        .files
        .iter()
        .map(harn_protocol::FileDiff::display_path)
        .collect();
    assert_eq!(wt_paths, vec!["notes.txt", "src.rs"]);

    // AgainstBase diff includes `committed.rs`, `notes.txt`, and `src.rs`, excluding `main_only.txt`.
    let base_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: created.workspace.id.clone(),
                scope: DiffScope::AgainstBase,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(base_diff.scope, DiffScope::AgainstBase);
    let base_paths: Vec<&str> = base_diff
        .files
        .iter()
        .map(harn_protocol::FileDiff::display_path)
        .collect();
    assert_eq!(base_paths, vec!["committed.rs", "notes.txt", "src.rs"]);

    // Missing workspace returns NotFound (-32001).
    let missing_err = client
        .call_err(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: harn_protocol::WorkspaceId::try_new("ws_missing").unwrap(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(missing_err.code, RPC_CODE_NOT_FOUND);

    // Non-Git project directory returns InvalidParams (-32602).
    let plain_dir = dir.path("plain");
    fs::create_dir_all(&plain_dir).unwrap();
    let local_ws: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("plain".to_owned()),
                root_path: plain_dir.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let non_git_err = client
        .call_err(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: local_ws.workspace.id,
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(non_git_err.code, RPC_CODE_INVALID_PARAMS);

    // Nested subdirectory of a Git repo registered via project: diff and `Old`-side
    // reject (not a Git root), while `New`-side annotation against files inside the subdirectory
    // succeeds cleanly.
    let nested_dir = repo.join("packages/sub");
    fs::create_dir_all(&nested_dir).unwrap();
    fs::write(
        nested_dir.join("local.rs"),
        "pub fn sub_fn() -> u32 { 7 }\n",
    )
    .unwrap();
    let nested_ws: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("nested-sub".to_owned()),
                root_path: nested_dir.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let nested_diff_err = client
        .call_err(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: nested_ws.workspace.id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(nested_diff_err.code, RPC_CODE_INVALID_PARAMS);

    let nested_old_err = client
        .call_err(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: nested_ws.workspace.id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: Some("nested".into()),
                expected_anchor: expected(&["    let old_removed = 2;"]),
                body_md: "old side on nested dir".to_owned(),
            }),
        )
        .await;
    assert_eq!(nested_old_err.code, RPC_CODE_INVALID_PARAMS);

    let nested_new: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: nested_ws.workspace.id,
                file_path: "local.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 1,
                end_line: 1,
                hunk_fingerprint: None,
                expected_anchor: expected(&["pub fn sub_fn() -> u32 { 7 }"]),
                body_md: "new side on nested dir works".to_owned(),
            }),
        )
        .await;
    assert_eq!(nested_new.annotation.file_path, "local.rs");

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn removal_blocks_annotation_updates_deletes_and_live_reconciliation() {
    let dir = ShortTempDir::new("removing");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let mut vcs = FaultInjectableGitVcs::new(Arc::default());
    vcs.removal_pause = Some((Arc::clone(&entered), Arc::clone(&resume)));
    let (server, mut client) = start_daemon(&dir, Arc::default(), Arc::new(vcs)).await;
    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("remove-me".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let workspace_id = created.workspace.id;
    let annotation: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: workspace_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 1,
                end_line: 1,
                hunk_fingerprint: None,
                expected_anchor: expected(&["fn alpha() {"]),
                body_md: "Check this".to_owned(),
            }),
        )
        .await;
    let annotation_id = annotation.annotation.id;
    let mut remover = RpcClient::connect(server.socket_path()).await;
    let params = WorkspaceRemoveParams {
        workspace_id: workspace_id.clone(),
        remove_mode: RemoveMode::Force,
        child_policy: WorkspaceChildPolicy::RemoveChildren {
            expected_descendant_ids: vec![],
        },
    };
    let removal = tokio::spawn(async move {
        remover
            .call::<_, WorkspaceRemoveResult>(METHOD_WORKSPACE_REMOVE, Some(params))
            .await
    });
    time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();

    let update = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: annotation_id.clone(),
                body_md: Some("Edited".to_owned()),
                status: None,
                expected_revision: 1,
                reanchor: None,
            }),
        )
        .await;
    let delete = client
        .call_err(
            METHOD_ANNOTATION_DELETE,
            Some(AnnotationDeleteParams {
                expected_revision: 1,
                annotation_id,
            }),
        )
        .await;
    let list = client
        .call_err(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: workspace_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    resume.notify_one();
    assert_eq!(removal.await.unwrap().removed_workspace_ids, [workspace_id]);
    for error in [update, delete, list] {
        assert_eq!(error.kind(), Some(&RpcErrorKind::InvalidStateTransition));
        assert_eq!(error.message, "workspace is currently being removed");
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn annotation_crud_validation_old_and_new_sides_and_status_transitions() {
    let dir = ShortTempDir::new("crud");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let outside = dir.path("outside.txt");
    fs::write(&outside, "secret outside workspace\n").unwrap();

    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, driver_state, Arc::new(GitVcs::new())).await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("crud-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-crud".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/crud".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Edit `src.rs` so lines 3..=4 are deleted on the old side and line 3 is added on the new side.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let fresh = 42;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    // Create a binary file, an out-of-workspace symlink, an in-workspace symlink targeting `.git`,
    // and a named pipe (FIFO) to verify non-regular files never block on open.
    fs::write(wt_path.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, wt_path.join("escape_link.txt")).unwrap();
        std::os::unix::fs::symlink(wt_path.join(".git"), wt_path.join("git_internal_link"))
            .unwrap();
        let fifo_status = Command::new("mkfifo")
            .arg(wt_path.join("named_pipe.fifo"))
            .status()
            .expect("mkfifo should spawn");
        assert!(fifo_status.success(), "mkfifo should create test FIFO");
    }

    // Confirm deleted line numbers via workspace.diff.
    let diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    let src_diff = diff
        .files
        .iter()
        .find(|f| f.display_path() == "src.rs")
        .expect("src.rs should be in diff");
    let deleted_lines: Vec<u32> = src_diff.hunks[0]
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Deleted)
        .filter_map(|l| l.old_line)
        .collect();
    assert_eq!(deleted_lines, vec![3, 4]);

    // Create a `New`-side annotation and an `Old`-side annotation on deleted lines 3..=4.
    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                expected_anchor: expected(&["    let fresh = 42;"]),
                body_md: "Consider naming `fresh` more descriptively.".to_owned(),
            }),
        )
        .await;
    assert_eq!(new_ann.annotation.side, DiffSide::New);
    assert_eq!(new_ann.annotation.status, AnnotationStatus::Open);
    assert!(new_ann.annotation.hunk_fingerprint.starts_with("v1:"));

    let observed_fp = baseline_fingerprint(&mut client, &ws_id, "src.rs").await;
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: Some(observed_fp),
                expected_anchor: expected(&[
                    "    let old_removed = 2;",
                    "    let old_removed_2 = 3;",
                ]),
                body_md: "Why were both old_removed vars deleted?".to_owned(),
            }),
        )
        .await;
    assert_eq!(old_ann.annotation.side, DiffSide::Old);
    assert_eq!(
        old_ann.annotation.hunk_fingerprint,
        src_diff.hunks[0].hunk_fingerprint
    );

    // Boundary rejections (including path aliases, canonical `.git` symlink, FIFO, oversized body).
    let oversized_body = "x".repeat(64 * 1024 + 1);
    let bad_cases: [(&str, DiffSide, u32, u32, &str); 16] = [
        ("../outside.txt", DiffSide::New, 1, 1, "note"),
        (".git/config", DiffSide::New, 1, 1, "note"),
        ("escape_link.txt", DiffSide::New, 1, 1, "note"),
        ("git_internal_link", DiffSide::New, 1, 1, "note"),
        ("named_pipe.fifo", DiffSide::New, 1, 1, "note"),
        ("src/./src.rs", DiffSide::New, 1, 1, "alias dot"),
        ("src//src.rs", DiffSide::New, 1, 1, "alias double slash"),
        ("src.rs/", DiffSide::New, 1, 1, "alias trailing slash"),
        ("blob.bin", DiffSide::New, 1, 1, "note"),
        ("src.rs", DiffSide::New, 0, 1, "note"),
        ("src.rs", DiffSide::New, 4, 2, "note"),
        ("src.rs", DiffSide::New, 1, 202, "note"),
        ("src.rs", DiffSide::New, 1, 1, "   "),
        ("src.rs", DiffSide::New, 1, 1, oversized_body.as_str()),
        ("src.rs", DiffSide::New, 1, 99, "out of bounds"),
        // Old-side line 2 is Context, not Deleted -> must reject.
        ("src.rs", DiffSide::Old, 2, 2, "context line not deleted"),
    ];
    for (file_path, side, start_line, end_line, body_md) in bad_cases {
        let err = client
            .call_err(
                METHOD_ANNOTATION_CREATE,
                Some(AnnotationCreateParams {
                    workspace_id: ws_id.clone(),
                    file_path: file_path.to_owned(),
                    side,
                    scope: DiffScope::WorkingTree,
                    start_line,
                    end_line,
                    hunk_fingerprint: Some(src_diff.hunks[0].hunk_fingerprint.clone()),
                    expected_anchor: expected(&vec![
                        "x";
                        end_line.saturating_sub(start_line) as usize
                            + 1
                    ]),
                    body_md: body_md.to_owned(),
                }),
            )
            .await;
        assert_eq!(
            err.code,
            if side == DiffSide::Old
                || matches!(file_path, "named_pipe.fifo" | "blob.bin")
                || end_line == 99
            {
                harn_protocol::RPC_CODE_ANCHOR_MISMATCH
            } else {
                RPC_CODE_INVALID_PARAMS
            },
            "unexpected code for ({file_path}, {side:?}, {start_line}..={end_line}, {body_md:?}), got {err:?}"
        );
    }

    // Status transitions: Open -> Resolved -> Open succeeds; manual Sent/Detached rejected.
    let resolved: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: Some("Updated review note.".to_owned()),
                status: Some(AnnotationStatus::Resolved),
                expected_revision: 1,
                reanchor: None,
            }),
        )
        .await;
    assert_eq!(resolved.annotation.status, AnnotationStatus::Resolved);
    assert_eq!(resolved.annotation.body_md, "Updated review note.");

    let list_resolved: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Resolved),
                file_path: Some("src.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(list_resolved.annotations.len(), 1);
    assert_eq!(list_resolved.annotations[0].id, new_ann.annotation.id);

    // Forbidden transitions take precedence over a range absent from the baseline diff.
    for forbidden_status in [AnnotationStatus::Sent, AnnotationStatus::Detached] {
        let err = client
            .call_err(
                METHOD_ANNOTATION_UPDATE,
                Some(AnnotationUpdateParams {
                    annotation_id: old_ann.annotation.id.clone(),
                    body_md: None,
                    status: Some(forbidden_status),
                    expected_revision: 1,
                    reanchor: Some(harn_protocol::AnnotationReanchor {
                        start_line: 999,
                        end_line: 999,
                        hunk_fingerprint: None,
                        expected_anchor: expected(&["missing"]),
                    }),
                }),
            )
            .await;
        assert_eq!(err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    }

    let reopened: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Open),
                expected_revision: 2,
                reanchor: None,
            }),
        )
        .await;
    assert_eq!(reopened.annotation.status, AnnotationStatus::Open);

    // Delete works once, then returns NotFound.
    let deleted: AnnotationDeleteResult = client
        .call(
            METHOD_ANNOTATION_DELETE,
            Some(AnnotationDeleteParams {
                expected_revision: 1,
                annotation_id: old_ann.annotation.id.clone(),
            }),
        )
        .await;
    assert!(deleted.ok);
    let repeat_err = client
        .call_err(
            METHOD_ANNOTATION_DELETE,
            Some(AnnotationDeleteParams {
                expected_revision: 1,
                annotation_id: old_ann.annotation.id,
            }),
        )
        .await;
    assert_eq!(repeat_err.code, RPC_CODE_NOT_FOUND);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn exception6_reanchoring_detachment_and_transient_vcs_safety() {
    let dir = ShortTempDir::new("reanchor");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let fault_mode = Arc::new(Mutex::new(DiffFaultMode::Normal));
    let vcs = Arc::new(FaultInjectableGitVcs::new(Arc::clone(&fault_mode)));
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, driver_state, vcs).await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("reanchor-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-reanchor".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/reanchor".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Delete lines 3..=4 from `src.rs` and add two new lines so both New and Old anchors exist.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let target_one = compute_one();\n    let target_two = compute_two();\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: None,
                expected_anchor: expected(&[
                    "    let target_one = compute_one();",
                    "    let target_two = compute_two();",
                ]),
                body_md: "Combine compute_one and compute_two.".to_owned(),
            }),
        )
        .await;
    let observed_fp = baseline_fingerprint(&mut client, &ws_id, "src.rs").await;
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 4,
                hunk_fingerprint: Some(observed_fp),
                expected_anchor: expected(&[
                    "    let old_removed = 2;",
                    "    let old_removed_2 = 3;",
                ]),
                body_md: "Check callers of old_removed.".to_owned(),
            }),
        )
        .await;

    // 1. Insert 3 header lines above in `src.rs`: New-side shifts from 3..=4 to 6..=7;
    //    Old-side deleted lines are still deleted and stay Open.
    fs::write(
        wt_path.join("src.rs"),
        "// line 1\n// line 2\n// line 3\nfn alpha() {\n    let a = 1;\n    let target_one = compute_one();\n    let target_two = compute_two();\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let after_shift: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let shifted_new = after_shift
        .annotations
        .iter()
        .find(|a| a.id == new_ann.annotation.id)
        .expect("new_ann should remain open");
    assert_eq!(shifted_new.start_line, 6);
    assert_eq!(shifted_new.end_line, 7);
    let still_open_old = after_shift
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .expect("old_ann should remain open");
    assert_eq!(still_open_old.start_line, 3);
    assert_eq!(still_open_old.end_line, 4);

    // 2. Recoverable VCS failures (Timeout, NotARepository, RefNotFound) during `annotation.list`
    //    MUST propagate errors and NEVER corrupt `old_ann` into `Detached`.
    for (mode, expected_code) in [
        (DiffFaultMode::Timeout, RPC_CODE_INTERNAL_ERROR),
        (DiffFaultMode::NotARepository, RPC_CODE_INVALID_PARAMS),
        (DiffFaultMode::RefNotFound, RPC_CODE_INVALID_PARAMS),
    ] {
        *fault_mode.lock().unwrap() = mode;
        let err = client
            .call_err(
                METHOD_ANNOTATION_LIST,
                Some(AnnotationListParams {
                    workspace_id: ws_id.clone(),
                    status: None,
                    file_path: None,
                    reconcile: AnnotationReconcileMode::Live,
                }),
            )
            .await;
        assert_eq!(err.code, expected_code, "wrong error code for {mode:?}");
    }
    *fault_mode.lock().unwrap() = DiffFaultMode::Normal;

    let after_recovery: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(
        after_recovery.annotations.len(),
        2,
        "neither annotation should have been detached by recoverable VCS failures"
    );

    // 3. Rewrite the target lines AND restore the deleted old lines -> BOTH annotations detach
    //    and appear immediately when querying `status: Some(Detached)`.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let old_removed = 2;\n    let old_removed_2 = 3;\n    let totally_different = 999;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let detached_list: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Detached),
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(detached_list.annotations.len(), 2);

    // 4. Re-anchoring a Detached annotation requires updating coordinates; status-only reopen fails.
    let reopen_without_range_err = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Open),
                expected_revision: 2,
                reanchor: None,
            }),
        )
        .await;
    assert_eq!(
        reopen_without_range_err.code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );

    let reanchored: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: new_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Open),
                expected_revision: 2,
                reanchor: Some(harn_protocol::AnnotationReanchor {
                    start_line: 5,
                    end_line: 5,
                    hunk_fingerprint: None,
                    expected_anchor: expected(&["    let totally_different = 999;"]),
                }),
            }),
        )
        .await;
    assert_eq!(reanchored.annotation.status, AnnotationStatus::Open);
    assert_eq!(reanchored.annotation.start_line, 5);
    assert_eq!(reanchored.annotation.end_line, 5);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn old_side_against_base_scope_and_renamed_file_anchoring() {
    let dir = ShortTempDir::new("rename");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;

    let provider: harn_protocol::ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "rename-codex".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    let added: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("rename-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-rename".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/rename".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Rename `src.rs` -> `renamed.rs` while deleting line 3, and COMMIT it so `WorkingTree` is
    // completely clean while `AgainstBase` shows the rename + deletion.
    fs::remove_file(wt_path.join("src.rs")).unwrap();
    fs::write(
        wt_path.join("renamed.rs"),
        "fn alpha() {\n    let a = 1;\n    let old_removed_2 = 3;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    git_in(&wt_path, &["add", "-A"]);
    git_in(
        &wt_path,
        &["commit", "-m", "rename src.rs and delete line 3"],
    );

    // Verify WorkingTree diff is empty, while AgainstBase reports the rename.
    let wt_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert!(wt_diff.files.is_empty());

    let base_diff: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::AgainstBase,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(base_diff.files.len(), 1);
    assert_eq!(base_diff.files[0].old_path.as_deref(), Some("src.rs"));
    assert_eq!(base_diff.files[0].new_path.as_deref(), Some("renamed.rs"));

    // A display path cannot authorize a write on a renamed baseline.
    let by_new_path = client
        .call_err(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "renamed.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::AgainstBase,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: Some(base_diff.files[0].hunks[0].hunk_fingerprint.clone()),
                expected_anchor: expected(&["    let old_removed = 2;"]),
                body_md: "Confirm deletion after rename.".to_owned(),
            }),
        )
        .await;
    let by_old_path: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::AgainstBase,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: Some(base_diff.files[0].hunks[0].hunk_fingerprint.clone()),
                expected_anchor: expected(&["    let old_removed = 2;"]),
                body_md: "Old path anchor still resolves.".to_owned(),
            }),
        )
        .await;

    assert_eq!(by_new_path.code, harn_protocol::RPC_CODE_ANCHOR_MISMATCH);
    assert_eq!(by_old_path.annotation.file_path, "src.rs");
    assert_eq!(by_old_path.annotation.scope, DiffScope::AgainstBase);

    // Even with a clean working tree, `annotation.list` reconciles against recorded `AgainstBase`
    // scope and exposes `scope` in the DTO while keeping the annotation `Open`.
    let listed: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: Some("src.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let ids: Vec<_> = listed.annotations.iter().map(|a| &a.id).collect();
    assert!(ids.contains(&&by_old_path.annotation.id));
    assert!(
        listed
            .annotations
            .iter()
            .all(|a| a.scope == DiffScope::AgainstBase)
    );

    // Second rename (`renamed.rs` -> `renamed_v2.rs`) PLUS recreating an unrelated `renamed.rs`:
    // because `file_path` is canonicalized to baseline `src.rs`, list, range update, and send_batch
    // all resolve against `src.rs -> renamed_v2.rs` without mislabeling the unrelated `renamed.rs`.
    fs::rename(wt_path.join("renamed.rs"), wt_path.join("renamed_v2.rs")).unwrap();
    fs::write(wt_path.join("renamed.rs"), "// brand new unrelated file\n").unwrap();
    let after_second_rename: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: Some("src.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let open_ids: Vec<_> = after_second_rename
        .annotations
        .iter()
        .map(|a| &a.id)
        .collect();
    assert!(open_ids.contains(&&by_old_path.annotation.id));

    for fingerprint in [None, Some(" ".to_owned()), Some("other-hunk".to_owned())] {
        let params = AnnotationCreateParams {
            workspace_id: ws_id.clone(),
            file_path: "src.rs".into(),
            side: DiffSide::Old,
            scope: DiffScope::AgainstBase,
            start_line: 3,
            end_line: 3,
            hunk_fingerprint: fingerprint.clone(),
            expected_anchor: expected(&["    let old_removed = 2;"]),
            body_md: "stale".into(),
        };
        let patch = AnnotationUpdateParams {
            annotation_id: by_old_path.annotation.id.clone(),
            expected_revision: 1,
            body_md: None,
            status: None,
            reanchor: Some(harn_protocol::AnnotationReanchor {
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: fingerprint,
                expected_anchor: params.expected_anchor.clone(),
            }),
        };
        assert_eq!(
            client
                .call_err(METHOD_ANNOTATION_CREATE, Some(params))
                .await
                .code,
            harn_protocol::RPC_CODE_ANCHOR_MISMATCH
        );
        assert_eq!(
            client
                .call_err(METHOD_ANNOTATION_UPDATE, Some(patch))
                .await
                .code,
            harn_protocol::RPC_CODE_ANCHOR_MISMATCH
        );
    }

    // Range recapture succeeds with the current baseline hunk after the second rename.
    let updated_range: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: by_old_path.annotation.id.clone(),
                body_md: None,
                status: None,
                expected_revision: 1,
                reanchor: Some(harn_protocol::AnnotationReanchor {
                    start_line: 3,
                    end_line: 3,
                    hunk_fingerprint: Some(
                        after_second_rename.annotations[0].hunk_fingerprint.clone(),
                    ),
                    expected_anchor: expected(&["    let old_removed = 2;"]),
                }),
            }),
        )
        .await;
    assert_eq!(updated_range.annotation.file_path, "src.rs");

    // Batch send labels the authoritative baseline `src.rs`, NOT the recreated unrelated `renamed.rs`.
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("rename-review".to_owned()),
            }),
        )
        .await;
    let sent: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: thread.thread.id,
                client_request_id: "batch-1".parse().unwrap(),
                items: items(vec![by_old_path.annotation.id], 2),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(sent.sent_count, 1);
    let prompts = driver_state.prompts();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("### 1. `src.rs` (deleted old L3)"));
    assert!(!prompts[0].contains("`renamed.rs`"));

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_diff_summary_and_annotation_list_skip_reconcile_avoid_unnecessary_work() {
    let temp = ShortTempDir::new("sumskip");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let fault_mode = Arc::new(Mutex::new(DiffFaultMode::Normal));
    let vcs: Arc<dyn WorkspaceVcs> = Arc::new(FaultInjectableGitVcs::new(Arc::clone(&fault_mode)));

    let server = DaemonServer::start_with_drivers_and_vcs(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        DriverRegistry::empty(),
        vcs,
    )
    .await
    .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    let proj: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_string_lossy().into_owned(),
                name: Some("SumSkip".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let ws_id = proj.workspace.id;

    fs::write(repo.join("src.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
    git_in(&repo, &["add", "src.rs"]);
    git_in(&repo, &["commit", "-m", "add src.rs"]);

    // Modify tracked file and create an untracked file.
    fs::write(
        repo.join("src.rs"),
        "fn alpha() {}\nfn beta_v2() {}\nfn gamma() {}\n",
    )
    .unwrap();
    fs::write(repo.join("notes.txt"), "one\ntwo\n").unwrap();

    // 1. DiffDetail::Summary returns exact totals and file list with empty hunks.
    let summary: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Summary,
            }),
        )
        .await;
    let full: WorkspaceDiffResult = client
        .call(
            METHOD_WORKSPACE_DIFF,
            Some(WorkspaceDiffParams {
                workspace_id: ws_id.clone(),
                scope: DiffScope::WorkingTree,
                detail: DiffDetail::Full,
            }),
        )
        .await;
    assert_eq!(summary.detail, DiffDetail::Summary);
    assert_eq!(full.detail, DiffDetail::Full);
    assert_eq!(summary.total_additions, full.total_additions);
    assert_eq!(summary.total_deletions, full.total_deletions);
    assert_eq!(summary.files.len(), full.files.len());
    assert!(summary.files.iter().all(|f| f.hunks.is_empty()));
    assert!(full.files.iter().any(|f| !f.hunks.is_empty()));

    // 2. Create both a `New`-side and an `Old`-side open annotation.
    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 2,
                end_line: 2,
                hunk_fingerprint: None,
                expected_anchor: expected(&["fn beta_v2() {}"]),
                body_md: "Check beta_v2".to_owned(),
            }),
        )
        .await;
    let observed_fp = baseline_fingerprint(&mut client, &ws_id, "src.rs").await;
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "src.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 2,
                end_line: 2,
                hunk_fingerprint: Some(observed_fp),
                expected_anchor: expected(&["fn beta() {}"]),
                body_md: "Why remove beta?".to_owned(),
            }),
        )
        .await;

    // Delete `src.rs` on disk and fault VCS diff so any live reconciliation attempt would detach
    // or fail; `AnnotationReconcileMode::Skip` must read directly from Turso without touching FS/VCS.
    fs::remove_file(repo.join("src.rs")).unwrap();
    *fault_mode.lock().unwrap() = DiffFaultMode::Timeout;

    let skipped: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Skip,
            }),
        )
        .await;
    assert_eq!(skipped.annotations.len(), 2);
    assert!(
        skipped
            .annotations
            .iter()
            .all(|a| a.status == AnnotationStatus::Open),
        "skip reconcile must return persisted open status without running FS/VCS checks"
    );

    // Restoring VCS and running `AnnotationReconcileMode::Live` reconciles the missing file to Detached.
    *fault_mode.lock().unwrap() = DiffFaultMode::Normal;
    let live: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id,
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let new_after = live
        .annotations
        .iter()
        .find(|a| a.id == new_ann.annotation.id)
        .unwrap();
    let old_after = live
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .unwrap();
    assert_eq!(new_after.status, AnnotationStatus::Detached);
    assert_eq!(old_after.status, AnnotationStatus::Open);

    server.shutdown().await.expect("daemon should shut down");
}
