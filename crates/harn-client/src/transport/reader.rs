//! Routes inbound frames in wire order while periodically yielding to local consumers.

use std::io;

use harn_protocol::{BoundedLineReader, LineReadError, RpcFrame, RpcResponse, decode_frame};
use tokio::io::BufReader;
use tokio::net::unix::OwnedReadHalf;

use super::{ServerNotification, Shared};
use crate::{ConnectionError, IoOperation};

/// Retains the handshake buffer across the transition to the read task.
pub(super) type Reader = BoundedLineReader<BufReader<OwnedReadHalf>>;

/// Shares the current thread with receivers during bursts of small cached frames.
const READER_YIELD_FRAME_BATCH: usize = 32;
/// Also yields after a large payload even if the frame count is low.
const READER_YIELD_BYTE_BATCH: usize = 1024 * 1024;

/// Routes responses without blocking on notification consumers.
pub(super) async fn run(mut reader: Reader, shared: &Shared) -> Result<(), ConnectionError> {
    let mut frames = 0;
    let mut bytes = 0;
    loop {
        let (response, len) = next(&mut reader, shared).await?;
        if let Some(response) = response {
            shared.respond(response)?;
        }
        frames += 1;
        bytes += len;
        if frames >= READER_YIELD_FRAME_BATCH || bytes >= READER_YIELD_BYTE_BATCH {
            tokio::task::yield_now().await;
            frames = 0;
            bytes = 0;
        }
    }
}

/// Delivers one notification or returns a response and the line's wire payload length.
pub(super) async fn next(
    reader: &mut Reader,
    shared: &Shared,
) -> Result<(Option<RpcResponse>, usize), ConnectionError> {
    let line = reader
        .next_line()
        .await?
        .ok_or(ConnectionError::UnexpectedEof)?;
    let frame = decode_frame(&line).map_err(|source| ConnectionError::Protocol { source })?;
    let len = line.len();
    match frame {
        RpcFrame::Request(req) => Err(ConnectionError::UnexpectedServerRequest {
            server_method: req.method,
        }),
        RpcFrame::Notification(raw) => {
            shared.notify(ServerNotification::decode(raw)?, len)?;
            Ok((None, len))
        }
        RpcFrame::Response(response) => Ok((Some(response), len)),
    }
}

impl From<LineReadError> for ConnectionError {
    fn from(err: LineReadError) -> Self {
        match err {
            LineReadError::FrameTooLarge { max } => ConnectionError::FrameTooLarge { max },
            LineReadError::InvalidUtf8(utf8) => ConnectionError::InvalidUtf8(utf8),
            LineReadError::Io(source) => ConnectionError::Io {
                operation: IoOperation::Read,
                source,
            },
            other => ConnectionError::Io {
                operation: IoOperation::Read,
                source: io::Error::other(other.to_string()),
            },
        }
    }
}
