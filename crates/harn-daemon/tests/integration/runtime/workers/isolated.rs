//! Exercises isolated dispatch, cumulative diffs, replay, rollback and workspace removal.

use super::*;
use crate::common::{git_in, init_git_repo, init_unborn_git_repo};
use std::{fs, path::Path};

fn isolate(task: &mut WorkerTaskSpec, branch: Option<&str>) {
    let WorkerTaskTarget::NewThread { workspace, .. } = &mut task.target else {
        panic!()
    };
    *workspace = WorkerWorkspaceMode::NewChild {
        branch_name: branch.map(str::to_owned),
    };
}

fn workspace_id(batch: &WorkerBatchSummary, i: usize) -> &WorkspaceId {
    let WorkerRunWorkspace::Isolated {
        workspace_id: Some(id),
        ..
    } = &batch.runs[i].workspace
    else {
        panic!()
    };
    id
}

fn remove(id: &WorkspaceId) -> WorkspaceRemoveParams {
    WorkspaceRemoveParams {
        workspace_id: id.clone(),
        remove_mode: RemoveMode::Force,
        child_policy: WorkspaceChildPolicy::KeepChildren,
    }
}

#[tokio::test]
async fn mixed_dispatch_pins_one_head_and_replays_after_child_deletion() {
    let temp = ShortTempDir::new("mixed");
    let repo = init_git_repo(&temp.repo_dir(), "main");
    let oid = git_in(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("local"), "not committed").unwrap();
    let (server, _, mut client, parent) = setup(&temp).await;
    let mut first = request(&parent, WorkerWakeMode::Manual, &["first"]);
    isolate(&mut first.tasks[0], Some("existing"));
    let prior = dispatch(&mut client, &first).await;
    let reused = child(&prior, 0);
    wait_for_thread_status(&mut client, workspace_id(&prior, 0), reused, |s| {
        *s == ThreadStatus::Ready
    })
    .await;

    let mut mixed = request(
        &parent,
        WorkerWakeMode::Manual,
        &["review", "edit", "edit2", "reuse"],
    );
    mixed.idempotency_key = Some("mixed".into());
    isolate(&mut mixed.tasks[1], Some("  topic  "));
    isolate(&mut mixed.tasks[2], None);
    mixed.tasks[3].target = WorkerTaskTarget::ExistingWorker {
        worker_thread_id: reused.clone(),
    };
    let mut other = RpcClient::connect(server.socket_path()).await;
    let (batch, replay) = tokio::join!(dispatch(&mut client, &mixed), dispatch(&mut other, &mixed));
    assert_eq!(batch.batch_id, replay.batch_id);
    assert_eq!(batch.runs[0].workspace, WorkerRunWorkspace::Inherit);
    assert_eq!(batch.runs[0].write_access, WorkerWriteAccess::ReadOnly);
    assert_eq!(batch.runs[3].workspace, prior.runs[0].workspace);
    let mut orders = vec![];
    for i in 1..=3 {
        let ws = server
            .store()
            .get_workspace(workspace_id(&batch, i))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ws.parent_workspace_id.as_ref(), Some(&parent.workspace_id));
        assert_eq!(ws.base_ref, oid);
        assert_eq!(git_in(Path::new(&ws.path), &["rev-parse", "HEAD"]), oid);
        assert!(!Path::new(&ws.path).join("local").exists());
        if i == 1 {
            assert_eq!(ws.branch_or_change, "topic");
        }
        if i == 2 {
            assert!(ws.branch_or_change.starts_with("harn-"));
        }
        assert_eq!(batch.runs[i].write_access, WorkerWriteAccess::ReadWrite);
        let thread = wait_for_thread_status(&mut client, &ws.id, child(&batch, i), |s| {
            *s == ThreadStatus::Ready
        })
        .await;
        assert_eq!(thread.permission_mode.as_deref(), Some("auto"));
        orders.push(ws.sort_order);
    }
    assert_eq!(orders[1], orders[0] + 1);
    assert_eq!(server.store().list_workspaces(None).await.unwrap().len(), 4);
    let _: ThreadDeleteResult = client
        .call(
            METHOD_THREAD_DELETE,
            Some(ThreadDeleteParams {
                thread_id: reused.clone(),
            }),
        )
        .await;
    access(&mut client, &parent, WorkerAccess::Disabled).await;
    isolate(&mut mixed.tasks[1], Some("topic"));
    let replay = dispatch(&mut client, &mixed).await;
    assert_eq!(replay.batch_id, batch.batch_id);
    assert_eq!(replay.runs[3].worker_thread_id, None);
    mixed.tasks[0].brief.push('!');
    assert_eq!(
        client
            .call_err(METHOD_WORKER_DISPATCH, Some(mixed))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_bases_and_duplicate_branches_never_reserve() {
    let temp = ShortTempDir::new("badbase");
    let (server, _, mut client, parent) = setup(&temp).await;
    let mut params = request(&parent, WorkerWakeMode::Manual, &["edit"]);
    isolate(&mut params.tasks[0], Some("feature"));
    for stage in 0..3 {
        if stage == 1 {
            init_unborn_git_repo(&temp.repo_dir(), "main");
        }
        if stage == 2 {
            init_git_repo(&temp.repo_dir(), "main");
            git_in(
                &temp.repo_dir(),
                &["symbolic-ref", "HEAD", "refs/heads/orphan"],
            );
        }
        assert_eq!(
            client
                .call_err(METHOD_WORKER_DISPATCH, Some(&params))
                .await
                .code,
            RPC_CODE_INVALID_PARAMS
        );
    }
    for name in ["   ", " feature "] {
        let mut duplicate = params.clone();
        duplicate.tasks.push(params.tasks[0].clone());
        isolate(&mut duplicate.tasks[1], Some(name));
        assert_eq!(
            client
                .call_err(METHOD_WORKER_DISPATCH, Some(duplicate))
                .await
                .code,
            RPC_CODE_INVALID_PARAMS
        );
    }
    assert!(
        server
            .store()
            .list_worker_batches(None, None)
            .await
            .unwrap()
            .is_empty()
    );
    server.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn sibling_and_reservation_failures_undo_worktrees_in_reverse_order() {
    use std::os::unix::fs::PermissionsExt;
    let temp = ShortTempDir::new("rollback");
    let repo = init_git_repo(&temp.repo_dir(), "main");
    let (server, _, mut client, parent) = setup(&temp).await;
    let hook = repo.join(".git/hooks/reference-transaction");
    fs::write(&hook,r#"#!/bin/sh
if [ "$1" = committed ]; then
  while read old new name; do
    case "$name" in refs/heads/*) echo "$name" >> "$(git rev-parse --git-common-dir)/worker-log" ;; esac
  done
fi
"#).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    for db_failure in [false, true] {
        let mut params = request(&parent, WorkerWakeMode::Manual, &["first", "second"]);
        isolate(&mut params.tasks[0], Some("first"));
        isolate(&mut params.tasks[1], Some("second"));
        if db_failure {
            access(&mut client, &parent, WorkerAccess::Disabled).await;
        } else {
            params.tasks.push(params.tasks[0].clone());
            isolate(&mut params.tasks[2], Some("main"));
        }
        client.call_err(METHOD_WORKER_DISPATCH, Some(params)).await;
        let log = repo.join(".git/worker-log");
        assert!(
            fs::read_to_string(&log)
                .unwrap()
                .ends_with("refs/heads/second\nrefs/heads/first\n")
        );
        fs::remove_file(log).unwrap();
        assert_eq!(
            git_in(&repo, &["branch", "--format=%(refname:short)"]),
            "main"
        );
        assert_eq!(git_in(&repo, &["worktree", "list"]).lines().count(), 1);
        assert_eq!(server.store().list_workspaces(None).await.unwrap().len(), 1);
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn settled_diff_and_removal_reach_the_filtered_parent() {
    let temp = ShortTempDir::new("changes");
    init_git_repo(&temp.repo_dir(), "main");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let mut params = request(&parent, WorkerWakeMode::Manual, &["wait_complete"]);
    isolate(&mut params.tasks[0], Some("topic"));
    let batch = dispatch(&mut client, &params).await;
    let id = workspace_id(&batch, 0);
    let ws = server.store().get_workspace(id).await.unwrap().unwrap();
    let path = Path::new(&ws.path);
    fs::remove_file(path.join("README.md")).unwrap();
    driver.telemetry().finish.notify_one();
    wait_for_thread_status(&mut client, id, child(&batch, 0), |s| {
        *s == ThreadStatus::Ready
    })
    .await;
    let settled = status(&mut client, &batch).await;
    let WorkerRunStatus::Settled {
        outcome:
            WorkerRunOutcome::Completed {
                changes: WorkerChangeReport::Summary(diff),
                ..
            },
        ..
    } = &settled.runs[0].status
    else {
        panic!("{settled:?}")
    };
    assert_eq!(diff.files[0].status, DiffFileStatus::Deleted);
    assert_eq!(diff.files[0].path, "README.md");

    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                workspace_id: Some(parent.workspace_id.clone()),
                ..Default::default()
            }),
        )
        .await;
    while sub.next_notification().await.method != NOTIF_PROJECTION_SNAPSHOT_END {}
    let _: WorkspaceRemoveResult = client.call(METHOD_WORKSPACE_REMOVE, Some(remove(id))).await;
    loop {
        let n = sub.next_notification().await;
        if n.method == NOTIF_WORKER_BATCH_CHANGED {
            let change: WorkerBatchChangedNotification =
                serde_json::from_value(n.params.unwrap()).unwrap();
            assert_eq!(change.workspace_id, parent.workspace_id);
            let run = &change.batch.runs[0];
            if run.worker_thread_id.is_none() {
                assert!(matches!(
                    run.workspace,
                    WorkerRunWorkspace::Isolated {
                        workspace_id: None,
                        ..
                    }
                ));
                assert_eq!(run.status, settled.runs[0].status);
                break;
            }
        }
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn unavailable_diff_and_independent_launch_failure_settle() {
    let temp = ShortTempDir::new("differ");
    init_git_repo(&temp.repo_dir(), "main");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let mut params = request(
        &parent,
        WorkerWakeMode::Auto,
        &["wait_complete", "wait_complete"],
    );
    for task in &mut params.tasks {
        isolate(task, None);
    }
    driver
        .telemetry()
        .fail_next_start
        .store(true, Ordering::SeqCst);
    let batch = dispatch(&mut client, &params).await;
    for i in 0..2 {
        let ws = server
            .store()
            .get_workspace(workspace_id(&batch, i))
            .await
            .unwrap()
            .unwrap();
        fs::rename(&ws.path, format!("{}-gone", ws.path)).unwrap();
    }
    driver.telemetry().finish.notify_one();
    wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
    let runs = status(&mut client, &batch).await.runs;
    assert!(runs.iter().any(|r| matches!(
        r.status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Failed { .. },
            ..
        }
    )));
    assert!(runs.iter().any(|r| matches!(
        r.status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Completed {
                changes: WorkerChangeReport::Unavailable { .. },
                ..
            },
            ..
        }
    )));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn keep_children_requires_settlement_in_both_modes() {
    for mode in [WorkerWakeMode::Manual, WorkerWakeMode::Auto] {
        let temp = ShortTempDir::new("keep");
        init_git_repo(&temp.repo_dir(), "main");
        let (server, driver, mut client, root) = setup(&temp).await;
        let project_id = server
            .store()
            .get_workspace(&root.workspace_id)
            .await
            .unwrap()
            .unwrap()
            .project_id;
        let ws: WorkspaceCreateResult = client
            .call(
                METHOD_WORKSPACE_CREATE,
                Some(WorkspaceCreateParams {
                    project_id,
                    name: None,
                    mode: WorkspaceCreateMode::NewWorktree {
                        branch_name: Some("parent".into()),
                        parent_workspace_id: None,
                        base_ref: None,
                    },
                }),
            )
            .await;
        let parent = create_thread(
            &mut client,
            &ws.workspace.id,
            &root.provider_instance_id,
            None,
        )
        .await;
        let mut params = request(&parent, mode, &["wait_complete"]);
        isolate(&mut params.tasks[0], None);
        let batch = dispatch(&mut client, &params).await;
        let id = child(&batch, 0);
        assert_eq!(
            client
                .call_err(METHOD_WORKSPACE_REMOVE, Some(remove(&parent.workspace_id)))
                .await
                .code,
            RPC_CODE_INVALID_STATE_TRANSITION
        );
        driver.telemetry().finish.notify_one();
        if mode == WorkerWakeMode::Auto {
            wait_status(&mut client, &parent, &parent.id, ThreadStatus::Ready).await;
        } else {
            wait_for_thread_status(&mut client, workspace_id(&batch, 0), id, |s| {
                *s == ThreadStatus::Ready
            })
            .await;
        }
        let _: WorkspaceRemoveResult = client
            .call(METHOD_WORKSPACE_REMOVE, Some(remove(&parent.workspace_id)))
            .await;
        assert_eq!(
            server
                .store()
                .get_thread(id)
                .await
                .unwrap()
                .unwrap()
                .parent_thread_id,
            None
        );
        server.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn completed_after_cancel_request_still_records_isolated_diff() {
    let temp = ShortTempDir::new("cancel");
    init_git_repo(&temp.repo_dir(), "main");
    let (server, driver, mut client, parent) = setup(&temp).await;
    let mut live = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult =
        live.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    let mut params = request(&parent, WorkerWakeMode::Manual, &["stream_chunks"]);
    isolate(&mut params.tasks[0], Some("race"));
    let batch = dispatch(&mut client, &params).await;
    let id = workspace_id(&batch, 0);
    let run = &batch.runs[0];
    while live.next_notification().await.method != NOTIF_THREAD_STREAM_DELTA {}
    let ws = server.store().get_workspace(id).await.unwrap().unwrap();
    fs::write(Path::new(&ws.path).join("kept.txt"), "done\n").unwrap();
    let _: WorkerCancelResult = client
        .call(
            METHOD_WORKER_CANCEL,
            Some(WorkerCancelParams {
                parent_thread_id: parent.id.clone(),
                run_id: run.run_id.clone(),
            }),
        )
        .await;
    assert!(
        driver
            .telemetry()
            .cancelled_turns
            .lock()
            .unwrap()
            .contains(&run.child_turn_id)
    );
    driver.telemetry().finish.notify_one();
    wait_for_thread_status(&mut client, id, child(&batch, 0), |s| {
        *s == ThreadStatus::Ready
    })
    .await;
    let settled = status(&mut client, &batch).await;
    let WorkerRunStatus::Settled {
        outcome:
            WorkerRunOutcome::Completed {
                changes: WorkerChangeReport::Summary(diff),
                ..
            },
        ..
    } = &settled.runs[0].status
    else {
        panic!("{settled:?}")
    };
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "kept.txt");
    server.shutdown().await.unwrap();
}
