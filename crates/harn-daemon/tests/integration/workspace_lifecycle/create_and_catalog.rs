//! Project registration, catalog notification ordering, and workspace creation tests.

use std::fs;
use std::path::PathBuf;

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    METHOD_PROJECT_ADD, METHOD_PROJECT_REMOVE, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_CREATE, METHOD_WORKSPACE_CREATE,
    METHOD_WORKSPACE_REMOVE, NOTIF_FOCUS_COUNTS_CHANGED, ProjectAddParams, ProjectAddResult,
    RPC_CODE_BRANCH_IN_USE, RPC_CODE_INVALID_PARAMS, RemoveMode, RequestId, RpcErrorKind, RpcFrame,
    RpcResponse, SystemSubscribeEventsResult, VcsKind, WorkspaceChildPolicy, WorkspaceCreateMode,
    WorkspaceCreateParams, WorkspaceCreateResult, WorkspaceRemoveParams,
};
use serde_json::{Value, json};

use crate::common::{RpcClient, ShortTempDir, git_in, init_git_repo, init_unborn_git_repo};

#[tokio::test]
async fn project_add_detects_default_branch_handles_unborn_plain_dirs_and_canonicalizes() {
    let temp = ShortTempDir::new("projadd");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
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
    //    and creating a worktree against the unborn branch fails with InvalidParams (UnbornRepository).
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
                    branch_name: Some("feat/init".to_owned()),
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
async fn project_root_uses_the_directory_branch_independently_of_the_project_base() {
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
    let git_on_local = init_git_repo(&temp.path("git-on-local"), "local");

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let added: ProjectAddResult = client
        .call(METHOD_PROJECT_ADD, Some(json!({"root_path": repo})))
        .await;
    assert_eq!(added.project.default_base_ref, "main");

    assert_eq!(added.workspace.branch_or_change, "feature/review");
    assert_eq!(added.workspace.id, added.project.root_workspace_id);
    assert_eq!(added.workspace.vcs_kind, VcsKind::ProjectFolder);
    for (path, expected_branch, expected_kind) in [
        (unborn, "develop", VcsKind::ProjectFolder),
        (detached, "detached HEAD", VcsKind::ProjectFolder),
        (plain, "local", VcsKind::PlainDirectory),
        (bare, "local", VcsKind::PlainDirectory),
        (custom, "topic", VcsKind::ProjectFolder),
        (git_on_local, "local", VcsKind::ProjectFolder),
    ] {
        let added: ProjectAddResult = client
            .call(
                METHOD_PROJECT_ADD,
                Some(json!({"root_path": path, "default_base_ref": "main"})),
            )
            .await;
        assert_eq!(added.workspace.branch_or_change, expected_branch);
        assert_eq!(added.workspace.vcs_kind, expected_kind);
        assert_eq!(added.workspace.base_ref, "main");
    }
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn catalog_mutations_precede_responses_and_reach_only_global_subscribers() {
    let temp = ShortTempDir::new("catalog");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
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
    let local_id = &project["workspace"]["id"];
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
            json!({"driver_kind":"agy","settings":{"label":"Agy","worker_access":"enabled"}}),
            "provider_instance_upserted",
        )
        .await;
    let account_id = &account["id"];
    caller
        .catalog_mutation(
            &mut sibling,
            harn_protocol::METHOD_PROVIDER_UPDATE_INSTANCE,
            json!({"instance_id": account_id, "settings":{"label":"Agy","worker_access":"enabled","system_prompt":"Use Rust."},"expected_revision":1}),
            "provider_instance_upserted",
        ).await;
    assert_eq!(
        filtered.next_notification().await.method,
        harn_protocol::NOTIF_QUOTA_UPDATED
    );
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
            json!({"project_id": project_id, "expected_workspace_ids": [local_id]}),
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
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let account: harn_protocol::ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(json!({"driver_kind":"agy","settings":{"label":"Agy","worker_access":"enabled"}})),
        )
        .await;
    client.subscribe_catalog().await;

    let edits = 32;
    for id in 1..=edits {
        client
            .send_request(
                RequestId::Int(id),
                harn_protocol::METHOD_PROVIDER_UPDATE_INSTANCE,
                Some(json!({
                    "instance_id": account.id,
                    "settings":{"label":"Agy","worker_access":"enabled","system_prompt":id.to_string()},"expected_revision":1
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
                prompts
                    .push(change.params.unwrap()["instance"]["settings"]["system_prompt"].take());
            }
            RpcFrame::Response(RpcResponse::Ok { result, .. }) => {
                assert!(prompts.contains(&result["settings"]["system_prompt"]));
                responses += 1;
            }
            RpcFrame::Response(RpcResponse::Err { error, .. }) => {
                assert_eq!(error.code, harn_protocol::RPC_CODE_PROVIDER_CONFLICT);
                responses += 1;
            }
            other => panic!("unexpected prompt update frame: {other:?}"),
        }
    }
    let listed: Value = client
        .call(harn_protocol::METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(prompts.len(), 1);
    assert_eq!(
        prompts.last().unwrap(),
        &listed[0]["settings"]["system_prompt"]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn workspace_create_new_child_existing_branch_in_use_and_root_protection() {
    let temp = ShortTempDir::new("wscreate");
    let repo = init_git_repo(&temp.path("repo"), "main");
    // Create an extra local branch `alt` (not checked out) for linked checkout testing.
    git_in(&repo, &["branch", "alt"]);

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
    assert_eq!(project.default_base_ref, "main");

    // 1. Create a top-level linked worktree under `<harn_home>/worktrees/<project_id>/...`.
    let parent_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: Some("Auth".to_owned()),
                mode: WorkspaceCreateMode::NewWorktree {
                    branch_name: Some("feat/auth".to_owned()),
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
                    branch_name: Some("fix/token".to_owned()),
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
                    branch_name: Some("feat/auth".to_owned()),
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
    let existing_conflict = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranchWorktree {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await;
    assert_eq!(existing_conflict.code, RPC_CODE_BRANCH_IN_USE);
    assert_eq!(
        existing_conflict.kind(),
        Some(&RpcErrorKind::BranchInUse {
            conflict_path: parent_ws.path.clone(),
        })
    );

    for remove_mode in [RemoveMode::Safe, RemoveMode::Force] {
        let err = client
            .call_err(
                METHOD_WORKSPACE_REMOVE,
                Some(WorkspaceRemoveParams {
                    workspace_id: project.root_workspace_id.clone(),
                    remove_mode,
                    child_policy: WorkspaceChildPolicy::KeepChildren,
                }),
            )
            .await;
        assert_eq!(err.code, RPC_CODE_INVALID_PARAMS);
    }
    let invalid = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(json!({
                "project_id": project.id,
                "mode": {
                    "kind": "existing_branch_worktree",
                    "branch_name": "alt",
                    "parent_workspace_id": parent_ws.id
                }
            })),
        )
        .await;
    assert_eq!(invalid.code, RPC_CODE_INVALID_PARAMS);
    let alt_ws = client
        .call::<_, WorkspaceCreateResult>(
            METHOD_WORKSPACE_CREATE,
            Some(WorkspaceCreateParams {
                project_id: project.id.clone(),
                name: None,
                mode: WorkspaceCreateMode::ExistingBranchWorktree {
                    branch_name: "alt".to_owned(),
                    base_ref: None,
                },
            }),
        )
        .await
        .workspace;
    assert_eq!(alt_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(alt_ws.branch_or_change, "alt");
    assert_eq!(git_in(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(
        git_in(
            std::path::Path::new(&alt_ws.path),
            &["branch", "--show-current"]
        ),
        "alt"
    );
    assert_eq!(alt_ws.base_ref, project.default_base_ref);

    drop(client);
    server.shutdown().await.expect("daemon should shut down");
}

#[tokio::test]
async fn project_folder_excludes_managed_paths_but_accepts_external_worktrees() {
    let temp = ShortTempDir::new("boundary");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let root = config.worktrees_dir();
    assert!(!root.exists());
    let added: ProjectAddResult = client
        .call(METHOD_PROJECT_ADD, Some(json!({"root_path": repo})))
        .await;
    let id = added.project.id;
    let check: Value = client
        .call(
            harn_protocol::METHOD_WORKSPACE_PREFLIGHT_CREATE,
            Some(json!({"project_id": id})),
        )
        .await;
    assert_eq!(check, json!({"kind": "ready", "resolved_base_ref": "main"}));
    assert!(!root.exists());
    let err = client
        .call_err(
            METHOD_WORKSPACE_CREATE,
            Some(json!({
                "project_id": id,
                "mode": {"kind": "existing_branch_worktree", "branch_name": "missing"}
            })),
        )
        .await;
    assert_eq!(err.code, RPC_CODE_INVALID_PARAMS);
    assert!(!root.join(id.as_str()).exists());
    git_in(&repo, &["branch", "alt"]);
    git_in(&repo, &["tag", "baseline"]);
    let linked: WorkspaceCreateResult = client
        .call(
            METHOD_WORKSPACE_CREATE,
            Some(json!({
                "project_id": id,
                "mode": {
                    "kind": "existing_branch_worktree",
                    "branch_name": "alt",
                    "base_ref": "baseline"
                }
            })),
        )
        .await;
    assert_eq!(linked.workspace.base_ref, "baseline");
    let path = PathBuf::from(&linked.workspace.path);
    let sub = path.join("sub");
    fs::create_dir(&sub).unwrap();
    let link = temp.path("link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    for candidate in [&root, &path, &sub, &link, &repo] {
        let err = client
            .call_err(METHOD_PROJECT_ADD, Some(json!({"root_path": candidate})))
            .await;
        assert_eq!(err.code, RPC_CODE_INVALID_PARAMS);
    }
    let external = root.with_file_name("worktrees-other");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "outside",
            external.to_str().unwrap(),
        ],
    );
    let other: ProjectAddResult = client
        .call(METHOD_PROJECT_ADD, Some(json!({"root_path": external})))
        .await;
    assert_eq!(other.workspace.branch_or_change, "outside");
    assert_eq!(server.store().list_workspaces(None).await.unwrap().len(), 3);
    let removed: Value = client
        .call(
            METHOD_PROJECT_REMOVE,
            Some(json!({
                "project_id": id,
                "expected_workspace_ids": [linked.workspace.id, added.workspace.id]
            })),
        )
        .await;
    assert_eq!(
        removed["removed_workspace_ids"],
        json!([added.workspace.id, linked.workspace.id])
    );
    assert!(!path.exists());
    assert!(repo.join("README.md").exists() && external.join("README.md").exists());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn automatic_branch_retries_only_collisions_and_refreshes_target() {
    use super::harness::{InstrumentedGitVcs, TeardownTelemetry};
    use std::sync::{Arc, atomic::Ordering};
    let temp = ShortTempDir::new("auto");
    let repo = init_git_repo(&temp.path("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let vcs = Arc::new(InstrumentedGitVcs::new(
        Arc::new(TeardownTelemetry::default()),
        std::time::Duration::ZERO,
    ));
    let server =
        DaemonServer::start_with_drivers_and_vcs(&config, DriverRegistry::empty(), vcs.clone())
            .await
            .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let added: ProjectAddResult = client
        .call(METHOD_PROJECT_ADD, Some(json!({"root_path": repo})))
        .await;
    let auto = json!({"project_id": added.project.id, "mode": {"kind": "new_worktree"}});
    for field in ["base_ref", "branch_name"] {
        for value in ["", "   "] {
            let mut params = auto.clone();
            params["mode"][field] = json!(value);
            assert_eq!(
                client
                    .call_err(METHOD_WORKSPACE_CREATE, Some(params))
                    .await
                    .code,
                RPC_CODE_INVALID_PARAMS
            );
        }
    }
    let attempts = || std::mem::take(&mut *vcs.create_attempts.lock().unwrap());
    assert_eq!(attempts().len(), 4);
    vcs.collide_first.store(10, Ordering::SeqCst);
    assert_eq!(
        client
            .call_err(METHOD_WORKSPACE_CREATE, Some(auto.clone()))
            .await
            .code,
        RPC_CODE_INVALID_PARAMS
    );
    assert_eq!(attempts().len(), 9);
    assert!(
        !config
            .worktrees_dir()
            .join(added.project.id.as_str())
            .exists()
    );
    let mut explicit = auto.clone();
    explicit["mode"]["branch_name"] = json!("feature");
    assert_eq!(
        client
            .call_err(METHOD_WORKSPACE_CREATE, Some(explicit))
            .await
            .code,
        RPC_CODE_INVALID_PARAMS
    );
    assert_eq!(attempts().len(), 1);
    vcs.collide_first.store(2, Ordering::SeqCst);
    let created: WorkspaceCreateResult = client.call(METHOD_WORKSPACE_CREATE, Some(auto)).await;
    let id = created.workspace.id.as_str();
    assert_eq!(
        created.workspace.branch_or_change,
        format!("harn-{}", &id[id.len() - 10..])
    );
    let calls = attempts();
    assert_eq!(calls.len(), 3);
    let mut ids = std::collections::HashSet::new();
    for spec in calls {
        let harn_vcs::WorktreeBranch::NewBranch { branch_name, .. } = spec.branch else {
            panic!("expected new branch")
        };
        let name = spec.target_dir.file_name().unwrap().to_str().unwrap();
        let (_, id) = name.rsplit_once('-').unwrap();
        assert!(ids.insert(id.to_owned()));
        assert_eq!(branch_name, format!("harn-{}", &id[id.len() - 10..]));
    }
    server.shutdown().await.unwrap();
}
