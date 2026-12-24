//! Real-Git workspace creation lineage, branch-in-use, dirty removal, and project removal tests.

use std::fs;
use std::path::{Path, PathBuf};

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_protocol::{
    ProjectAddResult, ProjectListResult, ProjectRemoveResult, WorkspaceCreateResult,
    WorkspaceListResult, WorkspaceRemoveResult,
};
use harn_store::VcsKind;

use crate::support::*;

#[tokio::test]
async fn harn_cli_ws_create_lineage_existing_branch_and_branch_in_use() {
    let temp = ShortTempDir::new("g2a-create");
    let repo = init_git_repo(&temp.root.join("repo"), "trunk");
    git_in(&repo, &["branch", "alt"]);

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let sock = server.socket_path().to_path_buf();
    let repo_str = repo.display().to_string();

    let added: ProjectAddResult =
        run_harn_json(&sock, &["project", "add", &repo_str, "--json"]).await;
    assert_eq!(added.project.default_base_ref, "trunk");
    let project_id = added.project.id.as_str();

    // 1. Create top-level linked worktree via `harn ws create`.
    let parent_created: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/parent",
            "--name",
            "Parent WT",
            "--json",
        ],
    )
    .await;
    let parent_ws = &parent_created.workspace;
    assert_eq!(parent_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(parent_ws.branch_or_change, "feat/parent");
    assert_eq!(parent_ws.base_ref, "trunk");
    assert_eq!(parent_ws.name, "Parent WT");
    assert!(parent_ws.parent_workspace_id.is_none());
    let parent_path = PathBuf::from(&parent_ws.path);
    assert!(parent_path.is_dir());

    // Commit inside parent worktree so child derivation proves parent HEAD inheritance.
    fs::write(parent_path.join("parent.txt"), "from parent\n").unwrap();
    git_in(&parent_path, &["add", "parent.txt"]);
    git_in(&parent_path, &["commit", "-m", "parent commit"]);

    // 2. Derive child worktree via `--parent`.
    let child_created: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/child",
            "--parent",
            parent_ws.id.as_str(),
            "--json",
        ],
    )
    .await;
    let child_ws = &child_created.workspace;
    assert_eq!(child_ws.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(child_ws.parent_workspace_id, Some(parent_ws.id.clone()));
    assert_eq!(child_ws.base_ref, "feat/parent");
    assert!(Path::new(&child_ws.path).join("parent.txt").exists());

    // 3. Check out an existing local branch in isolation.
    let branch_created: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--existing-branch",
            "alt",
            "--json",
        ],
    )
    .await;
    let branch_ws = &branch_created.workspace;
    assert_eq!(branch_ws.vcs_kind, VcsKind::GitWorktree);
    assert_ne!(PathBuf::from(&branch_ws.path), repo);
    assert_eq!(branch_ws.branch_or_change, "alt");
    assert_eq!(git_in(&repo, &["branch", "--show-current"]), "trunk");

    // 4. `harn ws ls` in both JSON and human modes surfaces VCS, branch, and parent lineage.
    let ws_list: WorkspaceListResult =
        run_harn_json(&sock, &["ws", "ls", "--project", project_id, "--json"]).await;
    assert_eq!(ws_list.workspaces.len(), 4);

    let ws_list_human = run_harn(&sock, &["ws", "ls", "--project", project_id]).await;
    assert!(ws_list_human.status.success());
    let list_stdout = String::from_utf8(ws_list_human.stdout).unwrap();
    assert!(list_stdout.contains("VCS"));
    assert!(list_stdout.contains("BRANCH"));
    assert!(list_stdout.contains("PARENT"));
    assert!(list_stdout.contains("git_worktree"));
    assert!(list_stdout.contains("project_folder"));
    assert!(list_stdout.contains("feat/child"));
    assert!(list_stdout.contains(parent_ws.id.as_str()));

    // 5. Exception #9 (`branch_in_use`): checked-out branch fails non-zero and prints conflict_path.
    let conflict_out = run_harn(
        &sock,
        &["ws", "create", project_id, "--branch", "feat/parent"],
    )
    .await;
    assert!(
        !conflict_out.status.success(),
        "creating worktree on checked-out branch must fail"
    );
    assert!(
        conflict_out.stdout.is_empty(),
        "stdout must stay empty on branch_in_use error"
    );
    let conflict_stderr = String::from_utf8_lossy(&conflict_out.stderr);
    assert!(
        conflict_stderr.contains("-32011"),
        "stderr should include -32011 code: {conflict_stderr}"
    );
    assert!(
        conflict_stderr.contains(&format!("conflict_path: {}", parent_ws.path)),
        "stderr should include exact conflict_path: {conflict_stderr}"
    );

    // 6. Human mode output for `harn ws create` includes lineage and VCS fields.
    let human_create = run_harn(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/human",
            "--parent",
            parent_ws.id.as_str(),
        ],
    )
    .await;
    assert!(
        human_create.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human_create.stderr)
    );
    let human_stdout = String::from_utf8(human_create.stdout).unwrap();
    assert!(human_stdout.contains("vcs=git_worktree"));
    assert!(human_stdout.contains("branch=feat/human"));
    assert!(human_stdout.contains(&format!("parent={}", parent_ws.id)));

    let auto: WorkspaceCreateResult =
        run_harn_json(&sock, &["ws", "create", project_id, "--json"]).await;
    let id = auto.workspace.id.as_str();
    assert_eq!(
        auto.workspace.branch_or_change,
        format!("harn-{}", &id[id.len() - 10..])
    );
    // 7. Removing `GitWorktree` preserves the primary repository directory on disk.
    let rm_branch: WorkspaceRemoveResult =
        run_harn_json(&sock, &["ws", "rm", branch_ws.id.as_str(), "--json"]).await;
    assert_eq!(rm_branch.removed_workspace_ids, vec![branch_ws.id.clone()]);
    assert!(rm_branch.detached_child_ids.is_empty());
    assert!(
        repo.join("README.md").exists(),
        "removing GitWorktree workspace must never delete primary repo files"
    );

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn harn_cli_ws_rm_dirty_children_policies_and_project_rm() {
    let temp = ShortTempDir::new("g2a-rm");
    let repo = init_git_repo(&temp.root.join("repo"), "main");

    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let sock = server.socket_path().to_path_buf();
    let repo_str = repo.display().to_string();

    let added: ProjectAddResult =
        run_harn_json(&sock, &["project", "add", &repo_str, "--json"]).await;
    let project_id = added.project.id.as_str();

    let parent: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/parent",
            "--json",
        ],
    )
    .await;
    let child: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/child",
            "--parent",
            parent.workspace.id.as_str(),
            "--json",
        ],
    )
    .await;
    let grandchild: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/grandchild",
            "--parent",
            child.workspace.id.as_str(),
            "--json",
        ],
    )
    .await;
    let dirty_leaf: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/leaf",
            "--json",
        ],
    )
    .await;

    // 1. Exception #8 (`dirty_workspace`): dirty leaf refused under Safe, removed under `--force`.
    fs::write(Path::new(&dirty_leaf.workspace.path).join("wip1.txt"), "a").unwrap();
    fs::write(Path::new(&dirty_leaf.workspace.path).join("wip2.txt"), "b").unwrap();

    let safe_dirty_out = run_harn(&sock, &["ws", "rm", dirty_leaf.workspace.id.as_str()]).await;
    assert!(!safe_dirty_out.status.success());
    assert!(safe_dirty_out.stdout.is_empty());
    let safe_dirty_err = String::from_utf8_lossy(&safe_dirty_out.stderr);
    assert!(
        safe_dirty_err.contains("-32010"),
        "stderr: {safe_dirty_err}"
    );
    assert!(
        safe_dirty_err.contains("dirty_files: 2"),
        "stderr: {safe_dirty_err}"
    );
    assert!(
        safe_dirty_err.contains("--force"),
        "stderr: {safe_dirty_err}"
    );
    assert!(Path::new(&dirty_leaf.workspace.path).exists());

    let forced_leaf: WorkspaceRemoveResult = run_harn_json(
        &sock,
        &[
            "ws",
            "rm",
            dirty_leaf.workspace.id.as_str(),
            "--force",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        forced_leaf.removed_workspace_ids,
        vec![dirty_leaf.workspace.id.clone()]
    );
    assert!(!Path::new(&dirty_leaf.workspace.path).exists());

    // Safe removal detaches direct children.
    let keep_res: WorkspaceRemoveResult = run_harn_json(
        &sock,
        &[
            "ws",
            "rm",
            parent.workspace.id.as_str(),
            "--keep-children",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        keep_res.removed_workspace_ids,
        vec![parent.workspace.id.clone()]
    );
    assert_eq!(
        keep_res.detached_child_ids,
        vec![child.workspace.id.clone()]
    );
    assert!(!Path::new(&parent.workspace.path).exists());
    assert!(Path::new(&child.workspace.path).exists());
    assert!(Path::new(&grandchild.workspace.path).exists());

    let after_detach: WorkspaceListResult =
        run_harn_json(&sock, &["ws", "ls", "--project", project_id, "--json"]).await;
    let detached_child = after_detach
        .workspaces
        .iter()
        .find(|w| w.id == child.workspace.id)
        .expect("detached child should still exist");
    assert!(detached_child.parent_workspace_id.is_none());

    // 4. `--force --remove-children` deletes subtree (tested in human mode).
    fs::write(Path::new(&grandchild.workspace.path).join("wip.txt"), "x").unwrap();
    let rm_subtree_out = run_harn(
        &sock,
        &[
            "ws",
            "rm",
            child.workspace.id.as_str(),
            "--force",
            "--remove-children",
        ],
    )
    .await;
    assert!(
        rm_subtree_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rm_subtree_out.stderr)
    );
    let subtree_stdout = String::from_utf8(rm_subtree_out.stdout).unwrap();
    assert!(subtree_stdout.contains(child.workspace.id.as_str()));
    assert!(subtree_stdout.contains(grandchild.workspace.id.as_str()));
    assert!(!subtree_stdout.contains("detached_child_ids"));
    assert!(!Path::new(&child.workspace.path).exists());
    assert!(!Path::new(&grandchild.workspace.path).exists());

    // 5. `harn project rm`: Safe refuses dirty managed worktree; `--force` cleans up while keeping repo root.
    let proj_wt: WorkspaceCreateResult = run_harn_json(
        &sock,
        &[
            "ws",
            "create",
            project_id,
            "--branch",
            "feat/proj-dirty",
            "--json",
        ],
    )
    .await;
    fs::write(
        Path::new(&proj_wt.workspace.path).join("dirty.txt"),
        "uncommitted",
    )
    .unwrap();

    let safe_proj_rm = run_harn(&sock, &["project", "rm", project_id]).await;
    assert!(!safe_proj_rm.status.success());
    assert!(safe_proj_rm.stdout.is_empty());
    let safe_proj_err = String::from_utf8_lossy(&safe_proj_rm.stderr);
    assert!(safe_proj_err.contains("-32010"), "stderr: {safe_proj_err}");
    assert!(
        safe_proj_err.contains("dirty_files: 1"),
        "stderr: {safe_proj_err}"
    );
    assert!(
        safe_proj_err.contains(proj_wt.workspace.id.as_str()),
        "stderr should report dirty workspace id: {safe_proj_err}"
    );
    assert!(safe_proj_err.contains("--force"));
    assert!(!safe_proj_err.contains("--remove-children"));

    let forced_proj_rm: ProjectRemoveResult =
        run_harn_json(&sock, &["project", "rm", project_id, "--force", "--json"]).await;
    assert_eq!(forced_proj_rm.project_id, added.project.id);
    assert!(
        forced_proj_rm
            .removed_workspace_ids
            .contains(&proj_wt.workspace.id)
    );
    assert!(
        forced_proj_rm
            .removed_workspace_ids
            .contains(&added.workspace.id)
    );
    assert!(!Path::new(&proj_wt.workspace.path).exists());
    assert!(
        repo.join("README.md").exists(),
        "force project rm must preserve primary repository root"
    );

    let projects_after: ProjectListResult =
        run_harn_json(&sock, &["project", "ls", "--json"]).await;
    assert!(projects_after.projects.is_empty());

    // 6. Human mode `harn project rm` on a clean project.
    let add = run_harn(&sock, &["project", "add", &repo_str]).await;
    assert!(add.status.success());
    let list: ProjectListResult = run_harn_json(&sock, &["project", "ls", "--json"]).await;
    let project = &list.projects[0];
    assert!(
        String::from_utf8(add.stdout)
            .unwrap()
            .contains(&format!("root_workspace={}", project.root_workspace_id))
    );
    let human_proj_rm = run_harn(&sock, &["project", "rm", project.id.as_str()]).await;
    assert!(
        human_proj_rm.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human_proj_rm.stderr)
    );
    let human_proj_stdout = String::from_utf8(human_proj_rm.stdout).unwrap();
    assert!(human_proj_stdout.contains(&format!("project removed: {}", project.id)));
    assert!(repo.join("README.md").exists());

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_creation_between_list_and_remove_reports_updated_snapshot() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};

    let temp = ShortTempDir::new("rm-race");
    let repo = init_git_repo(&temp.root.join("repo"), "main");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let sock = server.socket_path();
    let added: ProjectAddResult =
        run_harn_json(sock, &["project", "add", repo.to_str().unwrap(), "--json"]).await;
    let project = added.project.id.as_str();
    let parent: WorkspaceCreateResult =
        run_harn_json(sock, &["ws", "create", project, "--json"]).await;
    let parent = parent.workspace.id.as_str();
    let proxy = temp.root.join("proxy.sock");
    let listener = UnixListener::bind(&proxy).unwrap();
    for (args, hint) in [
        (
            &["ws", "rm", parent, "--remove-children"][..],
            "--remove-children",
        ),
        (
            &["project", "rm", project, "--force"][..],
            "harn project rm",
        ),
    ] {
        // Hold the workspace.list response until a second client has created a child.
        let relay = async {
            let (client, _) = listener.accept().await.unwrap();
            let daemon = UnixStream::connect(sock).await.unwrap();
            let mut client = BufReader::new(client);
            let mut daemon = BufReader::new(daemon);
            let mut created = None;
            for _ in 0..3 {
                let mut request = String::new();
                client.read_line(&mut request).await.unwrap();
                daemon
                    .get_mut()
                    .write_all(request.as_bytes())
                    .await
                    .unwrap();
                let mut reply = String::new();
                daemon.read_line(&mut reply).await.unwrap();
                if request.contains(harn_protocol::METHOD_WORKSPACE_LIST) {
                    let child: WorkspaceCreateResult = run_harn_json(
                        sock,
                        &["ws", "create", project, "--parent", parent, "--json"],
                    )
                    .await;
                    created = Some(child.workspace);
                }
                client.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
            created.unwrap()
        };
        let (output, child) = tokio::join!(run_harn(&proxy, args), relay);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success());
        for expected in [
            "-32013",
            "actual_workspaces:",
            child.id.as_str(),
            "harn ws ls",
            hint,
        ] {
            assert!(stderr.contains(expected), "{stderr}");
        }
        assert!(Path::new(&child.path).exists());
    }
    server.shutdown().await.unwrap();
}
