//! Tracks stable reading positions, disclosures and overlay navigation per thread.

use super::live::LiveReader;
use super::live_status::StatusPlacement;
use super::primitives::format_clock_hm;
use crate::timeline::{BlockKey, Outcome, ProjectedTurn, TurnKey};
use crate::ui::{HarnFonts, HarnPalette, ThreadBadgeState, render_status_glyph};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, Div, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window, div, px,
};
use harn_protocol::{EventPayload, EventSeq, ThreadId, WorkspaceId};
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) enum Disclosure {
    #[default]
    Auto,
    ManualOpen,
    ManualClosed,
}

/// Identifies an independently expandable part of a stable turn.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum DisclosureKey {
    /// Expands one durable delivery without affecting any other wake.
    WorkerWake(harn_protocol::EventSeq),
    /// Expands the final answer from one assignment.
    WorkerAnswer(harn_protocol::WorkerRunId),
    Work,
    Earlier,
    Tool(BlockKey),
    Reasoning(BlockKey),
    Plan,
    Edits,
    MoreFiles,
    File(String),
    Prompt,
    MoreAttachments,
    Attachment(String),
}
pub(super) type DisclosureState = HashMap<(TurnKey, DisclosureKey), Disclosure>;

/// Preserves a stable turn and the clipped portion of its first visible block across reflow.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) enum ReadingAnchor {
    /// Keeps new events in view.
    #[default]
    FollowingTail,
    /// Retains a detached reading position with a row offset for unmeasured blocks.
    Anchored {
        turn: TurnKey,
        block: Option<(BlockKey, f32)>,
        offset_in_item: f32,
    },
}

#[derive(Default)]
pub(super) struct ThreadReading {
    pub(super) position: ReadingAnchor,
    pub(super) disclosure: DisclosureState,
}

/// Routes read-only controls to the owning workbench.
#[derive(Clone)]
pub(crate) enum ReadingAction {
    Selection(
        super::selection::Source,
        Option<(String, gpui_kit::Point<Pixels>)>,
    ),
    UseSelection(
        Rc<super::selection::SelectionActionsOverlay>,
        super::SelectionCommand,
    ),
    DismissSelection,
    Toggle(TurnKey, DisclosureKey, bool),
    Earlier,
    SearchAll,
    StopSearch,
    FindStep(bool),
    CloseFind,
    Jump(TurnKey),
    Rail(bool),
    HoverRail(bool),
    Copy(String, String),
    CopyTurn(String, TurnKey),
    /// Opens the live Diff panel filtered to one turn's normalized workspace paths.
    OpenTurnReview {
        workspace_id: WorkspaceId,
        paths: std::collections::HashSet<String>,
    },
    /// Navigates the live Diff panel to a file header or verified line target.
    OpenDiffTarget(crate::review::DiffJumpTarget),
    /// Flashes the originating changed line while the inspector verifies its contents.
    OpenEditLine(TurnKey, SharedString, crate::review::DiffJumpTarget),
    Layout(
        ThreadId,
        TurnKey,
        Bounds<Pixels>,
        Option<Bounds<Pixels>>,
        Option<EventSeq>,
    ),
}
pub(super) type Dispatch = Rc<dyn Fn(ReadingAction, &mut Window, &mut App)>;

/// Supplies responsive gutters and the active tail's reserved space.
#[derive(Clone, Copy)]
pub(crate) struct ReadingLayout {
    pub(super) gutter: f32,
    pub(super) column: f32,
    pub(super) rail: bool,
    pub(super) active: bool,
    pub(super) find_open: bool,
}
impl ReadingLayout {
    pub(super) fn new(width: f32, active: bool) -> Self {
        let gutter = if width > 840. {
            28.
        } else if width > 680. {
            24.
        } else {
            16.
        };
        let column = (width - 2. * gutter).clamp(0., 760.);
        Self {
            gutter,
            column,
            rail: width >= column + 64.,
            active,
            find_open: false,
        }
    }

