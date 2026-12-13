//! Bounded cancel-safe NDJSON wire framing helpers and protocol error mapping.

use std::io;
use std::string::FromUtf8Error;

use harn_protocol::{ProtocolError, RpcErrorObject, RpcFrame, encode_ndjson_line};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// Failure encountered while reading a bounded NDJSON line from an async stream.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FramingError {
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
/// [`Self::next_line`] future inside `tokio::select!` (for example, when preempted by outbound
/// server push notifications) never discards bytes already consumed from the underlying
/// [`AsyncBufRead`] stream.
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
    /// Returns [`FramingError::FrameTooLarge`] if the line exceeds `max_payload_bytes`,
    /// [`FramingError::InvalidUtf8`] if the line contains invalid UTF-8 bytes, or
    /// [`FramingError::Io`] on underlying reader errors.
    pub async fn next_line(&mut self) -> Result<Option<String>, FramingError> {
        let max_with_cr = self.max_payload_bytes.saturating_add(1);

        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                if self.buf.len() > self.max_payload_bytes {
                    self.buf.clear();
                    return Err(FramingError::FrameTooLarge {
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
                    return Err(FramingError::FrameTooLarge {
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
                return Err(FramingError::FrameTooLarge {
                    max: self.max_payload_bytes,
                });
            }

            self.buf.extend_from_slice(available);
            let consumed = available.len();
            self.reader.consume(consumed);
        }
    }
}

/// Reads one NDJSON line without buffering more than `max_payload_bytes + 1` bytes.
///
/// Convenience wrapper for single-shot reads outside `tokio::select!`. For cancel-safe reads
/// multiplexed with outbound server pushes, construct [`BoundedLineReader`] instead.
///
/// # Errors
///
/// Returns [`FramingError::FrameTooLarge`] if the line payload exceeds `max_payload_bytes`,
/// [`FramingError::InvalidUtf8`] if the line contains invalid UTF-8 bytes, or [`FramingError::Io`]
/// on underlying reader errors.
pub async fn read_ndjson_line_bounded<R>(
    reader: &mut R,
    max_payload_bytes: usize,
) -> Result<Option<String>, FramingError>
where
    R: AsyncBufRead + Unpin,
{
    let mut bounded = BoundedLineReader::new(reader, max_payload_bytes);
    bounded.next_line().await
}

/// Encodes `frame` as a single NDJSON line and flushes it to `writer`.
///
/// # Errors
///
/// Returns [`io::Error`] if frame encoding fails (wrapped as `InvalidData`) or writing/flushing
/// to the socket fails.
pub(crate) async fn write_rpc_frame<W>(writer: &mut W, frame: &RpcFrame) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let line =
        encode_ndjson_line(frame).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await
}

/// Maps a [`ProtocolError`] from frame decoding into the corresponding JSON-RPC 2.0 error object.
#[must_use]
pub fn map_protocol_error(err: &ProtocolError) -> RpcErrorObject {
    match err {
        ProtocolError::Json(_) => RpcErrorObject::parse_error(err.to_string()),
        ProtocolError::InvalidId { .. } => RpcErrorObject::invalid_params(err.to_string()),
        // FrameTooLarge, EmbeddedNewline, InvalidJsonRpcVersion, InvalidFrame, and future variants.
        _ => RpcErrorObject::invalid_request(err.to_string()),
    }
}

const _: () = {
    const fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error_bounds::<FramingError>();
};

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use harn_protocol::{
        RPC_CODE_INVALID_PARAMS, RPC_CODE_INVALID_REQUEST, RPC_CODE_PARSE_ERROR, decode_frame,
    };
    use tokio::io::{AsyncRead, BufReader, ReadBuf};

    use super::*;

    /// Reader yielding tiny fixed chunks to exercise split-delimiter boundary behavior.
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

    /// Reader yielding one byte per poll with intervening `Pending` wakes to test cancel safety.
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
        let mut reader = BufReader::with_capacity(4, Cursor::new(input.as_slice()));

        assert_eq!(
            read_ndjson_line_bounded(&mut reader, 10).await.unwrap(),
            Some("0123456789".to_owned())
        );
        assert_eq!(
            read_ndjson_line_bounded(&mut reader, 10).await.unwrap(),
            Some("0123456789".to_owned())
        );
        assert_eq!(
            read_ndjson_line_bounded(&mut reader, 10).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn handles_crlf_split_across_reads_at_exact_limit() {
        let reader_inner = ChunkedReader {
            data: b"0123456789\r\n".to_vec(),
            offset: 0,
            chunk_size: 11,
        };
        let mut reader = BufReader::with_capacity(11, reader_inner);

        let line = read_ndjson_line_bounded(&mut reader, 10).await.unwrap();
        assert_eq!(line.as_deref(), Some("0123456789"));
    }

    #[tokio::test]
    async fn rejects_trailing_cr_followed_by_eof_over_limit() {
        let mut reader = BufReader::new(Cursor::new(b"0123456789\r".as_slice()));
        let err = read_ndjson_line_bounded(&mut reader, 10).await.unwrap_err();
        assert!(matches!(err, FramingError::FrameTooLarge { max: 10 }));
    }

    #[tokio::test]
    async fn rejects_oversized_stream_without_buffering_unbounded_bytes() {
        let oversized = vec![b'x'; 1024 * 1024];
        let mut reader = BufReader::with_capacity(64, Cursor::new(oversized));

        let err = read_ndjson_line_bounded(&mut reader, 16).await.unwrap_err();
        assert!(matches!(err, FramingError::FrameTooLarge { max: 16 }));
    }

    #[tokio::test]
    async fn rejects_invalid_utf8_line() {
        let mut reader = BufReader::new(Cursor::new(b"\xff\xfe\n".as_slice()));
        let err = read_ndjson_line_bounded(&mut reader, 16).await.unwrap_err();
        assert!(matches!(err, FramingError::InvalidUtf8(_)));
    }

    #[tokio::test]
    async fn accepts_final_line_without_trailing_newline() {
        let mut reader = BufReader::new(Cursor::new(b"hello".as_slice()));
        assert_eq!(
            read_ndjson_line_bounded(&mut reader, 10).await.unwrap(),
            Some("hello".to_owned())
        );
        assert_eq!(
            read_ndjson_line_bounded(&mut reader, 10).await.unwrap(),
            None
        );
    }

    #[test]
    fn maps_protocol_errors_to_expected_jsonrpc_codes() {
        let parse_err = decode_frame("{invalid").unwrap_err();
        assert_eq!(map_protocol_error(&parse_err).code, RPC_CODE_PARSE_ERROR);

        let version_err = decode_frame(r#"{"jsonrpc":"1.0","id":1,"method":"a"}"#).unwrap_err();
        assert_eq!(
            map_protocol_error(&version_err).code,
            RPC_CODE_INVALID_REQUEST
        );

        let frame_err = decode_frame(r#"{"jsonrpc":"2.0"}"#).unwrap_err();
        assert_eq!(
            map_protocol_error(&frame_err).code,
            RPC_CODE_INVALID_REQUEST
        );

        let id_err = harn_protocol::ThreadId::try_new("").unwrap_err();
        assert_eq!(map_protocol_error(&id_err).code, RPC_CODE_INVALID_PARAMS);
    }
}
