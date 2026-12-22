//! Binary entrypoint for the native GPUI Harn desktop workbench.

use std::process::ExitCode;

fn main() -> ExitCode {
    match harn_desktop::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
