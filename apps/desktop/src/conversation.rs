//! Conversation stage, Composer/IME submission guard, turn presentation, and view state.

mod composer;
mod edits;
mod find;
mod input_guard;
mod live;
mod live_status;
mod navigation;
mod primitives;
mod read_receipt;
mod stage;
mod state;
mod turn;
mod work_rail;

pub(crate) use input_guard::SubmitTrigger;
pub(crate) use live::LiveReader;
pub(crate) use navigation::{ReadingAction, ReadingLayout};
pub(crate) use read_receipt::Visibility;
pub(crate) use stage::reading_scroller;
pub(crate) use stage::{ConversationAction, StageChrome, render_stage, render_turn_row};
pub(crate) use state::ConversationState;
