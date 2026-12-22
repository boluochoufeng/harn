//! Conversation stage, Composer/IME submission guard, turn presentation, and view state.

mod composer;
mod input_guard;
mod stage;
mod state;
mod turn;

pub(crate) use input_guard::SubmitTrigger;
pub(crate) use stage::{ConversationAction, StageChrome, render_stage, render_turn_row};
pub(crate) use state::ConversationState;
