//! Shared workbench chrome primitives: pane header metrics, 5-state status glyphs, and icon buttons.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex};
use gpui_kit::{
    AnyElement, InteractiveElement as _, IntoElement as _, ParentElement as _, Stateful,
    Styled as _, div, px,
};

use super::theme::{HarnPalette, ThreadBadgeState};

/// Left inset reserved for macOS traffic lights inside the integrated 44px top header.
#[cfg(target_os = "macos")]
pub(crate) const TRAFFIC_LIGHT_INSET_PX: f32 = 76.0;

/// Left inset for the integrated 44px top header outside macOS.
#[cfg(not(target_os = "macos"))]
pub(crate) const TRAFFIC_LIGHT_INSET_PX: f32 = 12.0;

/// Uniform height shared by left, center, and right pane headers for one aligned hairline.
pub(crate) const PANE_HEADER_HEIGHT_PX: f32 = 44.0;

/// Renders the 5-state semantic glyph matching `apps/web/src/components/ui/StatusGlyph.tsx`.
#[must_use]
pub(crate) fn render_status_glyph(state: ThreadBadgeState, palette: HarnPalette) -> AnyElement {
    match state {
        ThreadBadgeState::Running => h_flex()
            .size(px(16.))
            .flex_shrink_0()
            .justify_center()
            .child(
                h_flex()
                    .size(px(13.))
                    .justify_center()
                    .rounded_full()
                    .bg(palette.running_bg)
                    .child(div().size(px(7.)).rounded_full().bg(palette.running)),
            )
            .into_any_element(),
        ThreadBadgeState::NeedsDecision => h_flex()
            .size(px(16.))
            .flex_shrink_0()
            .justify_center()
            .child(
                Icon::new(LucideIcon::Zap)
                    .size(px(13.))
                    .text_color(palette.decision),
            )
            .into_any_element(),
        ThreadBadgeState::Ready => h_flex()
            .size(px(16.))
            .flex_shrink_0()
            .justify_center()
            .child(
                Icon::new(IconName::Check)
                    .size(px(13.))
                    .text_color(palette.ready),
            )
            .into_any_element(),
        ThreadBadgeState::Error => h_flex()
            .size(px(16.))
            .flex_shrink_0()
            .justify_center()
            .child(
                Icon::new(LucideIcon::CircleAlert)
                    .size(px(13.))
                    .text_color(palette.error),
            )
            .into_any_element(),
        ThreadBadgeState::Idle => h_flex()
            .size(px(16.))
            .flex_shrink_0()
            .justify_center()
            .child(
                div()
                    .size(px(7.))
                    .rounded_full()
                    .border_1()
                    .border_color(palette.idle),
            )
            .into_any_element(),
    }
}

/// Borderless 28x28 hover icon button shared across sidebar, stage, and diff headers.
#[must_use]
pub(crate) fn icon_action_button(
    id: &'static str,
    icon: impl IconNamed,
    palette: HarnPalette,
) -> Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .size(px(28.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
        .child(Icon::new(icon).size(px(14.)).text_color(palette.fg_2))
}
