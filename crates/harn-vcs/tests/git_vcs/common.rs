//! Shared temporary Git repository helpers for `harn-vcs` integration tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

/// Runs an isolated `git` command in `dir`, immune to host global/system Git configuration.
pub(crate) fn git_cmd(dir: &Path, args: &[&str]) -> String {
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
pub(crate) fn init_temp_repo(initial_branch: &str) -> (TempDir, PathBuf) {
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
