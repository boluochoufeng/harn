//! Audits the release payload and verifies its behavior under isolated homes.

mod smoke;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{APP, CLI, DAEMON, DESKTOP, PAYLOAD_FILES, PLIST, archive_checksum};
use crate::error::{PathContext, TaskError};
use crate::isolation::{self, OfflineMode};
use crate::process::{TempDir, capture_stdout, repo_root, run_status};
use crate::workspace;

/// Lists the only directories in the signed app distribution.
const DIRECTORIES: [&str; 5] = [
    APP,
    "Harn.app/Contents",
    "Harn.app/Contents/MacOS",
    "Harn.app/Contents/Resources",
    "Harn.app/Contents/_CodeSignature",
];
/// Includes signature and checksum metadata outside the checksummed payload.
const METADATA: [&str; 2] = [
    "Harn.app/Contents/_CodeSignature/CodeResources",
    "SHA256SUMS",
];
/// Identifies development-only code that must be absent from release images.
const DEBUG_MARKERS: [&[u8]; 2] = [b"HARN_DESKTOP_SCENARIO", b"GPUI_KIT_DRIVER"];
/// Excludes graphics frameworks from the standalone CLI and daemon.
const GUI_FRAMEWORKS: [&str; 10] = [
    "AppKit",
    "Metal",
    "CoreGraphics",
    "CoreText",
    "QuartzCore",
    "Cocoa",
    "Carbon",
    "ApplicationServices",
    "CoreVideo",
    "IOSurface",
];
/// Restricts dynamic dependencies to Apple system libraries.
const SYSTEM_PREFIXES: [&str; 2] = ["/System/Library/Frameworks/", "/usr/lib/"];
/// Requires two lowercase hexadecimal digits per SHA-256 byte.
const SHA256_HEX_LEN: usize = 64;

/// Selects whether verification opens a desktop window.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GuiSmokeMode {
    /// Tests desktop startup and daemon survival.
    Run,
    /// Runs only the standalone smoke test.
    Skip,
}

/// Checks a staged release or extracts and verifies the host's default archive.
pub(crate) fn verify_macos(smoke: GuiSmokeMode, input: Option<PathBuf>) -> Result<(), TaskError> {
    if !cfg!(target_os = "macos") {
        return Err(TaskError::Validation("verification requires macOS".into()));
    }
    let version = workspace::version()?;
    let arch = workspace::macos_arch()?;
    let input = input.unwrap_or_else(|| workspace::archive_path(&version, arch));
    TempDir::with(|tmp| {
        let stage = resolve_stage(&input, tmp.path())?;
        verify(&stage, tmp, &version, arch, smoke)
    })
}

fn verify(
    stage: &Path,
    tmp: &TempDir,
    version: &str,
    arch: &str,
    smoke: GuiSmokeMode,
) -> Result<(), TaskError> {
    check_layout(stage)?;
    check_plist(&stage.join(PLIST), version)?;
    let desktop = stage.join(DESKTOP);
    scan_binary(&fs::read(&desktop).at(&desktop)?)?;
    for target in [DAEMON, APP, CLI] {
        let mut cmd = Command::new("codesign");
        cmd.arg("--verify");
        if target == APP {
            cmd.arg("--deep");
        }
        run_status(
            cmd.args(["--strict", "--verbose=2"])
                .arg(stage.join(target)),
        )?;
    }
    for target in [DESKTOP, DAEMON, CLI] {
        let binary = stage.join(target);
        let actual = capture_stdout(Command::new("lipo").arg("-archs").arg(&binary))?;
        if actual.trim() != arch {
            return Err(TaskError::Validation(format!(
                "expected {arch} only in {target}, found {}",
                actual.trim()
            )));
        }
        let links = capture_stdout(
            Command::new("otool")
                .env("LC_ALL", "C")
                .arg("-L")
                .arg(&binary),
        )?;
        check_libraries(target, &links)?;
    }
    let manifest = stage.join("SHA256SUMS");
    check_manifest(&fs::read_to_string(&manifest).at(&manifest)?)?;
    run_status(
        Command::new("shasum")
            .current_dir(stage)
            .args(["-a", "256", "-c", "SHA256SUMS"]),
    )?;
    isolation::check(repo_root(), OfflineMode::OfflineThenOnline)?;
    smoke::run(stage, tmp, version, smoke)?;
    println!("Verified Harn {version} ({arch})");
    Ok(())
}

