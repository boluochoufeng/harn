//! Object-safe agent runtime abstractions and native Codex and ACP drivers for Harn.

pub mod acp;
pub mod codex;
mod driver;
mod error;
mod event;
mod io;
mod mcp;
mod redaction;

pub use driver::{
    AgentDriver, AgentSession, AuthStatus, BoxFuture, DriverHealth, DriverInstanceProfile,
    DriverProbeSpec, EventStream, ModelInfo, SandboxLaunchPolicy, SessionStartSpec, TurnRequest,
};
pub use error::DriverError;
pub use event::{
    CommandAction, DriverEvent, QuestionItem, QuestionOption, ToolCallInput, ToolCallKind,
    ToolCallResult, ToolCallStatus, TurnFailure, TurnFailureKind,
};
