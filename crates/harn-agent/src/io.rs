//! Bounded cancel-safe NDJSON reading and subprocess lifecycle management.

use std::io;
use std::process::ExitStatus;
use std::time::Duration;

pub(crate) use harn_protocol::{BoundedLineReader, LineReadError};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

use crate::error::DriverError;

/// Owned agent subprocess isolated in its own Unix process group (`PGID == leader_pid`) so
/// graceful close, crash recovery, timeout escalation, and non-blocking `Drop` terminate
/// same-group descendants and reap the leader without PID-reuse hazards.
pub(crate) struct ProcessGroupChild {
    child: Child,
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
}

impl ProcessGroupChild {
    /// Spawns `cmd` as the leader of a dedicated Unix process group with `kill_on_drop(true)`.
    ///
    /// # Errors
    ///
    /// Propagates process launch failures.
    pub(crate) fn spawn(mut cmd: Command) -> io::Result<Self> {
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let child = cmd.spawn()?;
        #[cfg(unix)]
        let group = child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id.cast_signed()));
        Ok(Self {
            child,
            #[cfg(unix)]
            group,
        })
    }

    /// Transfers the piped stdin handle to the transport.
    pub(crate) fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// Transfers the piped stdout handle to the transport.
    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// Transfers the piped stderr handle to the transport.
    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Identifies the leader while its process group remains pinned.
    #[cfg(unix)]
    pub(crate) const fn process_group_leader(&self) -> Option<rustix::process::Pid> {
        self.group
    }

    /// Sends `SIGKILL` to the isolated process group while the leader PID is still un-reaped
    /// (pinning the PGID in the kernel process table so no unrelated process can reuse it).
    pub(crate) fn kill_group(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take()
            && let Err(err) =
                rustix::process::kill_process_group(group, rustix::process::Signal::KILL)
            && err != rustix::io::Errno::SRCH
        {
            tracing::debug!(
                pgid = group.as_raw_nonzero().get(),
                error = %err,
                "failed to signal agent process group"
            );
        }
    }

    /// Closes stdin, waits up to `shutdown_timeout` for cooperative leader exit without reaping,
    /// sweeps any surviving same-group descendants, and then reaps the leader.
    ///
    /// # Errors
    ///
    /// Reports failures to terminate or reap the process.
    pub(crate) async fn terminate_gracefully(
        &mut self,
        stdin: &mut Option<ChildStdin>,
        shutdown_timeout: Duration,
    ) -> Result<Option<ExitStatus>, DriverError> {
        if let Some(mut handle) = stdin.take() {
            let _ = handle.shutdown().await;
        }

        #[cfg(unix)]
        {
            if let Some(leader) = self.group {
                wait_for_leader_exit_unreaped(leader, shutdown_timeout).await;
                // Leader is still un-reaped (either running or zombie), so `leader` pins the PGID:
                // `force_kill_and_reap` sweeps any surviving same-group descendants without
                // altering a zombie leader's exit status, falls back to `start_kill`, and reaps.
                return self.force_kill_and_reap().await;
            }
        }

        if let Ok(Some(status)) = self.child.try_wait() {
            return Ok(Some(status));
        }

        if let Ok(wait_res) = tokio::time::timeout(shutdown_timeout, self.child.wait()).await {
            return wait_res.map(Some).map_err(|err| DriverError::Runtime {
                message: format!("failed waiting for agent exit: {err}"),
            });
        }

        self.force_kill_and_reap().await
    }

    /// Immediately kills the isolated process group (and direct child) and awaits leader reaping
    /// so no leader zombie or surviving same-group descendant remains.
    ///
    /// # Errors
    ///
    /// Reports failures to kill or reap the leader.
    pub(crate) async fn force_kill_and_reap(&mut self) -> Result<Option<ExitStatus>, DriverError> {
        // Signal the process group BEFORE reaping so the leader PID cannot be reused first.
        self.kill_group();
        if let Ok(Some(status)) = self.child.try_wait() {
            return Ok(Some(status));
        }
        if let Err(err) = self.child.start_kill()
            && err.kind() != io::ErrorKind::InvalidInput
        {
            return Err(DriverError::Runtime {
                message: format!("failed to kill agent process: {err}"),
            });
        }
        self.child
            .wait()
            .await
            .map(Some)
            .map_err(|err| DriverError::Runtime {
                message: format!("failed to reap agent process: {err}"),
            })
    }
}

impl Drop for ProcessGroupChild {
    fn drop(&mut self) {
        // Non-blocking, infallible process-tree kill before `Child`'s `kill_on_drop` runs.
        self.kill_group();
        if self.child.id().is_some() {
            let _ = self.child.start_kill();
        }
    }
}