fn resolve_stage(input: &Path, tmp: &Path) -> Result<PathBuf, TaskError> {
    let kind = fs::symlink_metadata(input).at(input)?.file_type();
    if kind.is_dir() {
        return fs::canonicalize(input).at(input);
    }
    if !kind.is_file() || input.extension().is_none_or(|ext| ext != "zip") {
        return Err(TaskError::Validation(format!(
            "expected a staged directory or .zip file: {}",
            input.display()
        )));
    }
    let archive = std::path::absolute(input).at(input)?;
    let sidecar = archive.with_added_extension("sha256");
    if sidecar.try_exists().at(&sidecar)?
        && fs::read(&sidecar).at(&sidecar)? != archive_checksum(&archive)?.as_bytes()
    {
        return Err(TaskError::Validation(format!(
            "archive checksum mismatch: {}",
            sidecar.display()
        )));
    }
    let out = tmp.join("archive");
    run_status(
        Command::new("ditto")
            .args(["-x", "-k"])
            .arg(archive)
            .arg(&out),
    )?;
    single_directory(&out)
}

fn single_directory(out: &Path) -> Result<PathBuf, TaskError> {
    let mut entries = fs::read_dir(out).at(out)?;
    if let Some(entry) = entries.next().transpose().at(out)?
        && entries.next().transpose().at(out)?.is_none()
        && entry.file_type().at(&entry.path())?.is_dir()
    {
        return Ok(entry.path());
    }
    Err(TaskError::Validation(
        "expected one non-symlink top-level archive directory".into(),
    ))
}

fn check_layout(stage: &Path) -> Result<(), TaskError> {
    let expected: BTreeSet<_> = PAYLOAD_FILES
        .into_iter()
        .chain(DIRECTORIES)
        .chain(METADATA)
        .map(PathBuf::from)
        .collect();
    let mut actual = BTreeSet::new();
    walk(stage, Path::new(""), &mut actual)?;
    if actual != expected {
        let missing: Vec<_> = expected.difference(&actual).collect();
        let extra: Vec<_> = actual.difference(&expected).collect();
        return Err(TaskError::Validation(format!(
            "unexpected archive contents: missing {missing:?}, extra {extra:?}"
        )));
    }
    Ok(())
}

fn walk(stage: &Path, relative: &Path, actual: &mut BTreeSet<PathBuf>) -> Result<(), TaskError> {
    let dir = stage.join(relative);
    for entry in fs::read_dir(&dir).at(&dir)? {
        let entry = entry.at(&dir)?;
        let path = entry.path();
        let name = relative.join(entry.file_name());
        let kind = fs::symlink_metadata(&path).at(&path)?.file_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(TaskError::Validation(format!(
                "unexpected link or special file: {}",
                name.display()
            )));
        }
        if kind.is_dir() && DIRECTORIES.iter().any(|dir| name == Path::new(dir)) {
            walk(stage, &name, actual)?;
        } else if kind.is_dir() {
            return Err(TaskError::Validation(format!(
                "unexpected directory: {}",
                name.display()
            )));
        }
        actual.insert(name);
    }
    Ok(())
}

fn check_plist(path: &Path, version: &str) -> Result<(), TaskError> {
    run_status(Command::new("plutil").arg("-lint").arg(path))?;
    for (key, kind, expected) in [
        ("CFBundleExecutable", None, "harn-desktop"),
        ("CFBundleIconFile", None, "Harn"),
        ("NSHighResolutionCapable", Some("bool"), "true"),
        ("CFBundleShortVersionString", Some("string"), version),
    ] {
        let actual = extract(path, key, kind)?;
        if actual != expected {
            return Err(TaskError::Validation(format!(
                "{key}: expected {expected:?}, found {actual:?}"
            )));
        }
    }
    Ok(())
}

