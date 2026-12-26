//! Drives local desktop development, CI checks and protocol binding generation.

use std::ffi::OsString;

use anyhow::Result;
use xshell::cmd;

use crate::isolation::{self, OfflineMode};
use crate::process::{cargo_bin, repo_root, repo_shell, run_status};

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

/// Builds the sibling daemon before launching the desktop with forwarded arguments.
pub(crate) fn desktop(profile: BuildProfile, extra_args: &[OsString]) -> Result<()> {
    let sh = repo_shell()?;
    let cargo = cargo_bin();
    let release = (profile == BuildProfile::Release).then_some("--release");
    run_status(cmd!(
        sh,
        "{cargo} build --locked {release...} -p harn-daemon --bin harnd"
    ))?;
    run_status(cmd!(
        sh,
        "{cargo} run {release...} -p harn-desktop --bin harn-desktop -- {extra_args...}"
    ))
}

/// Runs the selected verification commands in order, stopping at the first failure.
pub(crate) fn check(scope: CheckScope) -> Result<()> {
    let sh = repo_shell()?;
    if scope != CheckScope::WebOnly {
        let cargo = cargo_bin();
        run_status(cmd!(sh, "{cargo} fmt --check"))?;
        isolation::check(repo_root(), OfflineMode::Online)?;
        run_status(cmd!(
            sh,
            "{cargo} clippy --workspace --all-targets --locked -- -D warnings"
        ))?;
        run_status(cmd!(
            sh,
            "{cargo} clippy --release -p harn-desktop --locked -- -D warnings"
        ))?;
        run_status(
            cmd!(sh, "{cargo} doc --workspace --no-deps --locked")
                .env("RUSTDOCFLAGS", "-D warnings"),
        )?;
        run_status(cmd!(sh, "{cargo} test --workspace --locked"))?;
    }
    if scope != CheckScope::RustOnly {
        let _dir = sh.push_dir("apps/web");
        run_status(cmd!(sh, "npm run typecheck"))?;
        run_status(cmd!(sh, "npm test"))?;
        run_status(cmd!(sh, "npm run build"))?;
    }
    Ok(())
}

/// Regenerates TypeScript bindings through the protocol crate's export tests.
pub(crate) fn update_ts() -> Result<()> {
    let sh = repo_shell()?;
    let cargo = cargo_bin();
    run_status(cmd!(sh, "{cargo} test -p harn-protocol").env("HARN_UPDATE_TS", "1"))
}
