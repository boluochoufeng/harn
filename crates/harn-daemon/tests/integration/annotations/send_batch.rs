//! Annotation batch-send assembly, concurrency serialization, persistence, and detachment tests.

use super::harness::{baseline_fingerprint, expected, items};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harn_protocol::{
    AnnotationCreateParams, AnnotationCreateResult, AnnotationListParams, AnnotationListResult,
    AnnotationReconcileMode, AnnotationSendBatchParams, AnnotationSendBatchResult,
    AnnotationStatus, AnnotationUpdateParams, AnnotationUpdateResult, DiffNoteAttachmentOrigin,
    DiffNoteAttachmentRef, DiffScope, DiffSide, DriverKind, EventKind, EventPayload, HomeIsolation,
    METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_LIST, METHOD_ANNOTATION_SEND_BATCH,
    METHOD_ANNOTATION_UPDATE, METHOD_PROJECT_ADD, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_THREAD_CREATE, METHOD_THREAD_EVENTS, METHOD_THREAD_SEND_MESSAGE,
    METHOD_WORKSPACE_CREATE, ProjectAddParams, ProjectAddResult, PromptAttachment, PromptContext,
    ProviderAddInstanceParams, RPC_CODE_ANNOTATION_DETACHED, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_INVALID_STATE_TRANSITION, RpcErrorKind, ThreadCreateParams, ThreadCreateResult,
    ThreadEventsParams, ThreadEventsResult, ThreadSendMessageParams, ThreadSendMessageResult,
    WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreateResult,
};
use harn_vcs::GitVcs;
use tokio::time;

use super::harness::{
    CapturingDriverState, DiffFaultMode, FaultInjectableGitVcs, init_git_repo, start_daemon,
};
use crate::common::{RpcClient, ShortTempDir, git_in};