fn extract(path: &Path, key: &str, kind: Option<&str>) -> Result<String, TaskError> {
    let mut cmd = Command::new("plutil");
    cmd.args(["-extract", key, "raw"]);
    if let Some(kind) = kind {
        cmd.args(["-expect", kind]);
    }
    let mut value = capture_stdout(cmd.arg(path))?;
    if value.ends_with('\n') {
        value.pop();
    }
    Ok(value)
}

fn scan_binary(bytes: &[u8]) -> Result<(), TaskError> {
    for marker in DEBUG_MARKERS {
        if bytes.windows(marker.len()).any(|window| window == marker) {
            return Err(TaskError::Validation(format!(
                "desktop contains development marker {}",
                String::from_utf8_lossy(marker)
            )));
        }
    }
    Ok(())
}

fn check_libraries(target: &str, output: &str) -> Result<(), TaskError> {
    let mut lines = output.lines().skip(1).peekable();
    if lines.peek().is_none() {
        return Err(TaskError::Validation(format!(
            "no dynamic libraries found for {target}"
        )));
    }
    for line in lines {
        let path = line.trim().split(" (").next().unwrap_or_default();
        if !SYSTEM_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
        {
            return Err(TaskError::Validation(format!(
                "non-system dependency in {target}: {path}"
            )));
        }
        if target != DESKTOP
            && path.split('/').any(|part| {
                part.strip_suffix(".framework")
                    .is_some_and(|name| GUI_FRAMEWORKS.contains(&name))
            })
        {
            return Err(TaskError::Validation(format!(
                "graphics dependency in {target}: {path}"
            )));
        }
    }
    Ok(())
}

