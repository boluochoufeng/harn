//! Allocates request IDs in wire order and writes committed frames without per-call cancellation.

use std::io;

use harn_protocol::{RequestId, RpcFrame, RpcRequest, encode_ndjson_line};
use tokio::io::AsyncWriteExt;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;

use super::{HELLO_ID, Outbound, Shared};
use crate::{ClientError, ConnectionError, IoOperation};

/// Serializes outgoing frames until connection shutdown or a fatal write failure.
pub(super) async fn run(
    writer: &mut OwnedWriteHalf,
    queue: &mut mpsc::Receiver<Outbound>,
    shared: &Shared,
) -> Result<(), ConnectionError> {
    let mut last_id = HELLO_ID;
    while let Some(mut request) = queue.recv().await {
        if shared.error().is_some() {
            return Ok(());
        }
        if request.abandoned() {
            request.expire(shared);
            continue;
        }
        let Some(next) = last_id.checked_add(1) else {
            shared.fail(ConnectionError::RequestIdExhausted);
            return Ok(());
        };
        last_id = next;
        let id = RequestId::Int(next);
        let method = request.pending.method;
        let frame = RpcFrame::Request(RpcRequest::new(id.clone(), method, request.params.take()));
        let encoded = encode_ndjson_line(&frame);
        drop(frame);
        let line = match encoded {
            Ok(line) => line,
            Err(source) => {
                request
                    .pending
                    .reply
                    .reject(shared, ClientError::Encode { method, source });
                continue;
            }
        };
        if shared.register(id, request) {
            write(writer, &line).await?;
        }
    }
    Ok(())
}

/// Flushes a complete encoded line on the handshake or established socket.
pub(super) async fn write(writer: &mut OwnedWriteHalf, line: &str) -> Result<(), ConnectionError> {
    async {
        writer.write_all(line.as_bytes()).await?;
        writer.flush().await
    }
    .await
    .map_err(|source| ConnectionError::Io {
        operation: IoOperation::Write,
        source,
    })
}

/// Treats shutdown after peer disconnect as a successful local close.
pub(super) async fn shutdown(writer: &mut OwnedWriteHalf) -> io::Result<()> {
    match writer.shutdown().await {
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotConnected
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}