#[tokio::test]
async fn annotation_send_batch_assembles_markdown_fences_and_enforces_guards() {
    let dir = ShortTempDir::new("batch");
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
                    label: "test-codex".to_owned(),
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
                name: Some("batch-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id.clone(),
                name: Some("wt-batch".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/batch".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    let other_ws: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-other".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/other".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;

    let busy_thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("busy".to_owned()),
            }),
        )
        .await;
    let target_thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("reviewer".to_owned()),
            }),
        )
        .await;
    let foreign_thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: other_ws.workspace.id,
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("foreign".to_owned()),
            }),
        )
        .await;

    // Prepare files:
    // - `docs.md` containing triple backticks (to verify 4-backtick dynamic fence)
    // - `src.rs` with deleted lines 3..=4 and a disposable line we will later edit to trigger detach
    fs::write(
        wt_path.join("docs.md"),
        "# Example\n```rust\nfn demo() {}\n```\n",
    )
    .unwrap();
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let will_break = 7;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let fence_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "docs.md".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 2,
                end_line: 4,
                hunk_fingerprint: None,
                expected_anchor: expected(&["```rust", "fn demo() {}", "```"]),
                body_md: "Add error handling to the fenced snippet.".to_owned(),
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
                body_md: "Double-check removal of legacy constants.".to_owned(),
            }),
        )
        .await;
    let breaking_ann: AnnotationCreateResult = client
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
                expected_anchor: expected(&["    let will_break = 7;"]),
                body_md: "Rename will_break.".to_owned(),
            }),
        )
        .await;

    // 1. Parameter validation: empty list, duplicate IDs, cross-workspace thread.
    let empty_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                client_request_id: "batch-1".parse().unwrap(),
                items: items(Vec::new(), 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(empty_err.code, RPC_CODE_INVALID_PARAMS);

    let dup_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                client_request_id: "batch-2".parse().unwrap(),
                items: items(
                    vec![
                        fence_ann.annotation.id.clone(),
                        fence_ann.annotation.id.clone(),
                    ],
                    1,
                ),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(dup_err.code, RPC_CODE_INVALID_PARAMS);

    let foreign_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: foreign_thread.thread.id,
                client_request_id: "batch-3".parse().unwrap(),
                items: items(vec![fence_ann.annotation.id.clone()], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(foreign_err.code, RPC_CODE_INVALID_PARAMS);

    // 2. Busy thread guard: hold `busy_thread` in Running state and verify batch is rejected
    //    without marking annotations as `sent`.
    let _: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: busy_thread.thread.id.clone(),
                text: "hold_turn".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    let busy_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: busy_thread.thread.id,
                client_request_id: "batch-4".parse().unwrap(),
                items: items(vec![fence_ann.annotation.id.clone()], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(busy_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert_eq!(driver_state.prompts().len(), 1); // only "hold_turn"

    // 3. Detached batch rejection: modify `will_break` line so `breaking_ann` detaches, while
    //    `old_ann` (deleted lines 3..=4) and `fence_ann` remain valid.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let already_renamed = 7;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
    let detached_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                client_request_id: "batch-5".parse().unwrap(),
                items: items(
                    vec![
                        fence_ann.annotation.id.clone(),
                        old_ann.annotation.id.clone(),
                        breaking_ann.annotation.id.clone(),
                    ],
                    1,
                ),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(detached_err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert_eq!(
        detached_err.kind(),
        Some(&RpcErrorKind::AnnotationDetached {
            annotation_ids: vec![breaking_ann.annotation.id.clone()],
        })
    );
    // No turn was dispatched and valid annotations remain Open.
    assert_eq!(driver_state.prompts().len(), 1);
    let open_after_reject: AnnotationListResult = client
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
    assert_eq!(open_after_reject.annotations.len(), 2);

    // 4. Happy path: send the two valid annotations (`New` with triple backticks + `Old` deleted).
    let sent: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: target_thread.thread.id.clone(),
                client_request_id: "batch-6".parse().unwrap(),
                items: items(
                    vec![
                        old_ann.annotation.id.clone(),
                        fence_ann.annotation.id.clone(),
                    ],
                    1,
                ),
                extra_note: Some("Keep edits minimal and add tests.".to_owned()),
            }),
        )
        .await;
    assert_eq!(sent.sent_count, 2);
    assert_eq!(sent.annotations.len(), 2);
    for ann in &sent.annotations {
        assert_eq!(ann.status, AnnotationStatus::Sent);
        assert_eq!(ann.sent_thread_id.as_ref(), Some(&target_thread.thread.id));
    }

    let prompts = driver_state.prompts();
    assert_eq!(prompts.len(), 2);
    let batch_prompt = &prompts[1];
    assert!(batch_prompt.contains("Keep edits minimal and add tests."));
    assert!(batch_prompt.contains("### 1. `docs.md` (L2-L4)"));
    assert!(batch_prompt.contains("````\n```rust\nfn demo() {}\n```\n````"));
    assert!(batch_prompt.contains("Add error handling to the fenced snippet."));
    assert!(batch_prompt.contains("### 2. `src.rs` (deleted old L3-L4)"));
    assert!(
        batch_prompt
            .contains("```diff\n-    let old_removed = 2;\n-    let old_removed_2 = 3;\n```")
    );
    assert!(batch_prompt.contains("Double-check removal of legacy constants."));

    // 5. Re-sending an already-Sent annotation or editing its body is rejected; resolving succeeds.
    let resend_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: target_thread.thread.id,
                client_request_id: "batch-7".parse().unwrap(),
                items: items(vec![fence_ann.annotation.id.clone()], 2),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(resend_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let edit_sent_err = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: fence_ann.annotation.id.clone(),
                body_md: Some("Trying to rewrite history".to_owned()),
                status: None,
                expected_revision: 2,
                reanchor: None,
            }),
        )
        .await;
    assert_eq!(edit_sent_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let move_sent_err = client
        .call_err(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: fence_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                expected_revision: 2,
                reanchor: Some(harn_protocol::AnnotationReanchor {
                    start_line: 999,
                    end_line: 999,
                    hunk_fingerprint: None,
                    expected_anchor: expected(&["missing"]),
                }),
            }),
        )
        .await;
    assert_eq!(move_sent_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let resolve_sent: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: fence_ann.annotation.id,
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                expected_revision: 2,
                reanchor: None,
            }),
        )
        .await;
    assert_eq!(resolve_sent.annotation.status, AnnotationStatus::Resolved);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn concurrent_send_batch_and_update_are_serialized_per_workspace() {
    let dir = ShortTempDir::new("conc");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client1) =
        start_daemon(&dir, Arc::clone(&driver_state), Arc::new(GitVcs::new())).await;
    let mut client2 = RpcClient::connect(server.socket_path()).await;
    let mut client3 = RpcClient::connect(server.socket_path()).await;

    let provider: harn_protocol::ProviderInstance = client1
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "conc-codex".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;
    let added: ProjectAddResult = client1
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                name: Some("conc-proj".to_owned()),
                root_path: repo.to_string_lossy().into_owned(),
                default_base_ref: None,
            }),
        )
        .await;
    let created: WorkspaceCreateResult = client1
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added.project.id,
                name: Some("wt-conc".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/conc".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;

    let thread_a: ThreadCreateResult = client1
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("thread-a".to_owned()),
            }),
        )
        .await;
    let thread_b: ThreadCreateResult = client1
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("thread-b".to_owned()),
            }),
        )
        .await;

    let ann: AnnotationCreateResult = client1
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
                expected_anchor: expected(&["    let a = 1;"]),
                body_md: "Original body sent once.".to_owned(),
            }),
        )
        .await;

    // Pause Client 1 inside `start_session` while holding the workspace annotation lock.
    let (start_entered, release_start) = driver_state.pause_next_start();
    let ws_1 = ws_id.clone();
    let tid_a = thread_a.thread.id.clone();
    let ann_1 = ann.annotation.id.clone();
    let send1_task = tokio::spawn(async move {
        let res: AnnotationSendBatchResult = client1
            .call(
                METHOD_ANNOTATION_SEND_BATCH,
                Some(AnnotationSendBatchParams {
                    workspace_id: ws_1,
                    target_thread_id: tid_a,
                    client_request_id: "batch-8".parse().unwrap(),
                    items: items(vec![ann_1], 1),
                    extra_note: None,
                }),
            )
            .await;
        (client1, res)
    });

    time::timeout(Duration::from_secs(5), start_entered.notified())
        .await
        .expect("send1 should enter start_session");
    let busy = client2
        .call_err(harn_protocol::METHOD_SYSTEM_SHUTDOWN, None::<()>)
        .await;
    assert!(matches!(
        busy.kind(),
        Some(harn_protocol::RpcErrorKind::DaemonBusy {
            active_turns: 1,
            active_operations: 1..
        })
    ));

    // While Client 1 is mid-launch, Client 2 attempts a competing `send_batch` to `thread_b`, and
    // Client 3 attempts to mutate `body_md`. Both must queue behind the per-workspace lock.
    let ws_2 = ws_id.clone();
    let tid_b = thread_b.thread.id.clone();
    let ann_2 = ann.annotation.id.clone();
    let send2_task = tokio::spawn(async move {
        client2
            .call_err(
                METHOD_ANNOTATION_SEND_BATCH,
                Some(AnnotationSendBatchParams {
                    workspace_id: ws_2,
                    target_thread_id: tid_b,
                    client_request_id: "batch-9".parse().unwrap(),
                    items: items(vec![ann_2], 1),
                    extra_note: None,
                }),
            )
            .await
    });

    let ann_3 = ann.annotation.id.clone();
    let update_task = tokio::spawn(async move {
        client3
            .call_err(
                METHOD_ANNOTATION_UPDATE,
                Some(AnnotationUpdateParams {
                    annotation_id: ann_3,
                    body_md: Some("Mutated mid-flight!".to_owned()),
                    status: None,
                    expected_revision: 1,
                    reanchor: None,
                }),
            )
            .await
    });

    // Give both competing tasks a brief tick to reach the daemon before releasing Client 1.
    time::sleep(Duration::from_millis(40)).await;
    release_start.notify_waiters();

    let (mut client1, sent_res) = send1_task.await.unwrap();
    let send2_err = send2_task.await.unwrap();
    let update_err = update_task.await.unwrap();

    assert_eq!(sent_res.sent_count, 1);
    assert_eq!(send2_err.code, harn_protocol::RPC_CODE_ANNOTATION_CONFLICT);
    assert_eq!(update_err.code, harn_protocol::RPC_CODE_ANNOTATION_CONFLICT);

    let prompts = driver_state.prompts();
    assert_eq!(
        prompts.len(),
        1,
        "annotation must be dispatched exactly once"
    );
    assert!(prompts[0].contains("Original body sent once."));
    assert!(!prompts[0].contains("Mutated mid-flight!"));

    let final_list: AnnotationListResult = client1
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
    assert_eq!(final_list.annotations.len(), 1);
    assert_eq!(final_list.annotations[0].status, AnnotationStatus::Sent);
    assert_eq!(
        final_list.annotations[0].body_md,
        "Original body sent once."
    );

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn send_batch_rejects_unverified_oversized_or_truncated_anchors_and_batch_cap() {
    let dir = ShortTempDir::new("unverified");
    let repo = init_git_repo(&dir.path("repo"), "main");
    let fault_mode = Arc::new(Mutex::new(DiffFaultMode::Normal));
    let vcs = Arc::new(FaultInjectableGitVcs::new(Arc::clone(&fault_mode)));
    let driver_state = Arc::new(CapturingDriverState::default());
    let (server, mut client) = start_daemon(&dir, Arc::clone(&driver_state), vcs).await;

    let provider: harn_protocol::ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "unv-codex".to_owned(),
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
                name: Some("unv-proj".to_owned()),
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
                name: Some("wt-unv".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/unv".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("unv-thread".to_owned()),
            }),
        )
        .await;

    // 1. Oversized `New`-side file after creation: `list` preserves `Open`, `send_batch` blocks.
    fs::write(wt_path.join("grow.txt"), "line one\nline two\n").unwrap();
    let grow_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "grow.txt".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 1,
                end_line: 1,
                hunk_fingerprint: None,
                expected_anchor: expected(&["line one"]),
                body_md: "Review before growth.".to_owned(),
            }),
        )
        .await;
    let huge = vec![b'a'; 4 * 1024 * 1024 + 1024];
    fs::write(wt_path.join("grow.txt"), huge).unwrap();

    let list_after_grow: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: Some(AnnotationStatus::Open),
                file_path: Some("grow.txt".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(list_after_grow.annotations.len(), 1);
    assert_eq!(
        list_after_grow.annotations[0].status,
        AnnotationStatus::Open
    );

    let send_oversized_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id.clone(),
                client_request_id: "batch-10".parse().unwrap(),
                items: items(vec![grow_ann.annotation.id], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(send_oversized_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert!(driver_state.prompts().is_empty());

    // 2. Truncated `Old`-side diff: `list` preserves `Open`, `send_batch` blocks without dispatch.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();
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
                body_md: "Old lines under truncated diff.".to_owned(),
            }),
        )
        .await;

    *fault_mode.lock().unwrap() = DiffFaultMode::TruncatedEmpty;
    let list_truncated: AnnotationListResult = client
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
    assert_eq!(list_truncated.annotations.len(), 1);

    let send_truncated_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id.clone(),
                client_request_id: "batch-11".parse().unwrap(),
                items: items(vec![old_ann.annotation.id], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(send_truncated_err.code, RPC_CODE_INVALID_STATE_TRANSITION);
    assert!(driver_state.prompts().is_empty());
    *fault_mode.lock().unwrap() = DiffFaultMode::Normal;

    // 3. Batch count cap (> 200) is rejected before loading or dispatching.
    let too_many_ids: Vec<_> = (0..201)
        .map(|i| harn_protocol::AnnotationId::try_new(format!("ann_{i}")).unwrap())
        .collect();
    let cap_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: thread.thread.id,
                client_request_id: "batch-12".parse().unwrap(),
                items: items(too_many_ids, 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(cap_err.code, RPC_CODE_INVALID_PARAMS);
    assert!(driver_state.prompts().is_empty());

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn send_batch_persists_sent_turn_backlink_and_structured_diff_note_context_across_restart() {
    let dir = ShortTempDir::new("backlink");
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
                    label: "p3a-codex".to_owned(),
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
                name: Some("p3a-proj".to_owned()),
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
                name: Some("wt-p3a".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/p3a".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);

    // Edit `src.rs` so old lines 3..=4 are deleted and new line 3 is added.
    fs::write(
        wt_path.join("src.rs"),
        "fn alpha() {\n    let a = 1;\n    let replacement = 42;\n    println!(\"{a}\");\n}\n",
    )
    .unwrap();

    let thread_b: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("thread-b".to_owned()),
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
                body_md: "Restore deleted validation check.".to_owned(),
            }),
        )
        .await;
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
                expected_anchor: expected(&["    let replacement = 42;"]),
                body_md: "Rename replacement to validated_count.".to_owned(),
            }),
        )
        .await;

    assert!(old_ann.annotation.sent_turn_id.is_none());
    let old_anchor = old_ann
        .annotation
        .anchor
        .as_ref()
        .expect("old annotation should expose anchor snapshot");
    assert_eq!(old_anchor.target_lines.len(), 2);

    // Manual composer `diff_note` send must preserve structured metadata without mutating status.
    let manual_send: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thread_b.thread.id.clone(),
                text: "Manual reference to old_ann".to_owned(),
                reasoning_effort: None,
                context: Some(PromptContext {
                    body_text: "Check this manually".to_owned(),
                    attachments: vec![PromptAttachment::DiffNote {
                        id: "att_manual_1".to_owned(),
                        label: "src.rs:L3-L4 (old)".to_owned(),
                        payload: old_ann.annotation.body_md.clone(),
                        file_path: "src.rs".to_owned(),
                        diff_note: DiffNoteAttachmentRef {
                            annotation_id: old_ann.annotation.id.clone(),
                            scope: DiffScope::WorkingTree,
                            side: DiffSide::Old,
                            start_line: 3,
                            end_line: 4,
                            hunk_fingerprint: old_ann.annotation.hunk_fingerprint.clone(),
                            origin: DiffNoteAttachmentOrigin::Manual,
                            anchor: old_ann.annotation.anchor.clone(),
                        },
                    }],
                }),
            }),
        )
        .await;

    // Wait briefly for fake turn completion so thread_b returns to ready before batch send.
    time::sleep(Duration::from_millis(40)).await;

    let list_after_manual: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let manual_checked = list_after_manual
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .expect("old_ann should remain listed");
    assert_eq!(manual_checked.status, AnnotationStatus::Open);
    assert!(manual_checked.sent_thread_id.is_none());
    assert!(manual_checked.sent_turn_id.is_none());

    // Formal batch #1 sends old_ann to thread_b with extra_note.
    let batch_1: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread_b.thread.id.clone(),
                client_request_id: "batch-13".parse().unwrap(),
                items: items(vec![old_ann.annotation.id.clone()], 1),
                extra_note: Some("Please apply carefully.".to_owned()),
            }),
        )
        .await;
    assert_eq!(batch_1.sent_count, 1);
    assert_ne!(batch_1.turn_id, manual_send.turn_id);
    assert_eq!(
        batch_1.annotations[0].sent_thread_id.as_ref(),
        Some(&thread_b.thread.id)
    );
    assert_eq!(
        batch_1.annotations[0].sent_turn_id.as_ref(),
        Some(&batch_1.turn_id)
    );

    time::sleep(Duration::from_millis(40)).await;

    // Formal batch #2 sends new_ann to the SAME thread_b -> distinct sent_turn_id.
    let batch_2: AnnotationSendBatchResult = client
        .call(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread_b.thread.id.clone(),
                client_request_id: "batch-14".parse().unwrap(),
                items: items(vec![new_ann.annotation.id.clone()], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(batch_2.sent_count, 1);
    assert_ne!(batch_2.turn_id, batch_1.turn_id);
    assert_eq!(
        batch_2.annotations[0].sent_turn_id.as_ref(),
        Some(&batch_2.turn_id)
    );

    // Driver received full Markdown plain-text prompt for batch #1 including Additional instructions.
    let prompts = driver_state.prompts();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[1].contains("### 1. `src.rs` (deleted old L3-L4)"));
    assert!(prompts[1].contains("Restore deleted validation check."));
    assert!(prompts[1].contains("Additional instructions:\nPlease apply carefully."));

    // Shut down and restart daemon against the same DB to verify durable backlink + context replay.
    drop(client);
    server.shutdown().await.expect("daemon should shut down");

    let (restarted_server, mut client2) = start_daemon(
        &dir,
        Arc::new(CapturingDriverState::default()),
        Arc::new(GitVcs::new()),
    )
    .await;

    let reloaded_anns: AnnotationListResult = client2
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id.clone(),
                status: None,
                file_path: None,
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    let reloaded_old = reloaded_anns
        .annotations
        .iter()
        .find(|a| a.id == old_ann.annotation.id)
        .expect("old_ann should persist");
    let reloaded_new = reloaded_anns
        .annotations
        .iter()
        .find(|a| a.id == new_ann.annotation.id)
        .expect("new_ann should persist");
    assert_eq!(reloaded_old.sent_turn_id.as_ref(), Some(&batch_1.turn_id));
    assert_eq!(reloaded_new.sent_turn_id.as_ref(), Some(&batch_2.turn_id));
    assert!(reloaded_old.anchor.is_some());

    // Thread B event history preserves manual vs batch origins and structured diff_note attachments.
    let events_res: ThreadEventsResult = client2
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread_b.thread.id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: Some(100),
            }),
        )
        .await;
    let user_events: Vec<_> = events_res
        .events
        .iter()
        .filter(|e| e.kind() == EventKind::UserMessage)
        .collect();
    assert_eq!(user_events.len(), 3);

    let batch1_ev = user_events
        .iter()
        .find(|e| e.turn_id.as_ref() == Some(&batch_1.turn_id))
        .expect("batch_1 turn event should exist");
    let EventPayload::UserMessage(batch1_msg) = &batch1_ev.payload else {
        panic!("expected UserMessage payload");
    };
    let batch1_ctx = batch1_msg.context.as_ref().expect("batch1 context");
    assert_eq!(batch1_ctx.body_text, "Please apply carefully.");
    assert_eq!(batch1_ctx.attachments.len(), 1);
    let PromptAttachment::DiffNote {
        file_path,
        payload,
        diff_note,
        ..
    } = &batch1_ctx.attachments[0]
    else {
        panic!("batch produces a diff note")
    };
    assert_eq!(file_path, "src.rs");
    assert_eq!(payload, "Restore deleted validation check.");
    assert_eq!(diff_note.origin, DiffNoteAttachmentOrigin::Batch);
    assert_eq!(diff_note.annotation_id, old_ann.annotation.id);
    assert_eq!(diff_note.side, DiffSide::Old);
    assert_eq!(diff_note.start_line, 3);
    assert_eq!(diff_note.end_line, 4);
    assert!(
        diff_note
            .anchor
            .as_ref()
            .is_some_and(|a| a.target_lines.len() == 2)
    );

    // Resolving preserves sent_turn_id; reopening clears sent_thread_id and sent_turn_id.
    let resolved: AnnotationUpdateResult = client2
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: old_ann.annotation.id.clone(),
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                expected_revision: 2,
                reanchor: None,
            }),
        )
        .await;
    assert_eq!(resolved.annotation.status, AnnotationStatus::Resolved);
    assert_eq!(
        resolved.annotation.sent_turn_id.as_ref(),
        Some(&batch_1.turn_id)
    );

    let reopened: AnnotationUpdateResult = client2
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(AnnotationUpdateParams {
                annotation_id: old_ann.annotation.id,
                body_md: None,
                status: Some(AnnotationStatus::Open),
                expected_revision: 3,
                reanchor: None,
            }),
        )
        .await;
    assert_eq!(reopened.annotation.status, AnnotationStatus::Open);
    assert!(reopened.annotation.sent_thread_id.is_none());
    assert!(reopened.annotation.sent_turn_id.is_none());

    restarted_server
        .shutdown()
        .await
        .expect("restarted daemon should shut down");
}