fn check_manifest(manifest: &str) -> Result<(), TaskError> {
    // shasum -c skips malformed lines, so check every entry before invoking it.
    let mut lines = manifest.split_terminator('\n');
    for expected in PAYLOAD_FILES {
        let valid = lines
            .next()
            .and_then(|line| line.split_once("  "))
            .is_some_and(|(digest, name)| {
                name == expected
                    && digest.len() == SHA256_HEX_LEN
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            });
        if !valid {
            return Err(TaskError::Validation(format!(
                "expected lowercase SHA-256 and two spaces before {expected} in SHA256SUMS"
            )));
        }
    }
    if lines.next().is_some() {
        return Err(TaskError::Validation("extra lines in SHA256SUMS".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Exercises release checks with synthetic payloads on Linux and macOS.
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    use super::{
        CLI, DAEMON, DESKTOP, DIRECTORIES, GUI_FRAMEWORKS, METADATA, PAYLOAD_FILES, check_layout,
        check_libraries, check_manifest, scan_binary, single_directory,
    };
    use crate::process::TempDir;

    fn manifest(names: &[&str]) -> String {
        names
            .iter()
            .map(|name| format!("{}  {name}\n", "0123456789abcdef".repeat(4)))
            .collect()
    }

    #[test]
    fn checksums_require_every_file_once_in_release_order() {
        let names = [
            "Harn.app/Contents/Info.plist",
            "Harn.app/Contents/MacOS/harn-desktop",
            "Harn.app/Contents/MacOS/harnd",
            "Harn.app/Contents/Resources/Harn.icns",
            "LICENSE",
            "README.txt",
            "harn",
        ];
        let valid = manifest(&names);
        check_manifest(&valid).unwrap();
        let mut reversed = names;
        reversed.swap(1, 2);
        assert!(check_manifest(&manifest(&reversed)).is_err());
        assert!(check_manifest(&manifest(&names[1..])).is_err());
        assert!(check_manifest(&(valid.clone() + &manifest(&["harn"]))).is_err());
        assert!(check_manifest(&(valid.clone() + "\n")).is_err());
        assert!(check_manifest(&valid.replace("README.txt", "LICENSE")).is_err());
    }

    #[test]
    fn checksums_reject_bad_hex_width_separators_and_filenames() {
        let valid = manifest(&PAYLOAD_FILES);
        for (from, to) in [
            ("0", "A"),
            ("0", "g"),
            ("0", ""),
            ("0", "00"),
            ("  ", " "),
            ("  ", "   "),
            ("  ", "\t"),
            ("  ", " *"),
            ("LICENSE", "LIC ENSE"),
            ("README.txt", "README.txt "),
            ("\n", "\r\n"),
        ] {
            assert!(
                check_manifest(&valid.replacen(from, to, 1)).is_err(),
                "{from:?} to {to:?}"
            );
        }
    }

    #[test]
    fn otool_requires_at_least_one_library_and_only_system_paths() {
        let system = "my app/harn:\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1359.40.3)\n";
        check_libraries(CLI, system).unwrap();
        for output in [
            "",
            "harn:\n",
            "harn:\n\n",
            "harn:\n\t@rpath/test",
            "harn:\n/usr/library/test",
            "harn:\n/System/Library/PrivateFrameworks/Foo",
        ] {
            assert!(check_libraries(DESKTOP, output).is_err(), "{output:?}");
        }
        assert!(check_libraries(CLI, &format!("{system}\t/opt/lib.dylib\n")).is_err());
    }

    #[test]
    fn otool_rejects_gui_frameworks_only_in_headless_binaries() {
        for framework in GUI_FRAMEWORKS {
            let output = format!(
                "binary:\n\t/System/Library/Frameworks/{framework}.framework/Versions/A/{framework} (compatibility version 1.0.0)\n"
            );
            check_libraries(DESKTOP, &output).unwrap();
            for target in [CLI, DAEMON] {
                assert!(
                    check_libraries(target, &output).is_err(),
                    "{framework} in {target}"
                );
            }
        }
        check_libraries(
            CLI,
            "harn:\n\t/System/Library/Frameworks/Foundation.framework/Versions/C/Foundation",
        )
        .unwrap();
    }

    #[test]
    fn scans_binary_data_including_unterminated_and_non_utf8_regions() {
        scan_binary(b"\xffHARN_DESKTOP_SCENARI\0GPUI_KIT_DRIVE").unwrap();
        for bytes in [
            &b"\xff\0HARN_DESKTOP_SCENARIO\x80"[..],
            b"GPUI_KIT_DRIVER",
            b"\0GPUI_KIT_DRIVER",
        ] {
            assert!(scan_binary(bytes).is_err());
        }
    }

    #[test]
    fn archive_requires_one_real_directory_including_hidden_entries_in_count() {
        TempDir::with(|tmp| {
            let root = tmp.path();
            assert!(single_directory(root).is_err());
            let stage = root.join("stage");
            fs::create_dir(&stage).unwrap();
            assert_eq!(single_directory(root).unwrap(), stage);
            fs::write(root.join(".extra"), []).unwrap();
            assert!(single_directory(root).is_err());
            fs::remove_dir(&stage).unwrap();
            assert!(single_directory(root).is_err());
            fs::remove_file(root.join(".extra")).unwrap();
            symlink(root, stage).unwrap();
            assert!(single_directory(root).is_err());
            Ok(())
        })
        .unwrap();
    }

    fn trial_stage(tmp: &std::path::Path) {
        for dir in DIRECTORIES {
            fs::create_dir(tmp.join(dir)).unwrap();
        }
        for file in PAYLOAD_FILES.into_iter().chain(METADATA) {
            fs::write(tmp.join(file), []).unwrap();
        }
    }

    #[test]
    fn layout_reports_missing_and_unexpected_paths() {
        TempDir::with(|tmp| {
            let stage = tmp.path();
            trial_stage(stage);
            check_layout(stage).unwrap();
            fs::remove_file(stage.join("LICENSE")).unwrap();
            fs::write(stage.join("Harn.app/.extra"), []).unwrap();
            let error = check_layout(stage).unwrap_err().to_string();
            assert!(
                error.contains("LICENSE") && error.contains("Harn.app/.extra"),
                "{error}"
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn layout_rejects_links_sockets_and_directories_at_payload_paths() {
        TempDir::with(|tmp| {
            let stage = tmp.path();
            trial_stage(stage);
            let path = stage.join(CLI);
            fs::remove_file(&path).unwrap();
            symlink("LICENSE", &path).unwrap();
            assert!(check_layout(stage).is_err());
            fs::remove_file(&path).unwrap();
            let socket = UnixListener::bind(&path).unwrap();
            assert!(check_layout(stage).is_err());
            drop(socket);
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(check_layout(stage).is_err());
            Ok(())
        })
        .unwrap();
    }
}
