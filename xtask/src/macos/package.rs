//! Builds, signs and archives the macOS trial distribution.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use xshell::{Shell, cmd};

use super::{APP, CLI, DAEMON, DESKTOP, ICON, PAYLOAD_FILES, PLIST, archive_checksum};
use crate::error::PathContext;
use crate::process::{TempDir, capture_stdout, cargo_bin, repo_root, repo_shell, run_status};
use crate::workspace;

/// Supplies the development identity used by the bundle's preferences.
const DEFAULT_BUNDLE_ID: &str = "dev.harn.desktop";
/// Selects ad-hoc signing when no Developer ID is configured.
const AD_HOC: &str = "-";
/// Covers all base sizes required by the macOS iconset at both pixel densities.
const ICON_SIZES: [u32; 5] = [16, 32, 128, 256, 512];
/// Makes bundled programs executable for all users.
const EXECUTABLE_MODE: u32 = 0o755;
/// Keeps non-executable bundle resources readable for all users.
const RESOURCE_MODE: u32 = 0o644;

/// Produces a signed stage, redistributable zip and matching checksum sidecar.
pub(crate) fn package_macos() -> Result<()> {
    ensure!(cfg!(target_os = "macos"), "packaging requires macOS");
    TempDir::with(|tmp| package(tmp.path()))
}

fn package(tmp: &Path) -> Result<()> {
    let version = workspace::version()?;
    let arch = workspace::macos_arch()?;
    let bundle_id = match env::var("BUNDLE_ID") {
        Ok(id) => id,
        Err(env::VarError::NotPresent) => DEFAULT_BUNDLE_ID.into(),
        Err(err) => return Err(err).context("invalid BUNDLE_ID"),
    };
    validate_bundle_id(&bundle_id)?;
    let archive =
        std::path::absolute(workspace::archive_path(version, arch)).context("resolving OUT_DIR")?;
    let stage = archive.with_extension("");
    let sidecar = archive.with_added_extension("sha256");
    let assets = repo_root().join("apps/desktop/packaging/macos");
    let sh = repo_shell()?;
    build(&sh)?;
    let icon = tmp.join("Harn.icns");
    make_icon(&sh, &assets.join("Harn-1024.png"), &icon)?;
    if let Err(err) = fs::remove_dir_all(&stage)
        && err.kind() != io::ErrorKind::NotFound
    {
        return Err(err).at(&stage);
    }
    for dir in ["MacOS", "Resources"] {
        let path = stage.join(APP).join("Contents").join(dir);
        fs::create_dir_all(&path).at(&path)?;
    }
    let release = workspace::target_dir().join("release");
    for (binary, target) in [("harn-desktop", DESKTOP), ("harnd", DAEMON), ("harn", CLI)] {
        install(&release.join(binary), &stage.join(target), EXECUTABLE_MODE)?;
    }
    install(&icon, &stage.join(ICON), RESOURCE_MODE)?;
    install(
        &repo_root().join("LICENSE"),
        &stage.join("LICENSE"),
        RESOURCE_MODE,
    )?;
    for (template, target) in [("Info.plist.in", PLIST), ("README.txt.in", "README.txt")] {
        let source = assets.join(template);
        let rendered = fs::read_to_string(&source)
            .at(&source)?
            .replace("@VERSION@", version)
            .replace("@BUNDLE_ID@", &bundle_id)
            .replace("@ARCH@", arch);
        let path = stage.join(target);
        fs::write(&path, rendered).at(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(RESOURCE_MODE)).at(&path)?;
    }

    sign(&sh, &stage, tmp)?;
    let sums = capture_stdout(
        Command::new("shasum")
            .current_dir(&stage)
            .args(["-a", "256"])
            .args(PAYLOAD_FILES),
    )?;
    let manifest = stage.join("SHA256SUMS");
    fs::write(&manifest, sums).at(&manifest)?;
    for path in [&archive, &sidecar] {
        if let Err(err) = fs::remove_file(path)
            && err.kind() != io::ErrorKind::NotFound
        {
            return Err(err).at(path);
        }
    }
    zip(&sh, &stage, &archive)?;
    fs::write(&sidecar, archive_checksum(&archive)?).at(&sidecar)?;
    println!("Staged directory: {}", stage.display());
    println!("Archive: {}", archive.display());
    let path = archive.to_string_lossy();
    if path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        println!("Verify: cargo xtask verify-macos {path}");
    } else {
        println!(
            "Verify: cargo xtask verify-macos '{}'",
            path.replace('\'', "'\\''")
        );
    }
    Ok(())
}

