//! Shares virtual scrolling and lazy Markdown views between conversation sources.

use std::collections::HashMap;

use gpui_kit::base::{ElementExt as _, TextViewState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    StyleRefinement, Styled as _, div, px,
};

use super::ReadingLayout;
use crate::ui::HarnPalette;

/// Estimated height per unmeasured turn row (including inter-row spacing) for scrollbar sizing.
const STAGE_ROW_ESTIMATE_HEIGHT_PX: f32 = 220.0;

/// Uses a common estimate for unmeasured conversation rows.
pub(super) fn new_scroller(count: usize, cx: &mut App) -> Entity<MessageScrollerState> {
    cx.new(|cx| {
        MessageScrollerState::new(count, cx)
            .with_uniform_item_height(px(STAGE_ROW_ESTIMATE_HEIGHT_PX))
    })
}

/// Materializes Markdown only when its virtual row is requested.
pub(super) fn markdown_view<K: std::hash::Hash + Eq>(
    views: &mut HashMap<K, Entity<TextViewState>>,
    key: K,
    source: &str,
    cx: &mut App,
) -> Entity<TextViewState> {
    views
        .entry(key)
        .or_insert_with(|| cx.new(|cx| TextViewState::markdown(source, cx)))
        .clone()
}

/// Shares virtualization, tail following and selection across conversation sources.
pub(crate) fn reading_scroller<V: 'static>(
    state: &Entity<MessageScrollerState>,
    palette: HarnPalette,
    render_row: fn(&mut V, usize, HarnPalette, &mut Context<V>) -> AnyElement,
    layout: ReadingLayout,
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
