//! Classifies failures and bounds automatic retries within a user-initiated connection.

use super::{DaemonConnectionState, DaemonStatusModel};
use harn_client::{ClientError, ClientErrorCategory};
use std::time::Duration;

/// Limits the offline retry window to 31 seconds before requiring manual intervention.
const RETRY_SECONDS: [u64; 5] = [1, 2, 4, 8, 16];

/// Separates recoverable session loss from failures requiring user intervention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorDisposition {
    ConnectionLost,
    DaemonUnavailable,
    ProtocolIncompatible,
    Configuration,
    Server,
}

impl ErrorDisposition {
    /// Distinguishes a failed dial from the loss of an established transport.
    pub(super) fn classify(error: &ClientError) -> Self {
        match error {
            ClientError::SocketNotFound { .. }
            | ClientError::DaemonLaunch { .. }
            | ClientError::ConnectionRefused { .. }
            | ClientError::Connect { .. } => Self::DaemonUnavailable,
            _ => match error.category() {
                ClientErrorCategory::Connection | ClientErrorCategory::Timeout => {
                    Self::ConnectionLost
                }
                ClientErrorCategory::Protocol => Self::ProtocolIncompatible,
                ClientErrorCategory::Server => Self::Server,
                _ => Self::Configuration,
            },
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::ConnectionLost => "Connection lost",
            Self::DaemonUnavailable => "Daemon unavailable",
            Self::ProtocolIncompatible => "Protocol incompatible",
            Self::Configuration => "Configuration error",
            Self::Server => "Server error",
        }
    }
}

/// Owns the retry budget and user intent across successive transport generations.
pub(super) struct Reconnect {
    pub(super) ever_connected: bool,
    pub(super) manual_disconnect: bool,
    pub(super) attempt: usize,
    delays: [Duration; RETRY_SECONDS.len()],
}
impl Default for Reconnect {
    fn default() -> Self {
        Self {
            ever_connected: false,
            manual_disconnect: false,
            attempt: 0,
            delays: RETRY_SECONDS.map(Duration::from_secs),
        }
    }
}

impl Reconnect {
    /// Consumes a retry only for the loss of a previously established session.
    pub(super) fn failed(&mut self, reason: ErrorDisposition) {
        if self.ever_connected
            && !self.manual_disconnect
            && reason == ErrorDisposition::ConnectionLost
            && self.attempt < self.delays.len()
        {
            self.attempt += 1;
        } else {
            self.attempt = 0;
        }
    }
}

impl super::DaemonErrorReport {
    /// Names the recovery category independently of the detailed diagnostic.
    pub(crate) fn failure_kind(&self) -> &'static str {
        self.disposition.label()
    }
}

impl DaemonStatusModel {
    /// Returns a delay only while a recoverable error is waiting to retry.
    pub(in crate::daemon) fn reconnect_delay(&self) -> Option<Duration> {
        if !matches!(self.connection, DaemonConnectionState::Error(_)) {
            return None;
        }
        self.reconnect
            .delays
            .get(self.reconnect.attempt.checked_sub(1)?)
            .copied()
    }

    /// Describes the pending or connecting attempt without hiding the original diagnostic.
    pub(crate) fn retry_label(&self) -> Option<String> {
        let retry = &self.reconnect;
        (retry.attempt != 0)
            .then(|| format!("Reconnecting ({}/{})…", retry.attempt, retry.delays.len()))
    }

    /// Presents the same semantic failure and retry state on every connection surface.
    pub(crate) fn failure_label(&self, report: &super::DaemonErrorReport) -> String {
        let label = report.failure_kind();
        match self.retry_label() {
            Some(retry) => format!("{label} · {retry}"),
            None => label.into(),
        }
    }

    #[cfg(test)]
    /// Keeps the retry budget intact while shortening simulated clock steps.
    pub(in crate::daemon) fn set_retry_delay(&mut self, delay: Duration) {
        self.reconnect.delays.fill(delay);
    }
}
