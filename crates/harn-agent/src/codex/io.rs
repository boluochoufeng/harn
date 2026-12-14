//! Codex-specific NDJSON writes and version parsing.

use std::time::Duration;

use tokio::io::{AsyncWrite, AsyncWriteExt as _};

use crate::codex::frame::{CodexOutboundFrame, encode_outbound_line};
use crate::error::DriverError;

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
