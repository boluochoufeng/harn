//! Center conversation stage header and scrollable reading shell.

use super::composer::{ComposerAction, ComposerPresentation, SubmitMode};
use super::state::ConversationState;
use super::turn::render_turn;
use crate::composer::SubmitTrigger;
use crate::fixtures::{SampleThread, SampleTurn};
use crate::ui::HarnPalette;
use gpui_kit::base::{ElementExt as _, TextViewState};
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StyleRefinement, Styled as _, Window, div, px,
};

/// Interactive action emitted from the center conversation reading stage, turns, or composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConversationAction {
    /// Ensure the right Diff inspector panel is open and focused.
    OpenDiffPanel,
    /// Toggle a turn's collapsible work rail.
    ToggleTurnWork(String),
    /// Toggle an individual tool step output block inside a turn's work rail.
    ToggleWorkStep {
        /// Owning turn identifier.
        turn_id: String,
        /// Tool step identifier within the turn.
        step_id: String,
    },
    /// Toggle a turn's `Edited N files` summary card.
    ToggleTurnEdits(String),
    /// Copy a completed turn's Markdown response to the system clipboard.
    CopyTurnMarkdown {
        /// Copied turn identifier.
        turn_id: String,
        /// Full Markdown response source.
        markdown: String,
    },
    /// Attempt to submit the Composer draft.
    SubmitComposer(SubmitTrigger),
}

/// Read-only workbench context needed to render the conversation stage header and composer chrome.
pub(crate) struct StageChrome<'a> {
    /// Supplies the shared workbench tab strip.
    pub(crate) header: AnyElement,
    /// Reference to the active thread for composer model metadata.
    pub(crate) active_thread: Option<&'a SampleThread>,
    /// Whether the bottom Composer currently holds logical workbench focus.
    pub(crate) composer_focused: bool,
    /// Minimum center pane width in logical pixels.
    pub(crate) min_width_px: f32,
}

/// Renders the center conversation stage header, virtualized reading scroller, and composer dock.
pub(crate) fn render_stage<V: 'static>(
    conversation: &ConversationState,
    chrome: StageChrome<'_>,
    palette: HarnPalette,
    render_row: fn(&mut V, usize, HarnPalette, &mut Context<V>) -> AnyElement,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let scroller = reading_scroller(
        conversation.stage_scroller(),
        palette,
        render_row,
        super::ReadingLayout::new(900., false),
        cx,
    );

    let stage_focus = conversation.stage_focus().clone();

    v_flex()
        .id("harn-stage")
        .size_full()
        .min_w(px(chrome.min_width_px))
        .bg(palette.canvas)
        .child(chrome.header)
        .child(
            div()
                .id("stage-reading-container")
                .track_focus(conversation.stage_focus())
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    // Preserve focus on descendant `TextView`s so Mod+A and selection stay
                    // anchored to the clicked turn while empty-space clicks focus the stage.
                    if !stage_focus.contains_focused(window, cx) {
                        window.focus(&stage_focus, cx);
                    }
                })
                .flex_1()
                .min_h_0()
                .w_full()
                .child(scroller),
        )
        .child(
            conversation.composer.render(
                ComposerPresentation {
                    live: false,
                    editable: false,
                    usage: None,
                    model: chrome
                        .active_thread
                        .map_or("Local", |thread| thread.driver_label.as_str()),
                    effort: None,
                    permission: None,
                    mode: SubmitMode::Send,
                    attachments: &[],
                    focused: chrome.composer_focused,
                },
                palette,
                move |this, action, window, cx| match action {
                    ComposerAction::Submit(SubmitMode::Send, trigger) => on_action(
                        this,
                        ConversationAction::SubmitComposer(trigger),
                        window,
                        cx,
                    ),
                    _ => {
                        unreachable!("local samples have no queue")
                    }
                },
                cx,
            ),
        )
}

/// Renders one centered turn row inside the reading stage's virtualized list.
#[expect(
    clippy::too_many_arguments,
    reason = "localized row adapter forwarding turn index, state, style tokens, and action handler"
)]
pub(crate) fn render_turn_row<V: 'static>(
    index: usize,
    conversation: &ConversationState,
    turn: SampleTurn,
    text_view: Entity<TextViewState>,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> AnyElement {
    v_flex()
        .w_full()
        .when(index > 0, |row| row.pt(px(40.)))
        .items_center()
        .child(v_flex().w_full().max_w(px(760.)).child(render_turn(
            conversation,
            turn,
            text_view,
            palette,
            mono_font,
            on_action,
            cx,
        )))
        .into_any_element()
}

/// Shares virtualization, tail following and selection across conversation sources.
pub(crate) fn reading_scroller<V: 'static>(
    state: &Entity<gpui_kit::component::message_scroller::MessageScrollerState>,
    palette: HarnPalette,
    render_row: fn(&mut V, usize, HarnPalette, &mut Context<V>) -> AnyElement,
    layout: super::ReadingLayout,
    cx: &mut Context<V>,
) -> AnyElement {
    let weak_view = cx.entity().downgrade();
    let list_style = StyleRefinement::default()
        .pt(px(24.))
        .pb(px(if layout.active { 0. } else { 24. }))
        .pl(px(layout.gutter))
        .pr(px(layout.gutter));

    let scroller = MessageScroller::new(
        "stage-reading-scroll",
        state.clone(),
        move |index, _window, cx| {
            let Some(view) = weak_view.upgrade() else {
                return div().into_any_element();
            };
            view.update(cx, |this, cx| render_row(this, index, palette, cx))
        },
    )
    .jump_button(layout.show_jump_button())
    .with_list_style(list_style)
    .with_bottom_fade(palette.canvas)
    .with_jump_button_label("Jump to latest")
    .with_jump_button_renderer(move |button| {
        button
            .label("Jump to latest")
            .px_3()
            .h(px(30.))
            .bg(palette.elevated)
            .border_color(palette.border_strong)
            .text_color(palette.fg)
    })
    .size_full();

    div()
        .size_full()
        .child(scroller)
        .contain_text_selection("stage-reading-selection")
        .into_any_element()
}
