//! Shared ACP v1 subprocess driver for Antigravity, Qwen Code and Cursor Agent.

mod agy;
mod config;
mod driver;
mod session;
mod state;
mod transport;
mod turn;

pub use config::{AcpAgent, AcpDriverConfig, AcpLaunch};
pub use driver::AcpDriver;
