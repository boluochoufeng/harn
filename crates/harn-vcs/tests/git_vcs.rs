//! Temporary Git repository integration tests for [`harn_vcs::GitVcs`] and [`harn_vcs::WorkspaceVcs`].

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use harn_vcs::{
    ChildWorktreeSpec, DiffDetail, DiffFileStatus, DiffLineKind, GitVcs, MAX_FILE_DIFF_BYTES,
    RemoveMode, VcsDiffScope, VcsError, VcsHeadRef, VcsKind, WorkspaceCreateSpec, WorkspaceVcs,
    WorktreeBranch, compute_hunk_fingerprint,
};
use tempfile::TempDir;

/// Runs an isolated `git` command in `dir`, immune to host global/system Git configuration.
fn git_cmd(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("git binary must be installed to run harn-vcs integration tests");

    assert!(
        output.status.success(),
        "git {:?} in {} failed:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Creates a fresh isolated temporary Git repository with one initial commit on `initial_branch`.
fn init_temp_repo(initial_branch: &str) -> (TempDir, PathBuf) {
    let temp = TempDir::new().expect("create tempdir for git test");
    let repo_dir = temp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("create repo directory");

    git_cmd(&repo_dir, &["init"]);
    git_cmd(
        &repo_dir,
        &[
            "symbolic-ref",
            "HEAD",
            &format!("refs/heads/{initial_branch}"),
        ],
    );
    git_cmd(&repo_dir, &["config", "user.name", "Harn Test"]);
    git_cmd(&repo_dir, &["config", "user.email", "test@harn.local"]);
    git_cmd(&repo_dir, &["config", "commit.gpgsign", "false"]);

    fs::write(repo_dir.join("README.md"), "# Harn VCS Test\n").expect("write initial README");
    git_cmd(&repo_dir, &["add", "README.md"]);
    git_cmd(&repo_dir, &["commit", "-m", "chore: initial commit"]);

    let canonical_repo = fs::canonicalize(&repo_dir).expect("canonicalize temp repo path");
    (temp, canonical_repo)
}

#[tokio::test]
async fn workspace_root_requires_a_main_or_linked_checkout_root() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();
    git_cmd(&repo, &["worktree", "add", "--detach", "../linked"]);
    git_cmd(temp.path(), &["init", "--bare", "bare.git"]);
    let nested = repo.join("nested");
    fs::create_dir(&nested).unwrap();

    vcs.ensure_workspace_root(&repo).await.unwrap();
    vcs.ensure_workspace_root(&temp.path().join("linked"))
        .await
        .unwrap();
    for dir in [nested.as_path(), temp.path()] {
        assert!(matches!(
            vcs.ensure_workspace_root(dir).await,
            Err(VcsError::NotARepository { path }) if path == dir
        ));
    }
    assert!(matches!(
        vcs.ensure_workspace_root(&temp.path().join("bare.git"))
            .await,
        Err(VcsError::BareRepository { .. })
    ));
}

#[tokio::test]
async fn creates_new_worktree_on_new_branch_and_lists_worktrees() {
    let (temp, repo) = init_temp_repo("main");
    let vcs: Arc<dyn WorkspaceVcs> = Arc::new(GitVcs::new());
    let main_head = git_cmd(&repo, &["rev-parse", "HEAD"]);

    // Target directory sits inside a not-yet-created nested parent directory.
    let target_dir = temp
        .path()
        .join("worktrees")
        .join("nested")
        .join("feat-auth");
    let created = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: target_dir.clone(),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create new linked worktree");

    assert_eq!(created.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(created.branch_or_change, "feat/auth");
    assert_eq!(created.base_ref, "main");
    assert_eq!(created.head_commit, main_head);
    assert_eq!(created.path, fs::canonicalize(&target_dir).unwrap());
    assert!(created.path.join("README.md").exists());

    let worktrees = vcs.list_worktrees(&repo).await.expect("list worktrees");
    assert_eq!(worktrees.len(), 2);
    assert_eq!(worktrees[0].path, repo);
    assert_eq!(worktrees[0].branch(), Some("main"));
    assert_eq!(worktrees[1].path, created.path);
    assert_eq!(worktrees[1].branch(), Some("feat/auth"));
}

#[tokio::test]
async fn attaches_existing_branch_in_new_worktree_and_in_place() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Create two local branches that are not checked out anywhere.
    git_cmd(&repo, &["branch", "feat/existing-wt"]);
    git_cmd(&repo, &["branch", "feat/in-place"]);

    // 1. Attach existing branch into a dedicated linked worktree.
    let wt_dir = temp.path().join("wt-existing");
    let wt_created = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: wt_dir.clone(),
                branch: WorktreeBranch::ExistingBranch {
                    branch_name: "feat/existing-wt".to_owned(),
                    base_ref: None,
                },
            },
        )
        .await
        .expect("attach existing branch in linked worktree");

    assert_eq!(wt_created.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(wt_created.branch_or_change, "feat/existing-wt");
    assert_eq!(wt_created.base_ref, "main");
    assert_eq!(wt_created.path, fs::canonicalize(&wt_dir).unwrap());

    // 2. Bind currently checked-out branch (`main`) directly in `repo_root`.
    let main_bound = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::ExistingBranch {
                branch_name: "main".to_owned(),
                base_ref: None,
            },
        )
        .await
        .expect("bind current branch in repo root");
    assert_eq!(main_bound.vcs_kind, VcsKind::GitBranch);
    assert_eq!(main_bound.path, repo);
    assert_eq!(main_bound.branch_or_change, "main");

    // 3. Switch `repo_root` to another existing unattached branch in place.
    let switched = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::ExistingBranch {
                branch_name: "feat/in-place".to_owned(),
                base_ref: Some("main".to_owned()),
            },
        )
        .await
        .expect("switch repo root to existing branch");
    assert_eq!(switched.vcs_kind, VcsKind::GitBranch);
    assert_eq!(switched.path, repo);
    assert_eq!(switched.branch_or_change, "feat/in-place");
    assert_eq!(switched.base_ref, "main");
    assert_eq!(
        git_cmd(&repo, &["symbolic-ref", "--short", "HEAD"]),
        "feat/in-place"
    );
}

#[tokio::test]
async fn derives_child_worktree_from_parent_workspace_branch_and_detached_head() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Provision parent worktree on `feat/auth` and add a commit ahead of `main`.
    let parent_dir = temp.path().join("wt-parent");
    let parent = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: parent_dir,
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create parent worktree");

    fs::write(parent.path.join("auth.rs"), "pub fn login() {}\n").expect("write parent file");
    git_cmd(&parent.path, &["add", "auth.rs"]);
    git_cmd(&parent.path, &["commit", "-m", "feat: add auth module"]);
    let parent_head = git_cmd(&parent.path, &["rev-parse", "HEAD"]);

    // Derive child worktree from parent workspace without explicit base override.
    let child_dir = temp.path().join("wt-child");
    let child = vcs
        .create_child_workspace(
            &repo,
            ChildWorktreeSpec {
                parent_workspace_path: parent.path.clone(),
                branch_name: "fix/token".to_owned(),
                target_dir: child_dir,
                base_ref_override: None,
            },
        )
        .await
        .expect("create child worktree from parent");

    assert_eq!(child.vcs_kind, VcsKind::GitWorktree);
    assert_eq!(child.branch_or_change, "fix/token");
    assert_eq!(child.base_ref, "feat/auth");
    assert_eq!(child.head_commit, parent_head);
    assert!(
        child.path.join("auth.rs").exists(),
        "child worktree must inherit commits made in parent worktree"
    );

    // Derive another child when parent is in detached HEAD state.
    git_cmd(&parent.path, &["checkout", "--detach", "HEAD"]);
    let detached_child = vcs
        .create_child_workspace(
            &repo,
            ChildWorktreeSpec {
                parent_workspace_path: parent.path.clone(),
                branch_name: "fix/detached-sub".to_owned(),
                target_dir: temp.path().join("wt-child-detached"),
                base_ref_override: None,
            },
        )
        .await
        .expect("derive child from detached parent HEAD");
    assert_eq!(detached_child.base_ref, parent_head);
    assert_eq!(detached_child.head_commit, parent_head);

    // Explicit `base_ref_override` overrides the parent's HEAD and starts from `main`.
    let main_head = git_cmd(&repo, &["rev-parse", "main"]);
    let override_child = vcs
        .create_child_workspace(
            &repo,
            ChildWorktreeSpec {
                parent_workspace_path: parent.path.clone(),
                branch_name: "fix/override-base".to_owned(),
                target_dir: temp.path().join("wt-child-override"),
                base_ref_override: Some("main".to_owned()),
            },
        )
        .await
        .expect("derive child with explicit base_ref_override");
    assert_eq!(override_child.base_ref, "main");
    assert_eq!(override_child.head_commit, main_head);
    assert!(!override_child.path.join("auth.rs").exists());

    // Reject parent workspace belonging to a different Git repository.
    let (_other_temp, other_repo) = init_temp_repo("main");
    let err = vcs
        .create_child_workspace(
            &repo,
            ChildWorktreeSpec {
                parent_workspace_path: other_repo,
                branch_name: "fix/foreign".to_owned(),
                target_dir: temp.path().join("wt-foreign"),
                base_ref_override: None,
            },
        )
        .await
        .expect_err("foreign parent repo must be rejected");
    assert!(matches!(
        err,
        VcsError::InvalidInput {
            field: "parent_workspace_path",
            ..
        }
    ));
}

