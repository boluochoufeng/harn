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

use crate::error::{PathContext, TaskError};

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

fn failed(cmd: &Command, status: ExitStatus, stderr: &[u8]) -> TaskError {
    TaskError::Command {
        command: format!("{cmd:?}"),
        status,
        stderr: String::from_utf8_lossy(stderr).trim().to_owned(),
    }
}

/// Streams progress and diagnostics, failing on an unsuccessful exit.
pub(crate) fn run_status(cmd: &mut Command) -> Result<(), TaskError> {
    let status = cmd
        .status()
        .map_err(|err| TaskError::Io(format!("{cmd:?}"), err))?;
    if !status.success() {
        return Err(failed(cmd, status, &[]));
    }
    Ok(())
}

/// Returns unmodified UTF-8 output, retaining stderr for failed commands.
pub(crate) fn capture_stdout(cmd: &mut Command) -> Result<String, TaskError> {
    let output = cmd
        .output()
        .map_err(|err| TaskError::Io(format!("{cmd:?}"), err))?;
    if !output.status.success() {
        return Err(failed(cmd, output.status, &output.stderr));
    }
    String::from_utf8(output.stdout)
        .map_err(|err| TaskError::Validation(format!("{cmd:?} returned invalid UTF-8: {err}")))
}

/// Owns a private directory short enough for macOS Unix socket paths.
pub(crate) struct TempDir {
    path: PathBuf,
    cleanup: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

impl TempDir {
    /// Keeps the directory alive for the task and finishes cleanup before returning.
    pub(crate) fn with<T>(
        task: impl FnOnce(&Self) -> Result<T, TaskError>,
    ) -> Result<T, TaskError> {
        // The scope joins the worker outside Drop, including during unwinding.
        thread::scope(|scope| {
            let (cleanup, jobs) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
            thread::Builder::new()
                .spawn_scoped(scope, move || {
                    for job in jobs {
                        job();
                    }
                })
                .map_err(|err| TaskError::Io("starting temporary directory cleanup".into(), err))?;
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

    fn create() -> Result<PathBuf, TaskError> {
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
    use super::TempDir;
    use std::os::unix::fs::PermissionsExt;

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
            Err(super::TaskError::Validation("test failure".into()))
        });
        assert!(result.is_err());
        assert!(!removed.unwrap().exists());
    }
}
