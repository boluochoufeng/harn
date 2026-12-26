//! Presents virtual conversation rows from committed milestones, pending decisions and live buffers.

use super::find::FindSession;
use super::live_status::{HEIGHT, LiveStatusBar, StatusPlacement};
use super::navigation::{
    DisclosureKey as Key, Dispatch, ReadingAction, ReadingAnchor, ThreadReading,
};
use super::primitives::{
    format_clock_hm, format_duration_compact, format_tokens_compact, render_chevron,
    render_turn_footer_shell, render_work_rail_shell,
};
use super::scroll::{markdown_view, new_scroller};
use super::work_rail::{Block, Rail};
use crate::timeline::{
    ActiveBlock, BlockKey, LiveContent, LiveThreadStream, Outcome, ProjectedTurn, ThreadTimeline,
    ThreadTimelineStore, TurnKey, TurnStart,
};
use crate::ui::{HarnFonts, HarnPalette, render_spinning_icon};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{StyledExt as _, TextViewState};
use gpui_kit::component::{Icon, h_flex, message_scroller::MessageScrollerState, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, div, px,
};
use harn_protocol::{
    AssistantMessagePhase, EventPayload, SubAgentActivityKind, Thread, ThreadId, ThreadStatus,
    ToolCallStatus, WorkspaceId,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

type BlockGeometry = Rc<RefCell<Vec<(TurnKey, BlockKey, gpui_kit::Bounds<gpui_kit::Pixels>)>>>;

pub(super) type TextKey = (TurnKey, BlockKey);

pub(super) struct TextUpdate {
    source: Arc<str>,
    replacement: u64,
    _parsed: Option<gpui_kit::Subscription>,
}

/// Owns virtual layout and lazily materialized text for the selected thread.
pub(crate) struct LiveReader {
    pub(super) selection: Option<Rc<super::selection::SelectionActionsOverlay>>,
    pub(super) drawers: HashMap<(TurnKey, Key), super::find::Drawer>,
    pub(super) bar: Entity<LiveStatusBar>,
    pub(super) placement: StatusPlacement,
    pub(super) reading: HashMap<ThreadId, ThreadReading>,
    pub(super) find: Option<FindSession>,
    pub(super) dispatch: Dispatch,
    pub(super) copied: Option<String>,
    pub(super) edit_feedback: Option<(TurnKey, SharedString, gpui_kit::Task<()>)>,
    pub(super) breadcrumb: Option<(TurnKey, usize, String)>,
    pub(super) earlier: bool,
    pub(super) loading: bool,
    pub(super) rail_open: bool,
    pub(super) rail_hover: bool,
    pub(super) measured_blocks: BlockGeometry,
    pub(super) painted_blocks: BlockGeometry,
    pub(super) measured: Rc<RefCell<Vec<ReadingAction>>>,
    pub(super) frame: Rc<std::cell::Cell<u64>>,
    pub(super) viewport: Rc<std::cell::Cell<Option<gpui_kit::Bounds<gpui_kit::Pixels>>>>,
    pub(super) anchor: Option<ReadingAnchor>,
    pub(super) earlier_focus: gpui_kit::FocusHandle,
    pub(super) scroller: Entity<MessageScrollerState>,
    pub(super) thread: Option<ThreadId>,
    pub(super) workspace_id: Option<WorkspaceId>,
    pub(super) workspace_root: Option<String>,
    pub(super) status: Option<ThreadStatus>,
    pub(super) rows: Vec<Arc<ProjectedTurn>>,
    pub(super) positions: Rc<RefCell<HashMap<TurnKey, usize>>>,
    pub(super) preamble: bool,
    pending: bool,
    pending_changed: bool,
    cold: bool,
    pub(super) active_row: Option<usize>,
    pub(super) revisions: (u64, u64),
    pub(super) width: f32,
    pub(super) views: HashMap<TextKey, Entity<TextViewState>>,
    sources: HashMap<TextKey, TextUpdate>,
    replacement: u64,
}

impl LiveReader {
    /// Starts with no selected thread or materialized rows.
    pub(crate) fn new(cx: &mut App) -> Self {
        let scroller = new_scroller(0, cx);
        Self {
            selection: None,
            drawers: HashMap::new(),
            bar: cx.new(|_| LiveStatusBar::new(scroller.clone())),
            placement: StatusPlacement::Hidden,
            reading: HashMap::new(),
            find: None,
            dispatch: Rc::new(|_, _, _| {}),
            copied: None,
            edit_feedback: None,
            breadcrumb: None,
            earlier: false,
            loading: false,
            rail_open: false,
            rail_hover: false,
            viewport: Rc::default(),
            measured_blocks: Rc::default(),
            painted_blocks: Rc::default(),
            measured: Rc::default(),
            frame: Rc::default(),
            anchor: None,
            earlier_focus: cx.focus_handle(),
            scroller,
            thread: None,
            workspace_id: None,
            workspace_root: None,
            status: None,
            rows: vec![],
            positions: Rc::default(),
            preamble: false,
            pending: false,
            pending_changed: false,
            cold: false,
            active_row: None,
            revisions: (0, 0),
            width: 0.,
            views: HashMap::new(),
            sources: HashMap::new(),
            replacement: 0,
        }
    }

    /// Updates the active workspace identity and root path used to normalize historical edit and
    /// attachment paths for read-only Diff navigation.
    pub(crate) fn set_workspace(&mut self, workspace: Option<(WorkspaceId, String)>) {
        match workspace {
            Some((id, root)) => {
                self.workspace_id = Some(id);
                self.workspace_root = Some(root);
            }
            None => {
                self.workspace_id = None;
                self.workspace_root = None;
            }
        }
    }

    /// Tracks the source row until the feedback timer expires or another jump supersedes it.
    pub(crate) fn set_edit_feedback(
        &mut self,
        feedback: Option<(TurnKey, SharedString, gpui_kit::Task<()>)>,
    ) {
        self.edit_feedback = feedback;
    }

    /// Returns the reading width used for virtual row measurements.
    #[cfg(test)]
    pub(crate) fn reading_width(&self) -> f32 {
        self.width
    }

    /// Borrows the list shared by measurement and rendering.
    pub(crate) fn scroller(&self) -> &Entity<MessageScrollerState> {
        &self.scroller
    }

    /// Shares one trailing slot with a cold active turn until the authoritative prompt arrives.
    pub(crate) fn set_pending(&mut self, pending: bool) {
        self.pending_changed = self.pending != pending;
        self.pending = pending;
    }

    /// Locates the temporary prompt without assigning a synthetic sequence number.
    pub(crate) fn pending_row(&self, index: usize) -> bool {
        self.pending && index == self.rows.len() + usize::from(self.preamble)
    }

    /// Includes preambles and active turns with no committed milestones.
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty() && !self.preamble && !self.cold && !self.pending
    }

    /// Updates layout before list rendering, outside the scroller's row borrow.
    pub(crate) fn sync(
        &mut self,
        thread: Option<&Thread>,
        store: &ThreadTimelineStore,
        synced: bool,
        width: f32,
        cx: &mut App,
    ) {
        let id = thread.map(|t| &t.id);
        let changed = self.thread.as_ref() != id;
        let timeline = id.and_then(|id| store.get(id));
        let revisions = timeline.map_or((0, 0), ThreadTimeline::revisions);
        let status = thread.filter(|_| synced).map(|t| &t.status);
        let state_changed = self.status.as_ref() != status || self.pending_changed;
        if !changed && !state_changed && revisions == self.revisions && self.width == width {
            return;
        }
        if changed {
            if let Some(old) = self.thread.clone() {
                let position = self
                    .find
                    .take()
                    .map(|f| f.before)
                    .unwrap_or_else(|| self.position(cx));
                self.reading.entry(old).or_default().position = position;
            }
            self.breadcrumb = None;
            self.rail_open = false;
            self.rail_hover = false;
            self.anchor = None;
            self.viewport.set(None);
            self.painted_blocks.borrow_mut().clear();
            self.measured_blocks.borrow_mut().clear();
            self.drawers.clear();
            self.selection = None;
            self.views.clear();
            self.sources.clear();
            self.positions = Rc::default();
            self.thread = id.cloned();
        }
        let replacement = timeline.map_or(0, ThreadTimeline::replacement_revision);
        let replaced = self.replacement != replacement;
        self.replacement = replacement;
        let old_active = self.active_row;
        let structural = changed || self.revisions.0 != revisions.0;
        let old_preamble = self.preamble;
        let previous = structural.then(|| std::mem::take(&mut self.rows));
        if structural {
            self.rows = timeline
                .into_iter()
                .flat_map(ThreadTimeline::turns)
                .cloned()
                .collect();
            self.preamble = timeline.is_some_and(|t| !t.preamble().is_empty());
        }
        let active = status.and_then(|s| timeline?.active(s));
        if structural || state_changed || self.active_row.is_none() && active.is_some() {
            let mut positions = self.positions.borrow_mut();
            positions.clear();
            let offset = usize::from(self.preamble);
            positions.extend(
                self.rows
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (t.key.clone(), i + offset)),
            );
            self.cold = active.as_ref().is_some_and(|a| a.turn.is_none());
            self.active_row = active.as_ref().and_then(|a| {
                let key = TurnKey::Turn(a.turn_id.clone());
                if self.cold {
                    positions.insert(key.clone(), self.rows.len() + offset);
                }
                positions.get(&key).copied()
            });
        }
        let count =
            self.rows.len() + usize::from(self.preamble) + usize::from(self.cold || self.pending);
        let old = self.scroller.read(cx).item_count();
        let before = previous
            .as_ref()
            .and_then(|turns| turns.first())
            .and_then(|first| self.positions.borrow().get(&first.key).copied())
            .map(|row| row.saturating_sub(usize::from(old_preamble)))
            .unwrap_or(0)
            .min(count.saturating_sub(old));
        let prepended_turns = before.saturating_sub(usize::from(self.preamble && !old_preamble));
        let mut dirty = Vec::new();
        if self.pending_changed && count > 0 {
            dirty.push(count - 1);
        }
        self.pending_changed = false;
        if let Some(previous) = previous {
            if self.preamble != old_preamble && count > 0 {
                dirty.push(0);
            }
            dirty.extend(
                changed_turns(&previous, &self.rows, prepended_turns)
                    .map(|i| i + usize::from(self.preamble)),
            );
        }
        for row in old_active
            .map(|i| i + before)
            .into_iter()
            .chain(self.active_row)
        {
            if row < count && !dirty.contains(&row) {
                dirty.push(row);
            }
        }
        let stream = active.as_ref().and_then(|a| a.stream);
        if (structural || state_changed || replaced)
            && (!self.views.is_empty() || !self.drawers.is_empty())
        {
            self.sync_committed(&dirty, stream, cx);
        }
        if let Some(a) = active
            && let Some(stream) = stream
        {
            for item in stream.items() {
                if let LiveContent::Tool(output) = &item.content {
                    self.sync_drawer(
                        &TurnKey::Turn(a.turn_id.clone()),
                        Key::Tool(BlockKey::Item(item.key.clone())),
                        output.text(),
                        cx,
                    );
                } else if let LiveContent::Assistant { text, .. } = &item.content {
                    let key = (
                        TurnKey::Turn(a.turn_id.clone()),
                        BlockKey::Item(item.key.clone()),
                    );
                    self.sync_text(&key, text, cx);
                }
            }
        }
        self.status = status.cloned();
        self.scroller.update(cx, |list, cx| {
            if changed {
                list.reset(count, cx);
                return;
            }
            if before > 0 {
                list.prepend(before, cx);
            }
            if count > old + before {
                list.append(count - old - before, cx);
            } else if count < old {
                list.splice(count..old, 0, cx);
            }
            if self.width != width {
                list.remeasure_items(0..count, cx);
            } else {
                for row in dirty {
                    // Appended rows have no cached height until their first layout.
                    if row < old + before || Some(row) == self.active_row {
                        list.remeasure_items(row..row + 1, cx);
                    }
                }
            }
        });
        if changed && let Some(saved) = id.and_then(|id| self.reading.get(id)) {
            self.restore(&saved.position, cx);
        } else if before > 0
            && let Some(anchor) = self.anchor.take()
        {
            self.restore(&anchor, cx);
        }
        self.width = width;
        self.revisions = revisions;
    }

    /// Reports whether an explicit backward request is still holding a reading position.
    #[cfg(test)]
    pub(crate) fn has_anchor(&self) -> bool {
        self.anchor.is_some()
    }

    /// Observes the isolated activity clock in headless rendering tests.
    #[cfg(test)]
    pub(crate) fn observe_clock(
        &self,
        ticks: Rc<std::cell::Cell<usize>>,
        cx: &mut App,
    ) -> gpui_kit::Subscription {
        cx.observe(&self.bar, move |_, _| ticks.set(ticks.get() + 1))
    }

    /// Checks retention of navigation state for an inactive reader.
    #[cfg(test)]
    pub(crate) fn has_reading(&self, id: &ThreadId) -> bool {
        self.reading.contains_key(id)
    }

    /// Checks the single-message scenario for accidental cache duplication.
    #[cfg(test)]
    pub(crate) fn assistant_view(&self) -> Option<Entity<TextViewState>> {
        assert!(
            self.views.len() <= 1,
            "one assistant item must have exactly one text view"
        );
        self.views.values().next().cloned()
    }

    fn sync_committed(&mut self, rows: &[usize], stream: Option<&LiveThreadStream>, cx: &mut App) {
        for &row in rows {
            let Some(turn) = row
                .checked_sub(usize::from(self.preamble))
                .and_then(|i| self.rows.get(i))
                .cloned()
            else {
                continue;
            };
            for block in &turn.blocks {
                match block {
                    BlockKey::Item(crate::timeline::StreamItemKey::Assistant(_)) => {
                        if let Some(EventPayload::AssistantMessage(msg)) =
                            turn.block(block).map(|e| &e.payload)
                        {
                            self.sync_text(&(turn.key.clone(), block.clone()), &msg.text, cx);
                        }
                    }
                    BlockKey::Item(item @ crate::timeline::StreamItemKey::ToolOutput(id))
                        if !self.drawers.is_empty() =>
                    {
                        // The live overlay below owns this drawer while its stream is present.
                        if Some(row) == self.active_row
                            && stream.and_then(|s| s.item(item)).is_some()
                        {
                            continue;
                        }
                        let output = turn
                            .tools
                            .get(id)
                            .and_then(|tool| tool.output.as_deref())
                            .unwrap_or_default();
                        self.sync_drawer(&turn.key, Key::Tool(block.clone()), output, cx);
                    }
                    _ => {}
                }
            }
            for (path, changes) in &turn.edits.files {
                let file = Key::File(path.clone());
                if self.drawers.contains_key(&(turn.key.clone(), file.clone())) {
                    self.sync_drawer(&turn.key, file, &super::edits::captured_diff(changes), cx);
                }
            }
        }
    }

    fn sync_text(&mut self, key: &TextKey, source: &str, cx: &mut App) {
        let Some(previous) = self.sources.get(key) else {
            return;
        };
        if previous.source.as_ref() == source {
            return;
        }
        let Some(view) = self.views.get(key) else {
            return;
        };
        view.update(cx, |state, cx| {
            if previous.replacement == self.replacement
                && let Some(suffix) = source.strip_prefix(previous.source.as_ref())
            {
                state.push_str(suffix, cx);
            } else {
                state.set_text(source, cx);
            }
        });
        let update = self.track_parse(&key.0, view, source, cx);
        self.sources.insert(key.clone(), update);
    }

    pub(super) fn track_parse(
        &self,
        turn: &TurnKey,
        view: &Entity<TextViewState>,
        source: &str,
        cx: &mut App,
    ) -> TextUpdate {
        let source = Arc::<str>::from(source);
        let parsed = (view.read(cx).rendered_text().source() != source.as_ref()).then(|| {
            let positions = Rc::downgrade(&self.positions);
            let scroller = self.scroller.clone();
            let turn = turn.clone();
            let expected = source.clone();
            let mut pending = Some((positions, scroller, turn));
            cx.observe(view, move |view, cx| {
                let Some((positions, scroller, turn)) = pending
                    .take_if(|_| view.read(cx).rendered_text().source() == expected.as_ref())
                else {
                    return;
                };
                // Parsing can finish during layout or after history shifted the turn.
                cx.defer(move |cx| {
                    let Some(row) = positions
                        .upgrade()
                        .and_then(|map| map.borrow().get(&turn).copied())
                    else {
                        return;
                    };
                    scroller.update(cx, |list, cx| {
                        if row < list.item_count() {
                            list.remeasure_items(row..row + 1, cx);
                        }
                    });
                });
            })
        });
        TextUpdate {
            source,
            replacement: self.replacement,
            _parsed: parsed,
        }
    }

    fn markdown(
        &mut self,
        key: TextKey,
        source: &str,
        commentary: bool,
        p: HarnPalette,
        cx: &mut App,
    ) -> AnyElement {
        let view = markdown_view(&mut self.views, key.clone(), source, cx);
        if !self.sources.contains_key(&key) {
            let update = self.track_parse(&key.0, &view, source, cx);
            self.sources.insert(key.clone(), update);
        }
        self.highlight(&key.0, Some(&key.1), None, &view, cx);
        let content = div()
            .id(("selectable-markdown", view.entity_id()))
            .test_support()
            .w_full()
            .text_size(px(if commentary { 13. } else { 14. }))
            .line_height(px(if commentary { 20. } else { 23. }))
            .text_color(if commentary { p.fg_2 } else { p.fg })
            .child(crate::ui::selectable_markdown(
                &view,
                &p,
                self.selection_handler(key.clone(), view.entity_id()),
            ));
        if commentary {
            h_flex()
                .w_full()
                .items_start()
                .ml(px(2.))
                .pl(px(10.))
                .gap_2()
                .border_l(px(2.))
                .border_color(p.border_strong)
                .child(
                    div().mt(px(4.)).flex_shrink_0().child(
                        Icon::new(LucideIcon::CornerDownRight)
                            .size(px(12.5))
                            .text_color(p.fg_muted),
                    ),
                )
                .child(div().min_w_0().flex_1().child(content))
                .into_any_element()
        } else {
            content.into_any_element()
        }
    }

    /// Exposes the same durable turn used by virtual row layout, including synthetic groups.
    pub(crate) fn projected_row(&self, index: usize) -> Option<&ProjectedTurn> {
        self.rows
            .get(index.checked_sub(usize::from(self.preamble))?)
            .map(Arc::as_ref)
    }

    /// Renders one stable row, including a stream whose prompt has not loaded yet.
    pub(crate) fn row<V: 'static>(
        &mut self,
        index: usize,
        store: &ThreadTimelineStore,
        approval: Option<(harn_protocol::EventSeq, AnyElement)>,
        mut cards: HashMap<harn_protocol::EventSeq, AnyElement>,
        p: HarnPalette,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let Some(timeline) = self.thread.as_ref().and_then(|id| store.get(id)) else {
            return div().into_any_element();
        };
        let mono_font = HarnFonts::global(cx).mono;
        let mut body = v_flex()
            .w_full()
            .max_w(px(self.layout().column))
            .gap(px(16.))
            .text_color(p.fg)
            .line_height(px(20.));
        let mut geometry = None;

        if self.preamble && index == 0 {
            for e in timeline.preamble() {
                if let EventPayload::HandoffIn(h) = &e.payload {
                    body = body.child(render_handoff_card(h, p, mono_font.clone()));
                }
            }
        } else {
            let turn = self.rows.get(index - usize::from(self.preamble)).cloned();
            let status = self.status.clone();
            let active = status
                .as_ref()
                .filter(|_| self.active_row == Some(index))
                .and_then(|s| timeline.active(s));
            if turn
                .as_ref()
                .is_some_and(|t| t.start == TurnStart::PartialStart)
            {
                body = body.child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.fg_muted)
                        .child("Earlier steps are outside this page."),
                );
            }
            let Some(key) = turn
                .as_ref()
                .map(|t| t.key.clone())
                .or_else(|| active.as_ref().map(|a| TurnKey::Turn(a.turn_id.clone())))
            else {
                return div().into_any_element();
            };
            let turn_group = SharedString::from(match &key {
                TurnKey::Turn(id) => format!("turn-group-{id}"),
                TurnKey::Synthetic(seq) => format!("turn-group-syn-{seq}"),
            });
            let t = turn.as_deref();
            let durable = |k: &BlockKey| t?.block(k).map(|e| &e.payload);
            let mut blocks: Vec<_> = if let Some(a) = &active {
                a.blocks()
                    .map(|b| match b {
                        ActiveBlock::Committed(k, live) => Block {
                            key: k.clone(),
                            live,
                            event: durable(k),
                        },
                        ActiveBlock::Streaming(item) => Block {
                            key: BlockKey::Item(item.key.clone()),
                            live: Some(item),
                            event: None,
                        },
                    })
                    .collect()
            } else {
                t.into_iter()
                    .flat_map(|t| &t.blocks)
                    .map(|k| Block {
                        key: k.clone(),
                        live: None,
                        event: durable(k),
                    })
                    .collect()
            };
            if let Some((seq, card)) = approval {
                super::work_rail::place_approval(&mut blocks, seq);
                cards.insert(seq, card);
            }
            let rail = Rail::new(self, &key, t, &blocks, active.is_some());
            let latest = rail.latest_activity(&blocks, t);
            let settled = t.is_some_and(|t| t.outcome.is_some());
            let has_plan = t.is_some_and(|t| t.plan.is_some());
            let turn_duration = t.and_then(|t| t.duration_ms).filter(|&ms| ms > 0);
            let duration_above = (settled && rail.count > 0 && !has_plan)
                .then_some(turn_duration)
                .flatten();

            // Render the leading UserMessage first so `body.children.first()` remains the prompt
            // geometry anchor used by the 24px sticky breadcrumb.
            let mut start_idx = 0usize;
            if let Some(first_block) = blocks.first()
                && let Some(EventPayload::UserMessage(m)) = first_block.event
                && let Some(turn_ref) = t
                && let Some(event) = turn_ref.block(&first_block.key)
            {
                body = body.child(self.prompt(turn_ref, event.seq, event.created_at_ms, m, cx, p));
                start_idx = 1;
            }

            // Render PlanHeader at top level (replaces `Worked for ...` when settled with work).
            if let Some(turn_ref) = t
                && let Some(plan_el) = self.plan(turn_ref, settled && rail.count > 0, rail.open, p)
            {
                body = body.child(plan_el);
            }

            let mut body_items: Vec<AnyElement> = Vec::new();
            let mut work_group: Vec<AnyElement> = Vec::new();
            let flush_work_group =
                |body_items: &mut Vec<AnyElement>, work_group: &mut Vec<AnyElement>| {
                    if !work_group.is_empty() {
                        let steps = std::mem::take(work_group);
                        body_items.push(render_work_rail_shell(steps, p));
                    }
                };

            if rail.count > 0 && !(settled && has_plan) {
                body_items.push(self.render_work_toggle(
                    &key,
                    active.is_some(),
                    duration_above,
                    rail.open,
                    p,
                ));
            }

            let mut earlier_rendered = false;
            for (i, b) in blocks.iter().enumerate().skip(start_idx) {
                if matches!(b.event, Some(EventPayload::PlanUpdated(_))) {
                    continue;
                }
                if rail.open
                    && rail.earlier > 0
                    && !earlier_rendered
                    && matches!(
                        b.key,
                        BlockKey::Item(crate::timeline::StreamItemKey::ToolOutput(_))
                    )
                {
                    earlier_rendered = true;
                    flush_work_group(&mut body_items, &mut work_group);
                    body_items.push(self.render_earlier_work_toggle(
                        &key,
                        rail.earlier,
                        rail.show_earlier,
                        p,
                    ));
                }
                if !rail.shown(i, b, t) {
                    continue;
                }
                let is_pending_decision = b
                    .decision()
                    .is_some_and(|id| t.is_some_and(|t| t.pending.contains_key(id)));
                let item = match &b.key {
                    BlockKey::Event(seq) if cards.contains_key(seq) => cards.remove(seq),
                    BlockKey::Item(crate::timeline::StreamItemKey::ToolOutput(_)) => {
                        Some(self.tool(&key, t, b, rail.primary(i), p, cx))
                    }
                    BlockKey::Item(crate::timeline::StreamItemKey::Reasoning(_)) => {
                        Some(self.reasoning(&key, b, Some(i) == latest, p, cx))
                    }
                    _ if b.event.is_none() => match b.live.map(|l| &l.content) {
                        Some(LiveContent::Assistant { text, phase }) => Some(self.markdown(
                            (key.clone(), b.key.clone()),
                            text,
                            *phase == Some(AssistantMessagePhase::Commentary),
                            p,
                            cx,
                        )),
                        _ => None,
                    },
                    _ => t.and_then(|t| self.committed(index, t, &b.key, p, cx)),
                };
                if let Some(item) = item {
                    let measured = self.measured_blocks.clone();
                    let turn = key.clone();
                    let block = b.key.clone();
                    let reveal = b
                        .decision()
                        .and_then(|id| self.bar.read(cx).decision_target(id));
                    let wrap =
                        div()
                            .w_full()
                            .child(item)
                            .on_children_prepainted(move |bounds, w, _| {
                                if let Some(card) = bounds.first() {
                                    measured.borrow_mut().push((
                                        turn.clone(),
                                        block.clone(),
                                        *card,
                                    ));
                                    if reveal.as_ref().is_some_and(|r| r.replace(false)) {
                                        w.request_autoscroll(*card);
                                    }
                                }
                            });
                    let element = wrap.id(("live-block", i)).into_any_element();
                    if b.work() && !is_pending_decision {
                        work_group.push(element);
                    } else {
                        flush_work_group(&mut body_items, &mut work_group);
                        body_items.push(element);
                    }
                }
                if b.live.is_some_and(|l| l.truncated) {
                    flush_work_group(&mut body_items, &mut work_group);
                    body_items.push(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.fg_muted)
                            .child("Partial live output")
                            .into_any_element(),
                    );
                }
            }
            flush_work_group(&mut body_items, &mut work_group);

            if let Some(turn_ref) = t
                && matches!(turn_ref.outcome, Some(Outcome::Cancelled))
            {
                let clock = turn_ref
                    .events
                    .iter()
                    .rev()
                    .find(|e| matches!(e.payload, EventPayload::TurnCancelled(_)))
                    .and_then(|e| format_clock_hm(e.created_at_ms));
                let note = match clock {
                    Some(time) => format!("Turn interrupted at {time}"),
                    None => "Turn interrupted".to_owned(),
                };
                body_items.push(
                    h_flex()
                        .gap(px(6.))
                        .font_family(mono_font.clone())
                        .text_size(px(12.))
                        .text_color(p.fg_muted)
                        .child(
                            Icon::new(LucideIcon::CircleSlash)
                                .size(px(12.))
                                .text_color(p.fg_muted),
                        )
                        .child(note)
                        .into_any_element(),
                );
            }

            if !body_items.is_empty() {
                body = body.child(v_flex().w_full().gap(px(12.)).children(body_items));
            }

            if let Some(t) = t {
                if let Some(edits) = self.edits(t, p, cx) {
                    body = body.child(edits);
                }
                if t.outcome.is_some() {
                    let footer_duration = turn_duration.filter(|_| duration_above.is_none());
                    body = body.child(self.render_turn_footer(
                        t,
                        &key,
                        rail.count > 0,
                        rail.open,
                        footer_duration,
                        turn_group.clone(),
                        mono_font,
                        p,
                    ));
                }
            }
            if active.is_some() && self.placement != StatusPlacement::Hidden {
                body = body.pb(px(0.)).child(match self.placement {
                    StatusPlacement::Inline => self.bar.clone().into_any_element(),
                    _ => div().h(px(HEIGHT)).flex_none().into_any_element(),
                });
            }
            let completed = t.and_then(|t| match t.outcome {
                Some(Outcome::Completed(seq)) => Some(seq),
                _ => None,
            });
            let prompt = matches!(
                blocks.first().and_then(|b| b.event),
                Some(EventPayload::UserMessage(_))
            );
            geometry = Some((key, turn_group, completed, prompt));
        }

        let (scope, turn_group) = match geometry.as_ref() {
            Some((TurnKey::Turn(id), group, _, _)) => {
                (format!("live-turn-{id}"), Some(group.clone()))
            }
            Some((TurnKey::Synthetic(seq), group, _, _)) => {
                (format!("live-synthetic-{seq}"), Some(group.clone()))
            }
            None => ("live-preamble".to_owned(), None),
        };
        let mut row = v_flex()
            .id(SharedString::from(scope))
            .test_support()
            .when_some(turn_group, |el, group| el.group(group))
            .w_full()
            .when(index > 0, |el| el.pt(px(40.)))
            .items_center();

        if index == 0 && self.earlier {
            row = row.child(self.render_load_earlier(p));
        }

        if let Some((key, _, completed, prompt)) = geometry
            && let Some(thread) = self.thread.clone()
        {
            let measured = self.measured.clone();
            body = body.on_children_prepainted(move |children, _, _| {
                let Some(first) = children.first().copied() else {
                    return;
                };
                let Some(last) = children.last() else { return };
                let mut bounds = first;
                bounds.size.height = last.bottom() - bounds.top();
                let action = ReadingAction::Layout(
                    thread.clone(),
                    key.clone(),
                    bounds,
                    prompt.then_some(first),
                    completed,
                );
                measured.borrow_mut().push(action);
            });
        }
        row.child(body).into_any_element()
    }

    fn render_work_toggle(
        &self,
        key: &TurnKey,
        active: bool,
        duration_above: Option<u64>,
        open: bool,
        p: HarnPalette,
    ) -> AnyElement {
        let label = if active {
            "Working".to_owned()
        } else if let Some(dur) = duration_above {
            format!("Worked for {}", format_duration_compact(dur))
        } else {
            "Work details".to_owned()
        };
        let dispatch = self.dispatch.clone();
        let action = ReadingAction::Toggle(key.clone(), Key::Work, !open);
        h_flex()
            .w_full()
            .child(
                h_flex()
                    .id("work-toggle")
                    .test_support()
                    .aria_label(label.clone())
                    .px(px(6.))
                    .py(px(2.))
                    .gap(px(5.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .text_color(p.fg_2)
                    .hover(move |s| s.bg(p.hover))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(action.clone(), w, cx);
                    })
                    .child(render_chevron(open, 12., p.fg_muted))
                    .child(label),
            )
            .into_any_element()
    }

    fn render_earlier_work_toggle(
        &self,
        key: &TurnKey,
        earlier: usize,
        show_earlier: bool,
        p: HarnPalette,
    ) -> AnyElement {
        let label = format!("Earlier work · {earlier}");
        let dispatch = self.dispatch.clone();
        let action = ReadingAction::Toggle(key.clone(), Key::Earlier, !show_earlier);
        h_flex()
            .id("earlier-work")
            .test_support()
            .aria_label(label.clone())
            .gap(px(4.))
            .px(px(4.))
            .py(px(2.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(p.fg_muted)
            .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                dispatch(action.clone(), w, cx);
            })
            .child(render_chevron(show_earlier, 12., p.fg_muted))
            .child(label)
            .into_any_element()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "localized turn footer helper passing turn state, toggle flags, and palette tokens"
    )]
    fn render_turn_footer(
        &self,
        t: &ProjectedTurn,
        key: &TurnKey,
        has_work: bool,
        work_open: bool,
        footer_duration: Option<u64>,
        turn_group: SharedString,
        mono_font: SharedString,
        p: HarnPalette,
    ) -> AnyElement {
        let has_usage = t.usage.0 > 0 || t.usage.1 > 0;
        let mut left = h_flex().min_w_0().gap(px(6.)).items_center();
        let mut has_left_item = false;

        if has_work {
            let work_label = if work_open { "Hide work" } else { "View work" };
            let dispatch = self.dispatch.clone();
            let action = ReadingAction::Toggle(key.clone(), Key::Work, !work_open);
            left = left.child(
                h_flex()
                    .id("view-work")
                    .test_support()
                    .aria_label(work_label)
                    .px(px(6.))
                    .py(px(2.))
                    .gap(px(4.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(p.fg_muted)
                    .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        dispatch(action.clone(), w, cx);
                    })
                    .child(
                        Icon::new(LucideIcon::Wrench)
                            .size(px(11.))
                            .text_color(p.fg_muted),
                    )
                    .child(work_label),
            );
            has_left_item = true;
        }

        if let Some(ms) = footer_duration {
            if has_left_item {
                left = left.child("·");
            }
            left = left.child(
                h_flex()
                    .gap(px(4.))
                    .font_family(mono_font.clone())
                    .text_size(px(11.5))
                    .child(
                        Icon::new(LucideIcon::Clock)
                            .size(px(11.))
                            .text_color(p.fg_muted),
                    )
                    .child(format_duration_compact(ms)),
            );
            has_left_item = true;
        }

        if has_usage {
            if has_left_item {
                left = left.child("·");
            }
            left = left.child(
                div()
                    .truncate()
                    .font_family(mono_font)
                    .text_size(px(11.5))
                    .child(format!(
                        "{} in · {} out",
                        format_tokens_compact(t.usage.0),
                        format_tokens_compact(t.usage.1)
                    )),
            );
        }

        let (right, is_copied) = if super::find::response_markdown(t).is_some() {
            let (copy_el, copied) = self.copy_turn(t, p);
            (Some(copy_el), copied)
        } else {
            (None, false)
        };
        render_turn_footer_shell(left.into_any_element(), right, turn_group, is_copied, p)
    }

    fn render_load_earlier(&self, p: HarnPalette) -> AnyElement {
        let dispatch = self.dispatch.clone();
        let focus = self.earlier_focus.clone();
        div()
            .id("load-earlier")
            .test_support()
            .aria_label(if self.loading {
                "Loading earlier history…"
            } else {
                "Load earlier history"
            })
            .track_focus(&self.earlier_focus)
            .tab_index(0)
            .cursor_pointer()
            .px_3()
            .py_2()
            .mb_4()
            .rounded(px(6.))
            .text_size(px(12.))
            .text_color(p.fg_muted)
            .hover(move |s| s.bg(p.hover).text_color(p.fg_2))
            .child(if self.loading {
                "Loading earlier history…"
            } else {
                "Load earlier history"
            })
            .on_key_down(move |e, w, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    dispatch(ReadingAction::Earlier, w, cx)
                }
            })
            .on_click({
                let dispatch = self.dispatch.clone();
                move |_, w, cx| {
                    w.focus(&focus, cx);
                    dispatch(ReadingAction::Earlier, w, cx)
                }
            })
            .into_any_element()
    }

    fn committed(
        &mut self,
        index: usize,
        t: &ProjectedTurn,
        key: &BlockKey,
        p: HarnPalette,
        cx: &mut App,
    ) -> Option<AnyElement> {
        use EventPayload::*;
        let mono_font = HarnFonts::global(cx).mono;
        let e = t.block(key)?;
        Some(match &e.payload {
            UserMessage(m) => self.prompt(t, e.seq, e.created_at_ms, m, cx, p),
            AssistantMessage(a) => {
                let commentary = a.phase == Some(AssistantMessagePhase::Commentary);
                let text = self.markdown((t.key.clone(), key.clone()), &a.text, commentary, p, cx);
                if a.incomplete {
                    v_flex()
                        .gap_1()
                        .child(text)
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.fg_muted)
                                .child("Interrupted"),
                        )
                        .into_any_element()
                } else {
                    text
                }
            }
            AgentActivity(a) => match &a.activity {
                harn_protocol::AgentActivity::ContextCompaction { phase } => {
                    let is_active = t.compacting.contains(&a.activity_id)
                        && self.active_row == Some(index)
                        && t.outcome.is_none();
                    let is_interrupted =
                        matches!(phase, harn_protocol::ContextCompactionPhase::Interrupted);
                    let (icon_el, label) = if is_active {
                        (
                            render_spinning_icon(LucideIcon::LoaderCircle, px(12.), p.running),
                            "Compacting context",
                        )
                    } else if is_interrupted {
                        (
                            Icon::new(LucideIcon::CircleSlash)
                                .size(px(12.))
                                .text_color(p.fg_muted)
                                .into_any_element(),
                            "Compaction interrupted",
                        )
                    } else {
                        (
                            Icon::new(LucideIcon::Minimize2)
                                .size(px(12.))
                                .text_color(p.fg_muted)
                                .into_any_element(),
                            "Context compacted",
                        )
                    };
                    h_flex()
                        .py(px(2.))
                        .gap(px(6.))
                        .text_size(px(12.))
                        .child(icon_el)
                        .child(
                            div()
                                .font_medium()
                                .text_color(if is_active { p.fg_2 } else { p.fg_muted })
                                .child(label),
                        )
                        .into_any_element()
                }
                harn_protocol::AgentActivity::SubAgent {
                    agent_path,
                    activity,
                    model,
                    reasoning_effort,
                    ..
                } => {
                    let model_note = model.as_ref().map(|m| match reasoning_effort {
                        Some(effort) => format!("{m} · {effort}"),
                        None => m.clone(),
                    });
                    h_flex()
                        .w_full()
                        .py(px(2.))
                        .justify_between()
                        .gap_2()
                        .text_size(px(12.))
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_1()
                                .gap(px(6.))
                                .child(
                                    Icon::new(LucideIcon::Bot)
                                        .size(px(12.5))
                                        .text_color(p.syn_type),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_medium()
                                        .text_color(p.fg)
                                        .child("Sub-agent"),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono_font.clone())
                                        .text_color(p.fg_2)
                                        .child(agent_path.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.))
                                        .text_color(p.fg_muted)
                                        .child(format!("· {}", agent_activity(*activity))),
                                ),
                        )
                        .when_some(model_note, |r, note| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono_font)
                                    .text_size(px(10.5))
                                    .text_color(p.fg_muted)
                                    .child(note),
                            )
                        })
                        .into_any_element()
                }
                _ => return None,
            },
            ApprovalRequested(a) => {
                use harn_protocol::ApprovalAction;
                let is_pending = t.pending.contains_key(&a.approval_id);
                let title = if is_pending {
                    "Approval pending"
                } else {
                    "Approval requested"
                };
                let action = match &a.action {
                    ApprovalAction::CommandExecution { command, .. } => command.clone(),
                    ApprovalAction::FileChange { changes, .. } => {
                        format!("File changes · {}", changes.len())
                    }
                    ApprovalAction::Permissions { reason, .. } => reason
                        .as_deref()
                        .unwrap_or("Additional permissions")
                        .to_owned(),
                    ApprovalAction::ToolCall { title, .. } => title.clone(),
                    _ => "Tool access".into(),
                };
                h_flex()
                    .id("approval-card")
                    .test_support()
                    .aria_label(title)
                    .py(px(2.))
                    .gap(px(6.))
                    .text_size(px(12.))
                    .child(
                        Icon::new(LucideIcon::Zap)
                            .size(px(12.))
                            .text_color(p.fg_muted),
                    )
                    .child(div().font_medium().text_color(p.fg_2).child(title))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_family(mono_font)
                            .text_size(px(11.5))
                            .text_color(p.fg_muted)
                            .child(action),
                    )
                    .into_any_element()
            }
            ApprovalResolved(r) => {
                let options = t
                    .events
                    .iter()
                    .find_map(|e| match &e.payload {
                        ApprovalRequested(a) if a.approval_id == r.approval_id => {
                            Some(a.options.as_slice())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                use crate::decision::Audit;
                let (outcome, detail) = crate::decision::audit(&r.resolution, options);
                let (label, icon, color) = match outcome {
                    Audit::Approved => ("Approved", LucideIcon::ShieldCheck, p.ready),
                    Audit::Denied => ("Denied", LucideIcon::ShieldX, p.error),
                    Audit::Cancelled => ("Cancelled", LucideIcon::ShieldX, p.error),
                    Audit::Native => ("Selected native option", LucideIcon::CircleDot, p.fg_muted),
                    Audit::Resolved => ("Resolved", LucideIcon::CircleDot, p.fg_muted),
                };
                h_flex()
                    .id(SharedString::from(format!("audit-{}", r.approval_id)))
                    .test_support()
                    .aria_label(label)
                    .py(px(2.))
                    .gap(px(6.))
                    .text_size(px(12.))
                    .child(Icon::new(icon).size(px(12.5)).text_color(color))
                    .child(div().font_medium().text_color(p.fg).child(label))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font)
                            .text_size(px(11.5))
                            .text_color(p.fg_muted)
                            .child(detail.to_owned()),
                    )
                    .into_any_element()
            }
            QuestionAsked(q) => {
                let is_pending = t.pending.contains_key(&q.approval_id);
                let title = if is_pending {
                    "Clarification needed"
                } else {
                    "Question"
                };
                let body = q
                    .message
                    .as_deref()
                    .or_else(|| q.questions.first().map(|v| v.question.as_str()))
                    .unwrap_or("Clarification requested");
                v_flex()
                    .w_full()
                    .rounded(px(9.))
                    .bg(p.elevated)
                    .border_1()
                    .border_color(if is_pending { p.decision_bd } else { p.border })
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_semibold()
                            .text_color(if is_pending {
                                p.decision_fg
                            } else {
                                p.fg_muted
                            })
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(p.fg_2)
                            .child(body.to_owned()),
                    )
                    .into_any_element()
            }
            QuestionAnswered(_) => h_flex()
                .py(px(2.))
                .gap(px(6.))
                .text_size(px(12.))
                .child(
                    Icon::new(LucideIcon::ShieldCheck)
                        .size(px(12.5))
                        .text_color(p.ready),
                )
                .child(
                    div()
                        .font_medium()
                        .text_color(p.fg)
                        .child("Clarification answered"),
                )
                .into_any_element(),
            HandoffIn(h) => render_handoff_card(h, p, mono_font),
            Error(err) => render_error_card(err, p, mono_font),
            _ => return None,
        })
    }
}