#[tokio::test]
async fn preflight_detects_branch_in_use_on_new_worktree() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Create a linked worktree checked out on `feat/auth`.
    let auth_wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-auth"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create feat/auth worktree");

    // 1. NewWorktree(NewBranch) colliding with `main` checked out in main repo root.
    let err_main = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-main-dup"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "main".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect_err("main branch collision must fail");
    match err_main {
        VcsError::BranchInUse {
            branch,
            conflict_path,
        } => {
            assert_eq!(branch, "main");
            assert_eq!(conflict_path, repo);
        }
        other => panic!("expected BranchInUse for main, got {other:?}"),
    }

    // 2. NewWorktree(ExistingBranch) colliding with linked worktree `feat/auth`.
    let err_existing_wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-auth-dup"),
                branch: WorktreeBranch::ExistingBranch {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: None,
                },
            },
        )
        .await
        .expect_err("existing branch collision in new worktree must fail");
    match err_existing_wt {
        VcsError::BranchInUse {
            branch,
            conflict_path,
        } => {
            assert_eq!(branch, "feat/auth");
            assert_eq!(conflict_path, auth_wt.path);
        }
        other => panic!("expected BranchInUse for feat/auth, got {other:?}"),
    }
}

#[tokio::test]
async fn preflight_detects_branch_in_use_on_in_place_and_child_worktree() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    let auth_wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-auth"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/auth".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create feat/auth worktree");

    // 1. ExistingBranch (in-place in repo_root) colliding with linked worktree `feat/auth`.
    let err_in_place = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::ExistingBranch {
                branch_name: "feat/auth".to_owned(),
                base_ref: None,
            },
        )
        .await
        .expect_err("in-place existing branch collision must fail");
    match err_in_place {
        VcsError::BranchInUse {
            branch,
            conflict_path,
        } => {
            assert_eq!(branch, "feat/auth");
            assert_eq!(conflict_path, auth_wt.path);
        }
        other => panic!("expected BranchInUse for in-place feat/auth, got {other:?}"),
    }

    // 2. Child worktree colliding with active branch `feat/auth`.
    let err_child = vcs
        .create_child_workspace(
            &repo,
            ChildWorktreeSpec {
                parent_workspace_path: repo.clone(),
                branch_name: "feat/auth".to_owned(),
                target_dir: temp.path().join("wt-child-dup"),
                base_ref_override: None,
            },
        )
        .await
        .expect_err("child worktree branch collision must fail");
    match err_child {
        VcsError::BranchInUse {
            branch,
            conflict_path,
        } => {
            assert_eq!(branch, "feat/auth");
            assert_eq!(conflict_path, auth_wt.path);
        }
        other => panic!("expected BranchInUse for child feat/auth, got {other:?}"),
    }
}

#[tokio::test]
async fn dirty_workspace_blocks_safe_removal_and_allows_force_removal() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    let wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-dirty"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/dirty".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree");

    let clean_status = vcs.inspect_dirty(&wt.path).await.expect("inspect clean");
    assert_eq!(clean_status.dirty_files, 0);
    assert!(!clean_status.is_dirty());

    // Create 1 modified tracked file + 2 untracked files in a nested directory = 3 dirty files.
    fs::write(wt.path.join("README.md"), "# Modified\n").expect("modify tracked file");
    fs::create_dir_all(wt.path.join("untracked/sub")).expect("create nested untracked dir");
    fs::write(wt.path.join("untracked/a.txt"), "a").expect("write untracked a");
    fs::write(wt.path.join("untracked/sub/b.txt"), "b").expect("write untracked b");

    let dirty_status = vcs.inspect_dirty(&wt.path).await.expect("inspect dirty");
    assert_eq!(dirty_status.dirty_files, 3);
    assert!(dirty_status.is_dirty());

    // Safe removal must fail with exact dirty_files count and keep directory intact.
    let err = vcs
        .remove_workspace(&repo, &wt.path, RemoveMode::Safe)
        .await
        .expect_err("safe removal of dirty worktree must fail");
    match err {
        VcsError::DirtyWorkspace { path, dirty_files } => {
            assert_eq!(path, wt.path);
            assert_eq!(dirty_files, 3);
        }
        other => panic!("expected DirtyWorkspace, got {other:?}"),
    }
    assert!(wt.path.exists(), "safe removal must not delete dirty dir");

    // Force removal succeeds, deletes directory, prunes metadata, and preserves the branch ref.
    vcs.remove_workspace(&repo, &wt.path, RemoveMode::Force)
        .await
        .expect("force removal must succeed");
    assert!(!wt.path.exists(), "force removal must delete worktree dir");

    let remaining = vcs.list_worktrees(&repo).await.expect("list worktrees");
    assert_eq!(remaining.len(), 1);

    // Branch ref is preserved and can now be re-attached in a fresh worktree without BranchInUse.
    let reattached = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-reattached"),
                branch: WorktreeBranch::ExistingBranch {
                    branch_name: "feat/dirty".to_owned(),
                    base_ref: None,
                },
            },
        )
        .await
        .expect("re-attach freed branch after removal");
    assert_eq!(reattached.branch_or_change, "feat/dirty");
}

#[tokio::test]
async fn inspect_dirty_counts_staged_rename_once() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    git_cmd(&repo, &["mv", "README.md", "DOCS.md"]);
    let status = vcs.inspect_dirty(&repo).await.expect("inspect rename");
    assert_eq!(status.dirty_files, 1);
    assert_eq!(status.paths, vec!["DOCS.md"]);
}

