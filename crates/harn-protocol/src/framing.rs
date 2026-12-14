//! Cancel-safe bounded NDJSON line reader shared across daemon, CLI, and agent drivers.

use std::io;
use std::string::FromUtf8Error;

use tokio::io::{AsyncBufRead, AsyncBufReadExt as _};

/// Failure encountered while reading a bounded NDJSON line from an async stream.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LineReadError {
    /// Incoming line payload exceeded the allowed byte limit before a newline was reached.
    #[error("incoming ndjson frame exceeds maximum size of {max} bytes")]
    FrameTooLarge {
        /// Configured maximum UTF-8 payload byte length.
        max: usize,
    },

    /// Incoming bytes were not valid UTF-8.
    #[error("incoming ndjson frame is not valid utf-8: {0}")]
    InvalidUtf8(#[from] FromUtf8Error),

    /// Underlying stream I/O failure.
    #[error("stream i/o error: {0}")]
    Io(#[from] io::Error),
}

/// Cancel-safe bounded NDJSON line reader.
///
/// Storing the partial-line buffer on `self` guarantees that dropping a pending
/// [`Self::next_line`] future inside `tokio::select!` never discards bytes already consumed from
/// the underlying [`AsyncBufRead`] stream.
#[derive(Debug)]
pub struct BoundedLineReader<R> {
    reader: R,
    buf: Vec<u8>,
    max_payload_bytes: usize,
}

impl<R> BoundedLineReader<R>
where
    R: AsyncBufRead + Unpin,
{
    /// Creates a bounded line reader enforcing a `max_payload_bytes` UTF-8 line limit.
    #[must_use]
    pub const fn new(reader: R, max_payload_bytes: usize) -> Self {
        Self {
            reader,
            buf: Vec::new(),
            max_payload_bytes,
        }
    }

    /// Reads one bounded `\n` or `\r\n` terminated NDJSON line, returning `Ok(None)` on clean EOF.
    ///
    /// # Cancel safety
    ///
    /// This method is cancel safe: every `.await` point is strictly `self.reader.fill_buf().await`,
    /// and any bytes already consumed into `self.buf` remain buffered across cancellations.
    ///
    /// # Errors
    ///
    /// Returns [`LineReadError::FrameTooLarge`] if the line exceeds `max_payload_bytes`,
    /// [`LineReadError::InvalidUtf8`] if the line contains invalid UTF-8 bytes, or
    /// [`LineReadError::Io`] on underlying reader errors.
    pub async fn next_line(&mut self) -> Result<Option<String>, LineReadError> {
        let max_with_cr = self.max_payload_bytes.saturating_add(1);

        loop {
            let available = self.reader.fill_buf().await?;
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
                return Ok(Some(String::from_utf8(bytes)?));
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
                return Ok(Some(String::from_utf8(bytes)?));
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

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<LineReadError>();
};

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, BufReader, ReadBuf};

    use super::*;

    struct ChunkedReader {
        data: Vec<u8>,
        offset: usize,
        chunk_size: usize,
    }

    impl AsyncRead for ChunkedReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.offset >= self.data.len() {
                return Poll::Ready(Ok(()));
            }
            let remaining = self.data.len() - self.offset;
            let take = remaining.min(self.chunk_size).min(buf.remaining());
            buf.put_slice(&self.data[self.offset..self.offset + take]);
            self.offset += take;
            Poll::Ready(Ok(()))
        }
    }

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
    async fn bounded_line_reader_is_cancel_safe_across_select_preemptions() {
        let input = b"{\"id\":1,\"method\":\"a\"}\r\n{\"id\":2,\"method\":\"b\"}\n".to_vec();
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
        assert_eq!(lines[0], "{\"id\":1,\"method\":\"a\"}");
        assert_eq!(lines[1], "{\"id\":2,\"method\":\"b\"}");
        assert!(reader.next_line().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn reads_exact_limit_with_lf_and_crlf() {
        let input = b"0123456789\n0123456789\r\n";
        let mut reader = BoundedLineReader::new(
            BufReader::with_capacity(4, Cursor::new(input.as_slice())),
            10,
        );

        assert_eq!(
            reader.next_line().await.unwrap(),
            Some("0123456789".to_owned())
        );
        assert_eq!(
            reader.next_line().await.unwrap(),
            Some("0123456789".to_owned())
        );
        assert_eq!(reader.next_line().await.unwrap(), None);
    }

    #[tokio::test]
    async fn handles_crlf_split_across_reads_at_exact_limit() {
        let reader_inner = ChunkedReader {
            data: b"0123456789\r\n".to_vec(),
            offset: 0,
            chunk_size: 11,
        };
        let mut reader = BoundedLineReader::new(BufReader::with_capacity(11, reader_inner), 10);

        let line = reader.next_line().await.unwrap();
        assert_eq!(line.as_deref(), Some("0123456789"));
    }

    #[tokio::test]
    async fn rejects_trailing_cr_followed_by_eof_over_limit() {
        let mut reader =
            BoundedLineReader::new(BufReader::new(Cursor::new(b"0123456789\r".as_slice())), 10);
        let err = reader.next_line().await.unwrap_err();
        assert!(matches!(err, LineReadError::FrameTooLarge { max: 10 }));
    }

    #[tokio::test]
    async fn rejects_oversized_stream_without_buffering_unbounded_bytes() {
        let oversized = vec![b'x'; 1024 * 1024];
        let mut reader =
            BoundedLineReader::new(BufReader::with_capacity(64, Cursor::new(oversized)), 16);

        let err = reader.next_line().await.unwrap_err();
        assert!(matches!(err, LineReadError::FrameTooLarge { max: 16 }));
    }

    #[tokio::test]
    async fn rejects_invalid_utf8_line() {
        let mut reader =
            BoundedLineReader::new(BufReader::new(Cursor::new(b"\xff\xfe\n".as_slice())), 16);
        let err = reader.next_line().await.unwrap_err();
        assert!(matches!(err, LineReadError::InvalidUtf8(_)));
    }

    #[tokio::test]
    async fn accepts_final_line_without_trailing_newline() {
        let mut reader =
            BoundedLineReader::new(BufReader::new(Cursor::new(b"hello".as_slice())), 10);
        assert_eq!(reader.next_line().await.unwrap(), Some("hello".to_owned()));
        assert_eq!(reader.next_line().await.unwrap(), None);
    }
}
