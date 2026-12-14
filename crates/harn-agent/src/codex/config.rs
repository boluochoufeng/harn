//! Launch configuration and secret-safe `-c key=value` overlay builders for `codex app-server`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_protocol::McpServerSpec;

use crate::codex::protocol::CodexClientInfo;
use crate::error::DriverError;
pub(crate) use crate::redaction::SecretRedactor;

/// Default Codex CLI executable name resolved via `PATH`.
pub const DEFAULT_CODEX_EXECUTABLE: &str = "codex";

/// Environment variable selecting an isolated Codex home directory for a child process.
pub const ENV_CODEX_HOME: &str = "CODEX_HOME";

/// Defensive `-c` override ensuring isolated Codex accounts persist credentials in files instead
/// of sharing a host OS keychain across `CODEX_HOME` directories.
pub const CODEX_FILE_CREDENTIAL_STORE_OVERRIDE: &str = "cli_auth_credentials_store=\"file\"";

/// Default timeout for startup/health-probe handshake RPC sequences.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Default grace period for `codex app-server` to exit after closing stdin before `kill()`.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Default timeout bounding a single outbound NDJSON write/flush to child stdin.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

const ANALYTICS_DEFAULT_ENABLED_FLAG: &str = "--analytics-default-enabled";

/// Launch and lifecycle configuration for [`crate::codex::CodexDriver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexDriverConfig {
    executable: PathBuf,
    extra_args: Vec<String>,
    client_info: CodexClientInfo,
    handshake_timeout: Duration,
    shutdown_timeout: Duration,
    write_timeout: Duration,
}

impl Default for CodexDriverConfig {
    fn default() -> Self {
        Self {
            executable: PathBuf::from(DEFAULT_CODEX_EXECUTABLE),
            extra_args: Vec::new(),
            client_info: CodexClientInfo::harn_default(),
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
        }
    }
}

impl CodexDriverConfig {
    /// Creates a [`CodexDriverConfig`] using `"codex"` on `PATH` and Harn default timeouts.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the Codex executable path (for example, a pinned binary or mock test server).
    #[must_use]
    pub fn with_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.executable = executable.into();
        self
    }

    /// Sets optional extra CLI arguments appended after `app-server --stdio` and before Harn's
    /// mandatory isolation `-c` overrides.
    #[must_use]
    pub fn with_extra_args(mut self, args: impl IntoIterator<Item = String>) -> Self {
        self.extra_args = args.into_iter().collect();
        self
    }

    /// Overrides client identity metadata advertised in the `initialize` handshake.
    #[must_use]
    pub fn with_client_info(mut self, client_info: CodexClientInfo) -> Self {
        self.client_info = client_info;
        self
    }

    /// Sets the timeout bounding health probes and session startup handshakes.
    #[must_use]
    pub const fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// Sets the grace period waited after closing stdin before force-killing the child process.
    #[must_use]
    pub const fn with_shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = timeout;
        self
    }

    /// Sets the timeout bounding individual writes to the child process stdin pipe.
    #[must_use]
    pub const fn with_write_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = timeout;
        self
    }

    /// Returns the configured Codex executable path.
    #[must_use]
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// Returns optional extra arguments appended after `app-server --stdio`.
    #[must_use]
    pub fn extra_args(&self) -> &[String] {
        &self.extra_args
    }

    /// Returns the configured client metadata sent during `initialize`.
    #[must_use]
    pub const fn client_info(&self) -> &CodexClientInfo {
        &self.client_info
    }

    /// Returns the timeout applied to health probes and session startup handshakes.
    #[must_use]
    pub const fn handshake_timeout(&self) -> Duration {
        self.handshake_timeout
    }

    /// Returns the grace period waited during graceful shutdown before escalating to `kill()`.
    #[must_use]
    pub const fn shutdown_timeout(&self) -> Duration {
        self.shutdown_timeout
    }

    /// Returns the timeout applied to outbound stdin writes.
    #[must_use]
    pub const fn write_timeout(&self) -> Duration {
        self.write_timeout
    }
}