    pub(super) fn with_find_open(mut self, find_open: bool) -> Self {
        self.find_open = find_open;
        self
    }

    /// Shows the floating jump-to-latest pill only when idle and thread search is closed.
    pub(super) fn show_jump_button(self) -> bool {
        !self.active && !self.find_open
    }
}

pub(super) fn summary(turn: &ProjectedTurn) -> String {
    let text = turn
        .events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::UserMessage(m) => Some(
                m.context
                    .as_ref()
                    .map_or(&m.text, |c| &c.body_text)
                    .as_str(),
            ),
            EventPayload::WorkerBrief(b) => Some(b.brief.as_str()),
            EventPayload::WorkerDispatched(_) => Some("Worker assignments"),
            EventPayload::WorkerWake(_) => Some("Worker results"),
            _ => None,
        })
        .unwrap_or("Conversation turn");
    text.trim()
        .lines()
        .next()
        .unwrap_or("Conversation turn")
        .chars()
        .take(90)
        .collect()
}

fn turn_badge_state(turn: &ProjectedTurn, is_active: bool) -> ThreadBadgeState {
    if !turn.pending.is_empty() {
        return ThreadBadgeState::NeedsDecision;
    }
    if is_active {
        return ThreadBadgeState::Running;
    }
    match turn.outcome {
        Some(Outcome::Completed(_)) => ThreadBadgeState::Ready,
        Some(Outcome::Error) => ThreadBadgeState::Error,
        Some(Outcome::Cancelled) | None => ThreadBadgeState::Idle,
    }
}

fn tick_color(
    turn: &ProjectedTurn,
    is_current: bool,
    is_active: bool,
    p: HarnPalette,
) -> gpui_kit::Hsla {
    if is_current {
        return p.fg;
    }
    if !turn.pending.is_empty() {
        return p.decision_fg;
    }
    if is_active {
        return p.running;
    }
    match turn.outcome {
        Some(Outcome::Error) => p.error_fg,
        _ => p.border_strong,
    }
}