fn render_handoff_card(
    h: &harn_protocol::HandoffInEvent,
    p: HarnPalette,
    mono_font: SharedString,
) -> AnyElement {
    let title = match &h.source_thread_title {
        Some(src) if !src.trim().is_empty() => format!("Tab Hand Off from \"{src}\""),
        _ => "Tab Hand Off".to_owned(),
    };
    v_flex()
        .w_full()
        .rounded(px(10.))
        .bg(p.elevated)
        .border_1()
        .border_color(p.border)
        .px(px(14.))
        .py(px(10.))
        .gap(px(6.))
        .text_size(px(13.))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .gap(px(6.))
                        .font_medium()
                        .text_color(p.fg)
                        .child(
                            Icon::new(LucideIcon::ArrowRightLeft)
                                .size(px(13.))
                                .text_color(p.fg_muted),
                        )
                        .child(title),
                )
                .when_some(h.downgraded_permission_mode.clone(), |r, mode| {
                    r.child(
                        div()
                            .font_family(mono_font.clone())
                            .text_size(px(11.))
                            .text_color(p.decision_fg)
                            .child(format!("mode reset: {mode}")),
                    )
                }),
        )
        .child(
            div().text_color(p.fg_2).child(
                h.summary
                    .as_deref()
                    .unwrap_or("Continued from previous thread hand off.")
                    .to_owned(),
            ),
        )
        .when_some(h.snapshot_path.clone(), |card, path| {
            card.child(
                div()
                    .font_family(mono_font)
                    .text_size(px(11.5))
                    .text_color(p.fg_muted)
                    .child(format!("Snapshot: {path}")),
            )
        })
        .into_any_element()
}

