//! Redaction of private session settings from subprocess diagnostics.

use std::collections::BTreeSet;
use std::fmt;

use harn_protocol::McpServerSpec;

use crate::{DriverError, WorkerBridgeSpec};

/// Scrubs session credentials and instructions from provider diagnostics.
#[derive(Clone, Default)]
pub(crate) struct SecretRedactor {
    secrets: Vec<String>,
    standalone_instruction: Option<String>,
}

impl SecretRedactor {
    /// Scrubs shared credentials, the worker bootstrap token and any instructions sent.
    pub(crate) fn for_session(
        servers: &[McpServerSpec],
        worker_bridge: Option<&WorkerBridgeSpec>,
        append: Option<&str>,
    ) -> Self {
        let mut unique = BTreeSet::new();
        if let Some(bridge) = worker_bridge {
            unique.insert(bridge.bootstrap_token.clone());
        }
        let mut standalone_instruction = None;
        if let Some(append) = append.filter(|s| !s.trim().is_empty()) {
            let quoted = serde_json::to_string(append)
                .expect("a UTF-8 string always has a JSON representation");
            let escaped = &quoted[1..quoted.len() - 1];
            if escaped != append || append.contains(char::is_whitespace) {
                unique.insert(append.to_owned());
                unique.insert(escaped.to_owned());
            } else {
                // A single word like "error" can also be ordinary diagnostic text.
                standalone_instruction = Some(append.to_owned());
                unique.insert(quoted);
                unique.insert(format!("'{append}'"));
                unique.insert(format!("`{append}`"));
            }
        }
        for server in servers {
            match server {
                McpServerSpec::Stdio { env, .. } => {
                    for var in env {
                        if !var.value.is_empty() {
                            unique.insert(var.value.clone());
                        }
                    }
                }
                McpServerSpec::Http { headers, .. } | McpServerSpec::Sse { headers, .. } => {
                    for header in headers {
                        if !header.value.is_empty() {
                            unique.insert(header.value.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        // Sort longest-first so a secret containing a shorter secret as a substring is redacted intact.
        let mut secrets: Vec<String> = unique.into_iter().collect();
        secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        Self {
            secrets,
            standalone_instruction,
        }
    }

    /// Covers both plain and JSON-escaped echoes in provider diagnostics.
    pub(crate) fn add_secret(&mut self, value: &str) {
        if value.is_empty() {
            return;
        }
        let quoted =
            serde_json::to_string(value).expect("UTF-8 secrets have a JSON representation");
        for secret in [value, &quoted[1..quoted.len() - 1]] {
            if !self.secrets.iter().any(|s| s == secret) {
                let index = self.secrets.partition_point(|s| s.len() >= secret.len());
                self.secrets.insert(index, secret.to_owned());
            }
        }
    }

    pub(crate) fn redact_str(&self, text: &str) -> String {
        if self.secrets.is_empty() || text.is_empty() {
            return text.to_owned();
        }
        if self.standalone_instruction.as_deref() == Some(text.trim()) {
            return "[REDACTED]".to_owned();
        }
        let mut scrubbed = text.to_owned();
        for secret in &self.secrets {
            if scrubbed.contains(secret.as_str()) {
                scrubbed = scrubbed.replace(secret.as_str(), "[REDACTED]");
            }
        }
        scrubbed
    }

    pub(crate) fn redact_error(&self, err: DriverError) -> DriverError {
        if self.secrets.is_empty() {
            return err;
        }
        match err {
            DriverError::Runtime { message } => DriverError::Runtime {
                message: self.redact_str(&message),
            },
            DriverError::ProviderRpc { code, message } => DriverError::ProviderRpc {
                code,
                message: self.redact_str(&message),
            },
            DriverError::Protocol { message, source } => DriverError::Protocol {
                message: self.redact_str(&message),
                // Serde type errors can quote the offending value in the source chain.
                source: source.filter(|err| {
                    let detail = err.to_string();
                    self.redact_str(&detail) == detail
                }),
            },
            DriverError::Unauthenticated {
                driver,
                detail,
                guidance,
            } => DriverError::Unauthenticated {
                driver,
                detail: self.redact_str(&detail),
                guidance: harn_protocol::AuthGuidance {
                    instructions: self.redact_str(&guidance.instructions),
                    ..guidance
                },
            },
            DriverError::UnsupportedPermissionMode { mode, reason } => {
                DriverError::UnsupportedPermissionMode {
                    mode,
                    reason: self.redact_str(&reason),
                }
            }
            other => other,
        }
    }
}

impl fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretRedactor")
            .field("count", &self.secrets.len())
            .field(
                "has_standalone_instruction",
                &self.standalone_instruction.is_some(),
            )
            .finish_non_exhaustive()
    }
}