impl LiveReader {
    /// Activates a focusable reading control on pointer click or unmodified Enter and Space.
    pub(super) fn reading_button(
        &self,
        id: impl Into<ElementId>,
        action: ReadingAction,
    ) -> Stateful<Div> {
        let dispatch = self.dispatch.clone();
        let activate = Rc::new(move |window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            dispatch(action.clone(), window, cx);
        });
        let click = activate.clone();
        h_flex()
            .id(id)
            .tab_index(0)
            .on_key_down(move |event, window, cx| {
                let key = &event.keystroke;
                if !key.modifiers.modified()
                    && matches!(key.key.as_str(), "enter" | "space")
                    && !crate::ui::composing(window, cx)
                {
                    activate(window, cx);
                }
            })
            .on_click(move |event, window, cx| {
                // GPUI may synthesize another click on key-up if focus stayed on the button.
                if !matches!(event, ClickEvent::Keyboard(_)) {
                    click(window, cx);
                }
            })
    }

    /// Resolves manual and temporary search expansions together.
    pub(crate) fn open(&self, turn: &TurnKey, key: &DisclosureKey, auto: bool) -> bool {
        let id = (turn.clone(), key.clone());
        if self
            .find
            .as_ref()
            .is_some_and(|f| f.temporary_open.contains(&id))
        {
            return true;
        }
        self.persistent(&id, auto)
    }

    pub(super) fn persistent(&self, id: &(TurnKey, DisclosureKey), auto: bool) -> bool {
        match self
            .thread
            .as_ref()
            .and_then(|t| self.reading.get(t))
            .and_then(|s| s.disclosure.get(id))
            .copied()
            .unwrap_or_default()
        {
            Disclosure::Auto => auto,
            Disclosure::ManualOpen => true,
            Disclosure::ManualClosed => false,
        }
    }

    pub(super) fn copy_turn(&self, t: &ProjectedTurn, p: HarnPalette) -> (AnyElement, bool) {
        let id = format!("copy-turn-{}", t.events[0].seq);
        let is_copied = self.copied.as_ref() == Some(&id);
        let dispatch = self.dispatch.clone();
        let action = ReadingAction::CopyTurn(id.clone(), t.key.clone());
        let button = h_flex()
            .id(SharedString::from(id))
            .test_support()
            .aria_label(if is_copied {
                "Copied response"
            } else {
                "Copy response"
            })
            .h(px(24.))
            .px(px(6.))
            .gap(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_size(px(11.5))
            .text_color(if is_copied { p.ready_fg } else { p.fg_muted })
            .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                dispatch(action.clone(), w, cx);
            })
            .child(if is_copied {
                Icon::new(IconName::Check)
                    .size(px(11.))
                    .text_color(p.ready_fg)
            } else {
                Icon::new(IconName::Copy)
                    .size(px(11.))
                    .text_color(p.fg_muted)
            })
            .child(if is_copied { "Copied" } else { "Copy" })
            .into_any_element();
        (button, is_copied)
    }

    /// Builds the assistant response clipboard payload only after an explicit copy gesture.
    pub(crate) fn response_markdown(&self, key: &TurnKey) -> Option<String> {
        let row = *self.positions.borrow().get(key)?;
        let turn = self
            .rows
            .get(row.checked_sub(usize::from(self.preamble))?)?;
        super::find::response_markdown(turn)
    }

    pub(super) fn copy_button(
        &self,
        id: String,
        label: &str,
        text: String,
        p: HarnPalette,
    ) -> AnyElement {
        let is_copied = self.copied.as_ref() == Some(&id);
        let display = if is_copied { "Copied" } else { label };
        let dispatch = self.dispatch.clone();
        let action = ReadingAction::Copy(id.clone(), text);
        h_flex()
            .id(SharedString::from(id))
            .test_support()
            .aria_label(display.to_owned())
            .h(px(20.))
            .px(px(6.))
            .gap(px(4.))
            .rounded(px(4.))
            .cursor_pointer()
            .text_size(px(11.))
            .text_color(if is_copied { p.ready_fg } else { p.fg_muted })
            .hover(move |s| s.bg(p.hover).text_color(p.fg))
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                dispatch(action.clone(), w, cx);
            })
            .child(if is_copied {
                Icon::new(IconName::Check)
                    .size(px(11.))
                    .text_color(p.ready_fg)
            } else {
                Icon::new(IconName::Copy)
                    .size(px(11.))
                    .text_color(p.fg_muted)
            })
            .child(display.to_owned())
            .into_any_element()
    }

    pub(super) fn copy_icon_button(
        &self,
        id: String,
        aria_idle: &'static str,
        text: String,
        p: HarnPalette,
    ) -> (AnyElement, bool) {
        let is_copied = self.copied.as_ref() == Some(&id);
        let dispatch = self.dispatch.clone();
        let action = ReadingAction::Copy(id.clone(), text);
        let button = h_flex()
            .id(SharedString::from(id))
            .test_support()
            .aria_label(if is_copied { "Copied" } else { aria_idle })
            .size(px(20.))
            .flex_shrink_0()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                dispatch(action.clone(), w, cx);
            })
            .child(if is_copied {
                Icon::new(IconName::Check)
                    .size(px(11.))
                    .text_color(p.ready_fg)
            } else {
                Icon::new(IconName::Copy)
                    .size(px(11.))
                    .text_color(p.fg_muted)
            })
            .into_any_element();
        (button, is_copied)
    }

    pub(super) fn position(&self, cx: &App) -> ReadingAnchor {
        let list = self.scroller.read(cx);
        if list.is_following_tail() {
            return ReadingAnchor::FollowingTail;
        }
        let offset = list.logical_scroll_top();
        let Some(turn) = self
            .rows
            .get(offset.item_ix.saturating_sub(usize::from(self.preamble)))
        else {
            return ReadingAnchor::FollowingTail;
        };
        ReadingAnchor::Anchored {
            turn: turn.key.clone(),
            block: self.viewport.get().and_then(|viewport| {
                self.painted_blocks
                    .borrow()
                    .iter()
                    .filter(|(key, _, bounds)| {
                        key == &turn.key
                            && bounds.bottom() > viewport.top()
                            && bounds.top() < viewport.bottom()
                    })
                    .min_by_key(|(_, _, bounds)| bounds.top())
                    .map(|(_, key, bounds)| (key.clone(), (viewport.top() - bounds.top()).into()))
            }),
            offset_in_item: offset.offset_in_item.into(),
        }
    }

    /// Captures only geometry belonging to the displayed thread.
    pub(crate) fn capture_anchor(&self, id: &ThreadId, cx: &App) -> Option<ReadingAnchor> {
        (self.thread.as_ref() == Some(id)).then(|| self.position(cx))
    }

    /// Returns false until the projected turn is loaded, excluding live placeholder rows.
    pub(crate) fn apply_anchor(&self, anchor: &ReadingAnchor, cx: &mut App) -> bool {
        if let ReadingAnchor::Anchored { turn, block, .. } = anchor {
            let Some(row) = self.row_for(turn).and_then(|i| self.projected_row(i)) else {
                return false;
            };
            if let Some((key, _)) = block
                && row.start == crate::timeline::TurnStart::PartialStart
                && !row.blocks.contains(key)
            {
                return false;
            }
        }
        self.restore(anchor, cx);
        true
    }

    pub(super) fn restore(&self, position: &ReadingAnchor, cx: &mut App) {
        self.scroller.update(cx, |list, cx| match position {
            ReadingAnchor::FollowingTail => list.scroll_to_end(cx),
            ReadingAnchor::Anchored {
                turn,
                offset_in_item,
                block,
            } => {
                if let Some(&index) = self.positions.borrow().get(turn) {
                    let mut offset = list.logical_scroll_top();
                    let mut y = px(*offset_in_item);
                    if let Some((key, clipped)) = block
                        && let Some(viewport) = self.viewport.get()
                        && offset.item_ix == index
                        && let Some((_, _, bounds)) = self
                            .painted_blocks
                            .borrow()
                            .iter()
                            .find(|(t, k, _)| t == turn && k == key)
                    {
                        y = offset.offset_in_item + (bounds.top() - viewport.top()) + px(*clipped);
                    }
                    offset.item_ix = index;
                    offset.offset_in_item = y.max(px(0.));
                    list.scroll_to_offset(offset, cx);
                }
            }
        });
    }
    /// Matches an external control to its stable virtual row.
    pub(crate) fn row_for(&self, key: &TurnKey) -> Option<usize> {
        self.positions.borrow().get(key).copied()
    }

    /// Remeasures only the affected turn when controls outside the timeline change.
    pub(crate) fn invalidate(&self, key: &TurnKey, cx: &mut App) {
        if let Some(&index) = self.positions.borrow().get(key) {
            self.scroller.update(cx, |list, cx| {
                if index < list.item_count() {
                    list.remeasure_items(index..index + 1, cx);
                }
            });
        }
    }
    /// Applies an explicit disclosure independently of temporary search expansions.
    pub(crate) fn toggle(&mut self, turn: TurnKey, key: DisclosureKey, open: bool, cx: &mut App) {
        let Some(id) = &self.thread else { return };
        if open && matches!(key, DisclosureKey::Attachment(_)) {
            let entry = self.reading.entry(id.clone()).or_default();
            for ((existing_turn, existing_key), state) in &mut entry.disclosure {
                if existing_turn == &turn
                    && matches!(existing_key, DisclosureKey::Attachment(_))
                    && existing_key != &key
                    && *state == Disclosure::ManualOpen
                {
                    *state = Disclosure::ManualClosed;
                }
            }
            if let Some(find) = &mut self.find {
                find.temporary_open.retain(|(existing_turn, existing_key)| {
                    !(existing_turn == &turn
                        && matches!(existing_key, DisclosureKey::Attachment(_))
                        && existing_key != &key)
                });
            }
        }
        let index = (turn.clone(), key);
        if let Some(find) = &mut self.find {
            find.temporary_open.remove(&index);
        }
        self.reading
            .entry(id.clone())
            .or_default()
            .disclosure
            .insert(
                index,
                if open {
                    Disclosure::ManualOpen
                } else {
                    Disclosure::ManualClosed
                },
            );
        self.invalidate(&turn, cx);
    }
    /// Jumps to a loaded stable turn.
    pub(crate) fn jump(&self, key: &TurnKey, cx: &mut App) {
        if let Some(&row) = self.positions.borrow().get(key) {
            self.scroller
                .update(cx, |list, cx| list.scroll_to_item(row, cx));
        }
    }
    /// Returns the current column metrics.
    pub(crate) fn layout(&self) -> ReadingLayout {
        ReadingLayout::new(self.width, self.placement != StatusPlacement::Hidden)
            .with_find_open(self.find.is_some())
    }
    /// Keeps the same bar entity in its docked position.
    pub(crate) fn dock(&self) -> Option<AnyElement> {
        (self.placement == StatusPlacement::Docked).then(|| self.bar.clone().into_any_element())
    }

    fn breadcrumb_overlay(&self, p: HarnPalette, mono_font: SharedString) -> Option<AnyElement> {
        let (key, ordinal, label) = self.breadcrumb.as_ref()?;
        let layout = self.layout();
        let dispatch = self.dispatch.clone();
        let target_key = key.clone();
        let show_number = !self.earlier;
        let aria = if show_number {
            format!("Turn {ordinal} · {label}")
        } else {
            label.clone()
        };
        Some(
            h_flex()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(24.))
                .px(px(layout.gutter))
                .justify_center()
                .bg(p.canvas)
                .border_b_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .id("live-breadcrumb")
                        .test_support()
                        .aria_label(aria)
                        .w_full()
                        .max_w(px(layout.column))
                        .h_full()
                        .gap(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.text_color(p.fg))
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            dispatch(ReadingAction::Jump(target_key.clone()), w, cx);
                        })
                        .child(
                            Icon::new(LucideIcon::CornerLeftUp)
                                .size(px(12.))
                                .text_color(p.fg_muted),
                        )
                        .when(show_number, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono_font)
                                    .text_size(px(11.5))
                                    .text_color(p.fg_muted)
                                    .child(format!("Turn {ordinal}")),
                            )
                            .child(div().text_size(px(11.5)).text_color(p.fg_muted).child("·"))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(p.fg_2)
                                .child(label.clone()),
                        ),
                )
                .into_any_element(),
        )
    }

    fn tick_rail_overlay(
        &self,
        p: HarnPalette,
        mono_font: SharedString,
        cx: &App,
    ) -> Option<AnyElement> {
        if self.rows.len() < 2 || !self.layout().rail {
            return None;
        }
        let preamble = usize::from(self.preamble);
        let top_row = self.scroller.read(cx).logical_scroll_top().item_ix;
        let current_turn_idx = top_row
            .saturating_sub(preamble)
            .min(self.rows.len().saturating_sub(1));
        let active_turn_idx = self.active_row.and_then(|row| row.checked_sub(preamble));
        let show_numbers = !self.earlier;

        let dispatch_hover = self.dispatch.clone();
        let dispatch_rail = self.dispatch.clone();
        let rail_open = self.rail_open;

        let mut ticks = v_flex()
            .id("turn-rail")
            .test_support()
            .aria_label(if show_numbers {
                format!("Turn {} of {}", current_turn_idx + 1, self.rows.len())
            } else {
                format!("{} loaded turns", self.rows.len())
            })
            .items_end()
            .py_1()
            .cursor_pointer()
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                dispatch_rail(ReadingAction::Rail(!rail_open), w, cx);
            });

        if self.earlier {
            ticks = ticks.child(
                div()
                    .pr(px(2.))
                    .pb(px(2.))
                    .text_size(px(10.))
                    .text_color(p.fg_muted)
                    .child("⋮"),
            );
        }

        let step = self.rows.len().div_ceil(24);
        for (i, turn) in self.rows.iter().enumerate().step_by(step) {
            let is_current = i == current_turn_idx
                || (current_turn_idx > i && current_turn_idx < (i + step).min(self.rows.len()));
            let is_active = active_turn_idx == Some(i);
            let bar_color = tick_color(turn, is_current, is_active, p);
            let bar_width = if is_current { px(18.) } else { px(10.) };
            let key = turn.key.clone();
            let dispatch = self.dispatch.clone();
            let label = summary(turn);
            let aria = if show_numbers {
                format!("Jump to turn {}: {label}", i + 1)
            } else {
                format!("Jump to turn: {label}")
            };
            ticks = ticks.child(
                h_flex()
                    .id(SharedString::from(format!("turn-tick-{i}")))
                    .test_support()
                    .aria_label(aria)
                    .py(px(3.))
                    .pl_2()
                    .pr(px(2.))
                    .justify_end()
                    .cursor_pointer()
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(ReadingAction::Jump(key.clone()), w, cx);
                    })
                    .child(
                        div()
                            .h(px(2.))
                            .w(bar_width)
                            .rounded_full()
                            .bg(bar_color)
                            .when(!is_current, |bar| bar.opacity(0.78)),
                    ),
            );
        }

        let mut nav = h_flex()
            .id("turn-navigation")
            .items_center()
            .gap_2()
            .on_hover(move |hover, w, cx| {
                dispatch_hover(ReadingAction::HoverRail(*hover), w, cx);
            });

        if self.rail_open || self.rail_hover {
            nav = nav.child(self.render_tick_menu(
                current_turn_idx,
                active_turn_idx,
                show_numbers,
                p,
                mono_font,
            ));
        }
        nav = nav.child(ticks);

        Some(
            v_flex()
                .absolute()
                .right(px(14.))
                .top_0()
                .bottom_0()
                .justify_center()
                .items_end()
                .child(nav)
                .into_any_element(),
        )
    }

    fn render_tick_menu(
        &self,
        current_turn_idx: usize,
        active_turn_idx: Option<usize>,
        show_numbers: bool,
        p: HarnPalette,
        mono_font: SharedString,
    ) -> AnyElement {
        let mut menu = v_flex()
            .w(px(290.))
            .bg(p.canvas)
            .border_1()
            .border_color(p.border_strong)
            .rounded(px(10.))
            .p_1()
            .shadow_lg();
        if self.earlier {
            menu = menu.child(
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .text_size(px(11.))
                    .text_color(p.fg_muted)
                    .child("Earlier history available"),
            );
        }
        let rows = self.rows.clone();
        let dispatch = self.dispatch.clone();
        let height = px(rows.len().min(10) as f32 * 28.);
        let summaries = gpui_kit::uniform_list("turn-menu", rows.len(), move |range, _, _| {
            range
                .map(|i| {
                    let turn = &rows[i];
                    let label = summary(turn);
                    let is_current = i == current_turn_idx;
                    let is_active = active_turn_idx == Some(i);
                    let clock = turn
                        .events
                        .first()
                        .and_then(|e| format_clock_hm(e.created_at_ms));
                    let dispatch = dispatch.clone();
                    let key = turn.key.clone();
                    let mono = mono_font.clone();
                    let aria = if show_numbers {
                        format!("#{} {label}", i + 1)
                    } else {
                        label.clone()
                    };
                    h_flex()
                        .id(SharedString::from(format!("turn-summary-{i}")))
                        .test_support()
                        .aria_label(aria)
                        .h(px(28.))
                        .w_full()
                        .px(px(10.))
                        .gap_2()
                        .justify_between()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(p.fg)
                        .when(is_current, |row| row.bg(p.active))
                        .hover(move |s| s.bg(p.hover))
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            dispatch(ReadingAction::Jump(key.clone()), w, cx);
                        })
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_1()
                                .gap(px(6.))
                                .child(render_status_glyph(turn_badge_state(turn, is_active), p))
                                .when(show_numbers, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .font_family(mono.clone())
                                            .text_size(px(11.))
                                            .text_color(p.fg_muted)
                                            .child(format!("#{}", i + 1)),
                                    )
                                })
                                .child(div().min_w_0().flex_1().truncate().child(label)),
                        )
                        .when_some(clock, |row, time| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono)
                                    .text_size(px(10.5))
                                    .text_color(p.fg_muted)
                                    .child(time),
                            )
                        })
                })
                .collect()
        })
        .w_full()
        .h(height);
        menu.child(summaries).into_any_element()
    }

    /// Keeps a hovered summary separate from an explicitly pinned one.
    pub(crate) fn hover_rail(&mut self, hover: bool) {
        self.rail_hover = hover;
    }

    /// Tracks just the clipped prompt of the topmost tall turn.
    pub(crate) fn breadcrumb(
        &mut self,
        key: &TurnKey,
        bounds: Bounds<Pixels>,
        prompt: Option<Bounds<Pixels>>,
        cx: &App,
    ) -> bool {
        let Some(viewport) = self.viewport.get() else {
            return false;
        };
        let offset = self.scroller.read(cx).logical_scroll_top();
        if self.positions.borrow().get(key) != Some(&offset.item_ix) {
            return false;
        }
        let next = if bounds.size.height > (viewport.size.height * 0.85).max(px(240.))
            && prompt.is_some_and(|r| r.bottom() <= viewport.top())
        {
            let turn_idx = offset.item_ix.saturating_sub(usize::from(self.preamble));
            self.rows
                .get(turn_idx)
                .map(|t| (key.clone(), turn_idx + 1, summary(t)))
        } else {
            None
        };
        if self.breadcrumb == next {
            return false;
        }
        self.breadcrumb = next;
        true
    }
}

