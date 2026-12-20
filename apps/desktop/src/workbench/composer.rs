//! Bottom floating message composer mirroring Harn Web's `Composer` and `ContextRing`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use super::WorkbenchView;
use crate::composer_input::SubmitTrigger;
use crate::layout::PaneId;
use crate::sample::SampleThread;
use crate::theme::HarnPalette;

impl WorkbenchView {
    pub(super) fn render_composer_dock(
        &self,
        active_thread: Option<&SampleThread>,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let composer_focused = self.layout.focused_pane() == PaneId::Composer;
        let has_draft = !self.composer.read(cx).value().trim().is_empty();
        let is_composing = self.composer.read(cx).is_composing();
        let can_send = has_draft && !is_composing;
        let model_label = match active_thread.map(|thread| thread.driver_label.as_str()) {
            Some("Agy") => "Gemini 4 Neon",
            Some("Qwen") => "Qwen3 Coder",
            Some("Cursor") => "Cursor Agent",
            _ => "gpt-5.4",
        };

        v_flex()
            .w_full()
            .px(px(28.))
            .pt(px(6.))
            .pb(px(18.))
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(8.))
                    .rounded(px(14.))
                    .bg(palette.composer_bg)
                    .border_1()
                    .border_color(if composer_focused {
                        palette.border_strong
                    } else {
                        palette.border
                    })
                    .shadow_lg()
                    .child(Textarea::new(&self.composer).appearance(false).w_full())
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .gap(px(4.))
                                    .child(composer_pill(model_label, palette))
                                    .child(composer_pill_with_icon(
                                        LucideIcon::Brain,
                                        "High",
                                        palette,
                                    ))
                                    .child(composer_pill("Approve for me", palette)),
                            )
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .child(render_context_ring(palette))
                                    .child(
                                        h_flex()
                                            .id("composer-send-circle")
                                            .size(px(30.))
                                            .justify_center()
                                            .rounded_full()
                                            .bg(palette.ink_bg)
                                            .when(!can_send, |el| el.opacity(0.35))
                                            .when(can_send, |el| {
                                                el.cursor_pointer().hover(|s| s.opacity(0.9))
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.handle_composer_submit(
                                                    SubmitTrigger::SendButton,
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(
                                                Icon::new(IconName::ArrowUp)
                                                    .size(px(15.))
                                                    .text_color(palette.ink_fg),
                                            ),
                                    ),
                            ),
                    ),
            )
    }
}

/// Understated composer dropdown pill matching Web's model and permission selectors.
fn composer_pill(label: &str, palette: HarnPalette) -> impl IntoElement {
    h_flex()
        .h(px(28.))
        .px(px(10.))
        .gap(px(4.))
        .rounded_full()
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
        .child(
            div()
                .text_size(px(12.5))
                .font_medium()
                .text_color(palette.fg_2)
                .child(label.to_owned()),
        )
        .child(
            Icon::new(IconName::ChevronDown)
                .size(px(11.5))
                .text_color(palette.fg_muted),
        )
}

/// Composer dropdown pill with a leading icon (for example, `Brain` on reasoning effort).
fn composer_pill_with_icon(
    icon: impl IconNamed,
    label: &str,
    palette: HarnPalette,
) -> impl IntoElement {
    h_flex()
        .h(px(28.))
        .px(px(10.))
        .gap(px(5.))
        .rounded_full()
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
        .child(Icon::new(icon).size(px(12.)).text_color(palette.fg_muted))
        .child(
            div()
                .text_size(px(12.5))
                .font_medium()
                .text_color(palette.fg_2)
                .child(label.to_owned()),
        )
        .child(
            Icon::new(IconName::ChevronDown)
                .size(px(11.5))
                .text_color(palette.fg_muted),
        )
}

/// Minimal circular context usage indicator matching `ContextRing.tsx`.
fn render_context_ring(palette: HarnPalette) -> impl IntoElement {
    h_flex()
        .size(px(22.))
        .flex_shrink_0()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
        .child(
            div()
                .size(px(15.))
                .rounded_full()
                .border_2()
                .border_color(palette.border_strong),
        )
}
