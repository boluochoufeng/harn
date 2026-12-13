//! Bounded cancel-safe NDJSON reading and subprocess stderr diagnostics.

use std::io;
use std::process::ExitStatus;
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _};
use tokio::process::ChildStderr;
use tokio::task::JoinHandle;

use crate::error::DriverError;

/// Maximum bytes retained from the tail of a child process's stderr stream for diagnostics.
const MAX_STDERR_TAIL_BYTES: usize = 8 * 1024;

/// Maximum time waited for a stderr drainer task after the child has exited (protects against
/// grandchildren holding an inherited stderr pipe open).
const STDERR_JOIN_TIMEOUT: Duration = Duration::from_millis(200);

/// Failure encountered while reading a bounded NDJSON line from a subprocess stream.
#[derive(Debug)]
pub(crate) enum LineReadError {
    FrameTooLarge { max: usize },
    InvalidUtf8(std::string::FromUtf8Error),
    Io(io::Error),
}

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
        }
    }
}

/// Cancel-safe bounded NDJSON line reader.
///
/// Storing the partial-line buffer on `self` guarantees that dropping a pending
/// [`Self::next_line`] future inside `tokio::select!` never loses bytes already consumed from the
/// underlying [`AsyncBufRead`] stream.
pub(crate) struct BoundedLineReader<R> {
    reader: R,
    buf: Vec<u8>,
    max_payload_bytes: usize,
}

impl<R> BoundedLineReader<R>
where
    R: AsyncBufRead + Unpin,
{
    pub(crate) const fn new(reader: R, max_payload_bytes: usize) -> Self {
        Self {
            reader,
            buf: Vec::new(),
            max_payload_bytes,
        }
    }

    /// Reads one bounded `\n` or `\r\n` terminated line, returning `Ok(None)` on clean EOF.
    ///
    /// Cancel-safe: every `.await` is strictly `self.reader.fill_buf().await`, which does not
    /// advance the reader cursor until the subsequent synchronous `consume()` call.
    pub(crate) async fn next_line(&mut self) -> Result<Option<String>, LineReadError> {
        let max_with_cr = self.max_payload_bytes.saturating_add(1);

        loop {
            let available = self.reader.fill_buf().await.map_err(LineReadError::Io)?;
            if available.is_empty() {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                if self.buf.len() > self.max_payload_bytes {
                    self.buf.clear();
                    return Err(LineReadError::FrameTooLarge {
                        max: self.max_payload_bytes,
                    });
                }
                let bytes = std::mem::take(&mut self.buf);
                return String::from_utf8(bytes)
                    .map(Some)
                    .map_err(LineReadError::InvalidUtf8);
            }

            if let Some(nl_pos) = available.iter().position(|&byte| byte == b'\n') {
                let has_cr = if nl_pos > 0 {
                    available[nl_pos - 1] == b'\r'
                } else {
                    self.buf.last().copied() == Some(b'\r')
                };

                let total_before_nl = self.buf.len().saturating_add(nl_pos);
                let payload_len = if has_cr {
                    total_before_nl.saturating_sub(1)
                } else {
                    total_before_nl
                };

                if payload_len > self.max_payload_bytes {
                    self.reader.consume(nl_pos + 1);
                    self.buf.clear();
                    return Err(LineReadError::FrameTooLarge {
                        max: self.max_payload_bytes,
                    });
                }

                self.buf.extend_from_slice(&available[..nl_pos]);
                self.reader.consume(nl_pos + 1);
                if has_cr {
                    self.buf.pop();
                }
                let bytes = std::mem::take(&mut self.buf);
                return String::from_utf8(bytes)
                    .map(Some)
                    .map_err(LineReadError::InvalidUtf8);
            }

            let new_len = self.buf.len().saturating_add(available.len());
            let trailing_cr_only =
                new_len == max_with_cr && available.last().copied() == Some(b'\r');
            if new_len > self.max_payload_bytes && !trailing_cr_only {
                self.buf.clear();
                return Err(LineReadError::FrameTooLarge {
                    max: self.max_payload_bytes,
                });
            }

            self.buf.extend_from_slice(available);
            let consumed = available.len();
            self.reader.consume(consumed);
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

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, BufReader, ReadBuf};

    use super::*;

    struct DelayedOneByteReader {
        data: Vec<u8>,
        offset: usize,
        yield_next: bool,
    }

    impl AsyncRead for DelayedOneByteReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.offset >= self.data.len() {
                return Poll::Ready(Ok(()));
            }
            if self.yield_next {
                self.yield_next = false;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            self.yield_next = true;
            buf.put_slice(&self.data[self.offset..=self.offset]);
            self.offset += 1;
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn bounded_line_reader_is_cancel_safe_across_select_drops() {
        let input = b"{\"id\":1,\"result\":{}}\r\n{\"id\":2,\"result\":{}}\n".to_vec();
        let inner = DelayedOneByteReader {
            data: input,
            offset: 0,
            yield_next: false,
        };
        let mut reader = BoundedLineReader::new(BufReader::with_capacity(2, inner), 1024);

        let mut lines = Vec::new();
        while lines.len() < 2 {
            tokio::select! {
                biased;
                () = tokio::task::yield_now() => {
                    // Intentionally cancel `next_line()` mid-frame to prove no bytes are lost.
                }
                res = reader.next_line() => {
                    if let Some(line) = res.unwrap() {
                        lines.push(line);
                    }
                }
            }
        }
        assert_eq!(lines[0], "{\"id\":1,\"result\":{}}");
        assert_eq!(lines[1], "{\"id\":2,\"result\":{}}");
        assert!(reader.next_line().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn bounded_line_reader_rejects_oversized_lines() {
        let oversized = vec![b'x'; 256];
        let mut reader =
            BoundedLineReader::new(BufReader::with_capacity(16, Cursor::new(oversized)), 32);
        let err = reader.next_line().await.unwrap_err();
        assert!(matches!(err, LineReadError::FrameTooLarge { max: 32 }));
    }
}