impl LiveReader {
    pub(super) fn manually_closed(&self, turn: &TurnKey, key: &DisclosureKey) -> bool {
        self.thread
            .as_ref()
            .and_then(|id| self.reading.get(id))
            .and_then(|r| r.disclosure.get(&(turn.clone(), key.clone())))
            == Some(&Disclosure::ManualClosed)
    }

    /// Installs the window-scoped handler before mounting the list.
    pub(crate) fn bind(&mut self, dispatch: Dispatch) {
        self.dispatch = dispatch;
    }

    /// Records the stable first visible turn before a manual prepend.
    pub(crate) fn remember_anchor(&mut self, cx: &App) {
        self.anchor = Some(self.position(cx));
    }
    /// Updates the rail popover independently of the list.
    pub(crate) fn show_rail(&mut self, open: bool) {
        self.rail_open = open;
    }
    /// Records a temporary acknowledgement of a clipboard action.
    pub(crate) fn copied(&mut self, id: Option<String>) {
        self.copied = id;
    }
    /// Captures the actual list viewport without consuming extra layout space.
    pub(crate) fn container(&self, scroller: AnyElement, p: HarnPalette, cx: &App) -> AnyElement {
        let viewport = self.viewport.clone();
        let measured = self.measured.clone();
        let blocks = self.measured_blocks.clone();
        let painted = self.painted_blocks.clone();
        let dispatch = self.dispatch.clone();
        let frame = self.frame.clone();
        let list = self.scroller.clone();
        let mono_font = HarnFonts::global(cx).mono;
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .on_children_prepainted(move |bounds, w, cx| {
                viewport.set(bounds.first().copied());
                *painted.borrow_mut() = std::mem::take(&mut *blocks.borrow_mut());
                // Only the latest painted geometry can prove an outcome was visible.
                let actions = std::mem::take(&mut *measured.borrow_mut());
                let generation = frame.get() + 1;
                frame.set(generation);
                let frame = frame.clone();
                let dispatch = dispatch.clone();
                let list = list.clone();
                let top = list.read(cx).logical_scroll_top();
                w.on_next_frame(move |w, cx| {
                    if generation == frame.get() && list.read(cx).logical_scroll_top() == top {
                        for action in actions {
                            dispatch(action, w, cx);
                        }
                    }
                });
            })
            .child(scroller)
            .children(self.breadcrumb_overlay(p, mono_font.clone()))
            .children(self.tick_rail_overlay(p, mono_font, cx))
            .into_any_element()
    }
    /// Checks the bottom edge of the outcome rather than the enclosing turn.
    pub(crate) fn tail_visible(&self, key: &TurnKey, row: Bounds<Pixels>, cx: &App) -> bool {
        let Some(viewport) = self.viewport.get() else {
            return false;
        };
        let Some(&index) = self.positions.borrow().get(key) else {
            return false;
        };
        index >= self.scroller.read(cx).logical_scroll_top().item_ix
            && row.bottom() > viewport.top()
            && row.bottom() - px(4.) < viewport.bottom()
            && row.right() > viewport.left()
            && row.left() < viewport.right()
    }
    /// Resolves status placement outside the row callback and retires removed threads.
    pub(crate) fn prepare(
        &mut self,
        model: &crate::daemon::DaemonStatusModel,
        visible: bool,
        p: HarnPalette,
        cx: &mut App,
    ) {
        if let Some(c) = &model.catalog {
            self.reading.retain(|id, _| c.thread(id).is_some());
        }
        if model.page_mode() != Some(crate::daemon::HistoryMode::Earlier) {
            self.anchor = None;
        }
        let top = self.scroller.read(cx).logical_scroll_top().item_ix;
        if self
            .breadcrumb
            .as_ref()
            .is_some_and(|(key, _, _)| self.positions.borrow().get(key) != Some(&top))
        {
            self.breadcrumb = None;
        }
        self.check_selection(cx);
        let timeline = self.thread.as_ref().and_then(|id| model.timeline.get(id));
        let active = self
            .status
            .as_ref()
            .filter(|_| visible)
            .and_then(|s| timeline?.active(s));
        self.placement = StatusPlacement::resolve(
            active.is_some(),
            self.scroller.read(cx).is_scrolled_up(),
            self.active_row,
        );
        self.bar.update(cx, |bar, cx| {
            bar.sync(
                active.as_ref(),
                self.revisions.1,
                self.placement,
                self.active_row,
                p,
                cx,
            )
        });
        let earlier = timeline.is_some_and(|t| t.earlier().is_some());
        let loading = model.page_mode().is_some();
        if earlier != self.earlier || loading != self.loading {
            self.earlier = earlier;
            self.loading = loading;
            if !self.is_empty() {
                self.scroller
                    .update(cx, |list, cx| list.remeasure_items(0..1, cx));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gutters_and_margin_follow_the_actual_stage() {
        for (width, gutter, column, rail) in [
            (680., 16., 648., false),
            (681., 24., 633., false),
            (823., 24., 760., false),
            (824., 24., 760., true),
            (840., 24., 760., true),
            (841., 28., 760., true),
        ] {
            let l = ReadingLayout::new(width, false);
            assert_eq!((l.gutter, l.column, l.rail), (gutter, column, rail));
            assert!(l.show_jump_button());
            assert!(!l.with_find_open(true).show_jump_button());
        }
    }
}