fn validate_bundle_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')),
        "BUNDLE_ID must match [A-Za-z0-9.-]+"
    );
    Ok(())
}

fn build(sh: &Shell) -> Result<()> {
    let cargo = cargo_bin();
    let offline =
        (env::var_os("CARGO_OFFLINE").as_deref() == Some(OsStr::new("1"))).then_some("--offline");
    let build = cmd!(sh, "{cargo} build --release --locked {offline...}")
        .args(["-p", "harn-desktop", "--bin", "harn-desktop"])
        .args(["-p", "harn-daemon", "--bin", "harnd"])
        .args(["-p", "harn-cli", "--bin", "harn"]);
    run_status(build)
}

fn make_icon(sh: &Shell, source: &Path, output: &Path) -> Result<()> {
    let iconset = output.with_extension("iconset");
    fs::create_dir(&iconset).at(&iconset)?;
    for size in ICON_SIZES {
        for (scale, suffix) in [(1, ""), (2, "@2x")] {
            let pixels = (size * scale).to_string();
            let target = iconset.join(format!("icon_{size}x{size}{suffix}.png"));
            cmd!(sh, "sips -z {pixels} {pixels} {source} --out {target}").read()?;
        }
    }
    run_status(cmd!(sh, "iconutil -c icns {iconset} -o {output}"))
}

fn install(source: &Path, target: &Path, mode: u32) -> Result<()> {
    fs::copy(source, target)
        .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
    fs::set_permissions(target, fs::Permissions::from_mode(mode)).at(target)
}

fn sign(sh: &Shell, stage: &Path, tmp: &Path) -> Result<()> {
    let identity = env::var_os("SIGN_IDENTITY")
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| AD_HOC.into());
    // Sign nested code first so the app seal includes the final daemon signature.
    for target in [DAEMON, APP, CLI] {
        let mut sign = cmd!(sh, "codesign --force --sign {identity}");
        if identity != AD_HOC {
            sign = sign.args(["--options", "runtime", "--timestamp"]);
        }
        run_status(sign.arg(stage.join(target)))?;
    }
    if identity != AD_HOC
        && let Some(profile) = env::var_os("NOTARY_PROFILE").filter(|p| !p.is_empty())
    {
        let submission = tmp.join("submission.zip");
        zip(sh, stage, &submission)?;
        run_status(cmd!(
            sh,
            "xcrun notarytool submit {submission} --keychain-profile {profile} --wait"
        ))?;
        run_status(cmd!(sh, "xcrun stapler staple").arg(stage.join(APP)))?;
    }
    Ok(())
}

fn zip(sh: &Shell, stage: &Path, archive: &Path) -> Result<()> {
    run_status(cmd!(
        sh,
        "ditto -c -k --sequesterRsrc --keepParent {stage} {archive}"
    ))
}

#[cfg(test)]
mod tests {
    //! Checks the template substitution boundary.
    use super::validate_bundle_id;

    #[test]
    fn bundle_ids_are_nonempty_ascii_identifiers() {
        assert!(validate_bundle_id("dev.Harn-12.desktop").is_ok());
        for id in ["", "a_b", "a/b", "a&b", "a b", "汉", "a\n"] {
            assert!(validate_bundle_id(id).is_err(), "{id:?}");
        }
    }
}
