//! Shared workbench chrome primitives: pane header metrics, 5-state status glyphs, animated icons,
//! and icon buttons.

use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex};
use gpui_kit::{
    AnyElement, Easing, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    Pixels, Stateful, Styled as _, TimedTransformation, Transformation, div, px, size, svg,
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

/// Full clockwise rotation period for loading spinners, matching Tailwind `animate-spin`.
const SPINNER_ROTATION_PERIOD: Duration = Duration::from_secs(1);

/// Full pulse cycle for running thread badges, matching `harn-running-pulse` in `index.css`.
const RUNNING_PULSE_PERIOD: Duration = Duration::from_millis(1800);

/// Mid-cycle scale factor for the running status badge pulse, matching `harn-running-pulse`.
const RUNNING_PULSE_MIN_SCALE: f32 = 0.86;

/// Mid-cycle opacity multiplier for the running status badge pulse, matching `harn-running-pulse`.
const RUNNING_PULSE_MIN_ALPHA: f32 = 0.55;

/// Filled circle SVG mask reused for scene-animated running badge dots without view re-renders.
const SOLID_CIRCLE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="8"/></svg>"#;

/// Canonical Harn geometric `H` mark matching `SpatialSidebar.tsx`, rendered in the new-thread hero.
const HARN_MARK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 12 12" fill="none"><path d="M2 2V10M10 2V10M2 6H10" stroke="currentColor" stroke-width="1.8" stroke-linecap="square"/></svg>"#;

/// Renders the 44x44 rounded Harn brand emblem used above the centered new-thread hero.
#[must_use]
pub(crate) fn render_brand_mark(palette: HarnPalette) -> AnyElement {
    h_flex()
        .size(px(44.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(12.))
        .bg(palette.elevated)
        .border_1()
        .border_color(palette.border_strong)
        .child(
            svg()
                .data(HARN_MARK_SVG)
                .size(px(20.))
                .flex_shrink_0()
                .text_color(palette.fg),
        )
        .into_any_element()
}

fn spinner_rotation_transformation() -> TimedTransformation {
    TimedTransformation::rotation(SPINNER_ROTATION_PERIOD, Transformation::default())
}

/// Renders a continuously rotating icon using GPUI scene-level SVG animation.
///
/// The rotation stays phase-locked to GPUI's shared animation clock without triggering view
/// re-renders, and automatically stays static when `App::reduce_motion()` is enabled.
#[must_use]
pub(crate) fn render_spinning_icon(
    icon: impl IconNamed,
    icon_size: Pixels,
    color: Hsla,
) -> AnyElement {
    svg()
        .path(icon.path())
        .size(icon_size)
        .flex_shrink_0()
        .text_color(color)
        .with_timed_transformation(spinner_rotation_transformation())
        .into_any_element()
}

fn running_pulse_transformation() -> TimedTransformation {
    TimedTransformation::new(RUNNING_PULSE_PERIOD)
        .from(Transformation::default())
        .to(
            Transformation::scale(size(RUNNING_PULSE_MIN_SCALE, RUNNING_PULSE_MIN_SCALE))
                .with_alpha(RUNNING_PULSE_MIN_ALPHA),
        )
        .with_easing(Easing::EaseInOut)
        .alternate()
}

/// Renders the 5-state semantic glyph matching `apps/web/src/components/ui/StatusGlyph.tsx`.
#[must_use]
pub(crate) fn render_status_glyph(state: ThreadBadgeState, palette: HarnPalette) -> AnyElement {
    match state {
        ThreadBadgeState::Running => {
            let pulse = running_pulse_transformation();
            h_flex()
                .size(px(16.))
                .flex_shrink_0()
                .justify_center()
                .child(
                    div()
                        .relative()
                        .size(px(13.))
                        .child(
                            svg()
                                .data(SOLID_CIRCLE_SVG)
                                .absolute()
                                .inset_0()
                                .size(px(13.))
                                .text_color(palette.running_bg)
                                .with_timed_transformation(pulse),
                        )
                        .child(
                            svg()
                                .data(SOLID_CIRCLE_SVG)
                                .absolute()
                                .top(px(3.))
                                .left(px(3.))
                                .size(px(7.))
                                .text_color(palette.running)
                                .with_timed_transformation(pulse),
                        ),
                )
                .into_any_element()
        }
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

fn action_button_shell(id: &'static str, palette: HarnPalette) -> Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .size(px(28.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
}

/// Borderless 28x28 hover icon button shared across sidebar, stage, and diff headers.
#[must_use]
pub(crate) fn icon_action_button(
    id: &'static str,
    icon: impl IconNamed,
    palette: HarnPalette,
) -> Stateful<gpui_kit::Div> {
    action_button_shell(id, palette).child(Icon::new(icon).size(px(14.)).text_color(palette.fg_2))
}

/// Borderless 28x28 hover icon button with a continuously spinning icon for in-flight actions.
#[must_use]
pub(crate) fn spinning_icon_action_button(
    id: &'static str,
    icon: impl IconNamed,
    palette: HarnPalette,
) -> Stateful<gpui_kit::Div> {
    action_button_shell(id, palette).child(render_spinning_icon(icon, px(14.), palette.fg_2))
}

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconName as LucideIcon;
    use gpui_kit::{
        Context, IntoElement, Render, TestAppContext, VisualTestContext, Window, px, size,
    };

    use super::*;
    use crate::ui::{HarnAppearance, HarnPalette};

    struct AnimatedChromeHost {
        palette: HarnPalette,
    }

    impl Render for AnimatedChromeHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            h_flex()
                .gap_2()
                .child(render_brand_mark(self.palette))
                .child(render_spinning_icon(
                    LucideIcon::LoaderCircle,
                    px(13.),
                    self.palette.running,
                ))
                .child(render_status_glyph(ThreadBadgeState::Running, self.palette))
                .child(spinning_icon_action_button(
                    "test-refresh",
                    LucideIcon::RefreshCw,
                    self.palette,
                ))
        }
    }

    #[test]
    fn timed_transformations_are_non_static_and_match_web_timings() {
        let static_identity: TimedTransformation = Transformation::default().into();
        let spin = spinner_rotation_transformation();
        assert_ne!(spin, static_identity);
        assert_eq!(
            spin,
            TimedTransformation::rotation(Duration::from_secs(1), Transformation::default())
        );

        let pulse = running_pulse_transformation();
        assert_ne!(pulse, static_identity);
        assert_eq!(
            pulse,
            TimedTransformation::new(Duration::from_millis(1800))
                .from(Transformation::default())
                .to(Transformation::scale(size(0.86, 0.86)).with_alpha(0.55))
                .with_easing(Easing::EaseInOut)
                .alternate()
        );
    }

    #[gpui_kit::test]
    fn animated_chrome_renders_with_scene_animations_and_no_view_frame_loop(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        for (appearance, reduce_motion) in [
            (HarnAppearance::Dark, false),
            (HarnAppearance::Light, false),
            (HarnAppearance::Dark, true),
        ] {
            cx.update(|cx| cx.set_reduce_motion(reduce_motion));
            let palette = HarnPalette::for_appearance(appearance);
            let window = cx.open_window(size(px(160.), px(48.)), |_, _| AnimatedChromeHost {
                palette,
            });
            let mut vcx = VisualTestContext::from_window(window.into(), cx);
            vcx.run_until_parked();
            let scheduled = vcx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx)
            });
            assert_eq!(
                scheduled, 0,
                "scene-animated chrome must not schedule per-frame view re-renders \
                 (appearance={appearance:?}, reduce_motion={reduce_motion})"
            );
            vcx.update(|window, _| window.remove_window());
            vcx.run_until_parked();
        }
    }
}
