//! Prepares user prompts and tracks drafts independently of rendering and transport.

pub(crate) mod config;
pub(crate) mod draft;
pub(crate) mod editing;
mod guard;
mod prompt;
pub(crate) mod submission;

pub(crate) use guard::{ComposerInputGuard, CompositionState, SubmitDecision, SubmitTrigger};
pub(crate) use prompt::PreparedPrompt;
