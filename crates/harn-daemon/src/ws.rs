//! Loopback WebSocket JSON-RPC transport, Origin validation, and connection entrypoint.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use harn_protocol::{MAX_FRAME_BYTES, RpcFrame, encode_frame};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time;
use tokio_tungstenite::tungstenite::error::{
    CapacityError, Error as WsError, ProtocolError as WsProtocolError,
};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{self, StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async_with_config};

use crate::rpc::{FrameReadError, IncomingFrame, RpcFrameTransport, serve_transport};
use crate::runtime::DaemonRuntime;

/// Maximum time allowed for the HTTP-to-WebSocket upgrade handshake before dropping a stalled peer.
const WS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum time spent flushing a best-effort WebSocket Close frame during teardown.
const WS_CLOSE_TIMEOUT: Duration = Duration::from_millis(250);

/// Upgrades one accepted loopback TCP connection to WebSocket (validating `Origin` and frame size
/// bounds) and serves the shared JSON-RPC state machine until close or daemon shutdown.
pub(crate) async fn serve_ws_connection(
    stream: TcpStream,
    runtime: Arc<DaemonRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    if *shutdown_rx.borrow() {
        return;
    }

    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME_BYTES))
        .max_frame_size(Some(MAX_FRAME_BYTES));

    let handshake = accept_hdr_async_with_config(
        stream,
        |req: &Request, response: Response| match validate_request_origin(req) {
            Ok(()) => Ok(response),
            Err(err_resp) => Err(err_resp),
        },
        Some(ws_config),
    );

    let ws_stream = tokio::select! {
        res = time::timeout(WS_HANDSHAKE_TIMEOUT, handshake) => match res {
            Ok(Ok(ws)) => ws,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "websocket handshake rejected or failed");
                return;
            }
            Err(_) => {
                tracing::debug!("websocket handshake timed out");
                return;
            }
        },
        _ = shutdown_rx.changed() => {
            return;
        }
    };

    let transport = WsTransport { ws: ws_stream };
    serve_transport(transport, runtime, shutdown_rx).await;
}

struct WsTransport {
    ws: WebSocketStream<TcpStream>,
}

