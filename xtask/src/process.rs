//! Runs external tools and owns short-lived private work directories.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitStatus};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

use anyhow::{Context, Result};
use thiserror::Error;
use xshell::Shell;

use crate::error::PathContext;

/// Locates the workspace independently of the caller's working directory.
pub(crate) fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is a child of the workspace root")
}

/// Reuses the toolchain selected by the invoking Cargo.
pub(crate) fn cargo_bin() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

/// Runs workspace commands from the repository root without changing the host process.
pub(crate) fn repo_shell() -> Result<Shell> {
    let sh = Shell::new()?;
    sh.change_dir(repo_root());
    Ok(sh)
}

/// Identifies a nonzero exit separately from a failure to start the process.
#[derive(Debug, Error)]
#[error("{command} failed ({status}){diagnostics}")]
pub(crate) struct CommandError {
    command: String,
    status: ExitStatus,
    diagnostics: String,
}

fn check_status(cmd: &Command, status: ExitStatus, stderr: &[u8]) -> Result<()> {
    if status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(stderr);
    let diagnostics = match stderr.trim() {
        "" => String::new(),
        message => format!("\n{message}"),
    };
    Err(CommandError {
        command: format!("{cmd:?}"),
        status,
        diagnostics,
    }
    .into())
}

/// Streams progress and diagnostics, failing on an unsuccessful exit.
pub(crate) fn run_status(cmd: impl Into<Command>) -> Result<()> {
    // Command::status inherits stdin, while xshell's run closes it.
    let mut cmd = cmd.into();
    let status = cmd.status().with_context(|| format!("{cmd:?}"))?;
    check_status(&cmd, status, &[])
}

/// Returns unmodified UTF-8 output, retaining stderr for failed commands.
pub(crate) fn capture_stdout(cmd: &mut Command) -> Result<String> {
    let output = cmd.output().with_context(|| format!("{cmd:?}"))?;
    check_status(cmd, output.status, &output.stderr)?;
    String::from_utf8(output.stdout).with_context(|| format!("{cmd:?} returned invalid UTF-8"))
}

/// Owns a private directory short enough for macOS Unix socket paths.
pub(crate) struct TempDir {
    path: PathBuf,
    cleanup: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

impl TempDir {
    /// Keeps the directory alive for the task and finishes cleanup before returning.
    pub(crate) fn with<T>(task: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        // The scope joins the worker outside Drop, including during unwinding.
        thread::scope(|scope| {
            let (cleanup, jobs) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
            thread::Builder::new()
                .spawn_scoped(scope, move || {
                    for job in jobs {
                        job();
                    }
                })
                .context("starting temporary directory cleanup")?;
            let dir = Self {
                path: Self::create()?,
                cleanup,
            };
            task(&dir)
        })
    }

    /// Borrows the private directory for the duration of the task.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Queues blocking teardown in order before removing the directory.
    pub(crate) fn defer(&self, job: impl FnOnce() + Send + 'static) {
        let _ = self.cleanup.send(Box::new(job));
    }

    fn create() -> Result<PathBuf> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = PathBuf::from(format!("/tmp/hx-{}-{id}", process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result.at(&path)?,
            }
            return Ok(path);
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.path);
        self.defer(move || {
            let _ = fs::remove_dir_all(path);
        });
    }
}

#[cfg(test)]
mod tests {
    //! Checks the scratch directory's lifetime and access mode.
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use super::{CommandError, TempDir, capture_stdout};

    #[test]
    fn only_unsuccessful_exits_are_retryable() {
        let err =
            capture_stdout(Command::new("sh").args(["-c", "echo failed >&2; exit 7"])).unwrap_err();
        let failure = err.downcast_ref::<CommandError>().unwrap();
        assert_eq!(failure.status.code(), Some(7));
        assert!(err.to_string().ends_with("\nfailed"));

        let err = capture_stdout(&mut Command::new("")).unwrap_err();
        assert!(!err.is::<CommandError>());
        let err = capture_stdout(Command::new("printf").arg(r"\377")).unwrap_err();
        assert!(!err.is::<CommandError>());
    }

    #[test]
    fn captured_output_preserves_trailing_newlines() {
        let output = capture_stdout(Command::new("printf").arg("payload\n\n")).unwrap();
        assert_eq!(output, "payload\n\n");
    }

    #[test]
    fn private_scratch_directories_are_unique_and_removed() {
        let first = TempDir::with(|dir| {
            let first = dir.path();
            let second = TempDir::with(|dir| {
                let second = dir.path();
                assert_ne!(first, second);
                assert_eq!(
                    first.metadata().unwrap().permissions().mode() & 0o777,
                    0o700
                );
                assert!(first.join("manual/run/harnd.sock").as_os_str().len() < 103);
                Ok(second.to_owned())
            })?;
            assert!(!second.exists());
            assert!(first.is_dir());
            Ok(first.to_owned())
        })
        .unwrap();
        assert!(!first.exists());
    }

    #[test]
    fn cleanup_finishes_before_returning_a_task_error() {
        let mut removed = None;
        let result: Result<(), _> = TempDir::with(|dir| {
            let path = dir.path().to_owned();
            removed = Some(path.clone());
            dir.defer(move || assert!(path.is_dir()));
            anyhow::bail!("test failure")
        });
        assert!(result.is_err());
        assert!(!removed.unwrap().exists());
    }
}
