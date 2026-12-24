//! Workspace and project teardown, dirty policies, and concurrent mutation tests.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use harn_agent::AgentDriver;
use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    DriverKind, FocusCounts, HomeIsolation, METHOD_PROJECT_ADD, METHOD_PROJECT_LIST,
    METHOD_PROJECT_REMOVE, METHOD_PROVIDER_ADD_INSTANCE, METHOD_SYSTEM_STATUS,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_CREATE, METHOD_THREAD_LIST, METHOD_THREAD_QUEUE,
    METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_LIST,
    METHOD_WORKSPACE_REMOVE, ProjectAddParams, ProjectAddResult, ProjectListParams,
    ProjectListResult, ProjectRemoveParams, ProjectRemoveResult, ProviderAddInstanceParams,
    QueueAction, QueuedMessage, RPC_CODE_DIRTY_WORKSPACE, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_NOT_FOUND, RemoveMode, RequestId, RpcErrorKind, RpcResponse, SystemStatusResult,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult, ThreadCreateParams,
    ThreadCreateResult, ThreadListParams, ThreadListResult, ThreadQueue, ThreadQueueParams,
    ThreadSendMessageParams, ThreadSendMessageResult, WorkspaceChildPolicy, WorkspaceCreateMode,
    WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceListParams, WorkspaceListResult,
    WorkspaceRemoveParams, WorkspaceRemoveResult,
};
use harn_vcs::WorkspaceVcs;
use tokio::time;

use super::harness::*;
use crate::common::{RpcClient, ShortTempDir, init_git_repo};

