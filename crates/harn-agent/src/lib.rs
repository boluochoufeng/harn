//! Object-safe agent runtime abstractions and native Codex and ACP drivers for Harn.

pub mod acp;
pub mod codex;
mod discovery;
pub use discovery::discover_drivers;
mod driver;
mod error;
mod event;
mod io;
mod isolation;
mod mcp;
mod redaction;

pub use driver::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverHealth, DriverInstanceProfile,
    DriverProbeSpec, EventStream, ModelInfo, SandboxLaunchPolicy, SessionStartSpec, TurnRequest,
    WORKER_BRIDGE_BOOTSTRAP_ENV, WORKER_BRIDGE_SERVER_NAME, WorkerBridgeSpec,
};
pub use error::DriverError;
pub use event::{
    CommandAction, DriverEvent, QuestionItem, QuestionOption, ToolCallInput, ToolCallKind,
    ToolCallResult, ToolCallStatus, TurnFailure, TurnFailureKind,
};
pub use isolation::{
    CODEX_FILE_CREDENTIAL_STORE_OVERRIDE, ENV_CODEX_HOME, IsolatedLaunchSpec, LaunchEnvVar,
    build_auth_guidance,
};
