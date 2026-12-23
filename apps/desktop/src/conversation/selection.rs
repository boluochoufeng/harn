//! Anchors one selection toolbar outside the recycled list and validates its source on use.

use super::{LiveReader, ReadingAction, live::TextKey};
use crate::{timeline::TurnKey, ui::HarnPalette};
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    Anchor, AnyElement, App, EntityId, InteractiveElement as _, IntoElement, ListOffset,
    MouseButton, ParentElement as _, Pixels, Point, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, anchored, deferred, div, point, px,
};
use harn_protocol::{ThreadId, TurnId};
use std::rc::Rc;

/// Identifies the exact virtual row and text entity producing a deferred report.
#[derive(Clone, PartialEq)]
pub(crate) struct Source {
    thread: ThreadId,
    row: TextKey,
    generation: EntityId,
}

/// Preserves the immutable source and anchor through a press and any intervening paints.
pub(crate) struct SelectionActionsOverlay {
    source: Source,
    text: String,
    position: Point<Pixels>,
    anchor: ListOffset,
}

/// Selects a local action without creating a daemon thread.
#[derive(Clone, Copy)]
pub(crate) enum SelectionCommand {
    /// Attaches the selection to its original thread.
    Quote,
    /// Quotes into a local workspace draft.
    NewTab,
    /// Copies only the immutable selected text.
    Copy,
}

impl LiveReader {
    /// Captures the entity generation before the virtual list releases the row.
    pub(super) fn selection_handler(
        &self,
        row: TextKey,
        generation: EntityId,
    ) -> impl Fn(Option<(String, Point<Pixels>)>, &mut gpui_kit::Window, &mut App) + use<> {
        let source = Source {
            thread: self
                .thread
                .clone()
                .expect("markdown rows belong to a selected thread"),
            row,
            generation,
        };
        let dispatch = self.dispatch.clone();
        move |report, w, cx| dispatch(ReadingAction::Selection(source.clone(), report), w, cx)
    }

    fn current(&self, source: &Source) -> bool {
        self.thread.as_ref() == Some(&source.thread)
            && self.positions.borrow().contains_key(&source.row.0)
            && self
                .views
                .get(&source.row)
                .is_some_and(|v| v.entity_id() == source.generation)
    }

    /// Accepts clears only from the source which still owns the overlay.
    pub(crate) fn selected(
        &mut self,
        source: Source,
        report: Option<(String, Point<Pixels>)>,
        cx: &App,
    ) {
        if !self.current(&source) {
            return;
        }
        if let Some((text, position)) = report {
            self.selection = Some(Rc::new(SelectionActionsOverlay {
                source,
                text,
                position,
                anchor: self.scroller.read(cx).logical_scroll_top(),
            }));
        } else if self.selection.as_ref().is_some_and(|s| s.source == source) {
            self.selection = None;
        }
    }

    /// Requests scroll-driven repaint only while a toolbar is visible.
    pub(crate) fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    /// Dismisses the singleton independently of native copy support.
    pub(crate) fn dismiss_selection(&mut self) -> bool {
        self.selection.take().is_some()
    }

    fn valid_selection(&self, s: &SelectionActionsOverlay, cx: &App) -> bool {
        self.current(&s.source) && self.scroller.read(cx).logical_scroll_top() == s.anchor
    }

    /// Consumes an activation once, rejecting clicks from stale frames.
    pub(crate) fn take_selected(
        &mut self,
        s: &Rc<SelectionActionsOverlay>,
        cx: &App,
    ) -> Option<(ThreadId, Option<TurnId>, String)> {
        if !Rc::ptr_eq(self.selection.as_ref()?, s) {
            return None;
        }
        self.selection = None;
        if !self.valid_selection(s, cx) {
            return None;
        }
        let turn = match &s.source.row.0 {
            TurnKey::Turn(t) => Some(t.clone()),
            _ => None,
        };
        Some((s.source.thread.clone(), turn, s.text.clone()))
    }

    /// Expires a selection even when scrolling leaves the scrolled-up flag unchanged.
    pub(super) fn check_selection(&mut self, cx: &App) {
        if self
            .selection
            .as_ref()
            .is_some_and(|s| !self.valid_selection(s, cx))
        {
            self.selection = None;
        }
    }

    /// Keeps the entire toolbar in one fixed selection-preserving hit region.
    pub(crate) fn selection_overlay(&self, p: HarnPalette, cx: &App) -> Option<AnyElement> {
        let selected = self.selection.as_ref()?;
        if !self.valid_selection(selected, cx) {
            return None;
        }
        let dispatch = self.dispatch.clone();
        let mut bar = h_flex()
            .id("selection-actions")
            .test_support()
            .keep_text_selection("selection-keep")
            .occlude()
            .p_1()
            .rounded(px(8.))
            .shadow_lg()
            .bg(p.elevated)
            .border_1()
            .border_color(p.border_strong)
            .on_mouse_down(MouseButton::Left, |_, w, cx| {
                w.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_down_out(move |_, w, cx| dispatch(ReadingAction::DismissSelection, w, cx));
        for (id, label, action) in [
            ("selection-quote", "Quote", SelectionCommand::Quote),
            ("selection-tab", "New tab", SelectionCommand::NewTab),
            ("selection-copy", "Copy", SelectionCommand::Copy),
        ] {
            let dispatch = self.dispatch.clone();
            let snapshot = selected.clone();
            bar = bar.child(
                div()
                    .id(id)
                    .test_support()
                    .text_size(px(12.))
                    .text_color(p.fg)
                    .px_2()
                    .py_1()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .child(label)
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(ReadingAction::UseSelection(snapshot.clone(), action), w, cx);
                    }),
            );
        }
        Some(
            deferred(
                anchored()
                    .position(selected.position)
                    .anchor(Anchor::BottomLeft)
                    .offset(point(px(0.), px(-8.)))
                    .snap_to_window()
                    .child(bar),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}
