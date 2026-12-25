//! Builds, signs and archives the macOS trial distribution.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use super::{APP, CLI, DAEMON, DESKTOP, ICON, PAYLOAD_FILES, PLIST, archive_checksum};
use crate::error::{PathContext, TaskError};
use crate::process::{TempDir, capture_stdout, cargo_bin, repo_root, run_status};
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
pub(crate) fn package_macos() -> Result<(), TaskError> {
    if !cfg!(target_os = "macos") {
        return Err(TaskError::Validation("packaging requires macOS".into()));
    }
    TempDir::with(|tmp| package(tmp.path()))
}

fn package(tmp: &Path) -> Result<(), TaskError> {
    let version = workspace::version()?;
    let arch = workspace::macos_arch()?;
    let bundle_id = match env::var("BUNDLE_ID") {
        Ok(id) => id,
        Err(env::VarError::NotPresent) => DEFAULT_BUNDLE_ID.into(),
        Err(err) => return Err(TaskError::Validation(format!("invalid BUNDLE_ID: {err}"))),
    };
    validate_bundle_id(&bundle_id)?;
    let archive = std::path::absolute(workspace::archive_path(&version, arch))
        .map_err(|err| TaskError::Io("resolving OUT_DIR".into(), err))?;
    let stage = archive.with_extension("");
    let sidecar = archive.with_added_extension("sha256");
    let assets = repo_root().join("apps/desktop/packaging/macos");
    build()?;
    let icon = tmp.join("Harn.icns");
    make_icon(&assets.join("Harn-1024.png"), &icon)?;
    if let Err(err) = fs::remove_dir_all(&stage)
        && err.kind() != io::ErrorKind::NotFound
    {
        return Err(TaskError::Io(stage.display().to_string(), err));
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
            .replace("@VERSION@", &version)
            .replace("@BUNDLE_ID@", &bundle_id)
            .replace("@ARCH@", arch);
        let path = stage.join(target);
        fs::write(&path, rendered).at(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(RESOURCE_MODE)).at(&path)?;
    }

    sign(&stage, tmp)?;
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
            return Err(TaskError::Io(path.display().to_string(), err));
        }
    }
    zip(&stage, &archive)?;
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

fn validate_bundle_id(id: &str) -> Result<(), TaskError> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err(TaskError::Validation(
            "BUNDLE_ID must match [A-Za-z0-9.-]+".into(),
        ));
    }
    Ok(())
}

fn build() -> Result<(), TaskError> {
    let mut cmd = Command::new(cargo_bin());
    cmd.current_dir(repo_root())
        .args(["build", "--release", "--locked"]);
    if env::var_os("CARGO_OFFLINE").as_deref() == Some(OsStr::new("1")) {
        cmd.arg("--offline");
    }
    run_status(cmd.args([
        "-p",
        "harn-desktop",
        "--bin",
        "harn-desktop",
        "-p",
        "harn-daemon",
        "--bin",
        "harnd",
        "-p",
        "harn-cli",
        "--bin",
        "harn",
    ]))
}

fn make_icon(source: &Path, output: &Path) -> Result<(), TaskError> {
    let iconset = output.with_extension("iconset");
    fs::create_dir(&iconset).at(&iconset)?;
    for size in ICON_SIZES {
        for (scale, suffix) in [(1, ""), (2, "@2x")] {
            let pixels = (size * scale).to_string();
            let name = format!("icon_{size}x{size}{suffix}.png");
            capture_stdout(
                Command::new("sips")
                    .args(["-z", &pixels, &pixels])
                    .arg(source)
                    .arg("--out")
                    .arg(iconset.join(name)),
            )?;
        }
    }
    run_status(
        Command::new("iconutil")
            .args(["-c", "icns"])
            .arg(iconset)
            .arg("-o")
            .arg(output),
    )
}

fn install(source: &Path, target: &Path, mode: u32) -> Result<(), TaskError> {
    fs::copy(source, target).map_err(|err| {
        TaskError::Io(
            format!("copy {} to {}", source.display(), target.display()),
            err,
        )
    })?;
    fs::set_permissions(target, fs::Permissions::from_mode(mode)).at(target)
}

fn sign(stage: &Path, tmp: &Path) -> Result<(), TaskError> {
    let identity = env::var_os("SIGN_IDENTITY")
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| AD_HOC.into());
    // Sign nested code first so the app seal includes the final daemon signature.
    for target in [DAEMON, APP, CLI] {
        let mut cmd = Command::new("codesign");
        cmd.args(["--force", "--sign"]).arg(&identity);
        if identity != AD_HOC {
            cmd.args(["--options", "runtime", "--timestamp"]);
        }
        run_status(cmd.arg(stage.join(target)))?;
    }
    if identity != AD_HOC
        && let Some(profile) = env::var_os("NOTARY_PROFILE").filter(|p| !p.is_empty())
    {
        let submission = tmp.join("submission.zip");
        zip(stage, &submission)?;
        run_status(
            Command::new("xcrun")
                .args(["notarytool", "submit"])
                .arg(submission)
                .arg("--keychain-profile")
                .arg(profile)
                .arg("--wait"),
        )?;
        run_status(
            Command::new("xcrun")
                .args(["stapler", "staple"])
                .arg(stage.join(APP)),
        )?;
    }
    Ok(())
}

fn zip(stage: &Path, archive: &Path) -> Result<(), TaskError> {
    run_status(
        Command::new("ditto")
            .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
            .arg(stage)
            .arg(archive),
    )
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