/// Prepared command-line arguments for spawning `codex app-server --stdio` with redacted `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CodexLaunchArgs {
    args: Vec<String>,
    redacted_indices: BTreeSet<usize>,
    /// Carries stdio credentials only in the spawned child's environment.
    pub(super) mcp_env: BTreeMap<String, String>,
}

impl CodexLaunchArgs {
    pub(crate) fn build(
        config: &CodexDriverConfig,
        isolated_home: Option<&Path>,
        shared_mcp_servers: &[McpServerSpec],
    ) -> Result<Self, DriverError> {
        if config.extra_args().iter().any(|arg| {
            arg == ANALYTICS_DEFAULT_ENABLED_FLAG || arg.starts_with("--analytics-default-enabled=")
        }) {
            return Err(DriverError::protocol(
                "Harn forbids enabling Codex default analytics (`--analytics-default-enabled`)",
            ));
        }

        let mut args = vec!["app-server".to_owned(), "--stdio".to_owned()];
        let mut redacted_indices = BTreeSet::new();

        // Append user/test extra args first so Harn's mandatory isolation overrides always take
        // final CLI precedence (Codex resolves duplicate `-c key=value` flags last-wins).
        args.extend(config.extra_args().iter().cloned());

        if let Some(mcp_override) = encode_mcp_servers_override(shared_mcp_servers)? {
            args.push("-c".to_owned());
            redacted_indices.insert(args.len());
            args.push(mcp_override);
        }

        if isolated_home.is_some() {
            args.push("-c".to_owned());
            args.push(CODEX_FILE_CREDENTIAL_STORE_OVERRIDE.to_owned());
        }

        let mut mcp_env = BTreeMap::new();
        for server in shared_mcp_servers {
            if let McpServerSpec::Stdio { env, .. } = server {
                for var in env {
                    if var.name == ENV_CODEX_HOME {
                        return Err(DriverError::protocol(
                            "MCP servers cannot override CODEX_HOME",
                        ));
                    }
                    if let Some(previous) = mcp_env.insert(var.name.clone(), var.value.clone())
                        && previous != var.value
                    {
                        return Err(DriverError::protocol(format!(
                            "conflicting MCP environment values for `{}`",
                            var.name
                        )));
                    }
                }
            }
        }

        Ok(Self {
            args,
            redacted_indices,
            mcp_env,
        })
    }

    pub(crate) fn as_slice(&self) -> &[String] {
        &self.args
    }
}

impl fmt::Debug for CodexLaunchArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for (idx, arg) in self.args.iter().enumerate() {
            if self.redacted_indices.contains(&idx) {
                list.entry(&"[REDACTED_MCP_CONFIG]");
            } else {
                list.entry(arg);
            }
        }
        list.finish()
    }
}

/// Encodes shared [`McpServerSpec`] entries into a single Codex `-c` TOML overlay expression
/// (`mcp_servers={...}`) that merges per-field with existing `config.toml` servers without
/// mutating disk. Stdio environment names reference values supplied by the child environment.
///
/// Codex supports `stdio` and `streamable_http` (`McpServerSpec::Http`) MCP transports only;
/// legacy [`McpServerSpec::Sse`] entries are rejected honestly rather than silently misconfigured
/// as streamable HTTP. If a shared server reuses a name already defined in `config.toml` with a
/// conflicting transport kind, Codex rejects the merge at startup.
///
/// Never includes secret `EnvVar.value` or `HttpHeader.value` contents in returned error messages.
///
/// # Errors
///
/// Returns [`DriverError::Protocol`] if any server uses unsupported legacy SSE transport, if any
/// server name, command, URL, env var name, or header name is empty or duplicated, or if an
/// unrecognized [`McpServerSpec`] variant is supplied.
pub fn encode_mcp_servers_override(
    servers: &[McpServerSpec],
) -> Result<Option<String>, DriverError> {
    if servers.is_empty() {
        return Ok(None);
    }

    crate::mcp::validate_mcp_servers(servers)?;
    let mut out = String::from("mcp_servers={");

    for (idx, server) in servers.iter().enumerate() {
        let name = server.name();
        if idx > 0 {
            out.push_str(", ");
        }
        write_toml_basic_string(&mut out, name);
        out.push('=');
        write_mcp_server_entry(&mut out, server)?;
    }

    out.push('}');
    Ok(Some(out))
}

