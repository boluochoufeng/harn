//! Resolves workspace metadata, build output and host-specific archive names.

use std::env;
use std::fs;
use std::path::PathBuf;

use crate::error::{PathContext, TaskError};
use crate::process::repo_root;

/// Reads the release version from the root manifest.
pub(crate) fn version() -> Result<String, TaskError> {
    let path = repo_root().join("Cargo.toml");
    let manifest = fs::read_to_string(&path).at(&path)?;
    parse_version(&manifest).map(str::to_owned)
}

fn parse_version(manifest: &str) -> Result<&str, TaskError> {
    let lines = manifest
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim());
    let version = lines
        .skip_while(|line| *line != "[workspace.package]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "version").then_some(value.trim())
        })
        .ok_or_else(|| {
            TaskError::Validation("missing [workspace.package] version in Cargo.toml".into())
        })?;
    let invalid = || {
        TaskError::Validation(format!(
            "expected MAJOR.MINOR.PATCH in Cargo.toml, found {version}"
        ))
    };
    let value = version
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| {
            version
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
        })
        .ok_or_else(invalid)?;
    let mut parts = value.split('.');
    if !(0..3).all(|_| {
        parts
            .next()
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    }) || parts.next().is_some()
    {
        return Err(invalid());
    }
    Ok(value)
}

/// Resolves relative Cargo target directories from the workspace root.
pub(crate) fn target_dir() -> PathBuf {
    repo_root().join(
        env::var_os("CARGO_TARGET_DIR")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "target".into()),
    )
}

/// Translates the Rust architecture to the spelling used by lipo.
pub(crate) fn macos_arch() -> Result<&'static str, TaskError> {
    match env::consts::ARCH {
        "aarch64" => Ok("arm64"),
        "x86_64" => Ok("x86_64"),
        arch => Err(TaskError::Validation(format!(
            "unsupported macOS architecture {arch}"
        ))),
    }
}

/// Selects the same archive for packaging and default verification.
pub(crate) fn archive_path(version: &str, arch: &str) -> PathBuf {
    let out = env::var_os("OUT_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("dist/macos"));
    out.join(format!("Harn-{version}-macos-{arch}.zip"))
}

#[cfg(test)]
mod tests {
    //! Exercises the supported workspace manifest syntax.
    use super::parse_version;

    #[test]
    fn reads_only_the_workspace_package() {
        let manifest = "[package]\nversion = \"1.0.0\"\n[workspace.package]\n  version= \"2.10.9\" # release\n[dependencies]";
        assert_eq!(parse_version(manifest).unwrap(), "2.10.9");
        assert!(parse_version("[package]\nversion=\"1.0.0\"").is_err());
        assert!(parse_version("[workspace.package]\n[other]\nversion=\"1.0.0\"").is_err());
    }

    #[test]
    fn requires_three_ascii_numeric_components() {
        for value in [
            "",
            "1",
            "1.0",
            "1..0",
            ".0.1",
            "1.2.",
            "1.2.3.4",
            "1.2.3-beta",
            "１.2.3",
            "1.2.+3",
        ] {
            assert!(
                parse_version(&format!("[workspace.package]\nversion = \"{value}\"")).is_err(),
                "{value}"
            );
        }
    }
}