#[tokio::test]
async fn safe_remove_clean_worktree_and_guardrails_for_main_locked_missing_and_unregistered() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // 1. Clean worktree removes cleanly in Safe mode.
    let clean_wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-clean"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/clean".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create clean worktree");
    vcs.remove_workspace(&repo, &clean_wt.path, RemoveMode::Safe)
        .await
        .expect("safe remove clean worktree");
    assert!(!clean_wt.path.exists());

    // 2. Main working tree must never be removed even under RemoveMode::Force.
    let err_main = vcs
        .remove_workspace(&repo, &repo, RemoveMode::Force)
        .await
        .expect_err("removing main worktree must fail");
    assert!(matches!(
        err_main,
        VcsError::CannotRemoveMainWorktree { .. }
    ));
    assert!(repo.exists());

    // 3. Unrelated existing directory must never be deleted.
    let unrelated = temp.path().join("unrelated-dir");
    fs::create_dir_all(&unrelated).expect("create unrelated dir");
    fs::write(unrelated.join("keep.txt"), "precious").expect("write keep.txt");
    let err_unrelated = vcs
        .remove_workspace(&repo, &unrelated, RemoveMode::Force)
        .await
        .expect_err("removing unregistered directory must fail");
    assert!(matches!(err_unrelated, VcsError::NotAWorktree { .. }));
    assert!(unrelated.join("keep.txt").exists());

    // 4. Externally deleted linked worktree is pruned cleanly and idempotently.
    let missing_wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-external-del"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/external-del".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree to delete externally");
    fs::remove_dir_all(&missing_wt.path).expect("simulate external rm -rf");
    vcs.remove_workspace(&repo, &missing_wt.path, RemoveMode::Safe)
        .await
        .expect("pruning externally deleted worktree must succeed");
    assert_eq!(vcs.list_worktrees(&repo).await.unwrap().len(), 1);

    // 5. Locked linked worktree can still be removed under RemoveMode::Force.
    let locked_wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-locked"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/locked".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create locked worktree");
    git_cmd(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "testing lock",
            locked_wt.path.to_str().unwrap(),
        ],
    );
    vcs.remove_workspace(&repo, &locked_wt.path, RemoveMode::Force)
        .await
        .expect("force remove locked worktree");
    assert!(!locked_wt.path.exists());
}

#[tokio::test]
async fn detects_default_base_ref_across_origin_head_main_master_and_custom() {
    let vcs = GitVcs::new();

    // 1. Local repo with `master` (even if currently switched to a feature branch).
    let (_t1, master_repo) = init_temp_repo("master");
    git_cmd(&master_repo, &["checkout", "-b", "feat/work"]);
    assert_eq!(
        vcs.detect_default_base_ref(&master_repo).await.unwrap(),
        "master"
    );

    // 2. Local repo with custom default branch `trunk`.
    let (_t2, trunk_repo) = init_temp_repo("trunk");
    assert_eq!(
        vcs.detect_default_base_ref(&trunk_repo).await.unwrap(),
        "trunk"
    );

    // 3. Cloned repo where `origin/HEAD` points to `develop` (takes priority over local `master`).
    let (t3, upstream) = init_temp_repo("develop");
    let clone_dir = t3.path().join("clone");
    let output = Command::new("git")
        .args([
            "clone",
            upstream.to_str().unwrap(),
            clone_dir.to_str().unwrap(),
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("clone temp upstream");
    assert!(output.status.success());
    git_cmd(&clone_dir, &["branch", "master"]);
    assert_eq!(
        vcs.detect_default_base_ref(&clone_dir).await.unwrap(),
        "develop"
    );
}

#[tokio::test]
async fn rejects_invalid_branch_names_and_missing_or_existing_refs() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Option-like branch name -> InvalidInput.
    let err = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-flag"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "--force".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect_err("flag-like branch name must be rejected");
    assert!(matches!(
        err,
        VcsError::InvalidInput {
            field: "branch_name",
            ..
        }
    ));

    // Reserved branch name `HEAD` -> InvalidInput.
    let err = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-head"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "HEAD".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect_err("HEAD branch name must be rejected");
    assert!(matches!(
        err,
        VcsError::InvalidInput {
            field: "branch_name",
            ..
        }
    ));

    // Existing unattached branch on NewBranch -> BranchAlreadyExists.
    git_cmd(&repo, &["branch", "feat/taken"]);
    let err = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-taken"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/taken".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect_err("existing branch on NewBranch must fail");
    assert!(matches!(err, VcsError::BranchAlreadyExists { .. }));

    // Missing branch on ExistingBranch -> BranchNotFound.
    let err = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::ExistingBranch {
                branch_name: "feat/missing".to_owned(),
                base_ref: None,
            },
        )
        .await
        .expect_err("missing branch must fail");
    assert!(matches!(err, VcsError::BranchNotFound { .. }));

    // Missing base_ref -> RefNotFound.
    let err = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-bad-base"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/good".to_owned(),
                    base_ref: "no-such-ref".to_owned(),
                },
            },
        )
        .await
        .expect_err("unknown base_ref must fail");
    assert!(matches!(err, VcsError::RefNotFound { .. }));
}

#[tokio::test]
async fn rejects_non_repo_occupied_target_bare_repo_and_missing_git_binary() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Non-existent path -> NotARepository.
    let err = vcs
        .list_worktrees(&temp.path().join("does-not-exist"))
        .await
        .expect_err("missing dir must fail");
    assert!(matches!(err, VcsError::NotARepository { .. }));

    // Non-empty target_dir -> TargetDirExists.
    let occupied = temp.path().join("occupied");
    fs::create_dir_all(&occupied).expect("create occupied dir");
    fs::write(occupied.join("existing.txt"), "hello").expect("write file");
    let err = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: occupied,
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/occupied".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect_err("non-empty target_dir must fail");
    assert!(matches!(err, VcsError::TargetDirExists { .. }));

    // Bare repo cannot bind ExistingBranch in place -> BareRepository.
    let bare_dir = temp.path().join("bare.git");
    fs::create_dir_all(&bare_dir).expect("create bare dir");
    git_cmd(&bare_dir, &["init", "--bare"]);
    git_cmd(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let err = vcs
        .create_workspace(
            &bare_dir,
            WorkspaceCreateSpec::ExistingBranch {
                branch_name: "main".to_owned(),
                base_ref: None,
            },
        )
        .await
        .expect_err("bare repo in-place branch must fail");
    assert!(matches!(err, VcsError::BareRepository { .. }));

    // Unexecutable git binary path -> ProcessIo.
    let broken_vcs = GitVcs::with_git_binary(temp.path().join("no-such-git-binary"));
    let err = broken_vcs
        .list_worktrees(&repo)
        .await
        .expect_err("missing git executable must return ProcessIo");
    assert!(matches!(err, VcsError::ProcessIo { .. }));
}

/// Computes a relative path from `base` to `target` without mutating process CWD.
fn make_relative_path(base: &Path, target: &Path) -> PathBuf {
    let base_parts: Vec<Component<'_>> = base.components().collect();
    let target_parts: Vec<Component<'_>> = target.components().collect();
    let common = base_parts
        .iter()
        .zip(&target_parts)
        .take_while(|(a, b)| a == b)
        .count();

    let mut rel = PathBuf::new();
    for _ in common..base_parts.len() {
        rel.push("..");
    }
    for comp in &target_parts[common..] {
        rel.push(comp.as_os_str());
    }
    rel
}

#[cfg(unix)]
#[tokio::test]
async fn round_trips_worktree_paths_with_spaces_and_symlink_ancestor() {
    use std::os::unix::fs::symlink;

    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Access repository through a symlinked ancestor directory.
    let link_root = temp.path().join("symlink-root");
    symlink(&repo, &link_root).expect("create symlink to repo");

    let spaced_dir = temp.path().join("wt with spaces");
    let created = vcs
        .create_workspace(
            &link_root,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: spaced_dir.clone(),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/spaced-path".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree with spaces via symlinked repo root");
    assert_eq!(created.path, fs::canonicalize(&spaced_dir).unwrap());

    let err = vcs
        .create_workspace(
            &link_root,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-dup"),
                branch: WorktreeBranch::ExistingBranch {
                    branch_name: "feat/spaced-path".to_owned(),
                    base_ref: None,
                },
            },
        )
        .await
        .expect_err("duplicate branch must fail with exact conflict_path");
    match err {
        VcsError::BranchInUse {
            branch,
            conflict_path,
        } => {
            assert_eq!(branch, "feat/spaced-path");
            assert_eq!(conflict_path, created.path);
        }
        other => panic!("expected BranchInUse, got {other:?}"),
    }

    vcs.remove_workspace(&link_root, &created.path, RemoveMode::Safe)
        .await
        .expect("remove spaced worktree cleanly");
    assert!(!created.path.exists());
}

