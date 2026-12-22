//! Center conversation stage header and scrollable reading shell.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TextViewState;
use gpui_kit::base::{ElementExt as _, StyledExt as _};
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::{Icon, IconName, IconNamed, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, StyleRefinement,
    Styled as _, TestSupportExt as _, Window, WindowControlArea, div, px,
};

use super::composer::render_composer_dock;
use super::input_guard::SubmitTrigger;
use super::state::ConversationState;
use super::turn::render_turn;
use crate::fixtures::{SampleThread, SampleTurn};
use crate::ui::{
    HarnPalette, PANE_HEADER_HEIGHT_PX, TRAFFIC_LIGHT_INSET_PX, icon_action_button,
    render_status_glyph,
};

/// Interactive action emitted from the center conversation reading stage, turns, or composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConversationAction {
    /// Expand the collapsed sidebar.
    ToggleSidebar,
    /// Toggle the right Diff inspector panel.
    ToggleDiff,
    /// Ensure the right Diff inspector panel is open and focused.
    OpenDiffPanel,
    /// Switch to the selected conversation thread tab.
    SelectThread(String),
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
    /// Active project title displayed when the sidebar is collapsed.
    pub(crate) project_name: &'a str,
    /// Active Git branch name displayed when the sidebar is collapsed.
    pub(crate) active_branch: &'a str,
    /// Workspace thread tabs rendered in the top stage bar.
    pub(crate) threads: Vec<SampleThread>,
    /// Identifier of the currently selected thread.
    pub(crate) active_thread_id: &'a str,
    /// Reference to the active thread for composer model metadata.
    pub(crate) active_thread: Option<&'a SampleThread>,
    /// Aggregate `(additions, deletions)` badge shown in the top Diff toggle button.
    pub(crate) diff_stats: (usize, usize),
    /// Whether the left spatial sidebar is currently collapsed.
    pub(crate) sidebar_collapsed: bool,
    /// Whether the right Diff inspector panel is currently visible.
    pub(crate) diff_visible: bool,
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
    mono_font: SharedString,
    render_row: fn(&mut V, usize, HarnPalette, &mut Context<V>) -> AnyElement,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let weak_view = cx.entity().downgrade();
    let list_style = StyleRefinement::default()
        .pt(px(24.))
        .pb(px(24.))
        .pl(px(28.))
        .pr(px(28.));

    let scroller = MessageScroller::new(
        "stage-reading-scroll",
        conversation.stage_scroller().clone(),
        move |index, _window, cx| {
            let Some(view) = weak_view.upgrade() else {
                return div().into_any_element();
            };
            view.update(cx, |this, cx| render_row(this, index, palette, cx))
        },
    )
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

    let stage_focus = conversation.stage_focus().clone();

    v_flex()
        .id("harn-stage")
        .size_full()
        .min_w(px(chrome.min_width_px))
        .bg(palette.canvas)
        .child(render_stage_header(
            &chrome, palette, mono_font, on_action, cx,
        ))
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
                .child(
                    div()
                        .size_full()
                        .child(scroller)
                        .contain_text_selection("stage-reading-selection"),
                ),
        )
        .child(render_composer_dock(
            conversation,
            chrome.composer_focused,
            chrome.active_thread,
            palette,
            on_action,
            cx,
        ))
}

/// Renders one centered turn row inside the reading stage's virtualized list.
pub(crate) fn render_turn_row<V: 'static>(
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

