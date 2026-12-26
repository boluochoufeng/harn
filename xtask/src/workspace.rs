//! Resolves workspace metadata, build output and host-specific archive names.

use std::env;
use std::path::PathBuf;

use anyhow::{Result, bail, ensure};

use crate::process::repo_root;

/// Uses the version inherited from the workspace for both macOS release tasks.
pub(crate) fn version() -> Result<&'static str> {
    let version = env!("CARGO_PKG_VERSION");
    validate_version(version)?;
    Ok(version)
}

fn validate_version(version: &str) -> Result<()> {
    let mut parts = version.split('.');
    ensure!(
        (0..3).all(|_| parts
            .next()
            .is_some_and(|part| { !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) }))
            && parts.next().is_none(),
        "expected MAJOR.MINOR.PATCH in Cargo.toml, found {version}"
    );
    Ok(())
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
pub(crate) fn macos_arch() -> Result<&'static str> {
    match env::consts::ARCH {
        "aarch64" => Ok("arm64"),
        "x86_64" => Ok("x86_64"),
        arch => bail!("unsupported macOS architecture {arch}"),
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
    //! Checks the numeric version required by the release bundle.
    use super::validate_version;

    #[test]
    fn requires_three_ascii_numeric_components() {
        validate_version("2.10.9").unwrap();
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
            assert!(validate_version(value).is_err(), "{value}");
        }
    }
}
