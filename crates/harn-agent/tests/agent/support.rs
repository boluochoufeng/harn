//! Shared mock launch and stream helpers for `harn-agent` integration tests.

pub(crate) mod acp;

/// Provides a recognizable test credential for both mock provider transports.
pub(crate) fn worker_bridge() -> harn_agent::WorkerBridgeSpec {
    harn_agent::WorkerBridgeSpec {
        command: "/mock/harnd".into(),
        args: vec![
            "mcp-worker-bridge".into(),
            "--socket".into(),
            "/mock/socket".into(),
        ],
        bootstrap_token: "mock-worker-bootstrap".into(),
    }
}
