//! Conversation stage, Composer/IME submission guard, turn presentation, and view state.

mod composer;
mod edits;
mod find;
pub(crate) use find::drawer_source;
mod live;
mod live_status;
mod navigation;
mod primitives;
mod read_receipt;
mod scroll;
mod selection;
pub(crate) use selection::SelectionCommand;
#[cfg(any(debug_assertions, test))]
mod stage;
#[cfg(any(debug_assertions, test))]
mod state;
#[cfg(any(debug_assertions, test))]
mod turn;
mod work_rail;

#[cfg(any(debug_assertions, test))]
pub(crate) use crate::composer::SubmitTrigger;
pub(crate) use composer::{
    ComposerAction, ComposerPresentation, ComposerView, Selector, SubmitMode,
};
pub(crate) use live::LiveReader;
pub(crate) use navigation::{DisclosureKey, ReadingAction, ReadingAnchor, ReadingLayout};
pub(crate) use read_receipt::Visibility;
pub(crate) use scroll::reading_scroller;
#[cfg(any(debug_assertions, test))]
pub(crate) use stage::{ConversationAction, StageChrome, render_stage, render_turn_row};
#[cfg(any(debug_assertions, test))]
pub(crate) use state::ConversationState;
pub(crate) use work_rail::{attachment_meta, tool_review_note};
