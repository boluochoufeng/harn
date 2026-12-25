//! Exercises the shipped CLI, daemon and desktop without touching the user's socket.

use std::fs::{self, File};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::{CLI, DAEMON, DESKTOP, GuiSmokeMode, extract};
use crate::error::{PathContext, TaskError};
use crate::process::{TempDir, capture_stdout, run_status};

/// Excludes developer tools and any host installation of Harn from smoke tests.
const SMOKE_PATH: &str = "/usr/bin:/bin";
/// Allows the desktop and daemon to initialize before failing the status probe.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// Spaces CLI connection attempts during startup.
const START_INTERVAL: Duration = Duration::from_millis(200);
/// Bounds process teardown after a successful shutdown request.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Spaces process liveness checks during shutdown.
const STOP_INTERVAL: Duration = Duration::from_millis(100);
/// Identifies the expected signal exit when the desktop has no handler.
const SIGTERM: i32 = 15;
/// Accepts the shell convention for reporting termination by SIGTERM.
const SIGTERM_EXIT: i32 = 128 + SIGTERM;

/// Runs both launch paths and reaps cleanup processes before the scratch directory disappears.
pub(super) fn run(
    stage: &Path,
    tmp: &TempDir,
    version: &str,
    mode: GuiSmokeMode,
) -> Result<(), TaskError> {
    let home = tmp.path().join("u");
    fs::create_dir(&home).at(&home)?;
    SmokeGuard {
        stage,
        tmp,
        home,
        harn_home: tmp.path().join("manual"),
        child: None,
    }
    .test(version, mode)
}

struct SmokeGuard<'a> {
    stage: &'a Path,
    tmp: &'a TempDir,
    home: PathBuf,
    harn_home: PathBuf,
    child: Option<Child>,
}

impl Drop for SmokeGuard<'_> {
    fn drop(&mut self) {
        // Reap the launcher before checking for a remaining isolated daemon.
        let child = self.child.take();
        let socket = self.socket();
        let mut cli = self.command(CLI);
        self.tmp.defer(move || {
            if let Some(mut child) = child {
                let _ = child.kill();
                let _ = child.wait();
            }
            if fs::symlink_metadata(socket).is_ok_and(|meta| meta.file_type().is_socket()) {
                let _ = cli.args(["daemon", "stop"]).status();
            }
        });
    }
}