fn write_mcp_server_entry(out: &mut String, server: &McpServerSpec) -> Result<(), DriverError> {
    match server {
        McpServerSpec::Stdio {
            command, args, env, ..
        } => {
            out.push_str("{command=");
            write_toml_basic_string(out, command);
            if !args.is_empty() {
                out.push_str(", args=[");
                for (idx, arg) in args.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    write_toml_basic_string(out, arg);
                }
                out.push(']');
            }
            if !env.is_empty() {
                out.push_str(", env_vars=[");
                for (idx, var) in env.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    write_toml_basic_string(out, &var.name);
                }
                out.push(']');
            }
            out.push('}');
            Ok(())
        }
        McpServerSpec::Http { url, headers, .. } => {
            out.push_str("{url=");
            write_toml_basic_string(out, url);
            if !headers.is_empty() {
                out.push_str(", http_headers={");
                for (idx, header) in headers.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    write_toml_basic_string(out, &header.name);
                    out.push('=');
                    write_toml_basic_string(out, &header.value);
                }
                out.push('}');
            }
            out.push('}');
            Ok(())
        }
        McpServerSpec::Sse { name, .. } => Err(DriverError::protocol(format!(
            "MCP server `{name}` uses legacy SSE transport, which Codex does not support; use stdio or streamable HTTP"
        ))),
        _ => Err(DriverError::protocol(
            "unsupported MCP server transport for Codex `-c` override",
        )),
    }
}

