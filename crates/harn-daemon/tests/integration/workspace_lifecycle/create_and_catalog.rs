//! Project registration, catalog notification ordering, and workspace creation tests.

use std::fs;
use std::path::PathBuf;

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    METHOD_PROJECT_ADD, METHOD_PROJECT_REMOVE, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_CREATE, METHOD_WORKSPACE_CREATE,
    METHOD_WORKSPACE_REMOVE, NOTIF_FOCUS_COUNTS_CHANGED, ProjectAddParams, ProjectAddResult,
    ProviderAddInstanceResult, RPC_CODE_BRANCH_IN_USE, RPC_CODE_INVALID_PARAMS, RemoveMode,
    RequestId, RpcErrorKind, RpcFrame, RpcResponse, SystemSubscribeEventsResult, VcsKind,
    WorkspaceChildPolicy, WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreateResult,
    WorkspaceRegisterLocalResult, WorkspaceRemoveParams, WorkspaceRemoveResult,
};
use serde_json::{Value, json};

use crate::common::{RpcClient, ShortTempDir, git_in, init_git_repo, init_unborn_git_repo};

#[tokio::test]
async fn project_add_detects_default_branch_handles_unborn_plain_dirs_and_canonicalizes() {
    let temp = ShortTempDir::new("projadd");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .expect("daemon should start");
    let mut client = RpcClient::connect(server.socket_path()).await;

    // 1. Git repo with custom default branch `trunk`, added via symlinked path -> canonicalized + detected `trunk`.
    let trunk_repo = init_git_repo(&temp.path("repo-trunk"), "trunk");
    let symlink_path = temp.path("repo-trunk-link");
    std::os::unix::fs::symlink(&trunk_repo, &symlink_path).expect("symlink should create");

    let added_trunk: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: symlink_path.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(added_trunk.project.root_path, trunk_repo.to_str().unwrap());
    assert_eq!(added_trunk.project.default_base_ref, "trunk");
    assert_eq!(added_trunk.project.name, "repo-trunk");

    // 2. Unborn Git repo initialized on `develop` (zero commits) -> detects `develop` cleanly,
    //    and creating a worktree against the unborn branch fails with InvalidParams (RefNotFound).
    let unborn_repo = init_unborn_git_repo(&temp.path("repo-unborn"), "develop");
    let added_unborn: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: unborn_repo.to_str().unwrap().to_owned(),
                name: Some("unborn".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(added_unborn.project.default_base_ref, "develop");

    let unborn_wt_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: added_unborn.project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/init".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    assert_eq!(unborn_wt_err.code, RPC_CODE_INVALID_PARAMS);

    // 3. Plain non-Git directory -> falls back to `"main"`.
    let plain_dir = temp.path("plain-dir");
    fs::create_dir_all(&plain_dir).unwrap();
    let canonical_plain = fs::canonicalize(&plain_dir).unwrap();
    let added_plain: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: plain_dir.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(
        added_plain.project.root_path,
        canonical_plain.to_str().unwrap()
    );
    assert_eq!(added_plain.project.default_base_ref, "main");

    // 4. Explicit `default_base_ref` overrides detection.
    let explicit_repo = init_git_repo(&temp.path("repo-explicit"), "master");
    let added_explicit: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: explicit_repo.to_str().unwrap().to_owned(),
                name: None,
                default_base_ref: Some("release/v1".to_owned()),
            }),
        )
        .await;
    assert_eq!(added_explicit.project.default_base_ref, "release/v1");

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn register_local_uses_the_directory_branch_independently_of_the_project_base() {
    let temp = ShortTempDir::new("register");
    let repo = init_git_repo(&temp.path("repo"), "main");
    git_in(&repo, &["checkout", "-b", "feature/review"]);
    let detached = init_git_repo(&temp.path("detached"), "main");
    git_in(&detached, &["checkout", "--detach"]);
    let unborn = init_unborn_git_repo(&temp.path("unborn"), "develop");
    let plain = temp.make_dir("plain");
    let bare = temp.make_dir("bare.git");
    git_in(&bare, &["init", "--bare"]);
    let custom = init_git_repo(&temp.path("custom"), "topic");

    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let added: ProjectAddResult = client
        .call(METHOD_PROJECT_ADD, Some(json!({"root_path": repo})))
        .await;
    assert_eq!(added.project.default_base_ref, "main");

    for (path, label, expected) in [
        (repo, None, "feature/review"),
        (unborn, None, "develop"),
        (detached, None, "detached HEAD"),
        (plain, None, "local"),
        (bare, None, "local"),
        (custom, Some("custom label"), "custom label"),
    ] {
        let registered: WorkspaceRegisterLocalResult = client
            .call(
                harn_protocol::METHOD_WORKSPACE_REGISTER_LOCAL,
                Some(json!({
                    "project_id": added.project.id,
                    "path": path,
                    "branch_or_change": label,
                })),
            )
            .await;
        assert_eq!(registered.workspace.branch_or_change, expected, "{path:?}");
        assert_eq!(registered.workspace.base_ref, "main");
    }

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn catalog_mutations_precede_responses_and_reach_only_global_subscribers() {
    let temp = ShortTempDir::new("catalog");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start(&config).await.unwrap();
    let mut caller = RpcClient::connect(server.socket_path()).await;
    let mut sibling = RpcClient::connect(server.socket_path()).await;
    caller.subscribe_catalog().await;
    sibling.subscribe_catalog().await;

    let project = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_PROJECT_ADD,
            json!({"root_path": repo}),
            "project_upserted",
        )
        .await;
    let project_id = &project["project"]["id"];
    let local = caller
        .catalog_mutation(
            &mut sibling,
            harn_protocol::METHOD_WORKSPACE_REGISTER_LOCAL,
            json!({"project_id": project_id, "path": repo}),
            "workspace_upserted",
        )
        .await;
    let local_id = &local["workspace"]["id"];
    let mut filtered = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = filtered
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(json!({"workspace_id": local_id})),
        )
        .await;
    assert_eq!(
        filtered.next_notification().await.method,
        NOTIF_FOCUS_COUNTS_CHANGED
    );
    assert_eq!(
        filtered.next_notification().await.method,
        harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END
    );

    let linked = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_WORKSPACE_CREATE,
            json!({
                "project_id": project_id,
                "mode": {"kind": "new_worktree", "branch_name": "feature"}
            }),
            "workspace_upserted",
        )
        .await;
    let account = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_PROVIDER_ADD_INSTANCE,
            json!({"driver_kind": "agy", "label": "Agy"}),
            "provider_instance_upserted",
        )
        .await;
    let account_id = &account["instance"]["id"];
    caller
        .catalog_mutation(
            &mut sibling,
            harn_protocol::METHOD_PROVIDER_SET_SYSTEM_PROMPT,
            json!({"instance_id": account_id, "system_prompt_append": "Use Rust."}),
            "provider_system_prompt_updated",
        )
        .await;
    caller
        .catalog_mutation(
            &mut sibling,
            METHOD_THREAD_CREATE,
            json!({
                "workspace_id": local_id,
                "provider_instance_id": account_id,
                "permission_mode": "auto"
            }),
            "thread_upserted",
        )
        .await;
    caller
        .catalog_mutation(
            &mut sibling,
            METHOD_WORKSPACE_REMOVE,
            json!({"workspace_id": linked["workspace"]["id"]}),
            "workspaces_removed",
        )
        .await;
    // Focus counts follow the removal on every subscription, including the filtered one.
    for client in [&mut caller, &mut sibling, &mut filtered] {
        assert_eq!(
            client.next_notification().await.method,
            NOTIF_FOCUS_COUNTS_CHANGED
        );
    }
    let removed = caller
        .catalog_mutation(
            &mut sibling,
            METHOD_PROJECT_REMOVE,
            json!({"project_id": project_id}),
            "project_removed",
        )
        .await;
    assert_eq!(removed["removed_workspace_ids"], json!([local_id]));
    assert_eq!(
        filtered.next_notification().await.method,
        NOTIF_FOCUS_COUNTS_CHANGED
    );
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_prompt_deltas_end_at_the_persisted_value() {
    let temp = ShortTempDir::new("prompts");
    let config = DaemonConfig::from_data_dir(temp.data_dir());
    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let account: ProviderAddInstanceResult = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(json!({"driver_kind": "agy", "label": "Agy"})),
        )
        .await;
    client.subscribe_catalog().await;

    let edits = 32;
    for id in 1..=edits {
        client
            .send_request(
                RequestId::Int(id),
                harn_protocol::METHOD_PROVIDER_SET_SYSTEM_PROMPT,
                Some(json!({
                    "instance_id": account.instance.id,
                    "system_prompt_append": id.to_string()
                })),
            )
            .await;
    }
    let mut prompts = Vec::new();
    let mut responses = 0;
    while responses < edits {
        match client.recv_frame().await {
            RpcFrame::Notification(change) => {
                assert_eq!(change.method, harn_protocol::NOTIF_CATALOG_CHANGED);
                prompts.push(change.params.unwrap()["system_prompt_append"].take());
            }
            RpcFrame::Response(RpcResponse::Ok { result, .. }) => {
                assert!(prompts.contains(&result["system_prompt_append"]));
                responses += 1;
            }
            other => panic!("unexpected prompt update frame: {other:?}"),
        }
    }
    let listed: Value = client
        .call(harn_protocol::METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(prompts.len(), usize::try_from(edits).unwrap());
    assert_eq!(
        prompts.last().unwrap(),
        &listed["instances"][0]["system_prompt_append"]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn workspace_create_new_child_existing_branch_in_use_and_duplicate_in_place_preflight() {
    let temp = ShortTempDir::new("wscreate");
    let repo = init_git_repo(&temp.path("repo"), "main");
    // Create an extra local branch `alt` (not checked out) for in-place switch testing.
    git_in(&repo, &["branch", "alt"]);

    let config = DaemonConfig::from_data_dir(temp.data_dir());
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
    assert_eq!(project.default_base_ref, "main");

    // 1. Create a top-level linked worktree under `<harn_home>/worktrees/<project_id>/...`.
    let parent_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: Some("Auth".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(parent_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(parent_ws.branch_or_change, "feat/auth");
    assert_eq!(parent_ws.base_ref, "main");
    assert_eq!(parent_ws.name, "Auth");
    assert!(parent_ws.parent_workspace_id.is_none());

    let canonical_wt_parent = fs::canonicalize(config.worktrees_dir().join(project.id.as_str()))
        .expect("project worktrees dir should exist");
    let parent_path = PathBuf::from(&parent_ws.path);
    assert_eq!(parent_path.parent(), Some(canonical_wt_parent.as_path()));
    assert!(parent_path.exists());

    // Make a commit inside parent worktree so child derivation proves it branches from parent HEAD.
    fs::write(parent_path.join("auth.txt"), "auth v1\n").unwrap();
    git_in(&parent_path, &["add", "auth.txt"]);
    git_in(&parent_path, &["commit", "-m", "add auth"]);

    // 2. Derive child worktree from parent -> sibling directory (NEVER nested inside parent!).
    let child_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "fix/token".to_owned(),
                    base_ref: None,
                    parent_workspace_id: Some(parent_ws.id.clone()),
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(child_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(child_ws.parent_workspace_id, Some(parent_ws.id.clone()));
    assert_eq!(child_ws.branch_or_change, "fix/token");
    assert_eq!(child_ws.base_ref, "feat/auth");
    let child_path = PathBuf::from(&child_ws.path);
    assert_eq!(child_path.parent(), Some(canonical_wt_parent.as_path()));
    assert!(
        !child_path.starts_with(&parent_path),
        "child worktree must be a sibling, never nested inside parent"
    );
    assert!(
        child_path.join("auth.txt").exists(),
        "child worktree must inherit commits from parent branch"
    );

    // 3. Exception #9 (`branch_in_use`, -32011): attempting to create worktree on `feat/auth`
    //    or `main` returns exact canonical `conflict_path`.
    let conflict_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                    parent_workspace_id: None,
                },
            }),
        )
        .await;
    assert_eq!(conflict_err.code, RPC_CODE_BRANCH_IN_USE);
    assert_eq!(
        conflict_err.kind(),
        Some(&RpcErrorKind::BranchInUse {
            conflict_path: parent_ws.path.clone(),
        })
    );

    // Attempting `ExistingBranch` on a branch already checked out in a linked worktree -> BranchInUse.
    let in_place_conflict = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await;
    assert_eq!(in_place_conflict.code, RPC_CODE_BRANCH_IN_USE);
    assert_eq!(
        in_place_conflict.kind(),
        Some(&RpcErrorKind::BranchInUse {
            conflict_path: parent_ws.path.clone(),
        })
    );

    // 4. Bind `main` in place (`ExistingBranch` -> `VcsKind::GitBranch` on repo root).
    let main_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "main".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(main_ws.vcs_kind, VcsKind::GitBranch);
    assert_eq!(main_ws.path, repo.to_str().unwrap());
    assert_eq!(main_ws.branch_or_change, "main");
    assert_eq!(git_in(&repo, &["branch", "--show-current"]), "main");

    // 5. Duplicate in-place preflight: calling `ExistingBranch { branch_name: "alt" }` while repo
    //    root is already registered must reject BEFORE running `git switch`, leaving repo on `main`.
    let dup_err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "alt".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await;
    assert_eq!(dup_err.code, RPC_CODE_INVALID_PARAMS);
    assert_eq!(
        git_in(&repo, &["branch", "--show-current"]),
        "main",
        "failed duplicate ExistingBranch must never switch the already-registered repo branch"
    );

    // 6. Removing `GitBranch` unregisters DB row WITHOUT deleting the primary checkout on disk.
    let rm_main: WorkspaceRemoveResult = client
        .call(
            METHOD_WORKSPACE_REMOVE,
            Some(WorkspaceRemoveParams {
                workspace_id: main_ws.id.clone(),
                remove_mode: RemoveMode::Safe,
                child_policy: WorkspaceChildPolicy::KeepChildren,
            }),
        )
        .await;
    assert_eq!(rm_main.removed_workspace_ids, vec![main_ws.id]);
    assert!(rm_main.detached_child_ids.is_empty());
    assert!(
        repo.join("README.md").exists(),
        "primary repository working tree must never be deleted on GitBranch removal"
    );

    // Now that the primary checkout is unregistered, binding `alt` in place succeeds cleanly.
    let alt_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranch {
                    branch_name: "alt".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(alt_ws.vcs_kind, VcsKind::GitBranch);
    assert_eq!(alt_ws.branch_or_change, "alt");
    assert_eq!(git_in(&repo, &["branch", "--show-current"]), "alt");

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}
