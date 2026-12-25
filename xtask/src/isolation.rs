//! Enforces the dependency boundary between headless crates and the desktop.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::error::TaskError;
use crate::process::{capture_stdout, cargo_bin};

/// Identifies the three packages that must build without graphics dependencies.
const HEADLESS_PACKAGES: [&str; 3] = ["harn-daemon", "harn-cli", "harn-client"];

/// Matches graphics, windowing and font crate families excluded by CI.
const FORBIDDEN_GUI_PREFIXES: &[&str] = &[
    "gpui",
    "wgpu",
    "wayland",
    "x11",
    "xcb",
    "xkbcommon",
    "yeslogic-fontconfig",
    "fontconfig",
    "freetype",
    "accesskit",
    "ashpd",
    "vulkan",
    "khronos",
    "metal",
    "cocoa",
    "core-graphics",
    "core-text",
    "objc2-app-kit",
    "objc2-metal",
    "objc2-core-graphics",
    "winit",
    "gtk",
    "egui",
];

/// Selects Cargo's network policy for dependency inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OfflineMode {
    /// Uses Cargo's default network policy.
    Online,
    /// Requires the local cache to contain the full tree.
    Offline,
    /// Prefers cached dependencies during bundle verification.
    OfflineThenOnline,
}

/// Checks both directions of the desktop and daemon dependency boundary.
pub(crate) fn check(root: &Path, mode: OfflineMode) -> Result<(), TaskError> {
    let headless = tree(root, &HEADLESS_PACKAGES, mode)?;
    let desktop = tree(root, &["harn-desktop"], mode)?;
    validate(&headless, &desktop)?;
    println!("Dependency isolation verified");
    Ok(())
}

fn tree(root: &Path, packages: &[&str], mode: OfflineMode) -> Result<String, TaskError> {
    let mut cmd = Command::new(cargo_bin());
    cmd.current_dir(root).args(["tree", "--locked"]);
    if mode != OfflineMode::Online {
        cmd.arg("--offline");
    }
    for package in packages {
        cmd.args(["-p", package]);
    }
    cmd.args(["--prefix", "none"]);
    match capture_stdout(&mut cmd) {
        Err(err @ TaskError::Command { .. }) if mode == OfflineMode::OfflineThenOnline => {
            eprintln!("{err}\nRetrying cargo tree online");
            tree(root, packages, OfflineMode::Online)
        }
        result => result,
    }
}

fn crate_names(tree: &str) -> BTreeSet<&str> {
    tree.lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect()
}

fn validate(headless: &str, desktop: &str) -> Result<(), TaskError> {
    let headless = crate_names(headless);
    let desktop = crate_names(desktop);
    if headless.is_empty() || desktop.is_empty() {
        return Err(TaskError::Validation("empty dependency tree".into()));
    }
    let offenders: Vec<_> = headless
        .into_iter()
        .filter(|name| {
            FORBIDDEN_GUI_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    if !offenders.is_empty() {
        return Err(TaskError::Validation(format!(
            "graphics dependencies in {}: {}",
            HEADLESS_PACKAGES.join(", "),
            offenders.join(", ")
        )));
    }
    if desktop.contains("harn-daemon") {
        return Err(TaskError::Validation(
            "harn-desktop must communicate with harn-daemon over RPC".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Checks dependency names independently of Cargo's host-specific tree.
    use super::{FORBIDDEN_GUI_PREFIXES, crate_names, validate};

    #[test]
    fn extracts_unique_first_tokens_and_rejects_empty_trees() {
        assert_eq!(
            crate_names(" b v1 (*)\n\na v2\n b v2 (path)\n")
                .into_iter()
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(validate(" \n", "desktop").is_err());
        assert!(validate("cli", "").is_err());
    }

    #[test]
    fn rejects_graphics_families_only_at_the_start_and_lists_all_matches() {
        for prefix in FORBIDDEN_GUI_PREFIXES {
            assert!(
                validate(&format!("{prefix}-sys v1"), "desktop").is_err(),
                "{prefix}"
            );
        }
        let error = validate("wgpu-core v1\ngpui v2\ngpui v2 (*)", "desktop").unwrap_err();
        assert!(error.to_string().contains("gpui, wgpu-core"));
        assert!(validate("not-gpui v1\nobjc2-foundation v1", "gpui v1").is_ok());
    }

    #[test]
    fn desktop_daemon_match_is_exact() {
        assert!(validate("harn-daemon", "harn-daemon v1 (*)").is_err());
        assert!(validate("harn-daemon", "harn-daemon-api v1").is_ok());
    }
}