impl RpcFrameTransport for WsTransport {
    async fn next_frame(&mut self) -> Result<IncomingFrame, FrameReadError> {
        match self.ws.next().await {
            Some(Ok(Message::Text(text))) => {
                if text.len() > MAX_FRAME_BYTES {
                    return Err(FrameReadError::FrameTooLarge {
                        max: MAX_FRAME_BYTES,
                    });
                }
                Ok(IncomingFrame::Text(text.to_string()))
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => Ok(IncomingFrame::Control),
            Some(Ok(Message::Close(_))) => Ok(IncomingFrame::PeerClose),
            None => Ok(IncomingFrame::Eof),
            Some(Ok(Message::Binary(_))) => Err(FrameReadError::InvalidFrame(
                "binary websocket frames are not supported; send utf-8 json-rpc text".to_owned(),
            )),
            Some(Ok(Message::Frame(_))) => Ok(IncomingFrame::Control),
            Some(Err(WsError::ConnectionClosed | WsError::AlreadyClosed)) => Ok(IncomingFrame::Eof),
            Some(Err(WsError::Capacity(CapacityError::MessageTooLong { .. }))) => {
                Err(FrameReadError::FrameTooLarge {
                    max: MAX_FRAME_BYTES,
                })
            }
            Some(Err(WsError::Utf8(err))) => Err(FrameReadError::InvalidUtf8(err)),
            Some(Err(WsError::Io(io_err))) => Err(FrameReadError::Io(io_err)),
            Some(Err(WsError::Protocol(WsProtocolError::ResetWithoutClosingHandshake))) => {
                Ok(IncomingFrame::Eof)
            }
            Some(Err(other)) => Err(FrameReadError::Protocol(other.to_string())),
        }
    }

    async fn send_frame(&mut self, frame: &RpcFrame) -> io::Result<()> {
        let encoded =
            encode_frame(frame).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        self.ws
            .send(Message::Text(encoded.into()))
            .await
            .map_err(ws_err_to_io)
    }

    async fn flush_control(&mut self) -> io::Result<()> {
        self.ws.flush().await.map_err(ws_err_to_io)
    }

    async fn flush_peer_close(&mut self) {
        let _ = time::timeout(WS_CLOSE_TIMEOUT, self.ws.flush()).await;
    }

    async fn close(&mut self) {
        let _ = time::timeout(WS_CLOSE_TIMEOUT, self.ws.close(None)).await;
    }
}

fn ws_err_to_io(err: WsError) -> io::Error {
    match err {
        WsError::Io(io_err) => io_err,
        WsError::ConnectionClosed | WsError::AlreadyClosed => {
            io::Error::new(io::ErrorKind::BrokenPipe, err.to_string())
        }
        other => io::Error::other(other.to_string()),
    }
}

fn validate_request_origin(req: &Request) -> Result<(), ErrorResponse> {
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let Some(first) = origins.next() else {
        // Non-browser CLI / integration test clients omit Origin.
        return Ok(());
    };
    if origins.next().is_some() {
        return Err(forbidden_origin_response(
            "multiple Origin headers are not permitted",
        ));
    }

    match first.to_str() {
        Ok(origin) if is_allowed_ws_origin(origin) => Ok(()),
        _ => Err(forbidden_origin_response(
            "websocket Origin must be localhost, 127.0.0.1, or [::1]",
        )),
    }
}

fn forbidden_origin_response(message: &str) -> ErrorResponse {
    http::Response::builder()
        .status(StatusCode::FORBIDDEN)
        .body(Some(message.to_owned()))
        .expect("static 403 response builder is always valid")
}

/// Validates a browser `Origin` header against loopback HTTP(S) origins to mitigate CSWSH.
///
/// Accepts `http(s)://localhost[:port]`, `http(s)://127.0.0.1[:port]`, and
/// `http(s)://[::1][:port]`. Rejects `null`, non-HTTP(S) schemes, paths, userinfo, and
/// suffix-spoofed hostnames such as `localhost.evil.com`.
pub(crate) fn is_allowed_ws_origin(origin: &str) -> bool {
    let Some(authority) = strip_http_scheme(origin) else {
        return false;
    };
    if authority.is_empty() {
        return false;
    }

    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host_str, suffix)) = rest.split_once(']') else {
            return false;
        };
        let Ok(ip) = host_str.parse::<Ipv6Addr>() else {
            return false;
        };
        if ip != Ipv6Addr::LOCALHOST {
            return false;
        }
        return validate_optional_port(suffix);
    }

    let (host, port_suffix) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };

    let host_ok = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip == Ipv4Addr::LOCALHOST);
    if !host_ok {
        return false;
    }

    match port_suffix {
        None => true,
        Some(port_str) => is_valid_port(port_str),
    }
}

fn strip_http_scheme(value: &str) -> Option<&str> {
    if value.len() >= 7 && value[..7].eq_ignore_ascii_case("http://") {
        Some(&value[7..])
    } else if value.len() >= 8 && value[..8].eq_ignore_ascii_case("https://") {
        Some(&value[8..])
    } else {
        None
    }
}

fn validate_optional_port(suffix: &str) -> bool {
    if suffix.is_empty() {
        return true;
    }
    suffix.strip_prefix(':').is_some_and(is_valid_port)
}

fn is_valid_port(port_str: &str) -> bool {
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok_and(|port| port > 0)
}

#[cfg(test)]
mod tests {
    use super::is_allowed_ws_origin;

    #[test]
    fn allows_loopback_http_and_https_origins() {
        for origin in [
            "http://localhost",
            "https://localhost",
            "http://localhost:5173",
            "https://LOCALHOST:8443",
            "http://127.0.0.1",
            "https://127.0.0.1:5173",
            "http://[::1]",
            "https://[::1]:5173",
        ] {
            assert!(is_allowed_ws_origin(origin), "should allow {origin}");
        }
    }

    #[test]
    fn rejects_non_loopback_and_spoofed_origins() {
        for origin in [
            "",
            "null",
            "ws://localhost:5173",
            "file://localhost",
            "http://evil.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "http://localhost@evil.com",
            "http://localhost:5173/ws",
            "http://localhost:0",
            "http://localhost:+5173",
            "http://localhost:99999",
            "http://127.0.0.2:5173",
            "http://[::2]:5173",
            "http://[::1]trailing",
            "http://localhost:5173 ",
        ] {
            assert!(!is_allowed_ws_origin(origin), "should reject {origin}");
        }
    }
}