impl SmokeGuard<'_> {
    fn test(&mut self, version: &str, mode: GuiSmokeMode) -> Result<(), TaskError> {
        for (program, name) in [(DAEMON, "harnd"), (CLI, "harn")] {
            let output = capture_stdout(self.command(program).arg("--version"))?;
            if output.trim_end_matches('\n') != format!("{name} {version}") {
                return Err(TaskError::Validation(format!(
                    "expected {name} {version}, got {output:?}"
                )));
            }
        }
        println!("Testing standalone CLI and daemon");
        self.launch(DAEMON, "manual.log")?;
        self.wait_for_status("manual")?;
        self.stop_daemon()?;
        let status = self.wait_for_exit()?;
        if !status.success() {
            return Err(TaskError::Validation(format!("harnd exited with {status}")));
        }
        if mode == GuiSmokeMode::Skip {
            println!("Skipping GUI smoke test");
            return Ok(());
        }

        println!("Testing bundled desktop launch and daemon survival");
        self.harn_home = self.tmp.path().join("h");
        self.launch(DESKTOP, "desktop.log")?;
        let status = self.wait_for_status("desktop")?;
        if !self.harn_home.join("logs/harnd.log").is_file() {
            return Err(TaskError::Validation("missing daemon log".into()));
        }
        let instance = extract(&status, "daemon.instance_id", None)?;
        let pid = extract(&status, "daemon.pid", Some("integer"))?;
        if instance.is_empty() || pid.parse::<std::num::NonZeroU32>().is_err() {
            return Err(TaskError::Validation(
                "invalid desktop daemon identity".into(),
            ));
        }
        let desktop = self
            .child
            .as_ref()
            .expect("desktop remains owned until reaped");
        run_status(
            Command::new("/bin/kill")
                .arg("-TERM")
                .arg(desktop.id().to_string()),
        )?;
        let exit = self.wait_for_exit()?;
        if !exit.success() && exit.signal() != Some(SIGTERM) && exit.code() != Some(SIGTERM_EXIT) {
            return Err(TaskError::Validation(format!(
                "unexpected desktop exit: {exit}"
            )));
        }
        let after = self.status()?;
        if extract(&after, "daemon.instance_id", None)? != instance {
            return Err(TaskError::Validation(
                "daemon changed after desktop exit".into(),
            ));
        }
        self.stop_daemon()?;
        wait_for_daemon_exit(&pid)
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(self.stage.join(program));
        if program == DESKTOP {
            cmd.env_clear();
        } else {
            cmd.env_remove("HARN_DAEMON_BIN")
                .env_remove("HARN_SOCKET")
                .env_remove("HARN_WS_LISTEN");
        }
        cmd.current_dir(self.tmp.path())
            .env("HARN_HOME", &self.harn_home)
            .env("HOME", &self.home)
            .env("PATH", SMOKE_PATH);
        cmd
    }

    fn launch(&mut self, program: &str, log_name: &str) -> Result<(), TaskError> {
        let path = self.tmp.path().join(log_name);
        let log = File::create(&path).at(&path)?;
        let child = self
            .command(program)
            .stdout(log.try_clone().at(&path)?)
            .stderr(log)
            .spawn()
            .at(&self.stage.join(program))?;
        self.child = Some(child);
        Ok(())
    }

    fn socket(&self) -> PathBuf {
        self.harn_home.join("run/harnd.sock")
    }

    fn status(&self) -> Result<PathBuf, TaskError> {
        let output = capture_stdout(self.command(CLI).args(["status", "--json"]))?;
        let path = self.tmp.path().join("status.json");
        fs::write(&path, output).at(&path)?;
        Ok(path)
    }

    fn wait_for_status(&mut self, origin: &str) -> Result<PathBuf, TaskError> {
        let deadline = Instant::now() + START_TIMEOUT;
        let status = loop {
            match self.status() {
                Ok(path) => break path,
                Err(err @ TaskError::Command { .. }) => {
                    let child = self
                        .child
                        .as_mut()
                        .expect("a launch precedes every readiness probe");
                    if Instant::now() >= deadline || child.try_wait().at(self.stage)?.is_some() {
                        return Err(err);
                    }
                    thread::sleep(START_INTERVAL);
                }
                Err(err) => return Err(err),
            }
        };
        let socket = self.socket();
        if !fs::symlink_metadata(&socket)
            .at(&socket)?
            .file_type()
            .is_socket()
        {
            return Err(TaskError::Validation(format!(
                "missing isolated socket {}",
                socket.display()
            )));
        }
        let executable = PathBuf::from(extract(&status, "daemon.executable_path", None)?);
        let daemon = self.stage.join(DAEMON);
        let actual = fs::metadata(&executable).at(&executable)?;
        let expected = fs::metadata(&daemon).at(&daemon)?;
        if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
            return Err(TaskError::Validation(format!(
                "wrong daemon executable: {}",
                executable.display()
            )));
        }
        if extract(&status, "daemon.launch_origin", None)? != origin {
            return Err(TaskError::Validation(format!("expected {origin} launch")));
        }
        Ok(status)
    }

    fn stop_daemon(&self) -> Result<(), TaskError> {
        run_status(self.command(CLI).args(["daemon", "stop"]))?;
        let socket = self.socket();
        if socket.try_exists().at(&socket)? {
            return Err(TaskError::Validation(
                "daemon socket remains after stop".into(),
            ));
        }
        Ok(())
    }

    fn wait_for_exit(&mut self) -> Result<ExitStatus, TaskError> {
        let deadline = Instant::now() + STOP_TIMEOUT;
        let child = self
            .child
            .as_mut()
            .expect("each launch has exactly one exit check");
        loop {
            if let Some(status) = child.try_wait().at(self.stage)? {
                self.child = None;
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(TaskError::Validation(format!(
                    "process {} did not exit",
                    child.id()
                )));
            }
            thread::sleep(STOP_INTERVAL);
        }
    }
}

fn wait_for_daemon_exit(pid: &str) -> Result<(), TaskError> {
    let deadline = Instant::now() + STOP_TIMEOUT;
    while Command::new("/bin/kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .at(Path::new("/bin/kill"))?
        .success()
    {
        if Instant::now() >= deadline {
            return Err(TaskError::Validation(format!(
                "harnd {pid} still running after stop"
            )));
        }
        thread::sleep(STOP_INTERVAL);
    }
    Ok(())
}