#[tokio::test]
async fn project_remove_deletes_worktrees_leaf_first_and_reports_catalog_order() {
    let temp = ShortTempDir::new("forest");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let telemetry = Arc::new(TeardownTelemetry::default());
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::ZERO,
    ));
    let server = DaemonServer::start_with_drivers_and_vcs(&config, DriverRegistry::empty(), vcs)
        .await
        .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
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
    let project_id = added.project.id;
    let project_dir = config.worktrees_dir().join(project_id.as_str());

    let mut ids = Vec::new();
    let mut expected = Vec::new();
    for branch in ["parent", "child", "grandchild"] {
        let created: WorkspaceCreateResult = client
            .call(
                METHOD_WORKSPACE_CREATE,
                Some(WorkspaceCreateParams {
                    project_id: project_id.clone(),
                    name: None,
                    mode: WorkspaceCreateMode::NewWorktree {
                        branch_name: Some(branch.to_owned()),
                        base_ref: None,
                        parent_workspace_id: ids.last().cloned(),
                    },
                }),
            )
            .await;
        ids.push(created.workspace.id);
        expected.push(format!("vcs_remove:{}", created.workspace.path));
    }
    ids.insert(0, added.workspace.id);
    let removed: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                expected_workspace_ids: ids.iter().rev().cloned().collect(),
                project_id,
                remove_mode: RemoveMode::Force,
            }),
        )
        .await;
    assert_eq!(removed.removed_workspace_ids, ids);
    expected.reverse();
    assert_eq!(*telemetry.events.lock().unwrap(), expected);
    assert!(!project_dir.exists());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn workspace_remove_safe_keep_and_remove_children_atomic_preflight() {
    let temp = ShortTempDir::new("wsremove");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    let project = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    // Create tree: parent -> child -> grandchild, plus an independent leaf.
    let parent = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/parent".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;
    let child = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/child".to_owned()),
                    base_ref: None,
                    parent_workspace_id: Some(parent.id.clone()),
                },
            }),
        )
        .await
        .workspace;
    let grandchild = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/grandchild".to_owned()),
                    base_ref: None,
                    parent_workspace_id: Some(child.id.clone()),
                },
            }),
        )
        .await
        .workspace;
    let leaf = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/leaf".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    // 1. Clean leaf removes under Safe.
    let rm_leaf: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: leaf.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_leaf.removed_workspace_ids, vec![leaf.id]);
    assert!(!Path::new(&leaf.path).exists());
    let project_dir = config.worktrees_dir().join(project.id.as_str());
    assert!(project_dir.is_dir());

    // 2. Make grandchild dirty (2 untracked files) while parent & child remain clean.
    fs::write(Path::new(&grandchild.path).join("wip1.txt"), "a").unwrap();
    fs::write(Path::new(&grandchild.path).join("wip2.txt"), "b").unwrap();

    // Safe + RemoveChildren preflight must detect BOTH dirty_files=2 AND dirty_workspace_ids=[grandchild],
    // without deleting any directory!
    let safe_rm_children_err = client
        .call_err(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: parent.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::RemoveChildren {
                    expected_descendant_ids: vec![grandchild.id.clone(), child.id.clone()],
                },
            }),
        )
        .await;
    assert_eq!(safe_rm_children_err.code, RPC_CODE_DIRTY_WORKSPACE);
    assert_eq!(
        safe_rm_children_err.kind(),
        Some(&RpcErrorKind::DirtyWorkspace {
            dirty_files: 2,
            dirty_workspace_ids: vec![grandchild.id.clone()],
        })
    );
    assert!(Path::new(&parent.path).exists());
    assert!(Path::new(&child.path).exists());
    assert!(Path::new(&grandchild.path).exists());

    // A clean parent detaches children even when a retained descendant is dirty.
    let safe_keep: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: parent.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(safe_keep.removed_workspace_ids, vec![parent.id.clone()]);
    assert_eq!(safe_keep.detached_child_ids, vec![child.id.clone()]);
    assert!(!Path::new(&parent.path).exists());
    assert!(Path::new(&child.path).exists());
    assert!(Path::new(&grandchild.path).join("wip1.txt").exists());

    let remaining = client
        .call::<_, WorkspaceListResult>(
            METHOD_WORKSPACE_LIST,
            Some(WorkspaceListParams {
                project_id: Some(project.id.clone()),
            }),
        )
        .await
        .workspaces;
    assert_eq!(remaining.len(), 3);
    let updated_child = remaining.iter().find(|w| w.id == child.id).unwrap();
    assert!(updated_child.parent_workspace_id.is_none());
    let updated_grandchild = remaining.iter().find(|w| w.id == grandchild.id).unwrap();
    assert_eq!(
        updated_grandchild.parent_workspace_id,
        Some(child.id.clone())
    );

    // 5. Force + RemoveChildren on child removes both child and dirty grandchild cleanly.
    let force_subtree: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: child.id.clone(),
                remove_mode: RemoveMode::Force,
                child_policy: WorkspaceChildPolicy::RemoveChildren {
                    expected_descendant_ids: vec![grandchild.id.clone()],
                },
            }),
        )
        .await;
    assert_eq!(
        force_subtree.removed_workspace_ids,
        vec![child.id.clone(), grandchild.id.clone()]
    );
    assert!(force_subtree.detached_child_ids.is_empty());
    assert!(!Path::new(&child.path).exists());
    assert!(!Path::new(&grandchild.path).exists());
    assert!(!project_dir.exists());

    let after_all = client
        .call::<_, WorkspaceListResult>(
            METHOD_WORKSPACE_LIST,
            Some(WorkspaceListParams {
                project_id: Some(project.id),
            }),
        )
        .await
        .workspaces;
    assert_eq!(after_all.len(), 1);
    assert!(after_all[0].vcs_kind.is_project_folder());

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_and_project_remove_tear_down_active_sessions_before_disk_delete_and_update_focus()
 {
    let temp = ShortTempDir::new("teardown");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let telemetry = Arc::new(TeardownTelemetry::default());
    let mut drivers = DriverRegistry::empty();
    drivers.register(Arc::new(HoldingFakeDriver::new(Arc::clone(&telemetry))));
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::ZERO,
    ));

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers_and_vcs(&config, drivers, vcs)
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;
    let mut sub_client = RpcClient::connect(server.socket_path()).await;

    let _sub: SystemSubscribeEventsResult = sub_client
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: harn_protocol::EventSeq::ZERO,
                workspace_id: None,
            }),
        )
        .await;

    let provider = client
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Test Codex".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    let project = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let ws_active = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/active-session".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    let thr_active = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_active.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                title: Some("Running turn".to_owned()),
            }),
        )
        .await
        .thread;

    // Launch a turn that stays open until cancelled/closed.
    let _sent: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thr_active.id.clone(),
                text: "hold_open".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;

    let status_before: SystemStatusResult = client
        .call(METHOD_SYSTEM_STATUS, None::<serde_json::Value>)
        .await;
    assert_eq!(status_before.active_turns, 1);

    let child: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(serde_json::json!({
                "project_id": project.id,
                "mode": {"kind": "new_worktree", "parent_workspace_id": ws_active.id}
            })),
        )
        .await;
    let child = child.workspace;
    crate::common::git_in(
        &repo,
        &["worktree", "lock", "--reason", "reviewing", &ws_active.path],
    );
    let actual = vec![
        project.root_workspace_id.clone(),
        ws_active.id.clone(),
        child.id.clone(),
    ];
    for remove_mode in [RemoveMode::Safe, RemoveMode::Force] {
        let err = client
            .call_err(
                METHOD_PROJECT_REMOVE,
                Some(ProjectRemoveParams {
                    project_id: project.id.clone(),
                    remove_mode,
                    expected_workspace_ids: actual[..2].to_vec(),
                }),
            )
            .await;
        assert_eq!(
            err.kind(),
            Some(&RpcErrorKind::WorkspacesChanged {
                actual_workspace_ids: actual.clone()
            })
        );
        let err = client
            .call_err(
                METHOD_WORKSPACE_REMOVE,
                Some(WorkspaceRemoveParams {
                    workspace_id: ws_active.id.clone(),
                    remove_mode,
                    child_policy: WorkspaceChildPolicy::RemoveChildren {
                        expected_descendant_ids: vec![],
                    },
                }),
            )
            .await;
        assert_eq!(
            err.kind(),
            Some(&RpcErrorKind::WorkspacesChanged {
                actual_workspace_ids: vec![child.id.clone()]
            })
        );
    }
    assert_eq!(telemetry.worktree_lists.load(Ordering::SeqCst), 0);
    for child_policy in [
        WorkspaceChildPolicy::KeepChildren,
        WorkspaceChildPolicy::RemoveChildren {
            expected_descendant_ids: vec![child.id.clone()],
        },
    ] {
        let err = client
            .call_err(
                METHOD_WORKSPACE_REMOVE,
                Some(WorkspaceRemoveParams {
                    workspace_id: ws_active.id.clone(),
                    remove_mode: RemoveMode::Safe,
                    child_policy,
                }),
            )
            .await;
        assert_eq!(err.code, RPC_CODE_INVALID_PARAMS);
        for hint in [
            "reviewing",
            "git worktree unlock",
            "--force",
            &ws_active.path,
        ] {
            assert!(err.message.contains(hint));
        }
    }
    let err = client
        .call_err(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                project_id: project.id.clone(),
                remove_mode: RemoveMode::Safe,
                expected_workspace_ids: actual.clone(),
            }),
        )
        .await;
    assert_eq!(err.code, RPC_CODE_INVALID_PARAMS);
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 0);
    assert_eq!(telemetry.worktree_lists.load(Ordering::SeqCst), 3);
    assert_eq!(telemetry.dirty_checks.load(Ordering::SeqCst), 0);
    assert_eq!(telemetry.cancelled_turns.load(Ordering::SeqCst), 0);
    assert!(Path::new(&child.path).exists() && Path::new(&ws_active.path).exists());
    assert!(
        !telemetry
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.starts_with("vcs_remove:"))
    );
    crate::common::git_in(&repo, &["worktree", "unlock", &ws_active.path]);
    let _: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: child.id.clone(),
                child_policy: WorkspaceChildPolicy::KeepChildren,
                remove_mode: RemoveMode::Safe,
            }),
        )
        .await;
    for remove_mode in [RemoveMode::Safe, RemoveMode::Force] {
        let err = client
            .call_err(
                METHOD_PROJECT_REMOVE,
                Some(ProjectRemoveParams {
                    project_id: project.id.clone(),
                    remove_mode,
                    expected_workspace_ids: actual.clone(),
                }),
            )
            .await;
        assert_eq!(
            err.kind(),
            Some(&RpcErrorKind::WorkspacesChanged {
                actual_workspace_ids: actual[..2].to_vec()
            })
        );
        let err = client
            .call_err(
                METHOD_WORKSPACE_REMOVE,
                Some(WorkspaceRemoveParams {
                    workspace_id: ws_active.id.clone(),
                    remove_mode,
                    child_policy: WorkspaceChildPolicy::RemoveChildren {
                        expected_descendant_ids: vec![child.id.clone()],
                    },
                }),
            )
            .await;
        assert_eq!(
            err.kind(),
            Some(&RpcErrorKind::WorkspacesChanged {
                actual_workspace_ids: vec![]
            })
        );
    }
    // Dirty the worktree first and confirm Safe removal rejects WITHOUT closing the live session!
    fs::write(Path::new(&ws_active.path).join("dirty.txt"), "unsaved").unwrap();
    let dirty_err = client
        .call_err(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: ws_active.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(dirty_err.code, RPC_CODE_DIRTY_WORKSPACE);
    assert_eq!(
        telemetry.closed_sessions.load(Ordering::SeqCst),
        0,
        "failed Safe preflight must not close active sessions"
    );

    // Now force-remove: session MUST be cancelled & closed STRICTLY BEFORE `vcs.remove_workspace`!
    let rm_res: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: ws_active.id.clone(),
                remove_mode: RemoveMode::Force,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_res.removed_workspace_ids, vec![ws_active.id.clone()]);
    assert!(!Path::new(&ws_active.path).exists());
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);
    assert!(telemetry.cancelled_turns.load(Ordering::SeqCst) >= 1);

    let events = telemetry.events.lock().unwrap().clone();
    let close_pos = events
        .iter()
        .position(|e| e.starts_with("session_close:"))
        .expect("session_close must have been recorded");
    let vcs_rm_pos = events
        .iter()
        .position(|e| e == &format!("vcs_remove:{}", ws_active.path))
        .expect("vcs_remove must have been recorded");
    assert!(
        close_pos < vcs_rm_pos,
        "AgentSession must close BEFORE worktree directory removal; events={events:?}"
    );

    let status_after: SystemStatusResult = client
        .call(METHOD_SYSTEM_STATUS, None::<serde_json::Value>)
        .await;
    assert_eq!(status_after.active_turns, 0);

    let ws_wt = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/project-rm".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    let thr_ready = client
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws_wt.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                title: Some("Ready thread".to_owned()),
            }),
        )
        .await
        .thread;
    let _sent_ready: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thr_ready.id.clone(),
                text: "complete_ready".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;

    // Wait for Ready focus count = 1.
    wait_for_focus_counts(
        &mut sub_client,
        FocusCounts {
            needs_decision: 0,
            ready: 1,
            error: 0,
        },
    )
    .await;

    // Dirty the linked worktree; `project.remove` under Safe must reject and keep everything intact.
    fs::write(Path::new(&ws_wt.path).join("uncommitted.txt"), "wip").unwrap();
    let proj_dirty_err = client
        .call_err(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                expected_workspace_ids: vec![ws_wt.id.clone(), project.root_workspace_id.clone()],
                project_id: project.id.clone(),
                remove_mode: RemoveMode::Safe,
            }),
        )
        .await;
    assert_eq!(proj_dirty_err.code, RPC_CODE_DIRTY_WORKSPACE);
    assert_eq!(
        proj_dirty_err.kind(),
        Some(&RpcErrorKind::DirtyWorkspace {
            dirty_files: 1,
            dirty_workspace_ids: vec![ws_wt.id.clone()],
        })
    );
    assert!(Path::new(&ws_wt.path).exists());
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);

    // Force-remove project: closes live idle session on `thr_ready`, removes linked worktree dir,
    // preserves primary repo root , deletes project + cascades rows, and pushes FocusCounts=0.
    let proj_rm: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                expected_workspace_ids: vec![ws_wt.id.clone(), project.root_workspace_id.clone()],
                project_id: project.id.clone(),
                remove_mode: RemoveMode::Force,
            }),
        )
        .await;
    assert_eq!(proj_rm.project_id, project.id);
    assert_eq!(proj_rm.removed_workspace_ids.len(), 2);
    assert!(
        proj_rm
            .removed_workspace_ids
            .contains(&project.root_workspace_id)
    );
    assert!(proj_rm.removed_workspace_ids.contains(&ws_wt.id));

    assert_eq!(
        telemetry.closed_sessions.load(Ordering::SeqCst),
        2,
        "cached live session on removed project's workspace must be closed"
    );
    assert!(!Path::new(&ws_wt.path).exists());
    assert!(
        repo.join("README.md").exists(),
        "project.remove must never delete the primary repository root directory"
    );
    assert!(
        !config.worktrees_dir().join(project.id.as_str()).exists(),
        "empty per-project worktrees dir should be cleaned up after project.remove"
    );

    // Focus Bar must update to zero after cascading thread deletion.
    wait_for_focus_counts(&mut sub_client, FocusCounts::default()).await;

    let projects_after = client
        .call::<_, ProjectListResult>(METHOD_PROJECT_LIST, Some(ProjectListParams::default()))
        .await
        .projects;
    assert!(projects_after.is_empty());
    let threads_after = client
        .call::<_, ThreadListResult>(METHOD_THREAD_LIST, Some(ThreadListParams::default()))
        .await
        .threads;
    assert!(threads_after.is_empty());

    // Removing the same project again returns NotFound (-32001).
    let missing_proj_err = client
        .call_err(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                expected_workspace_ids: vec![],
                project_id: project.id,
                remove_mode: RemoveMode::Safe,
            }),
        )
        .await;
    assert_eq!(missing_proj_err.code, RPC_CODE_NOT_FOUND);

    drop(sub_client);
    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn concurrent_workspace_mutations_on_same_project_are_serialized() {
    let temp = ShortTempDir::new("serial");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let telemetry = Arc::new(TeardownTelemetry::default());
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::from_millis(80),
    ));

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers_and_vcs(
        &config,
        DriverRegistry::empty(),
        Arc::clone(&vcs) as Arc<dyn WorkspaceVcs>,
    )
    .await
    .expect("daemon should start");

    let mut client1 = RpcClient::connect(server.socket_path()).await;
    let mut client2 = RpcClient::connect(server.socket_path()).await;

    let project = client1
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let pid1 = project.id.clone();
    let pid2 = project.id.clone();
    let (res1, res2) = tokio::join!(
        client1.call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: pid1,
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/conc-1".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        ),
        client2.call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: pid2,
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/conc-2".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
    );

    assert_ne!(res1.workspace.id, res2.workspace.id);
    assert_ne!(res1.workspace.sort_order, res2.workspace.sort_order);
    assert_eq!(
        vcs.max_concurrent_creates.load(Ordering::SeqCst),
        1,
        "per-project lifecycle lock must serialize concurrent workspace mutations"
    );

    drop(client1);
    drop(client2);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_remove_during_session_launch_closes_session_before_deleting_worktree() {
    let temp = ShortTempDir::new("rmlaunch");
    let repo = init_git_repo(&temp.path("repo"), "main");

    let telemetry = Arc::new(TeardownTelemetry::default());
    let driver = Arc::new(HoldingFakeDriver::new(Arc::clone(&telemetry)));
    let (start_entered, start_gate) = driver.pause_next_start();
    let mut drivers = DriverRegistry::empty();
    drivers.register(Arc::clone(&driver) as Arc<dyn AgentDriver>);
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::ZERO,
    ));

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers_and_vcs(&config, drivers, vcs)
        .await
        .expect("daemon should start");

    let mut client1 = RpcClient::connect(server.socket_path()).await;
    let mut client2 = RpcClient::connect(server.socket_path()).await;

    let provider = client1
        .call::<_, harn_protocol::ProviderInstance>(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Codex,
                settings: harn_protocol::ProviderSettings {
                    label: "Launch Codex".to_owned(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
                isolation: HomeIsolation::Managed,
            }),
        )
        .await;

    let project = client1
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let ws = client1
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/launch-race".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    let thread = client1
        .call::<_, ThreadCreateResult>(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: ws.id.clone(),
                provider_instance_id: provider.id.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                title: Some("Launching turn".to_owned()),
            }),
        )
        .await
        .thread;

    let thread_id = thread.id.clone();
    let send_task = tokio::spawn(async move {
        let err = client1
            .call_err(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    client_request_id: None,
                    thread_id: thread.id,
                    text: "hold_open".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        (client1, err)
    });

    // Wait until `start_session` is actively executing (TurnPhase::Launching).
    time::timeout(Duration::from_secs(5), start_entered.notified())
        .await
        .expect("start_session should enter");

    let turn_id = server
        .store()
        .get_thread(&thread_id)
        .await
        .unwrap()
        .unwrap()
        .status
        .active_turn_id()
        .expect("launching thread should have an active turn")
        .clone();
    let mut probe = RpcClient::connect(server.socket_path()).await;

    let ws_id = ws.id.clone();
    let remove_task = tokio::spawn(async move {
        let res: WorkspaceRemoveResult = client2
            .call(
                METHOD_WORKSPACE_REMOVE,
                Some(WorkspaceRemoveParams {
                    workspace_id: ws_id,
                    remove_mode: RemoveMode::Safe,
                    child_policy: WorkspaceChildPolicy::KeepChildren,
                }),
            )
            .await;
        (client2, res)
    });

    // Wait until `workspace.remove` finishes preflight checks, marks `removing_workspaces`, and
    // sets `cancel_requested` (in the same lock scope as registering `launch_done`) before
    // releasing `start_session`.
    let mut revision = 0;
    time::timeout(Duration::from_secs(5), async {
        loop {
            match probe
                .call_raw(
                    METHOD_THREAD_QUEUE,
                    Some(ThreadQueueParams {
                        thread_id: thread_id.clone(),
                        revision,
                        action: QueueAction::Enqueue {
                            client_request_id: None,
                            turn_id: turn_id.clone(),
                            message: QueuedMessage {
                                text: "probe".to_owned(),
                                context: None,
                                reasoning_effort: None,
                            },
                        },
                    }),
                )
                .await
            {
                RpcResponse::Err { error, .. } => {
                    assert_eq!(
                        error.kind(),
                        Some(&RpcErrorKind::InvalidStateTransition),
                        "unexpected queue probe error: {error:?}"
                    );
                    break;
                }
                RpcResponse::Ok { result, .. } => {
                    let queued: ThreadQueue = serde_json::from_value(result).unwrap();
                    let cleared: ThreadQueue = probe
                        .call(
                            METHOD_THREAD_QUEUE,
                            Some(ThreadQueueParams {
                                thread_id: thread_id.clone(),
                                revision: queued.revision,
                                action: QueueAction::Remove { index: 0 },
                            }),
                        )
                        .await;
                    revision = cleared.revision;
                    time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
    })
    .await
    .expect("teardown should mark launching thread as cancelling");
    drop(probe);
    start_gate.notify_one();

    let (client1, send_err) = send_task.await.unwrap();
    let (mut client2, remove_res) = remove_task.await.unwrap();
    assert_eq!(send_err.kind(), Some(&RpcErrorKind::InvalidStateTransition));
    assert_eq!(remove_res.removed_workspace_ids, vec![ws.id]);
    assert!(!Path::new(&ws.path).exists());

    // The freshly launched session MUST have been closed BEFORE `vcs.remove_workspace` ran!
    assert_eq!(telemetry.started_sessions.load(Ordering::SeqCst), 1);
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);
    let events = telemetry.events.lock().unwrap().clone();
    let close_pos = events
        .iter()
        .position(|e| e.starts_with("session_close:"))
        .expect("session_close must have been recorded");
    let vcs_rm_pos = events
        .iter()
        .position(|e| e == &format!("vcs_remove:{}", ws.path))
        .expect("vcs_remove must have been recorded");
    assert!(
        close_pos < vcs_rm_pos,
        "launching session must close before worktree deletion; events={events:?}"
    );

    let status: SystemStatusResult = client2
        .call(METHOD_SYSTEM_STATUS, None::<serde_json::Value>)
        .await;
    assert_eq!(status.active_turns, 0);

    drop(client1);
    drop(client2);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_parent_validation_missing_dir_cleanup_and_safe_project_remove() {
    let temp = ShortTempDir::new("edgecases");
    let repo_a = init_git_repo(&temp.path("repo-a"), "main");
    let repo_b = init_git_repo(&temp.path("repo-b"), "main");

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    let proj_a = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo_a.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;
    let proj_b = client
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo_b.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await
        .project;

    let ws_a = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_a.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/a".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;

    // 1. Cross-project parent_workspace_id is rejected without creating `<worktrees>/<proj_b>`.
    let cross_proj_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_b.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/cross".to_owned()),
                    base_ref: None,
                    parent_workspace_id: Some(ws_a.id.clone()),
                },
            }),
        )
        .await;
    assert_eq!(cross_proj_err.code, RPC_CODE_INVALID_PARAMS);
    assert!(!config.worktrees_dir().join(proj_b.id.as_str()).exists());

    // 2. Non-existent parent_workspace_id returns NotFound (-32001).
    let missing_parent_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_b.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/missing-parent".to_owned()),
                    base_ref: None,
                    parent_workspace_id: Some(
                        harn_protocol::WorkspaceId::try_new("ws_nonexistent").unwrap(),
                    ),
                },
            }),
        )
        .await;
    assert_eq!(missing_parent_err.code, RPC_CODE_NOT_FOUND);

    let failed = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_b.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/unavailable-base".to_owned()),
                    base_ref: Some("nonexistent-base".to_owned()),
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    assert_eq!(failed.code, RPC_CODE_INVALID_PARAMS);
    assert!(!config.worktrees_dir().join(proj_b.id.as_str()).exists());

    // 3. Externally deleted linked worktree removes cleanly under Safe (prunes git metadata).
    let ws_externally_deleted = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: proj_a.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/ext-del".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;
    fs::remove_dir_all(&ws_externally_deleted.path).unwrap();
    let rm_ext: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: ws_externally_deleted.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_ext.removed_workspace_ids, vec![ws_externally_deleted.id]);

    // 4. Clean `project.remove` under Safe removes linked worktrees, preserves primary repo root,
    //    and deletes the project cleanly.
    let rm_proj_a: ProjectRemoveResult = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(ProjectRemoveParams {
                expected_workspace_ids: vec![proj_a.root_workspace_id.clone(), ws_a.id.clone()],
                project_id: proj_a.id.clone(),
                remove_mode: RemoveMode::Safe,
            }),
        )
        .await;
    assert_eq!(rm_proj_a.project_id, proj_a.id);
    assert_eq!(
        rm_proj_a.removed_workspace_ids,
        vec![proj_a.root_workspace_id, ws_a.id]
    );
    assert!(!Path::new(&ws_a.path).exists());
    assert!(repo_a.join("README.md").exists());

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn workspace_create_survives_client_disconnect_and_shutdown_drain_beyond_500ms() {
    let temp = ShortTempDir::new("owned");
    let repo = init_git_repo(&temp.path("repo"), "main");

    // Hold `create_workspace` for 700ms (strictly above the old 500ms connection grace window)
    // to prove runtime-owned operations finish both across abrupt client disconnect and across
    // daemon shutdown without orphaning Git worktrees.
    let telemetry = Arc::new(TeardownTelemetry::default());
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::clone(&telemetry),
        Duration::from_millis(700),
    ));
    let create_entered = Arc::clone(&vcs.create_entered);

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers_and_vcs(&config, DriverRegistry::empty(), vcs)
        .await
        .expect("daemon should start");

    let mut observer = RpcClient::connect(server.socket_path()).await;
    let project = observer
        .call::<_, ProjectAddResult>(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.display().to_string(),
                name: Some("OwnedOps".to_owned()),
                default_base_ref: None,
            }),
        )
        .await
        .project;

    // 1. Abrupt client disconnect mid-`workspace.create`: runtime-owned task finishes and persists.
    let mut c_disconnect = RpcClient::connect(server.socket_path()).await;
    c_disconnect
        .send_request(
            RequestId::Int(101),
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: Some("Survives Disconnect".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/survives-disconnect".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    create_entered.notified().await;
    drop(c_disconnect);
    let busy = observer
        .call_err(harn_protocol::METHOD_SYSTEM_SHUTDOWN, None::<()>)
        .await;
    assert!(matches!(
        busy.kind(),
        Some(harn_protocol::RpcErrorKind::DaemonBusy {
            active_turns: 0,
            active_operations: 1..
        })
    ));

    let deadline = time::Instant::now() + Duration::from_secs(5);
    loop {
        let workspaces = observer
            .call::<_, WorkspaceListResult>(
                METHOD_WORKSPACE_LIST,
                Some(WorkspaceListParams {
                    project_id: Some(project.id.clone()),
                }),
            )
            .await
            .workspaces;
        if workspaces
            .iter()
            .any(|ws| ws.branch_or_change == "feat/survives-disconnect")
        {
            break;
        }
        assert!(
            time::Instant::now() < deadline,
            "workspace.create must complete and persist after client disconnect"
        );
        time::sleep(Duration::from_millis(50)).await;
    }

    // 2. Daemon shutdown mid-`workspace.create` (>500ms): shutdown drains the owned op cleanly
    //    before closing the store so the newly created worktree is persisted with zero orphans.
    let mut c_shutdown = RpcClient::connect(server.socket_path()).await;
    c_shutdown
        .send_request(
            RequestId::Int(102),
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: Some("Survives Shutdown".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/survives-shutdown".to_owned()),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    create_entered.notified().await;
    drop(observer);
    drop(c_shutdown);

    server
        .shutdown()
        .await
        .expect("daemon shutdown must drain >500ms runtime-owned workspace.create cleanly");

    // Restart daemon against the same data_dir and verify both workspaces are registered cleanly.
    let restarted = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("restarted daemon should open cleanly");
    let mut verify = RpcClient::connect(restarted.socket_path()).await;
    let listed = verify
        .call::<_, WorkspaceListResult>(
            METHOD_WORKSPACE_LIST,
            Some(WorkspaceListParams {
                project_id: Some(project.id),
            }),
        )
        .await
        .workspaces;
    let branches: Vec<&str> = listed
        .iter()
        .map(|ws| ws.branch_or_change.as_str())
        .collect();
    assert!(
        branches.contains(&"feat/survives-disconnect"),
        "expected disconnected workspace in DB, got {branches:?}"
    );
    assert!(
        branches.contains(&"feat/survives-shutdown"),
        "expected shutdown-drained workspace in DB, got {branches:?}"
    );
    drop(verify);
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn thread_delete_drains_after_disconnect_before_project_or_workspace_disk_removal() {
    use harn_protocol::{
        CatalogSnapshotNotification, METHOD_THREAD_DELETE, NOTIF_CATALOG_CHANGED,
        NOTIF_CATALOG_SNAPSHOT, NOTIF_PROJECTION_SNAPSHOT_END, RpcFrame, RpcResponse,
        ThreadDeleteParams,
    };
    for project in [false, true] {
        let temp = ShortTempDir::new("delclose");
        let repo = init_git_repo(&temp.path("repo"), "main");
        let telemetry = Arc::new(TeardownTelemetry::default());
        let drivers = DriverRegistry::empty()
            .with_driver(Arc::new(HoldingFakeDriver::new(telemetry.clone())));
        let vcs = Arc::new(InstrumentedGitVcs::new(telemetry.clone(), Duration::ZERO));
        let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
        let server = DaemonServer::start_with_drivers_and_vcs(&config, drivers, vcs)
            .await
            .unwrap();
        let mut client = RpcClient::connect(server.socket_path()).await;
        let mut sub = RpcClient::connect(server.socket_path()).await;
        sub.subscribe_catalog().await;
        let provider: harn_protocol::ProviderInstance = client
            .call(
                METHOD_PROVIDER_ADD_INSTANCE,
                Some(ProviderAddInstanceParams {
                    driver_kind: DriverKind::Codex,
                    settings: harn_protocol::ProviderSettings {
                        label: "test".into(),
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
                    root_path: repo.display().to_string(),
                    name: None,
                    default_base_ref: None,
                }),
            )
            .await;
        let project_id = added.project.id;
        let created: WorkspaceCreateResult = client
            .call(
                METHOD_WORKSPACE_CREATE,
                Some(WorkspaceCreateParams {
                    project_id: project_id.clone(),
                    name: None,
                    mode: WorkspaceCreateMode::NewWorktree {
                        branch_name: Some("feat/idle".into()),
                        base_ref: None,
                        parent_workspace_id: None,
                    },
                }),
            )
            .await;
        let workspace_id = created.workspace.id;
        let thread: ThreadCreateResult = client
            .call(
                METHOD_THREAD_CREATE,
                Some(ThreadCreateParams {
                    client_request_id: None,
                    workspace_id: workspace_id.clone(),
                    provider_instance_id: provider.id,
                    model_id: None,
                    permission_mode: Some("auto".into()),
                    title: None,
                }),
            )
            .await;
        let thread_id = thread.thread.id;
        let _: ThreadSendMessageResult = client
            .call(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    client_request_id: None,
                    thread_id: thread_id.clone(),
                    text: "complete_ready".into(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        wait_for_focus_counts(
            &mut sub,
            FocusCounts {
                ready: 1,
                ..Default::default()
            },
        )
        .await;
        let release = Arc::new(tokio::sync::Notify::new());
        *telemetry.close_gate.lock().unwrap() = Some(release.clone());
        client
            .send_request(
                RequestId::Int(91),
                METHOD_THREAD_DELETE,
                Some(ThreadDeleteParams {
                    thread_id: thread_id.clone(),
                }),
            )
            .await;
        loop {
            let n = sub.next_notification().await;
            if n.method == NOTIF_CATALOG_CHANGED && n.params.unwrap()["kind"] == "thread_removed" {
                break;
            }
        }
        drop(client);
        time::timeout(Duration::from_secs(3), telemetry.close_entered.notified())
            .await
            .unwrap();
        let mut remove = RpcClient::connect(server.socket_path()).await;
        if project {
            remove
                .send_request(
                    RequestId::Int(92),
                    METHOD_PROJECT_REMOVE,
                    Some(ProjectRemoveParams {
                        project_id,
                        expected_workspace_ids: vec![added.workspace.id, workspace_id],
                        remove_mode: RemoveMode::Force,
                    }),
                )
                .await;
        } else {
            remove
                .send_request(
                    RequestId::Int(92),
                    METHOD_WORKSPACE_REMOVE,
                    Some(WorkspaceRemoveParams {
                        workspace_id,
                        remove_mode: RemoveMode::Force,
                        child_policy: WorkspaceChildPolicy::KeepChildren,
                    }),
                )
                .await;
        }
        let mut snapshot = RpcClient::connect(server.socket_path()).await;
        let _: SystemSubscribeEventsResult = snapshot
            .call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>)
            .await;
        let first = snapshot.next_notification().await;
        assert_eq!(first.method, NOTIF_CATALOG_SNAPSHOT);
        let catalog: CatalogSnapshotNotification =
            serde_json::from_value(first.params.unwrap()).unwrap();
        assert!(!catalog.threads.iter().any(|t| t.id == thread_id));
        wait_for_focus_counts(&mut snapshot, FocusCounts::default()).await;
        assert_eq!(
            snapshot.next_notification().await.method,
            harn_protocol::NOTIF_QUOTA_UPDATED
        );
        assert_eq!(
            snapshot.next_notification().await.method,
            NOTIF_PROJECTION_SNAPSHOT_END
        );
        assert!(Path::new(&created.workspace.path).exists());
        assert!(
            !telemetry
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.starts_with("vcs_remove"))
        );
        release.notify_one();
        assert!(matches!(
            remove.recv_frame().await,
            RpcFrame::Response(RpcResponse::Ok { .. })
        ));
        server.shutdown().await.unwrap();
        assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);
        assert_eq!(telemetry.cancelled_turns.load(Ordering::SeqCst), 0);
        let events = telemetry.events.lock().unwrap();
        assert!(
            events.iter().position(|e| e == "close_released").unwrap()
                < events
                    .iter()
                    .position(|e| e.starts_with("vcs_remove"))
                    .unwrap()
        );
    }
}