#[tokio::test]
async fn resolves_relative_repo_root_and_relative_target_without_double_prefix() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    let cwd = std::env::current_dir().expect("read process cwd");
    let rel_repo = make_relative_path(&cwd, &repo);
    assert!(rel_repo.is_relative());

    let created = vcs
        .create_workspace(
            &rel_repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: PathBuf::from("../rel-wt"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/relative".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree via relative repo_root and relative target_dir");

    let expected_path = fs::canonicalize(temp.path().join("rel-wt")).unwrap();
    assert_eq!(created.path, expected_path);
    assert!(expected_path.exists());

    vcs.remove_workspace(&rel_repo, Path::new("../rel-wt"), RemoveMode::Safe)
        .await
        .expect("remove worktree via relative paths");
    assert!(!expected_path.exists());
}

#[tokio::test]
async fn missing_locked_worktree_fails_safe_and_frees_branch_on_force() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    let wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-missing-locked"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/lock-gone".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree");
    git_cmd(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "keep registration",
            wt.path.to_str().unwrap(),
        ],
    );
    fs::remove_dir_all(&wt.path).expect("delete locked worktree dir externally");

    // Safe removal must respect the lock and NOT silently succeed via `worktree prune`.
    let err = vcs
        .remove_workspace(&repo, &wt.path, RemoveMode::Safe)
        .await
        .expect_err("safe removal of missing locked worktree must fail");
    assert!(matches!(err, VcsError::CommandFailed { .. }));

    // Force removal must clear the locked missing registration and free the branch.
    vcs.remove_workspace(&repo, &wt.path, RemoveMode::Force)
        .await
        .expect("force removal of missing locked worktree must succeed");
    assert_eq!(vcs.list_worktrees(&repo).await.unwrap().len(), 1);

    let reattached = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-reattach-lock-gone"),
                branch: WorktreeBranch::ExistingBranch {
                    branch_name: "feat/lock-gone".to_owned(),
                    base_ref: None,
                },
            },
        )
        .await
        .expect("freed branch must reattach cleanly");
    assert_eq!(reattached.branch_or_change, "feat/lock-gone");
}

#[tokio::test]
async fn preserves_custom_default_base_before_switch_and_resolves_contextual_head() {
    let (temp, repo) = init_temp_repo("trunk");
    let vcs = GitVcs::new();

    // Tag `trunk` at the initial commit, then advance branch `trunk` so branch != tag.
    git_cmd(&repo, &["tag", "trunk"]);
    fs::write(repo.join("trunk.txt"), "branch tip\n").expect("write trunk file");
    git_cmd(&repo, &["add", "trunk.txt"]);
    git_cmd(&repo, &["commit", "-m", "feat: advance trunk branch"]);
    let trunk_branch_oid = git_cmd(&repo, &["rev-parse", "refs/heads/trunk"]);

    git_cmd(&repo, &["branch", "feat/in-place", "refs/heads/trunk"]);

    // 1. Default detection reads full symbolic ref so it returns `"trunk"`, not `"heads/trunk"`.
    assert_eq!(vcs.detect_default_base_ref(&repo).await.unwrap(), "trunk");

    // 2. Creating a new branch off `"trunk"` qualifies `refs/heads/trunk` for Git (not tag `trunk`)
    // while recording the readable branch name `"trunk"`.
    let from_trunk = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-from-trunk"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/from-trunk".to_owned(),
                    base_ref: "trunk".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree from branch sharing name with tag");
    assert_eq!(from_trunk.base_ref, "trunk");
    assert_eq!(from_trunk.head_commit, trunk_branch_oid);

    // 3. Passing contextual `"HEAD"` resolves to its concrete commit OID rather than literal `"HEAD"`.
    let from_head = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-from-head"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/from-head".to_owned(),
                    base_ref: "HEAD".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree from contextual HEAD");
    assert_eq!(from_head.base_ref, trunk_branch_oid);
    assert_eq!(from_head.head_commit, trunk_branch_oid);

    // 4. In-place switch on custom-default `trunk` samples `"trunk"` BEFORE switching.
    let switched = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::ExistingBranch {
                branch_name: "feat/in-place".to_owned(),
                base_ref: None,
            },
        )
        .await
        .expect("switch in-place on custom trunk repo");
    assert_eq!(switched.branch_or_change, "feat/in-place");
    assert_eq!(switched.base_ref, "trunk");
}

#[tokio::test]
async fn submodule_dirty_detection_overrides_ignore_all_and_clean_submodule_requires_force() {
    let (temp, repo) = init_temp_repo("main");
    let (_sub_temp, sub_repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    git_cmd(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub_repo.to_str().unwrap(),
            "deps/sub",
        ],
    );
    git_cmd(&repo, &["config", "submodule.deps/sub.ignore", "all"]);
    git_cmd(&repo, &["commit", "-m", "chore: add submodule"]);

    let wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: temp.path().join("wt-sub"),
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/sub".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .expect("create worktree with submodule");
    git_cmd(
        &wt.path,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
        ],
    );

    // Clean initialized submodule reports 0 dirty files; Git rejects Safe removal directly.
    assert_eq!(vcs.inspect_dirty(&wt.path).await.unwrap().dirty_files, 0);
    let err_clean_sub = vcs
        .remove_workspace(&repo, &wt.path, RemoveMode::Safe)
        .await
        .expect_err("safe remove of worktree with initialized submodule must fail");
    assert!(matches!(err_clean_sub, VcsError::CommandFailed { .. }));
    assert!(wt.path.exists());

    // Modifying a file inside the ignored submodule must still surface as dirty_files == 1.
    fs::write(wt.path.join("deps/sub/README.md"), "# dirty submodule\n").expect("dirty submodule");
    let dirty = vcs.inspect_dirty(&wt.path).await.unwrap();
    assert_eq!(dirty.dirty_files, 1);
    let err_dirty_sub = vcs
        .remove_workspace(&repo, &wt.path, RemoveMode::Safe)
        .await
        .expect_err("safe remove of dirty submodule worktree must return DirtyWorkspace");
    assert!(matches!(
        err_dirty_sub,
        VcsError::DirtyWorkspace { dirty_files: 1, .. }
    ));

    // Force removal cleans up the submodule worktree completely.
    vcs.remove_workspace(&repo, &wt.path, RemoveMode::Force)
        .await
        .expect("force remove submodule worktree must succeed");
    assert!(!wt.path.exists());
}

#[tokio::test]
async fn staged_delete_plus_recreated_untracked_file_counts_once() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    git_cmd(&repo, &["rm", "README.md"]);
    fs::write(repo.join("README.md"), "# recreated\n").expect("recreate README.md");

    let status = vcs.inspect_dirty(&repo).await.unwrap();
    assert_eq!(status.dirty_files, 1);
    assert_eq!(status.paths, vec!["README.md"]);
}