#[tokio::test]
async fn send_batch_detaches_ambiguous_shifted_duplicate_with_32012() {
    let dir = ShortTempDir::new("ambig");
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
                    label: "ambig-codex".to_owned(),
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
                name: Some("ambig-proj".to_owned()),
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
                name: Some("wt-ambig".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/ambig".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("ambig-thread".to_owned()),
            }),
        )
        .await;

    fs::write(
        wt_path.join("dup.rs"),
        "fn work() {\n    guard();\n    apply_important_patch();\n    finish();\n}\n",
    )
    .unwrap();

    let ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "dup.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                expected_anchor: expected(&["    apply_important_patch();"]),
                body_md: "Check this specific patch call.".to_owned(),
            }),
        )
        .await;

    // Shift original block down AND duplicate the exact snippet + surrounding context.
    fs::write(
        wt_path.join("dup.rs"),
        "// inserted header 1\n// inserted header 2\nfn work_a() {\n    guard();\n    apply_important_patch();\n    finish();\n}\nfn work_b() {\n    guard();\n    apply_important_patch();\n    finish();\n}\n",
    )
    .unwrap();

    let err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id,
                client_request_id: "batch-15".parse().unwrap(),
                items: items(vec![ann.annotation.id.clone()], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert!(
        driver_state.prompts().is_empty(),
        "ambiguous shifted duplicate must never dispatch a turn"
    );

    let list: AnnotationListResult = client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: ws_id,
                status: None,
                file_path: Some("dup.rs".to_owned()),
                reconcile: AnnotationReconcileMode::Live,
            }),
        )
        .await;
    assert_eq!(list.annotations.len(), 1);
    assert_eq!(list.annotations[0].status, AnnotationStatus::Detached);

    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn send_batch_rejects_rewritten_new_side_copied_elsewhere_and_tied_old_side_deletions_with_32012()
 {
    let dir = ShortTempDir::new("stale-send");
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
                    label: "stale-codex".to_owned(),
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
                name: Some("stale-proj".to_owned()),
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
                name: Some("wt-stale".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/stale".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    let ws_id = created.workspace.id;
    let wt_path = PathBuf::from(&created.workspace.path);
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("gpt-5.4".to_owned()),
                permission_mode: None,
                title: Some("stale-thread".to_owned()),
            }),
        )
        .await;

    // 1. New-side target rewritten at L3 while an unrelated function at L8 has the same statement
    //    with completely different surrounding context -> must detach and reject with -32012.
    fs::write(
        wt_path.join("rewrite.rs"),
        "fn alpha() {\n    step_alpha();\n    perform_auth_check();\n    done_alpha();\n}\n",
    )
    .unwrap();
    let new_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "rewrite.rs".to_owned(),
                side: DiffSide::New,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: None,
                expected_anchor: expected(&["    perform_auth_check();"]),
                body_md: "Review auth check in alpha.".to_owned(),
            }),
        )
        .await;

    fs::write(
        wt_path.join("rewrite.rs"),
        "fn alpha() {\n    step_alpha();\n    bypass_alpha();\n    done_alpha();\n}\nfn beta() {\n    step_beta();\n    perform_auth_check();\n    done_beta();\n    // unrelated tail\n}\n",
    )
    .unwrap();

    let new_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id.clone(),
                target_thread_id: thread.thread.id.clone(),
                client_request_id: "batch-16".parse().unwrap(),
                items: items(vec![new_ann.annotation.id], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(new_err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert!(driver_state.prompts().is_empty());

    // 2. Old-side tied deletions after HEAD changes (neither hunk matches saved fingerprint and
    //    both match incomplete context) -> must detach and reject with -32012 instead of picking L3.
    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    legacy_check();\n    finish();\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\n// pad 5\n",
    )
    .unwrap();
    git_in(&wt_path, &["add", "old_tie.rs"]);
    git_in(&wt_path, &["commit", "-m", "add old_tie baseline"]);

    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    finish();\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\n// pad 5\n",
    )
    .unwrap();
    let observed_fp = baseline_fingerprint(&mut client, &ws_id, "old_tie.rs").await;
    let old_ann: AnnotationCreateResult = client
        .call(
            METHOD_ANNOTATION_CREATE,
            Some(AnnotationCreateParams {
                workspace_id: ws_id.clone(),
                file_path: "old_tie.rs".to_owned(),
                side: DiffSide::Old,
                scope: DiffScope::WorkingTree,
                start_line: 3,
                end_line: 3,
                hunk_fingerprint: Some(observed_fp),
                expected_anchor: expected(&["    legacy_check();"]),
                body_md: "Why was legacy_check removed?".to_owned(),
            }),
        )
        .await;

    // Advance HEAD with two nearly identical functions whose trailing lines differ from the saved
    // anchor, then delete `legacy_check()` from both so L3 (dist 0) and L13 tie with non-matching fps.
    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    legacy_check();\n    finish();\n    // changed tail 1\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\nfn check() {\n    prep();\n    legacy_check();\n    finish();\n    // changed tail 2\n}\n",
    )
    .unwrap();
    git_in(&wt_path, &["add", "old_tie.rs"]);
    git_in(
        &wt_path,
        &["commit", "-m", "rewrite HEAD with duplicate checks"],
    );

    fs::write(
        wt_path.join("old_tie.rs"),
        "fn check() {\n    prep();\n    finish();\n    // changed tail 1\n}\n// pad 1\n// pad 2\n// pad 3\n// pad 4\nfn check() {\n    prep();\n    finish();\n    // changed tail 2\n}\n",
    )
    .unwrap();

    let old_err = client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(AnnotationSendBatchParams {
                workspace_id: ws_id,
                target_thread_id: thread.thread.id,
                client_request_id: "batch-17".parse().unwrap(),
                items: items(vec![old_ann.annotation.id], 1),
                extra_note: None,
            }),
        )
        .await;
    assert_eq!(old_err.code, RPC_CODE_ANNOTATION_DETACHED);
    assert!(
        driver_state.prompts().is_empty(),
        "tied old-side deletions without matching fingerprint and full context must not dispatch"
    );

    server.shutdown().await.expect("daemon should shut down");
}