/// Waits until `leader` exits while leaving it un-reaped (`WNOWAIT`), returning `true` only when
/// `waitid` confirms leader exit and `false` if signal delivery or `waitid` is unavailable.
///
/// Cancel-safe: holds no mutable wait state across awaits because `sigchld` remains registered on
/// the caller and `waitid(WNOHANG | WNOWAIT)` re-checks kernel state on every poll.
#[cfg(unix)]
pub(crate) async fn await_leader_exit_unreaped(
    sigchld: &mut tokio::signal::unix::Signal,
    leader: rustix::process::Pid,
) -> bool {
    loop {
        match rustix::process::waitid(
            rustix::process::WaitId::Pid(leader),
            rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOHANG
                | rustix::process::WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if sigchld.recv().await.is_none() {
                    return false;
                }
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => {
                tracing::debug!(
                    pid = leader.as_raw_nonzero().get(),
                    error = %err,
                    "non-reaping waitid failed for agent leader"
                );
                return false;
            }
        }
    }
}

/// Waits up to `timeout` for `leader` to exit while leaving it un-reaped (`WNOWAIT`) so its
/// process group ID stays pinned in the kernel process table until the group is swept.
#[cfg(unix)]
async fn wait_for_leader_exit_unreaped(leader: rustix::process::Pid, timeout: Duration) {
    let mut sigchld = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child()) {
        Ok(sig) => sig,
        Err(err) => {
            tracing::debug!(error = %err, "failed to register SIGCHLD handler for agent teardown");
            return;
        }
    };
    let _ = tokio::time::timeout(timeout, await_leader_exit_unreaped(&mut sigchld, leader)).await;
}

/// Maximum bytes retained from the tail of a child process's stderr stream for diagnostics.
const MAX_STDERR_TAIL_BYTES: usize = 8 * 1024;

/// Maximum time waited for a stderr drainer task after the child has exited (protects against
/// grandchildren holding an inherited stderr pipe open).
const STDERR_JOIN_TIMEOUT: Duration = Duration::from_millis(200);

impl From<LineReadError> for DriverError {
    fn from(err: LineReadError) -> Self {
        match err {
            LineReadError::FrameTooLarge { max } => Self::protocol(format!(
                "agent stdout frame exceeds maximum size of {max} bytes"
            )),
            LineReadError::InvalidUtf8(utf8) => {
                Self::protocol(format!("agent stdout frame is not valid UTF-8: {utf8}"))
            }
            LineReadError::Io(io_err) => Self::Runtime {
                message: format!("failed to read agent stdout: {io_err}"),
            },
            other => Self::protocol(format!("failed to read agent stdout frame: {other}")),
        }
    }
}

/// Background stderr drainer retaining a bounded diagnostic tail without deadlocking pipe buffers.
pub(crate) struct StderrDrainer {
    handle: Option<JoinHandle<String>>,
}

impl StderrDrainer {
    pub(crate) fn spawn(mut stderr: ChildStderr) -> Self {
        let handle = tokio::spawn(async move {
            let mut tail = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(read) => {
                        append_bounded_tail(&mut tail, &chunk[..read], MAX_STDERR_TAIL_BYTES);
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "agent stderr read stopped");
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&tail).trim().to_owned();
            if !text.is_empty() {
                tracing::debug!(stderr_bytes = text.len(), "agent stderr drained");
            }
            text
        });
        Self {
            handle: Some(handle),
        }
    }

    pub(crate) async fn collect_tail(&mut self) -> String {
        let Some(mut handle) = self.handle.take() else {
            return String::new();
        };
        if let Ok(joined) = tokio::time::timeout(STDERR_JOIN_TIMEOUT, &mut handle).await {
            joined.unwrap_or_default()
        } else {
            handle.abort();
            String::new()
        }
    }
}

impl Drop for StderrDrainer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn append_bounded_tail(tail: &mut Vec<u8>, chunk: &[u8], limit: usize) {
    if chunk.len() >= limit {
        tail.clear();
        tail.extend_from_slice(&chunk[chunk.len() - limit..]);
        return;
    }
    let overflow = tail.len().saturating_add(chunk.len()).saturating_sub(limit);
    if overflow > 0 {
        tail.drain(..overflow);
    }
    tail.extend_from_slice(chunk);
}

/// Formats an exit status and optional stderr tail into a concise diagnostic suffix.
pub(crate) fn format_exit_diagnostic(status: Option<ExitStatus>, stderr_tail: &str) -> String {
    let status_part = status.map_or_else(
        || "exit status unknown".to_owned(),
        |code| format!("exit status {code}"),
    );
    if stderr_tail.is_empty() {
        status_part
    } else {
        format!("{status_part}; stderr: {stderr_tail}")
    }
}

pub(crate) fn attach_stderr_if_runtime(
    err: DriverError,
    status: Option<ExitStatus>,
    stderr_tail: &str,
) -> DriverError {
    match err {
        DriverError::Runtime { message } if !stderr_tail.is_empty() || status.is_some() => {
            DriverError::Runtime {
                message: format!(
                    "{message} ({})",
                    format_exit_diagnostic(status, stderr_tail)
                ),
            }
        }
        other => other,
    }
}
