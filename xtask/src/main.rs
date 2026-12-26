//! Runs Harn development, verification and release tasks.

mod dev;
mod error;
mod isolation;
mod macos;
mod process;
mod workspace;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{CommandFactory, Parser, Subcommand};

use dev::{BuildProfile, CheckScope};
use isolation::OfflineMode;
use macos::GuiSmokeMode;

/// Runs Harn development, verification and release tasks.
#[derive(Debug, Parser)]
#[command(bin_name = "cargo xtask")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
enum Command {
    /// Builds the daemon and launches the desktop app.
    Desktop {
        /// Builds both binaries in release mode.
        #[arg(long)]
        release: bool,

        /// Forwards arguments after -- to harn-desktop.
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Builds and signs the macOS distribution.
    PackageMacos,
    /// Verifies a macOS archive or staged distribution.
    VerifyMacos {
        /// Skips desktop launch but still tests the CLI and daemon.
        #[arg(long)]
        skip_gui_smoke: bool,

        /// Defaults to the archive for the current version and architecture.
        #[arg(value_name = "ARCHIVE_OR_STAGE_DIR")]
        path: Option<PathBuf>,
    },
    /// Checks dependency isolation between the desktop and headless crates.
    CheckIsolation {
        /// Requires all dependencies to be cached locally.
        #[arg(long)]
        offline: bool,
    },
    /// Runs Rust and Web checks.
    Check {
        /// Skips the Web checks.
        #[arg(long, conflicts_with = "web_only")]
        rust_only: bool,

        /// Skips the Rust checks.
        #[arg(long)]
        web_only: bool,
    },
    /// Regenerates TypeScript bindings from the protocol crate.
    UpdateTs,
}

fn run(cli: Cli) -> Result<()> {
    let Some(command) = cli.command else {
        Cli::command().print_help()?;
        return Ok(());
    };
    match command {
        Command::Desktop { release, args } => {
            let profile = if release {
                BuildProfile::Release
            } else {
                BuildProfile::Debug
            };
            dev::desktop(profile, &args)
        }
        Command::PackageMacos => macos::package_macos(),
        Command::VerifyMacos {
            skip_gui_smoke,
            path,
        } => {
            let smoke = if skip_gui_smoke {
                GuiSmokeMode::Skip
            } else {
                GuiSmokeMode::Run
            };
            macos::verify_macos(smoke, path)
        }
        Command::CheckIsolation { offline } => {
            let mode = if offline {
                OfflineMode::Offline
            } else {
                OfflineMode::Online
            };
            isolation::check(process::repo_root(), mode)
        }
        Command::Check {
            rust_only,
            web_only,
        } => {
            let scope = if rust_only {
                CheckScope::RustOnly
            } else if web_only {
                CheckScope::WebOnly
            } else {
                CheckScope::All
            };
            dev::check(scope)
        }
        Command::UpdateTs => dev::update_ts(),
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return if err.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    //! Checks accepted command lines and rejects unconsumed arguments.
    use std::os::unix::ffi::OsStringExt;

    use super::{Cli, Command, OsString, Parser};

    fn cli(input: &str) -> Result<Command, clap::Error> {
        Cli::try_parse_from(std::iter::once("xtask").chain(input.split_whitespace()))
            .map(|cli| cli.command.unwrap())
    }

    #[test]
    fn help_is_successful_with_or_without_a_command() {
        assert!(Cli::try_parse_from(["xtask"]).unwrap().command.is_none());
        for input in ["help", "--help", "-h", "check --help", "help desktop"] {
            assert_eq!(
                cli(input).unwrap_err().kind(),
                clap::error::ErrorKind::DisplayHelp
            );
        }
    }

    #[test]
    fn accepts_tasks_and_scopes() {
        assert_eq!(cli("package-macos").unwrap(), Command::PackageMacos);
        assert_eq!(cli("update-ts").unwrap(), Command::UpdateTs);
        for (input, rust_only, web_only) in [
            ("check", false, false),
            ("check --rust-only", true, false),
            ("check --web-only", false, true),
        ] {
            assert_eq!(
                cli(input).unwrap(),
                Command::Check {
                    rust_only,
                    web_only
                }
            );
        }
        assert_eq!(
            cli("check-isolation").unwrap(),
            Command::CheckIsolation { offline: false }
        );
        assert_eq!(
            cli("check-isolation --offline").unwrap(),
            Command::CheckIsolation { offline: true }
        );
    }

    #[test]
    fn desktop_forwards_only_after_separator() {
        for input in ["desktop", "desktop --"] {
            assert_eq!(
                cli(input).unwrap(),
                Command::Desktop {
                    release: false,
                    args: vec![]
                }
            );
        }
        assert_eq!(
            cli("desktop -- --release").unwrap(),
            Command::Desktop {
                release: false,
                args: vec!["--release".into()]
            }
        );
        let raw = OsString::from_vec(vec![0xff]);
        let cli = Cli::try_parse_from([
            "xtask".into(),
            "desktop".into(),
            "--release".into(),
            "--".into(),
            "--help".into(),
            "a b".into(),
            raw.clone(),
        ])
        .unwrap();
        assert_eq!(
            cli.command.unwrap(),
            Command::Desktop {
                release: true,
                args: vec!["--help".into(), "a b".into(), raw]
            }
        );
    }

    #[test]
    fn verification_accepts_optional_archive_and_gui_flag() {
        for (input, skip_gui_smoke, path) in [
            ("verify-macos", false, None),
            ("verify-macos --skip-gui-smoke", true, None),
            ("verify-macos stage", false, Some("stage")),
            ("verify-macos --skip-gui-smoke a.zip", true, Some("a.zip")),
            ("verify-macos a.zip --skip-gui-smoke", true, Some("a.zip")),
        ] {
            assert_eq!(
                cli(input).unwrap(),
                Command::VerifyMacos {
                    skip_gui_smoke,
                    path: path.map(Into::into)
                }
            );
        }
        assert!(Cli::try_parse_from(["xtask", "verify-macos", ""]).is_err());
    }

    #[test]
    fn rejects_unknown_conflicting_or_repeated_arguments() {
        for input in [
            "unknown",
            "help extra",
            "package-macos --release",
            "desktop a",
            "desktop --other",
            "desktop --release --release",
            "verify-macos a b",
            "verify-macos --unknown",
            "verify-macos --skip-gui-smoke --skip-gui-smoke",
            "check-isolation --online",
            "check --rust-only --web-only",
            "check --other",
            "update-ts extra",
        ] {
            assert!(cli(input).is_err(), "{input}");
        }
    }
}
