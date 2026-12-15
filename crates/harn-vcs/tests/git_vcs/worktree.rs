//! Worktree lifecycle, ref resolution, dirty detection, submodule, and removal integration tests.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use harn_vcs::{
    ChildWorktreeSpec, GitVcs, RemoveMode, VcsError, VcsKind, WorkspaceCreateSpec, WorkspaceVcs,
    WorktreeBranch,
};

/// Runs an isolated `git` command in `dir`, immune to host global/system Git configuration.
use crate::common::{git_cmd, init_temp_repo};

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
async fn current_branch_tracks_symbolic_and_detached_head_from_within_the_worktree() {
    let (_temp, repo) = init_temp_repo("main");
    let vcs = GitVcs::new();
    git_cmd(&repo, &["checkout", "-b", "feature/review"]);
    let nested = repo.join("nested");
    fs::create_dir(&nested).unwrap();
    for dir in [&repo, &nested] {
        assert_eq!(
            vcs.current_branch(dir).await.unwrap().as_deref(),
            Some("feature/review"),
            "{dir:?}"
        );
    }

    git_cmd(&repo, &["checkout", "--detach"]);
    assert_eq!(vcs.current_branch(&repo).await.unwrap(), None);

    git_cmd(&repo, &["checkout", "--orphan", "develop"]);
    assert_eq!(
        vcs.current_branch(&repo).await.unwrap().as_deref(),
        Some("develop")
    );
}

#[tokio::test]
async fn current_branch_distinguishes_plain_directories_from_bare_repositories() {
    let temp = tempfile::tempdir().unwrap();
    let vcs = GitVcs::new();
    assert!(matches!(
        vcs.current_branch(temp.path()).await,
        Err(VcsError::NotARepository { .. })
    ));

    git_cmd(temp.path(), &["init", "--bare"]);
    assert!(matches!(
        vcs.current_branch(temp.path()).await,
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
