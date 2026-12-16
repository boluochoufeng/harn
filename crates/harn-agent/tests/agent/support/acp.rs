//! Shared mock launches and session fixtures for ACP integration tests.

use std::path::{Path, PathBuf};
use std::time::Duration;

use harn_agent::acp::{AcpAgent, AcpDriver, AcpDriverConfig, AcpLaunch};
use harn_agent::{
    DriverEvent, DriverProbeSpec, EventStream, SandboxLaunchPolicy, SessionStartSpec,
};
use harn_protocol::{ThreadId, TurnId};

/// Runs the selected agent profile against the Python fixture.
pub fn mock_driver(agent: AcpAgent, args: Vec<String>) -> AcpDriver {
    AcpDriver::with_config(agent, mock_config(args))
}

/// Configures the mock subprocess and bounded test timeouts.
pub fn mock_config(extra_args: Vec<String>) -> AcpDriverConfig {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mock_acp_agent.py");
    let mut argv = vec![script.to_string_lossy().into_owned()];
    argv.extend(extra_args);
    AcpDriverConfig {
        launch_override: Some(AcpLaunch {
            executable: PathBuf::from("python3"),
            args: argv,
        }),
        handshake_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(3),
        shutdown_timeout: Duration::from_millis(500),
    }
}

/// Scopes the health probe to the temporary home.
pub fn probe_spec(home: &Path) -> DriverProbeSpec {
    DriverProbeSpec {
        isolated_home_dir: Some(home.to_path_buf()),
        model_id: None,
    }
}

/// Creates an isolated session for the requested permission mode.
pub fn session_spec(root: &Path, mode: &str) -> SessionStartSpec {
    SessionStartSpec {
        thread_id: ThreadId::try_new("thread-acp").expect("static ACP thread ID is valid"),
        workspace_path: root.to_path_buf(),
        model_id: None,
        permission_mode: Some(mode.to_owned()),
        isolated_home_dir: Some(root.join("home")),
        system_prompt_append: None,
        existing_session_id: None,
        shared_mcp_servers: Vec::new(),
        worker_bridge: None,
        sandbox_scope: SandboxLaunchPolicy::Direct,
    }
}

pub fn turn_id(number: u64) -> TurnId {
    TurnId::try_new(format!("turn-{number}")).expect("generated turn ID is valid")
}

pub async fn next(stream: &mut EventStream) -> Option<DriverEvent> {
    tokio::time::timeout(
        Duration::from_secs(5),
        std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)),
    )
    .await
    .expect("mock ACP event must arrive before timeout")
    .map(|result| result.expect("mock event stream should yield normalized events"))
}

pub async fn collect(stream: &mut EventStream) -> Vec<DriverEvent> {
    let mut events = Vec::new();
    while let Some(event) = next(stream).await {
        events.push(event);
    }
    events
}