struct ErrorCardText<'a> {
    heading: String,
    instructions: Option<&'a str>,
    command: Option<&'a str>,
}

fn error_card_text(err: &harn_protocol::ErrorEvent) -> ErrorCardText<'_> {
    use harn_protocol::AuthAction;
    let heading = match err.code.as_str() {
        "rate_limited" => "Account rate limit reached".to_owned(),
        "cgroup_oom" => format!(
            "Workspace memory limit exceeded ({} MiB)",
            err.limit_mb.unwrap_or(4096)
        ),
        "driver_unavailable" => "Agent CLI unavailable".to_owned(),
        "authentication_required" => "Login required".to_owned(),
        _ if err.transient => format!("Temporary error ({})", err.code),
        _ => format!("Error ({})", err.code),
    };
    let (instructions, command) = match (err.code.as_str(), &err.auth_guidance) {
        ("authentication_required", Some(guidance)) => {
            let command = match &guidance.action {
                AuthAction::RunCommand { command } | AuthAction::OpenCli { command } => {
                    Some(command.as_str())
                }
                _ => None,
            };
            (Some(guidance.instructions.as_str()), command)
        }
        ("driver_unavailable", _) => (err.install_hint.as_deref(), None),
        _ => (None, None),
    };
    ErrorCardText {
        heading,
        instructions,
        command,
    }
}

