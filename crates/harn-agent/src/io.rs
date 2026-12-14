//! Bounded cancel-safe NDJSON reading and subprocess stderr diagnostics.

use std::process::ExitStatus;
use std::time::Duration;

pub(crate) use harn_protocol::{BoundedLineReader, LineReadError};
use tokio::io::AsyncReadExt as _;
use tokio::process::ChildStderr;
use tokio::task::JoinHandle;

use crate::error::DriverError;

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
