//! Redaction of private session settings from subprocess diagnostics.

use std::collections::BTreeSet;
use std::fmt;

use harn_protocol::McpServerSpec;

use crate::error::DriverError;

/// Scrubs known MCP credential literals (`EnvVar.value` and `HttpHeader.value`) from diagnostic
/// text and errors returned across the subprocess boundary.
#[derive(Clone, Default)]
pub(crate) struct SecretRedactor {
    secrets: Vec<String>,
    standalone_instruction: Option<String>,
}

impl SecretRedactor {
    pub(crate) fn from_mcp_servers(servers: &[McpServerSpec]) -> Self {
        Self::for_session(servers, None)
    }

    /// Includes the configured instructions if a provider echoes them in an error.
    pub(crate) fn for_session(servers: &[McpServerSpec], append: Option<&str>) -> Self {
        let mut unique = BTreeSet::new();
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
                source,
            },
            DriverError::Unauthenticated {
                driver,
                detail,
                login_hint,
            } => DriverError::Unauthenticated {
                driver,
                detail: self.redact_str(&detail),
                login_hint,
            },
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
