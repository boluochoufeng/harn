//! Isolated Git repository fixture helpers for daemon integration tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn git_in(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
    let output = cmd.output().expect("git command should spawn");
    assert!(
        output.status.success(),
        "git -C {} {:?} failed:\nstdout: {}\nstderr: {}",
        dir.display(),
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

pub(crate) fn init_git_repo_with_file(
    dir: &Path,
    default_branch: &str,
    file_name: &str,
    content: &str,
) -> PathBuf {
    fs::create_dir_all(dir).expect("repo dir should be created");
    git_in(dir, &["init", "-b", default_branch]);
    git_in(dir, &["config", "user.name", "Harn Test"]);
    git_in(dir, &["config", "user.email", "test@harn.invalid"]);
    git_in(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(dir.join(file_name), content).expect("initial fixture file should write");
    git_in(dir, &["add", file_name]);
    git_in(dir, &["commit", "-m", "initial commit"]);
    fs::canonicalize(dir).expect("repo dir should canonicalize")
}

pub(crate) fn init_git_repo(dir: &Path, default_branch: &str) -> PathBuf {
    init_git_repo_with_file(dir, default_branch, "README.md", "hello harn\n")
}

pub(crate) fn init_unborn_git_repo(dir: &Path, default_branch: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("unborn repo dir should be created");
    git_in(dir, &["init", "-b", default_branch]);
    git_in(dir, &["config", "user.name", "Harn Test"]);
    git_in(dir, &["config", "user.email", "test@harn.invalid"]);
    git_in(dir, &["config", "commit.gpgsign", "false"]);
    fs::canonicalize(dir).expect("unborn repo dir should canonicalize")
}