fn render_stage_header<V: 'static>(
    chrome: &StageChrome<'_>,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let thread_count = chrome.threads.len();
    let tab_elements: Vec<AnyElement> = chrome
        .threads
        .iter()
        .enumerate()
        .map(|(idx, thread)| {
            render_thread_tab(
                idx,
                thread.clone(),
                thread.id == chrome.active_thread_id,
                thread_count,
                palette,
                mono_font.clone(),
                on_action,
                cx,
            )
        })
        .collect();

    let (total_add, total_del) = chrome.diff_stats;
    let sidebar_collapsed = chrome.sidebar_collapsed;
    let diff_visible = chrome.diff_visible;
    let stage_header_pl = if sidebar_collapsed {
        px(TRAFFIC_LIGHT_INSET_PX)
    } else {
        px(14.)
    };

    h_flex()
        .h(px(PANE_HEADER_HEIGHT_PX))
        .w_full()
        .pl(stage_header_pl)
        .pr(px(14.))
        .justify_between()
        .gap_2()
        .border_b_1()
        .border_color(palette.border)
        .window_control_area(WindowControlArea::Drag)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap(px(6.))
                .when(sidebar_collapsed, |el| {
                    el.child(
                        icon_action_button("stage-open-sidebar", IconName::PanelLeftOpen, palette)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_action(this, ConversationAction::ToggleSidebar, window, cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .overflow_hidden()
                            .mr_1()
                            .gap(px(4.))
                            .font_family(mono_font.clone())
                            .text_size(px(12.))
                            .text_color(palette.fg_muted)
                            .child(div().flex_shrink_0().child(chrome.project_name.to_owned()))
                            .child(div().flex_shrink_0().child("/"))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(palette.fg_2)
                                    .child(chrome.active_branch.to_owned()),
                            ),
                    )
                })
                .children(tab_elements)
                .child(icon_action_button("stage-new-tab", IconName::Plus, palette))
                .child(icon_action_button(
                    "stage-thread-actions",
                    IconName::Ellipsis,
                    palette,
                )),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap(px(6.))
                .child(
                    h_flex()
                        .id("stage-open-editor")
                        .h(px(28.))
                        .px_2()
                        .gap(px(5.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(palette.hover))
                        .child(
                            Icon::new(IconName::ExternalLink)
                                .size(px(13.))
                                .text_color(palette.fg_2),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_medium()
                                .text_color(palette.fg_2)
                                .child("Open"),
                        ),
                )
                .child(
                    h_flex()
                        .id("stage-toggle-diff")
                        .test_support()
                        .h(px(28.))
                        .px(px(10.))
                        .gap(px(6.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(palette.border_strong)
                        .when(diff_visible, |el| el.bg(palette.active))
                        .cursor_pointer()
                        .hover(|style| style.bg(palette.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(this, ConversationAction::ToggleDiff, window, cx);
                        }))
                        .child(
                            Icon::new(LucideIcon::FileDiff)
                                .size(px(13.))
                                .text_color(palette.fg),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_medium()
                                .text_color(palette.fg)
                                .child("Diff"),
                        )
                        .child(
                            h_flex()
                                .gap(px(4.))
                                .font_family(mono_font)
                                .text_size(px(11.5))
                                .child(
                                    div()
                                        .text_color(palette.diff_add_fg)
                                        .child(format!("+{total_add}")),
                                )
                                .child(
                                    div()
                                        .text_color(palette.diff_del_fg)
                                        .child(format!("-{total_del}")),
                                ),
                        ),
                )
                .child(
                    bordered_icon_button("stage-add-side-pane", IconName::Plus, palette)
                        .test_support()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_action(this, ConversationAction::OpenDiffPanel, window, cx);
                        })),
                ),
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "localized tab item builder passing state, style tokens, and fn pointer dispatcher"
)]
fn render_thread_tab<V: 'static>(
    index: usize,
    thread: SampleThread,
    is_active: bool,
    thread_count: usize,
    palette: HarnPalette,
    mono_font: SharedString,
    on_action: fn(&mut V, ConversationAction, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> AnyElement {
    let thread_id = thread.id.clone();

    h_flex()
        .id(SharedString::from(format!("tab-{}", thread.id)))
        .h(px(28.))
        .min_w(px(64.))
        .overflow_hidden()
        .px(px(10.))
        .gap(px(6.))
        .rounded(px(7.))
        .cursor_pointer()
        .when(is_active, |el| el.bg(palette.active))
        .hover(|style| style.bg(palette.hover))
        .on_click(cx.listener(move |this, _, window, cx| {
            on_action(
                this,
                ConversationAction::SelectThread(thread_id.clone()),
                window,
                cx,
            );
        }))
        .child(render_status_glyph(thread.state, palette))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .font_medium()
                .text_color(if is_active {
                    palette.fg
                } else {
                    palette.fg_muted
                })
                .child(thread.title),
        )
        .when(thread_count > 1, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(palette.fg_muted)
                    .child(thread.driver_label),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font)
                    .text_size(px(11.))
                    .text_color(palette.fg_muted)
                    .child((index + 1).to_string()),
            )
        })
        .into_any_element()
}

/// Bordered 28x28 icon button matching Web `StageHeader` right-hand side-panel actions.
fn bordered_icon_button(
    id: &'static str,
    icon: impl IconNamed,
    palette: HarnPalette,
) -> Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .size(px(28.))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(7.))
        .border_1()
        .border_color(palette.border_strong)
        .cursor_pointer()
        .hover(move |style| style.bg(palette.hover))
        .child(Icon::new(icon).size(px(14.)).text_color(palette.fg_2))
}
