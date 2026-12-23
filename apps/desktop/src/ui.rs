//! Shared Harn desktop design tokens, icon assets, syntax highlighting, and pane chrome
//! primitives.

mod assets;
mod chrome;
mod input_guard;
pub(crate) use input_guard::{composing, guard_input};
mod markdown;
mod theme;

pub(crate) use assets::HarnAssets;
pub(crate) use chrome::{
    PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, icon_action_button, render_status_glyph,
};
pub(crate) use markdown::{
    highlight_code_4hue, read_only_code_drawer, read_only_diff_drawer, read_only_markdown,
    selectable_markdown,
};
pub(crate) use theme::{
    HarnAppearance, HarnFonts, HarnPalette, ThreadBadgeState, apply_harn_theme,
};
