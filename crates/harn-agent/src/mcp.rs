//! Validates shared MCP configuration before any provider process starts.

use std::collections::HashSet;

use harn_protocol::McpServerSpec;

use crate::DriverError;

/// Checks server and transport fields without including credentials in diagnostics.
///
/// # Errors
///
/// Returns a protocol error for missing, duplicate, or unsupported entries.
pub(crate) fn validate_mcp_servers(servers: &[McpServerSpec]) -> Result<(), DriverError> {
    let mut names = HashSet::new();
    for server in servers {
        let name = server.name();
        if name.trim().is_empty() || !names.insert(name) {
            return Err(DriverError::protocol(format!(
                "empty or duplicate MCP server name `{name}`"
            )));
        }
        match server {
            McpServerSpec::Stdio { command, env, .. } => {
                if command.trim().is_empty() {
                    return Err(DriverError::protocol(format!(
                        "stdio MCP server `{name}` command must not be empty"
                    )));
                }
                let mut variables = HashSet::new();
                for var in env {
                    if var.name.trim().is_empty() || !variables.insert(&var.name) {
                        return Err(DriverError::protocol(format!(
                            "MCP server `{name}` has an empty or duplicate env variable `{}`",
                            var.name
                        )));
                    }
                }
            }
            McpServerSpec::Http { url, headers, .. } | McpServerSpec::Sse { url, headers, .. } => {
                if url.trim().is_empty() {
                    return Err(DriverError::protocol(format!(
                        "MCP server `{name}` URL must not be empty"
                    )));
                }
                let mut keys = HashSet::new();
                for header in headers {
                    if header.name.trim().is_empty()
                        || !keys.insert(header.name.to_ascii_lowercase())
                    {
                        return Err(DriverError::protocol(format!(
                            "MCP server `{name}` has an empty or duplicate HTTP header `{}`",
                            header.name
                        )));
                    }
                }
            }
            _ => return Err(DriverError::protocol("unsupported MCP transport")),
        }
    }
    Ok(())
}
