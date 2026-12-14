//! Bounded cancel-safe NDJSON wire framing helpers and protocol error mapping.

use std::io;

pub use harn_protocol::{BoundedLineReader, LineReadError as FramingError};
use harn_protocol::{ProtocolError, RpcErrorObject, RpcFrame, encode_ndjson_line};
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt as _};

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

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use harn_protocol::{
        RPC_CODE_INVALID_PARAMS, RPC_CODE_INVALID_REQUEST, RPC_CODE_PARSE_ERROR, decode_frame,
    };
    use tokio::io::BufReader;

    use super::*;

    #[tokio::test]
    async fn read_ndjson_line_bounded_delegates_to_shared_reader() {
        let mut reader = BufReader::new(Cursor::new(b"hello\r\nworld\n".as_slice()));
        assert_eq!(
            read_ndjson_line_bounded(&mut reader, 10).await.unwrap(),
            Some("hello".to_owned())
        );
        assert_eq!(
            read_ndjson_line_bounded(&mut reader, 10).await.unwrap(),
            Some("world".to_owned())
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
