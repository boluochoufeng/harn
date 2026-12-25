//! Shares the macOS trial bundle contract between packaging and verification.

mod package;
mod verify;

use std::path::Path;
use std::process::Command;

use crate::error::TaskError;
use crate::process::capture_stdout;

pub(crate) use package::package_macos;
pub(crate) use verify::{GuiSmokeMode, verify_macos};

/// Names the signed app at the root of the distribution.
const APP: &str = "Harn.app";
/// Identifies the bundle metadata audited by plutil.
const PLIST: &str = "Harn.app/Contents/Info.plist";
/// Names the app's main executable inside the signed bundle.
const DESKTOP: &str = "Harn.app/Contents/MacOS/harn-desktop";
/// Locates the sibling daemon launched by the desktop.
const DAEMON: &str = "Harn.app/Contents/MacOS/harnd";
/// Locates the icon selected by CFBundleIconFile.
const ICON: &str = "Harn.app/Contents/Resources/Harn.icns";
/// Names the standalone CLI distributed alongside the app.
const CLI: &str = "harn";
/// Defines the complete ordered input to the release SHA256SUMS manifest.
const PAYLOAD_FILES: [&str; 7] = [PLIST, DESKTOP, DAEMON, ICON, "LICENSE", "README.txt", CLI];

/// Hashes only the basename so that the sidecar remains valid after moving the zip.
fn archive_checksum(archive: &Path) -> Result<String, TaskError> {
    let parent = archive
        .parent()
        .expect("archive paths include a zip filename");
    let name = archive
        .file_name()
        .expect("archive paths include a zip filename");
    capture_stdout(
        Command::new("shasum")
            .current_dir(parent)
            .args(["-a", "256", "--"])
            .arg(name),
    )
}
