//! Codex-specific NDJSON writes, process teardown, and version parsing.

use std::io;
use std::process::ExitStatus;
use std::time::Duration;

use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::codex::frame::{CodexOutboundFrame, encode_outbound_line};
use crate::error::DriverError;

/// Owned Codex subprocess isolated in its own Unix process group (`PGID == leader_pid`) so
/// graceful close, crash recovery, timeout escalation, and non-blocking `Drop` terminate
/// same-group descendants and reap the leader without PID-reuse hazards.
pub(crate) struct ProcessGroupChild {
    child: Child,
    #[cfg(unix)]
    group: Option<rustix::process::Pid>,
}

impl ProcessGroupChild {
    /// Spawns `cmd` as the leader of a dedicated Unix process group with `kill_on_drop(true)`.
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

    pub(crate) fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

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
                "failed to signal codex process group"
            );
        }
    }

    /// Closes stdin, waits up to `shutdown_timeout` for cooperative leader exit without reaping,
    /// sweeps any surviving same-group descendants, and then reaps the leader.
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
                message: format!("failed waiting for codex app-server exit: {err}"),
            });
        }

        self.force_kill_and_reap().await
    }

    /// Immediately kills the isolated process group (and direct child) and awaits leader reaping
    /// so no leader zombie or surviving same-group descendant remains.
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
                message: format!("failed to kill codex app-server process: {err}"),
            });
        }
        self.child
            .wait()
            .await
            .map(Some)
            .map_err(|err| DriverError::Runtime {
                message: format!("failed to reap codex app-server process: {err}"),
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
                    "non-reaping waitid failed for codex leader"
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
            tracing::debug!(error = %err, "failed to register SIGCHLD handler for codex teardown");
            return;
        }
    };
    let _ = tokio::time::timeout(timeout, await_leader_exit_unreaped(&mut sigchld, leader)).await;
}

/// Encodes and flushes a single [`CodexOutboundFrame`] line to an async writer within `timeout`.
pub(crate) async fn write_outbound_frame_with_timeout<W>(
    writer: &mut W,
    frame: &CodexOutboundFrame,
    timeout: Duration,
) -> Result<(), DriverError>
where
    W: AsyncWrite + Unpin,
{
    let line = encode_outbound_line(frame)?;
    let write_fut = async {
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|err| DriverError::Runtime {
                message: format!("failed to write frame to codex stdin: {err}"),
            })?;
        writer.flush().await.map_err(|err| DriverError::Runtime {
            message: format!("failed to flush codex stdin: {err}"),
        })
    };
    tokio::time::timeout(timeout, write_fut)
        .await
        .map_err(|_| DriverError::Runtime {
            message: format!("timed out writing frame to codex stdin after {timeout:?}"),
        })?
}

/// Extracts a concise CLI version token from Codex's `initialize.userAgent` string (for example,
/// `"harn/0.174.0 (Ubuntu ...)"` -> `"0.174.0"`).
#[must_use]
pub(crate) fn extract_cli_version(user_agent: Option<&str>) -> Option<String> {
    let trimmed = user_agent?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let first_token = trimmed.split_whitespace().next()?;
    if let Some((_, version)) = first_token.split_once('/')
        && !version.is_empty()
    {
        return Some(version.to_owned());
    }
    Some(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_cli_version_from_user_agent() {
        assert_eq!(
            extract_cli_version(Some("harn/0.174.0 (Ubuntu 26.4.0; x86_64) dumb")),
            Some("0.174.0".to_owned())
        );
        assert_eq!(
            extract_cli_version(Some("codex-cli/0.173.0")),
            Some("0.173.0".to_owned())
        );
        assert_eq!(
            extract_cli_version(Some("custom-agent")),
            Some("custom-agent".to_owned())
        );
        assert_eq!(extract_cli_version(Some("   ")), None);
        assert_eq!(extract_cli_version(None), None);
    }
}
