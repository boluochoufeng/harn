//! Runs Harn development, verification and release tasks.

mod dev;
mod error;
mod isolation;
mod macos;
mod process;
mod workspace;

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use dev::{BuildProfile, CheckScope};
use error::TaskError;
use isolation::OfflineMode;
use macos::GuiSmokeMode;

/// Lists the supported task syntax, including the desktop argument boundary.
const HELP: &str = "Usage: cargo xtask <command>

  desktop [--release] [-- <harn-desktop args...>]
  package-macos
  verify-macos [--skip-gui-smoke] [ARCHIVE_OR_STAGE_DIR]
  check-isolation [--offline]
  check [--rust-only | --web-only]
  update-ts
  help | --help | -h";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Desktop(BuildProfile, Vec<OsString>),
    PackageMacos,
    VerifyMacos(GuiSmokeMode, Option<PathBuf>),
    CheckIsolation(OfflineMode),
    Check(CheckScope),
    UpdateTs,
}

fn parse(args: &[OsString]) -> Result<Command, TaskError> {
    let Some((task, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    let invalid =
        || TaskError::Validation(format!("invalid command or arguments {args:?}\n{HELP}"));
    match (task.to_str(), rest) {
        (Some("help" | "--help" | "-h"), []) => Ok(Command::Help),
        (Some("desktop"), args) => {
            let (profile, args) = match args {
                [flag, tail @ ..] if flag == "--release" => (BuildProfile::Release, tail),
                _ => (BuildProfile::Debug, args),
            };
            match args {
                [] => Ok(Command::Desktop(profile, Vec::new())),
                [separator, tail @ ..] if separator == "--" => {
                    Ok(Command::Desktop(profile, tail.to_vec()))
                }
                _ => Err(invalid()),
            }
        }
        (Some("package-macos"), []) => Ok(Command::PackageMacos),
        (Some("verify-macos"), args) => {
            let mut smoke = GuiSmokeMode::Run;
            let mut path = None;
            for arg in args {
                if arg == "--skip-gui-smoke" && smoke == GuiSmokeMode::Run {
                    smoke = GuiSmokeMode::Skip;
                } else if path.is_none()
                    && !arg.is_empty()
                    && !arg.as_encoded_bytes().starts_with(b"-")
                {
                    path = Some(PathBuf::from(arg));
                } else {
                    return Err(invalid());
                }
            }
            Ok(Command::VerifyMacos(smoke, path))
        }
        (Some("check-isolation"), []) => Ok(Command::CheckIsolation(OfflineMode::Online)),
        (Some("check-isolation"), [flag]) if flag == "--offline" => {
            Ok(Command::CheckIsolation(OfflineMode::Offline))
        }
        (Some("check"), []) => Ok(Command::Check(CheckScope::All)),
        (Some("check"), [flag]) if flag == "--rust-only" => {
            Ok(Command::Check(CheckScope::RustOnly))
        }
        (Some("check"), [flag]) if flag == "--web-only" => Ok(Command::Check(CheckScope::WebOnly)),
        (Some("update-ts"), []) => Ok(Command::UpdateTs),
        _ => Err(invalid()),
    }
}

fn run(command: Command) -> Result<(), TaskError> {
    match command {
        Command::Help => {
            println!("{HELP}");
            Ok(())
        }
        Command::Desktop(profile, args) => dev::desktop(profile, &args),
        Command::PackageMacos => macos::package_macos(),
        Command::VerifyMacos(smoke, path) => macos::verify_macos(smoke, path),
        Command::CheckIsolation(mode) => isolation::check(process::repo_root(), mode),
        Command::Check(scope) => dev::check(scope),
        Command::UpdateTs => dev::update_ts(),
    }
}

fn main() -> ExitCode {
    match parse(&env::args_os().skip(1).collect::<Vec<_>>()).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    //! Checks accepted command lines and rejects unconsumed arguments.
    use super::{BuildProfile, CheckScope, Command, GuiSmokeMode, OfflineMode, TaskError, parse};

    fn cli(input: &str) -> Result<Command, TaskError> {
        parse(&input.split_whitespace().map(Into::into).collect::<Vec<_>>())
    }

    #[test]
    fn accepts_tasks_and_scopes() {
        for help in ["", "help", "--help", "-h"] {
            assert_eq!(cli(help).unwrap(), Command::Help);
        }
        assert_eq!(cli("package-macos").unwrap(), Command::PackageMacos);
        assert_eq!(cli("update-ts").unwrap(), Command::UpdateTs);
        assert_eq!(cli("check").unwrap(), Command::Check(CheckScope::All));
        assert_eq!(
            cli("check --rust-only").unwrap(),
            Command::Check(CheckScope::RustOnly)
        );
        assert_eq!(
            cli("check --web-only").unwrap(),
            Command::Check(CheckScope::WebOnly)
        );
        assert_eq!(
            cli("check-isolation").unwrap(),
            Command::CheckIsolation(OfflineMode::Online)
        );
        assert_eq!(
            cli("check-isolation --offline").unwrap(),
            Command::CheckIsolation(OfflineMode::Offline)
        );
    }

    #[test]
    fn desktop_forwards_only_after_separator() {
        assert_eq!(
            cli("desktop").unwrap(),
            Command::Desktop(BuildProfile::Debug, vec![])
        );
        assert_eq!(
            cli("desktop -- --release").unwrap(),
            Command::Desktop(BuildProfile::Debug, vec!["--release".into()])
        );
        assert_eq!(
            parse(&[
                "desktop".into(),
                "--release".into(),
                "--".into(),
                "--help".into(),
                "a b".into()
            ])
            .unwrap(),
            Command::Desktop(BuildProfile::Release, vec!["--help".into(), "a b".into()])
        );
    }

    #[test]
    fn verification_accepts_optional_archive_and_gui_flag() {
        assert_eq!(
            cli("verify-macos").unwrap(),
            Command::VerifyMacos(GuiSmokeMode::Run, None)
        );
        assert_eq!(
            cli("verify-macos --skip-gui-smoke").unwrap(),
            Command::VerifyMacos(GuiSmokeMode::Skip, None)
        );
        assert_eq!(
            cli("verify-macos stage").unwrap(),
            Command::VerifyMacos(GuiSmokeMode::Run, Some("stage".into()))
        );
        for input in [
            "verify-macos --skip-gui-smoke a.zip",
            "verify-macos a.zip --skip-gui-smoke",
        ] {
            assert_eq!(
                cli(input).unwrap(),
                Command::VerifyMacos(GuiSmokeMode::Skip, Some("a.zip".into()))
            );
        }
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
