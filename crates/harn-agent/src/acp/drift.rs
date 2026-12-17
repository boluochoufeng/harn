//! Bounded diagnostics for unrecognized ACP protocol shapes.

use std::collections::HashSet;

use harn_protocol::DriverKind;

/// Caps per-session memory and diagnostic volume for extension-heavy agents.
const MAX_DRIFT_SHAPES: usize = 1024;
/// Limits diagnostic tokens to short protocol identifiers.
const MAX_DRIFT_TOKEN_LEN: usize = 128;

/// Distinguishes independent ACP extension points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum DriftKind {
    Request,
    Notification,
    SessionUpdate,
    Plan,
    Mode,
    Property,
    ArrayItems,
}

/// Records each sanitized extension identifier once per connection.
pub(super) struct DriftRecorder {
    driver: DriverKind,
    seen: HashSet<(DriftKind, String)>,
    overflow: bool,
}

impl DriftRecorder {
    /// Attributes diagnostics to the launching driver.
    pub(super) fn new(driver: DriverKind) -> Self {
        Self {
            driver,
            seen: HashSet::new(),
            overflow: false,
        }
    }

    /// Discards arbitrary text before storage or logging.
    pub(super) fn record(&mut self, kind: DriftKind, token: &str) {
        if self.overflow {
            return;
        }
        let shape = if token.is_empty() {
            "<empty>"
        } else if token.len() <= MAX_DRIFT_TOKEN_LEN
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
        {
            token
        } else {
            "<non-token>"
        };
        let key = (kind, shape.to_owned());
        if self.seen.len() == MAX_DRIFT_SHAPES {
            if !self.seen.contains(&key) {
                self.overflow = true;
                tracing::debug!(driver = ?self.driver, "ACP drift diagnostic limit reached");
            }
        } else if self.seen.insert(key) {
            tracing::debug!(driver = ?self.driver, ?kind, shape, "ignoring unsupported ACP shape");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_only_unique_bounded_protocol_tokens() {
        let mut recorder = DriftRecorder::new(DriverKind::Agy);
        let kind = DriftKind::Request;
        let token = "antigravity/session/child_update-1.0";
        for name in [
            token,
            token,
            "",
            "secret text",
            "a?key",
            "é",
            &"a".repeat(MAX_DRIFT_TOKEN_LEN + 1),
        ] {
            recorder.record(kind, name);
        }
        assert_eq!(
            recorder.seen,
            HashSet::from([token, "<empty>", "<non-token>"].map(|s| (kind, s.to_owned())))
        );
        recorder.record(DriftKind::Notification, token);
        for i in 4..MAX_DRIFT_SHAPES {
            recorder.record(kind, &i.to_string());
        }
        recorder.record(kind, token);
        assert!(!recorder.overflow);
        recorder.record(kind, "overflow");
        assert!(recorder.overflow);
        assert_eq!(recorder.seen.len(), MAX_DRIFT_SHAPES);
    }
}
