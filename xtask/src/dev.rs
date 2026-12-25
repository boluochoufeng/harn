//! Drives local desktop development, CI checks and protocol binding generation.

use std::ffi::OsString;
use std::process::Command;

use crate::error::TaskError;
use crate::isolation::{self, OfflineMode};
use crate::process::{cargo_bin, repo_root, run_status};

/// Selects a common profile for both sibling binaries.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BuildProfile {
    /// Uses Cargo's development profile.
    Debug,
    /// Builds optimized binaries.
    Release,
}

/// Selects the project gates to run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CheckScope {
    /// Runs Rust checks followed by Web checks.
    All,
    /// Skips the npm commands.
    RustOnly,
    /// Skips the Rust toolchain commands.
    WebOnly,
}

fn cargo() -> Command {
    let mut cmd = Command::new(cargo_bin());
    cmd.current_dir(repo_root());
    cmd
}

/// Builds the sibling daemon before launching the desktop with forwarded arguments.
pub(crate) fn desktop(profile: BuildProfile, extra_args: &[OsString]) -> Result<(), TaskError> {
    let mut build = cargo();
    let mut run = cargo();
    build.args(["build", "--locked"]);
    run.arg("run");
    if profile == BuildProfile::Release {
        build.arg("--release");
        run.arg("--release");
    }
    run_status(build.args(["-p", "harn-daemon", "--bin", "harnd"]))?;
    run_status(
        run.args(["-p", "harn-desktop", "--bin", "harn-desktop", "--"])
            .args(extra_args),
    )
}

/// Runs the selected verification commands in order, stopping at the first failure.
pub(crate) fn check(scope: CheckScope) -> Result<(), TaskError> {
    if scope != CheckScope::WebOnly {
        run_status(cargo().args(["fmt", "--check"]))?;
        isolation::check(repo_root(), OfflineMode::Online)?;
        run_status(cargo().args([
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ]))?;
        run_status(cargo().args([
            "clippy",
            "--release",
            "-p",
            "harn-desktop",
            "--locked",
            "--",
            "-D",
            "warnings",
        ]))?;
        run_status(
            cargo()
                .args(["doc", "--workspace", "--no-deps", "--locked"])
                .env("RUSTDOCFLAGS", "-D warnings"),
        )?;
        run_status(cargo().args(["test", "--workspace", "--locked"]))?;
    }
    if scope != CheckScope::RustOnly {
        let web = repo_root().join("apps/web");
        for args in [&["run", "typecheck"][..], &["test"], &["run", "build"]] {
            run_status(Command::new("npm").current_dir(&web).args(args))?;
        }
    }
    Ok(())
}

/// Regenerates TypeScript bindings through the protocol crate's export tests.
pub(crate) fn update_ts() -> Result<(), TaskError> {
    run_status(
        cargo()
            .args(["test", "-p", "harn-protocol"])
            .env("HARN_UPDATE_TS", "1"),
    )
}