fn render_error_card(
    err: &harn_protocol::ErrorEvent,
    p: HarnPalette,
    mono_font: SharedString,
) -> AnyElement {
    let is_oom = err.code == "cgroup_oom";
    let ErrorCardText {
        heading,
        instructions,
        command,
    } = error_card_text(err);
    v_flex()
        .w_full()
        .rounded(px(10.))
        .bg(p.error_bg)
        .border_1()
        .border_color(p.error_bd)
        .px(px(14.))
        .py_3()
        .gap_2()
        .child(
            h_flex()
                .gap(px(6.))
                .text_size(px(13.))
                .font_semibold()
                .text_color(p.error_fg)
                .child(
                    Icon::new(if is_oom {
                        LucideIcon::ShieldAlert
                    } else {
                        LucideIcon::TriangleAlert
                    })
                    .size(px(14.))
                    .text_color(p.error_fg),
                )
                .child(heading),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(p.fg)
                .child(err.message.clone()),
        )
        .when_some(instructions, |card, text| {
            card.child(
                div()
                    .text_size(px(13.))
                    .text_color(p.fg_2)
                    .child(text.to_owned()),
            )
        })
        .when_some(command, |card, command| {
            card.child(
                div()
                    .font_family(mono_font)
                    .text_size(px(12.))
                    .text_color(p.fg)
                    .child(command.to_owned()),
            )
        })
        .into_any_element()
}

fn changed_turns<'a>(
    previous: &'a [Arc<ProjectedTurn>],
    current: &'a [Arc<ProjectedTurn>],
    prepended: usize,
) -> impl Iterator<Item = usize> + 'a {
    current
        .iter()
        .enumerate()
        .skip(prepended)
        .filter_map(move |(i, turn)| {
            previous
                .get(i - prepended)
                .is_none_or(|old| !Arc::ptr_eq(old, turn))
                .then_some(i)
        })
}

pub(super) fn tool_status(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Completed => "Completed",
        ToolCallStatus::Declined => "Declined",
        ToolCallStatus::Failed => "Failed",
        ToolCallStatus::Cancelled => "Cancelled",
        _ => "Finished",
    }
}

fn agent_activity(activity: SubAgentActivityKind) -> &'static str {
    match activity {
        SubAgentActivityKind::Started => "Agent started",
        SubAgentActivityKind::Interacted => "Message exchanged",
        SubAgentActivityKind::Interrupted => "Agent interrupted",
        SubAgentActivityKind::Completed => "Agent completed",
        _ => "Agent activity",
    }
}

#[cfg(test)]
mod tests;