/// Encodes `value` as a TOML 1.0 basic string (`"..."`) escaping quotes, backslashes, and all
/// control characters including `U+007F`.
fn write_toml_basic_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let code = u32::from(c);
                if code <= 0xFFFF {
                    let _ = write!(out, "\\u{code:04X}");
                } else {
                    let _ = write!(out, "\\U{code:08X}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CodexDriverConfig>();
    assert_send_sync::<SecretRedactor>();
};

#[cfg(test)]
mod tests {
    use harn_protocol::{EnvVar, HttpHeader};

    use super::*;

    #[test]
    fn encodes_stdio_and_http_mcp_servers_redacts_debug_and_places_file_store_last() {
        let servers = vec![
            McpServerSpec::Stdio {
                name: "my.stdio".to_owned(),
                command: "npx".to_owned(),
                args: vec!["-y".to_owned(), "pkg\"quoted".to_owned()],
                env: vec![EnvVar {
                    name: "API_TOKEN".to_owned(),
                    value: "super-secret-env-token".to_owned(),
                }],
            },
            McpServerSpec::Http {
                name: "remote-http".to_owned(),
                url: "https://example.com/mcp".to_owned(),
                headers: vec![HttpHeader {
                    name: "Authorization".to_owned(),
                    value: "Bearer super-secret-header".to_owned(),
                }],
            },
        ];

        let encoded = encode_mcp_servers_override(&servers).unwrap().unwrap();
        assert_eq!(
            encoded,
            concat!(
                r#"mcp_servers={"my.stdio"={command="npx", args=["-y", "pkg\"quoted"], env_vars=["API_TOKEN"]}, "#,
                r#""remote-http"={url="https://example.com/mcp", http_headers={"Authorization"="Bearer super-secret-header"}}}"#,
            )
        );

        let cfg = CodexDriverConfig::new().with_extra_args(vec![
            "-c".to_owned(),
            "cli_auth_credentials_store=\"keyring\"".to_owned(),
        ]);
        let launch =
            CodexLaunchArgs::build(&cfg, Some(Path::new("/tmp/codex-home")), &servers).unwrap();
        assert_eq!(launch.mcp_env["API_TOKEN"], "super-secret-env-token");
        let slice = launch.as_slice();
        assert!(
            !slice
                .iter()
                .any(|arg| arg.contains("super-secret-env-token"))
        );
        assert_eq!(
            slice.last().map(String::as_str),
            Some(CODEX_FILE_CREDENTIAL_STORE_OVERRIDE),
            "mandatory file credential store override must come after extra_args"
        );

        let debug_str = format!("{launch:?}");
        assert!(!debug_str.contains("super-secret-env-token"));
        assert!(!debug_str.contains("super-secret-header"));
        assert!(debug_str.contains("[REDACTED_MCP_CONFIG]"));

        let redactor = SecretRedactor::from_mcp_servers(&servers);
        let scrubbed = redactor.redact_str(
            "stderr failed: Bearer super-secret-header and super-secret-env-token leaked",
        );
        assert!(!scrubbed.contains("super-secret-header"));
        assert!(!scrubbed.contains("super-secret-env-token"));
        assert!(scrubbed.contains("[REDACTED]"));
    }

    #[test]
    fn stdio_environment_must_be_consistent_across_servers_and_preserve_codex_home() {
        let server = |name: &str, key: &str, value: &str| McpServerSpec::Stdio {
            name: name.to_owned(),
            command: "echo".to_owned(),
            args: Vec::new(),
            env: vec![EnvVar {
                name: key.to_owned(),
                value: value.to_owned(),
            }],
        };
        let config = CodexDriverConfig::new();
        let shared = server("first", "KEY", "secret-a");
        let same = server("second", "KEY", "secret-a");
        let args = CodexLaunchArgs::build(&config, None, &[shared.clone(), same]).unwrap();
        assert_eq!(args.mcp_env.len(), 1);
        let different = server("second", "KEY", "secret-b");
        let conflict = CodexLaunchArgs::build(&config, None, &[shared, different]).unwrap_err();
        assert!(matches!(conflict, DriverError::Protocol { .. }));
        assert!(!conflict.to_string().contains("secret"));
        let servers = [server("home", ENV_CODEX_HOME, "secret")];
        for home in [None, Some(Path::new("account"))] {
            let conflict = CodexLaunchArgs::build(&config, home, &servers).unwrap_err();
            assert!(matches!(conflict, DriverError::Protocol { .. }));
            assert!(conflict.to_string().contains(ENV_CODEX_HOME));
            assert!(!conflict.to_string().contains("secret"));
        }
    }

    #[test]
    fn rejects_unsupported_sse_duplicate_keys_and_analytics_flag() {
        let sse = vec![McpServerSpec::Sse {
            name: "legacy-sse".to_owned(),
            url: "https://example.com/sse".to_owned(),
            headers: Vec::new(),
        }];
        let sse_err = encode_mcp_servers_override(&sse).unwrap_err();
        assert!(sse_err.to_string().contains("legacy SSE"));

        let dup_env = vec![McpServerSpec::Stdio {
            name: "srv".to_owned(),
            command: "echo".to_owned(),
            args: Vec::new(),
            env: vec![
                EnvVar {
                    name: "TOKEN".to_owned(),
                    value: "secret-a".to_owned(),
                },
                EnvVar {
                    name: "TOKEN".to_owned(),
                    value: "secret-b".to_owned(),
                },
            ],
        }];
        let err = encode_mcp_servers_override(&dup_env).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("TOKEN"));
        assert!(!msg.contains("secret-a"));
        assert!(!msg.contains("secret-b"));

        let bad_cfg = CodexDriverConfig::new()
            .with_extra_args(vec![ANALYTICS_DEFAULT_ENABLED_FLAG.to_owned()]);
        assert!(CodexLaunchArgs::build(&bad_cfg, None, &[]).is_err());
    }
}