#[cfg(unix)]
#[tokio::test]
async fn enforces_timeout_and_handles_unborn_and_remote_only_default_ref() {
    use std::os::unix::fs::PermissionsExt as _;

    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // 1. Timeout enforcement via custom binary wrapper.
    let slow_git = temp.path().join("slow-git.sh");
    fs::write(&slow_git, "#!/bin/sh\nsleep 2\n").expect("write slow script");
    fs::set_permissions(&slow_git, fs::Permissions::from_mode(0o755)).expect("chmod script");
    let timed_vcs = GitVcs::with_git_binary(&slow_git).with_timeout(Duration::from_millis(80));
    let err = timed_vcs
        .list_worktrees(&repo)
        .await
        .expect_err("slow git binary must time out");
    assert!(matches!(err, VcsError::CommandTimedOut { .. }));

    // 2. Unborn repo: `list_worktrees` reports `head_commit() == None` and default base is `"main"`.
    let unborn = temp.path().join("unborn");
    fs::create_dir_all(&unborn).expect("create unborn dir");
    git_cmd(&unborn, &["init"]);
    git_cmd(&unborn, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let unborn_wts = vcs.list_worktrees(&unborn).await.unwrap();
    assert_eq!(unborn_wts.len(), 1);
    assert_eq!(unborn_wts[0].branch(), Some("main"));
    assert_eq!(unborn_wts[0].head_commit(), None);
    assert_eq!(vcs.detect_default_base_ref(&unborn).await.unwrap(), "main");

    // 3. Cloned repo where local default branch was deleted -> falls back to `"origin/develop"`.
    let (up_temp, upstream) = init_temp_repo("develop");
    let clone_dir = up_temp.path().join("clone-remote-only");
    let clone_output = Command::new("git")
        .args([
            "clone",
            upstream.to_str().unwrap(),
            clone_dir.to_str().unwrap(),
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("clone upstream");
    assert!(clone_output.status.success());
    git_cmd(&clone_dir, &["checkout", "-b", "feat/only-local"]);
    git_cmd(&clone_dir, &["branch", "-D", "develop"]);
    assert_eq!(
        vcs.detect_default_base_ref(&clone_dir).await.unwrap(),
        "origin/develop"
    );
}

/// Recursively collects every relative file path inside `root` for read-only invariance checks.
fn collect_dir_entries(root: &Path) -> Vec<PathBuf> {
    fn walk(base: &Path, cur: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else if let Ok(rel) = path.strip_prefix(base) {
                out.push(rel.to_path_buf());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[tokio::test]
async fn diff_working_tree_and_against_base_use_merge_base_and_stay_read_only() {
    let (temp, repo) = init_temp_repo("main");
    let vcs: Arc<dyn WorkspaceVcs> = Arc::new(GitVcs::new());

    // Create feature worktree off `main`.
    let wt_dir = temp.path().join("wt-review");
    let wt = vcs
        .create_workspace(
            &repo,
            WorkspaceCreateSpec::NewWorktree {
                target_dir: wt_dir,
                branch: WorktreeBranch::NewBranch {
                    branch_name: "feat/review".to_owned(),
                    base_ref: "main".to_owned(),
                },
            },
        )
        .await
        .unwrap();

    // Commit one feature file on `feat/review`.
    fs::write(
        wt.path.join("feature.rs"),
        "pub fn one() -> u32 {\n    1\n}\n",
    )
    .unwrap();
    git_cmd(&wt.path, &["add", "feature.rs"]);
    git_cmd(&wt.path, &["commit", "-m", "feat: add feature.rs"]);

    // Advance `main` independently so `main` is ahead of `merge-base(main, feat/review)`.
    fs::write(repo.join("teammate.rs"), "pub fn teammate() {}\n").unwrap();
    git_cmd(&repo, &["add", "teammate.rs"]);
    git_cmd(&repo, &["commit", "-m", "feat: teammate commit on main"]);

    // Add live uncommitted edit, untracked file, and gitignored file inside `feat/review`.
    fs::write(wt.path.join(".gitignore"), "ignored.log\n").unwrap();
    git_cmd(&wt.path, &["add", ".gitignore"]);
    fs::write(
        wt.path.join("feature.rs"),
        "pub fn one() -> u32 {\n    2\n}\n",
    )
    .unwrap();
    fs::write(wt.path.join("notes.md"), "line one\nline two\n").unwrap();
    fs::write(wt.path.join("ignored.log"), "secret build output\n").unwrap();

    // Capture `.git/objects` and index state to prove `diff()` is 100% read-only.
    let objects_dir = repo.join(".git").join("objects");
    let objects_before = collect_dir_entries(&objects_dir);
    let wt_index_path = PathBuf::from(git_cmd(&wt.path, &["rev-parse", "--git-path", "index"]));
    let wt_index_before = fs::read(&wt_index_path).unwrap();

    // 1. WorkingTree: only staged (.gitignore), unstaged edit on feature.rs, and untracked notes.md.
    let wt_diff = vcs
        .diff(&wt.path, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert!(!wt_diff.is_truncated);
    let wt_paths: Vec<&str> = wt_diff
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(wt_paths, vec![".gitignore", "feature.rs", "notes.md"]);

    let wt_feature = wt_diff
        .files
        .iter()
        .find(|f| f.display_path() == "feature.rs")
        .unwrap();
    assert_eq!(wt_feature.status, DiffFileStatus::Modified);
    assert_eq!(wt_feature.additions, 1);
    assert_eq!(wt_feature.deletions, 1);
    assert_eq!(wt_feature.hunks.len(), 1);
    assert_eq!(
        wt_feature.hunks[0].hunk_fingerprint,
        compute_hunk_fingerprint(&wt_feature.hunks[0].lines)
    );

    let wt_notes = wt_diff
        .files
        .iter()
        .find(|f| f.display_path() == "notes.md")
        .unwrap();
    assert_eq!(wt_notes.status, DiffFileStatus::Added);
    assert_eq!(wt_notes.old_path, None);
    assert_eq!(wt_notes.new_path.as_deref(), Some("notes.md"));
    assert_eq!(wt_notes.additions, 2);
    assert_eq!(wt_notes.deletions, 0);
    assert_eq!(wt_notes.hunks.len(), 1);
    assert_eq!(wt_notes.hunks[0].new_start, 1);
    assert_eq!(wt_notes.hunks[0].new_count, 2);

    // 2. AgainstBase: includes committed + live feature.rs (3 lines added total) + .gitignore +
    // notes.md, and MUST NOT include `teammate.rs` from `main` thanks to merge-base.
    let base_diff = vcs
        .diff(
            &wt.path,
            VcsDiffScope::AgainstBase {
                base_ref: "main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    let base_paths: Vec<&str> = base_diff
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(base_paths, vec![".gitignore", "feature.rs", "notes.md"]);
    assert!(
        !base_paths.contains(&"teammate.rs"),
        "merge-base diff must exclude unrelated commits added on main after branching"
    );
    let base_feature = base_diff
        .files
        .iter()
        .find(|f| f.display_path() == "feature.rs")
        .unwrap();
    assert_eq!(base_feature.status, DiffFileStatus::Added);
    assert_eq!(base_feature.additions, 3);
    assert_eq!(base_feature.deletions, 0);

    // Prove zero objects written and real index untouched.
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);
    assert_eq!(fs::read(&wt_index_path).unwrap(), wt_index_before);
}

#[tokio::test]
async fn diff_hunk_fingerprint_stays_stable_when_external_edits_shift_line_numbers() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    let mut original_lines: Vec<String> = (1..=30).map(|i| format!("line_{i:02}")).collect();
    fs::write(
        repo.join("shift.txt"),
        format!("{}\n", original_lines.join("\n")),
    )
    .unwrap();
    git_cmd(&repo, &["add", "shift.txt"]);
    git_cmd(&repo, &["commit", "-m", "add shift.txt"]);

    // Modify line 20.
    original_lines[19] = "line_20_changed".to_owned();
    fs::write(
        repo.join("shift.txt"),
        format!("{}\n", original_lines.join("\n")),
    )
    .unwrap();

    let diff1 = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert_eq!(diff1.files.len(), 1);
    assert_eq!(diff1.files[0].hunks.len(), 1);
    let fp_before = diff1.files[0].hunks[0].hunk_fingerprint.clone();
    let new_start_before = diff1.files[0].hunks[0].new_start;

    // Insert 10 new lines at the top of the file (outside line 20's 3-line context).
    let mut shifted = (1..=10)
        .map(|i| format!("header_{i:02}"))
        .collect::<Vec<_>>();
    shifted.extend(original_lines);
    fs::write(repo.join("shift.txt"), format!("{}\n", shifted.join("\n"))).unwrap();

    let diff2 = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert_eq!(diff2.files.len(), 1);
    assert_eq!(diff2.files[0].hunks.len(), 2);
    let shifted_hunk = &diff2.files[0].hunks[1];
    assert_eq!(shifted_hunk.new_start, new_start_before + 10);
    assert_eq!(
        shifted_hunk.hunk_fingerprint, fp_before,
        "hunk_fingerprint must stay identical when external edits only shift line numbers"
    );
}

#[tokio::test]
async fn diff_handles_renames_deletes_binaries_oversized_untracked_spaces_and_non_utf8() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Seed repository with several files to rename, delete, and modify.
    let multi_line = "alpha\nbeta\ngamma\ndelta\nepsilon\n";
    fs::write(repo.join("old name.rs"), multi_line).unwrap();
    fs::write(repo.join("to_delete.txt"), "gone1\ngone2\n").unwrap();
    fs::write(repo.join("tracked.bin"), [0u8, 1, 2, 3, 4]).unwrap();
    fs::write(repo.join("latin1.txt"), b"hello \xff world\n").unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(&repo, &["commit", "-m", "seed fixtures"]);

    // 1. Rename with edit.
    git_cmd(&repo, &["mv", "old name.rs", "new name.rs"]);
    fs::write(repo.join("new name.rs"), format!("{multi_line}zeta\n")).unwrap();

    // 2. Delete file.
    fs::remove_file(repo.join("to_delete.txt")).unwrap();

    // 3. Modify tracked binary file + add untracked binary file.
    fs::write(repo.join("tracked.bin"), [0u8, 9, 8, 7, 6]).unwrap();
    fs::write(
        repo.join("untracked.bin"),
        [0x89, b'P', b'N', b'G', 0x00, 0x01],
    )
    .unwrap();

    // 4. Modify non-UTF-8 text file.
    fs::write(repo.join("latin1.txt"), b"hello \xfe world\n").unwrap();

    // 5. Add oversized untracked text file (> MAX_FILE_DIFF_BYTES) to verify O(1) truncation.
    let huge_text = vec![b'a'; MAX_FILE_DIFF_BYTES + 1024];
    fs::write(repo.join("huge_generated.txt"), huge_text).unwrap();

    // 6. Add untracked symlink (including a broken target so we prove we never follow it).
    #[cfg(unix)]
    std::os::unix::fs::symlink("nonexistent/target.rs", repo.join("link.rs")).unwrap();

    let diff = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert!(diff.is_truncated);

    let renamed = diff
        .files
        .iter()
        .find(|f| f.display_path() == "new name.rs")
        .unwrap();
    assert_eq!(renamed.status, DiffFileStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("old name.rs"));
    assert_eq!(renamed.new_path.as_deref(), Some("new name.rs"));
    assert_eq!(renamed.additions, 1);
    assert_eq!(renamed.deletions, 0);

    let deleted = diff
        .files
        .iter()
        .find(|f| f.display_path() == "to_delete.txt")
        .unwrap();
    assert_eq!(deleted.status, DiffFileStatus::Deleted);
    assert_eq!(deleted.old_path.as_deref(), Some("to_delete.txt"));
    assert_eq!(deleted.new_path, None);
    assert_eq!(deleted.deletions, 2);
    assert_eq!(deleted.hunks[0].lines[0].kind, DiffLineKind::Deleted);
    assert_eq!(deleted.hunks[0].lines[0].old_line, Some(1));
    assert_eq!(deleted.hunks[0].lines[0].new_line, None);

    let tracked_bin = diff
        .files
        .iter()
        .find(|f| f.display_path() == "tracked.bin")
        .unwrap();
    assert!(tracked_bin.is_binary);
    assert!(tracked_bin.hunks.is_empty());

    let untracked_bin = diff
        .files
        .iter()
        .find(|f| f.display_path() == "untracked.bin")
        .unwrap();
    assert_eq!(untracked_bin.status, DiffFileStatus::Added);
    assert!(untracked_bin.is_binary);
    assert!(!untracked_bin.is_truncated);
    assert!(untracked_bin.hunks.is_empty());

    let latin1 = diff
        .files
        .iter()
        .find(|f| f.display_path() == "latin1.txt")
        .unwrap();
    assert_eq!(latin1.hunks[0].lines[0].content, "hello \u{fffd} world");
    assert_eq!(latin1.hunks[0].lines[1].content, "hello \u{fffd} world");

    let huge = diff
        .files
        .iter()
        .find(|f| f.display_path() == "huge_generated.txt")
        .unwrap();
    assert_eq!(huge.status, DiffFileStatus::Added);
    assert!(!huge.is_binary);
    assert!(huge.is_truncated);
    assert!(huge.hunks.is_empty());

    #[cfg(unix)]
    {
        let link = diff
            .files
            .iter()
            .find(|f| f.display_path() == "link.rs")
            .unwrap();
        assert_eq!(link.status, DiffFileStatus::Added);
        assert_eq!(link.additions, 1);
        assert_eq!(link.hunks[0].lines[0].content, "nonexistent/target.rs");
    }
}

#[tokio::test]
async fn diff_and_snapshot_facts_handle_unborn_orphan_detached_and_errors() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // 1. Unborn repo: both WorkingTree and AgainstBase("main") diff against empty tree.
    let unborn = temp.path().join("unborn-diff");
    fs::create_dir_all(&unborn).unwrap();
    git_cmd(&unborn, &["init"]);
    git_cmd(&unborn, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    fs::write(unborn.join("staged.rs"), "pub fn staged() {}\n").unwrap();
    git_cmd(&unborn, &["add", "staged.rs"]);
    fs::write(unborn.join("untracked.rs"), "pub fn fresh() {}\n").unwrap();

    let unborn_wt = vcs
        .diff(&unborn, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let unborn_paths: Vec<&str> = unborn_wt
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(unborn_paths, vec!["staged.rs", "untracked.rs"]);

    let unborn_base = vcs
        .diff(
            &unborn,
            VcsDiffScope::AgainstBase {
                base_ref: "main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    assert_eq!(unborn_base.files.len(), 2);

    let unborn_qualified_base = vcs
        .diff(
            &unborn,
            VcsDiffScope::AgainstBase {
                base_ref: "refs/heads/main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    assert_eq!(unborn_qualified_base.files.len(), 2);

    let unborn_facts = vcs.snapshot_facts(&unborn, "main").await.unwrap();
    assert_eq!(
        unborn_facts.head,
        VcsHeadRef::Branch {
            name: "main".to_owned(),
            commit: None,
        }
    );
    assert_eq!(unborn_facts.dirty_files, 2);
    assert_eq!(
        unborn_facts.modified_files,
        vec!["staged.rs", "untracked.rs"]
    );
    assert_eq!(unborn_facts.diff_stat, "2 files changed, 2 insertions(+)");

    let missing_ref = vcs
        .diff(
            &unborn,
            VcsDiffScope::AgainstBase {
                base_ref: "nonexistent".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap_err();
    assert!(matches!(missing_ref, VcsError::RefNotFound { .. }));

    // 2. Orphan branch (no common ancestor with `main`): AgainstBase falls back to direct diff.
    git_cmd(&repo, &["checkout", "--orphan", "orphan-branch"]);
    git_cmd(&repo, &["rm", "-rf", "."]);
    fs::write(repo.join("orphan.txt"), "independent history\n").unwrap();
    git_cmd(&repo, &["add", "orphan.txt"]);
    git_cmd(&repo, &["commit", "-m", "orphan root"]);

    let orphan_diff = vcs
        .diff(
            &repo,
            VcsDiffScope::AgainstBase {
                base_ref: "main".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap();
    let orphan_paths: Vec<&str> = orphan_diff
        .files
        .iter()
        .map(harn_vcs::FileDiff::display_path)
        .collect();
    assert_eq!(orphan_paths, vec!["README.md", "orphan.txt"]);

    // 3. Detached HEAD snapshot_facts reports `VcsHeadRef::Detached`.
    let orphan_head = git_cmd(&repo, &["rev-parse", "HEAD"]);
    git_cmd(&repo, &["checkout", "--detach", "HEAD"]);
    fs::write(repo.join("extra.txt"), "uncommitted\n").unwrap();
    let detached_facts = vcs.snapshot_facts(&repo, "main").await.unwrap();
    assert_eq!(
        detached_facts.head,
        VcsHeadRef::Detached {
            commit: orphan_head,
        }
    );
    assert_eq!(detached_facts.base_ref, "main");
    assert_eq!(detached_facts.dirty_files, 1);
    assert_eq!(
        detached_facts.modified_files,
        vec!["README.md", "extra.txt", "orphan.txt"]
    );
    assert_eq!(
        detached_facts.diff_stat,
        "3 files changed, 2 insertions(+), 1 deletion(-)"
    );

    // 4. Invalid ref syntax and non-repository paths fail with structured errors.
    let bad_flag = vcs
        .diff(
            &repo,
            VcsDiffScope::AgainstBase {
                base_ref: "--evil".to_owned(),
            },
            DiffDetail::Full,
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_flag, VcsError::InvalidInput { .. }));

    let plain_dir = temp.path().join("not-a-repo");
    fs::create_dir_all(&plain_dir).unwrap();
    assert!(matches!(
        vcs.diff(&plain_dir, VcsDiffScope::WorkingTree, DiffDetail::Full)
            .await,
        Err(VcsError::NotARepository { .. })
    ));
    assert!(matches!(
        vcs.snapshot_facts(&plain_dir, "main").await,
        Err(VcsError::NotARepository { .. })
    ));
}

#[tokio::test]
async fn read_queries_never_mutate_index_on_stat_change_and_ignore_textconv() {
    use std::time::SystemTime;

    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Configure a `textconv` driver with `cachetextconv = true` to verify `--no-textconv`
    // prevents synthetic converted lines and avoids writing textconv note objects.
    fs::write(repo.join(".gitattributes"), "*.conv diff=faketext\n").unwrap();
    fs::write(repo.join("sample.conv"), "raw_v1\n").unwrap();
    git_cmd(&repo, &["add", ".gitattributes", "sample.conv"]);
    git_cmd(&repo, &["commit", "-m", "add textconv fixture"]);
    git_cmd(
        &repo,
        &["config", "diff.faketext.textconv", "printf 'CONVERTED\\n'"],
    );
    git_cmd(&repo, &["config", "diff.faketext.cachetextconv", "true"]);

    // 1. Touch `README.md` (mtime-only change with identical bytes) and confirm `inspect_dirty`,
    // `diff`, and `snapshot_facts` leave `.git/index` and `.git/objects` bit-for-bit untouched.
    let index_path = repo.join(".git").join("index");
    let objects_dir = repo.join(".git").join("objects");
    let index_before = fs::read(&index_path).unwrap();
    let objects_before = collect_dir_entries(&objects_dir);

    let future = SystemTime::now() + Duration::from_secs(120);
    fs::File::options()
        .write(true)
        .open(repo.join("README.md"))
        .unwrap()
        .set_modified(future)
        .unwrap();

    assert!(!vcs.inspect_dirty(&repo).await.unwrap().is_dirty());
    assert!(
        vcs.diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
            .await
            .unwrap()
            .files
            .is_empty()
    );
    assert_eq!(
        vcs.snapshot_facts(&repo, "main").await.unwrap().dirty_files,
        0
    );

    assert_eq!(
        fs::read(&index_path).unwrap(),
        index_before,
        "read-only VCS queries must not refresh or rewrite .git/index on stat-only changes"
    );
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);

    // 2. Edit `sample.conv` and confirm raw lines are diffed (never `CONVERTED`) with zero new objects.
    fs::write(repo.join("sample.conv"), "raw_v2\n").unwrap();
    let conv_diff = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    assert_eq!(conv_diff.files.len(), 1);
    assert_eq!(conv_diff.files[0].hunks[0].lines[0].content, "raw_v1");
    assert_eq!(conv_diff.files[0].hunks[0].lines[1].content, "raw_v2");

    let conv_facts = vcs.snapshot_facts(&repo, "main").await.unwrap();
    assert_eq!(conv_facts.modified_files, vec!["sample.conv"]);
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);
    assert_eq!(fs::read(&index_path).unwrap(), index_before);
}

#[tokio::test]
async fn diff_and_snapshot_facts_handle_staged_delete_recreate_and_special_paths() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // 1. Staged delete + recreated untracked file at the same path.
    git_cmd(&repo, &["rm", "-q", "README.md"]);
    fs::write(repo.join("README.md"), "# fresh\nsecond line\n").unwrap();

    // 2. Real C-quoted filename (tab + quote) and multiline symlink target on Unix.
    #[cfg(unix)]
    {
        fs::write(repo.join("tab\tquote\".txt"), "initial\n").unwrap();
        git_cmd(&repo, &["add", "tab\tquote\".txt"]);
        fs::write(repo.join("tab\tquote\".txt"), "edited\n").unwrap();
        std::os::unix::fs::symlink("line1\nline2", repo.join("multi_link")).unwrap();
    }

    let diff = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let readme_entries: Vec<DiffFileStatus> = diff
        .files
        .iter()
        .filter(|f| f.display_path() == "README.md")
        .map(|f| f.status)
        .collect();
    assert_eq!(
        readme_entries,
        vec![DiffFileStatus::Deleted, DiffFileStatus::Added],
        "staged deletion plus untracked recreation must surface both removed and recreated contents"
    );

    let facts = vcs.snapshot_facts(&repo, "main").await.unwrap();
    assert_eq!(
        facts
            .modified_files
            .iter()
            .filter(|p| p.as_str() == "README.md")
            .count(),
        1,
        "snapshot_facts must deduplicate README.md in modified_files"
    );

    #[cfg(unix)]
    {
        let quoted = diff
            .files
            .iter()
            .find(|f| f.display_path() == "tab\tquote\".txt")
            .expect("C-quoted path must decode accurately");
        assert_eq!(quoted.status, DiffFileStatus::Added);
        assert_eq!(quoted.hunks[0].lines[0].content, "edited");

        let link = diff
            .files
            .iter()
            .find(|f| f.display_path() == "multi_link")
            .expect("multiline symlink must synthesize cleanly");
        assert_eq!(link.additions, 2);
        assert_eq!(link.hunks[0].lines.len(), 2);
        assert_eq!(link.hunks[0].lines[0].content, "line1");
        assert_eq!(link.hunks[0].lines[1].content, "line2");
    }
}

#[tokio::test]
async fn diff_summary_matches_full_metadata_with_empty_hunks_and_preserves_readonly_and_errors() {
    let (temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Seed tracked files covering modify, rename, delete, staged-delete+recreate, and binary.
    let multi = "a\nb\nc\nd\ne\n";
    fs::write(repo.join("mod.rs"), "old1\nold2\n").unwrap();
    fs::write(repo.join("old name.rs"), multi).unwrap();
    fs::write(repo.join("gone.txt"), "x\ny\n").unwrap();
    fs::write(repo.join("reborn.txt"), "prior\n").unwrap();
    fs::write(repo.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(&repo, &["commit", "-m", "seed"]);

    fs::write(repo.join("mod.rs"), "new1\nold2\nnew3\n").unwrap();
    git_cmd(&repo, &["mv", "old name.rs", "new name.rs"]);
    fs::write(repo.join("new name.rs"), format!("{multi}f\n")).unwrap();
    fs::remove_file(repo.join("gone.txt")).unwrap();
    git_cmd(&repo, &["rm", "-q", "reborn.txt"]);
    fs::write(repo.join("reborn.txt"), "reborn1\nreborn2\n").unwrap();
    fs::write(repo.join("blob.bin"), [0u8, 9, 8, 7, 6]).unwrap();

    // Add >16 untracked files (plus binary and oversized) to exercise chunked concurrent scans.
    let untracked_dir = repo.join("extra");
    fs::create_dir_all(&untracked_dir).unwrap();
    for i in 0..20 {
        fs::write(
            untracked_dir.join(format!("u_{i:02}.txt")),
            format!("line1\nline2\nfile {i}\n"),
        )
        .unwrap();
    }
    fs::write(
        untracked_dir.join("untracked.bin"),
        [0x89, b'P', 0x00, 0x01],
    )
    .unwrap();
    fs::write(
        untracked_dir.join("oversized.txt"),
        vec![b'z'; MAX_FILE_DIFF_BYTES + 256],
    )
    .unwrap();

    let index_path = repo.join(".git").join("index");
    let objects_dir = repo.join(".git").join("objects");
    let index_before = fs::read(&index_path).unwrap();
    let objects_before = collect_dir_entries(&objects_dir);

    let full = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let summary = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
        .await
        .unwrap();

    assert_eq!(summary.total_additions, full.total_additions);
    assert_eq!(summary.total_deletions, full.total_deletions);
    assert_eq!(summary.is_truncated, full.is_truncated);
    assert_eq!(summary.files.len(), full.files.len());

    for (sum_f, full_f) in summary.files.iter().zip(full.files.iter()) {
        assert_eq!(sum_f.status, full_f.status);
        assert_eq!(sum_f.old_path, full_f.old_path);
        assert_eq!(sum_f.new_path, full_f.new_path);
        assert_eq!(sum_f.additions, full_f.additions);
        assert_eq!(sum_f.deletions, full_f.deletions);
        assert_eq!(sum_f.is_binary, full_f.is_binary);
        assert_eq!(sum_f.is_truncated, full_f.is_truncated);
        assert!(
            sum_f.hunks.is_empty(),
            "DiffDetail::Summary must never populate hunks for {}",
            sum_f.display_path()
        );
    }

    // Calling diff from a subdirectory resolves to the exact same toplevel summary.
    let subdir_summary = vcs
        .diff(
            &untracked_dir,
            VcsDiffScope::WorkingTree,
            DiffDetail::Summary,
        )
        .await
        .unwrap();
    assert_eq!(subdir_summary, summary);

    // Strictly read-only: index and objects untouched.
    assert_eq!(fs::read(&index_path).unwrap(), index_before);
    assert_eq!(collect_dir_entries(&objects_dir), objects_before);

    // Bare repository and plain directory errors remain cleanly distinguished under optimized toplevel lookup.
    let bare_repo = temp.path().join("bare.git");
    fs::create_dir_all(&bare_repo).unwrap();
    git_cmd(&bare_repo, &["init", "--bare"]);
    assert!(matches!(
        vcs.diff(&bare_repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
            .await,
        Err(VcsError::BareRepository { .. })
    ));

    let plain_dir = temp.path().join("plain-summary-dir");
    fs::create_dir_all(&plain_dir).unwrap();
    assert!(matches!(
        vcs.diff(&plain_dir, VcsDiffScope::WorkingTree, DiffDetail::Summary)
            .await,
        Err(VcsError::NotARepository { .. })
    ));
}

#[tokio::test]
async fn diff_summary_skips_mtime_only_preserves_chmod_and_matches_full_on_binary_to_symlink() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    fs::write(repo.join("untouched.txt"), "same content\n").unwrap();
    fs::write(
        repo.join("untouched.bin"),
        [0x89, b'P', b'N', b'G', 0x00, 0x02],
    )
    .unwrap();
    fs::write(repo.join("moved_old.bin"), [0x00, 0x01, 0x02, 0x03, 0x04]).unwrap();
    fs::write(repo.join("script.sh"), "#!/bin/sh\necho ok\n").unwrap();
    fs::write(repo.join("edited.txt"), "line1\n").unwrap();
    fs::write(repo.join("icon.png"), [0x89, b'P', b'N', b'G', 0x00, 0x01]).unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(&repo, &["commit", "-m", "seed"]);

    // 1. Touch mtime of both text and binary tracked files without changing content, rename a
    //    binary file with 100% similarity, chmod `script.sh`, and edit `edited.txt`.
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    for unchanged in ["untouched.txt", "untouched.bin"] {
        fs::File::options()
            .write(true)
            .open(repo.join(unchanged))
            .unwrap()
            .set_modified(future)
            .unwrap();
    }
    git_cmd(&repo, &["mv", "moved_old.bin", "moved_new.bin"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(repo.join("script.sh")).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(repo.join("script.sh"), perms).unwrap();
    }
    fs::write(repo.join("edited.txt"), "line1\nline2\n").unwrap();

    let full = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .unwrap();
    let summary = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
        .await
        .unwrap();

    assert_eq!(summary.files.len(), full.files.len());
    assert_eq!(summary.total_additions, full.total_additions);
    assert_eq!(summary.total_deletions, full.total_deletions);
    for (sum_f, full_f) in summary.files.iter().zip(full.files.iter()) {
        assert_eq!(sum_f.status, full_f.status);
        assert_eq!(sum_f.old_path, full_f.old_path);
        assert_eq!(sum_f.new_path, full_f.new_path);
        assert_eq!(sum_f.additions, full_f.additions);
        assert_eq!(sum_f.deletions, full_f.deletions);
        assert_eq!(sum_f.is_binary, full_f.is_binary);
        assert!(sum_f.hunks.is_empty());
    }
    assert!(
        !summary
            .files
            .iter()
            .any(|f| f.display_path() == "untouched.txt" || f.display_path() == "untouched.bin"),
        "mtime-only touched text and binary files must not appear as phantom changes in summary diff"
    );
    #[cfg(unix)]
    assert!(
        summary
            .files
            .iter()
            .any(|f| f.display_path() == "script.sh" && f.additions == 0 && f.deletions == 0),
        "chmod-only file must be preserved in summary diff"
    );

    // 2. Replace tracked binary `icon.png` with a symlink (`T` typechange): summary must fall back
    //    to full unified parsing (with empty hunks) so totals and entries match `DiffDetail::Full`.
    #[cfg(unix)]
    {
        fs::remove_file(repo.join("icon.png")).unwrap();
        std::os::unix::fs::symlink("icons/active.png", repo.join("icon.png")).unwrap();

        let full_tc = vcs
            .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
            .await
            .unwrap();
        let summary_tc = vcs
            .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
            .await
            .unwrap();

        assert_eq!(summary_tc.files.len(), full_tc.files.len());
        assert_eq!(summary_tc.total_additions, full_tc.total_additions);
        assert_eq!(summary_tc.total_deletions, full_tc.total_deletions);
        assert_eq!(summary_tc.is_truncated, full_tc.is_truncated);
        for (sum_f, full_f) in summary_tc.files.iter().zip(full_tc.files.iter()) {
            assert_eq!(sum_f.status, full_f.status);
            assert_eq!(sum_f.old_path, full_f.old_path);
            assert_eq!(sum_f.new_path, full_f.new_path);
            assert_eq!(sum_f.additions, full_f.additions);
            assert_eq!(sum_f.deletions, full_f.deletions);
            assert_eq!(sum_f.is_binary, full_f.is_binary);
            assert!(sum_f.hunks.is_empty());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn diff_caps_untracked_scan_batches_to_remaining_file_budget() {
    use std::os::unix::fs::PermissionsExt as _;

    // Restore permissions unconditionally on cleanup (even if assertions fail).
    struct RestorePerms(PathBuf);
    impl Drop for RestorePerms {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644));
        }
    }

    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();

    // Seed 999 normal untracked files + 1 normal file (#1000) + 1 unreadable file (#1001).
    let dir = repo.join("many");
    fs::create_dir_all(&dir).unwrap();
    for idx in 0..1_000usize {
        fs::write(dir.join(format!("a_{idx:04}.txt")), "x\n").unwrap();
    }
    let beyond_budget = dir.join("z_1000_unreadable.txt");
    fs::write(&beyond_budget, "secret\n").unwrap();
    fs::set_permissions(&beyond_budget, fs::Permissions::from_mode(0o000)).unwrap();

    let _restore = RestorePerms(beyond_budget.clone());

    // Only assert unreadable-file avoidance when the OS enforces mode 000 (non-root).
    let enforces_000 = fs::read(&beyond_budget).is_err();

    let summary = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Summary)
        .await
        .expect("summary diff must cap untracked scan batches to remaining file budget");
    assert_eq!(summary.files.len(), 1_000);
    assert!(summary.is_truncated);

    let full = vcs
        .diff(&repo, VcsDiffScope::WorkingTree, DiffDetail::Full)
        .await
        .expect("full diff must cap untracked scan batches to remaining file budget");
    assert_eq!(full.files.len(), 1_000);
    assert!(full.is_truncated);

    if enforces_000 {
        assert!(
            !summary
                .files
                .iter()
                .any(|f| f.display_path().ends_with("z_1000_unreadable.txt"))
        );
    }
}
