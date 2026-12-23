//! Searches logical blocks without mounting virtualized text views.

use super::live::{LiveReader, TextKey};
use super::navigation::{DisclosureKey as Key, ReadingAction, ReadingPosition};
use super::work_rail::{attachment_meta, prompt_text, tool_input};
use crate::{
    timeline::{BlockKey, LiveContent, ProjectedTurn, StreamItemKey, ThreadTimelineStore, TurnKey},
    ui::{HarnFonts, HarnPalette},
};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::text::editor_host::{BlockNode, Paragraph, parse_markdown};
use gpui_kit::base::{MarkdownExtensions, RangeHighlight, TextViewState};
use gpui_kit::component::{
    Icon, IconName, h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, TestSupportExt as _, div, px,
};
use harn_protocol::{EventPayload as E, EventSeq};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

fn paragraph(p: &Paragraph, out: &mut String) {
    for part in p.children() {
        out.push_str(part.text())
    }
}
fn extract_readable_text(nodes: &[BlockNode]) -> String {
    fn walk(block: &BlockNode, out: &mut String) {
        let start = out.len();
        match block {
            BlockNode::Heading { children, .. } | BlockNode::Paragraph(children) => {
                paragraph(children, out)
            }
            BlockNode::CodeBlock(code) => out.push_str(&code.code()),
            BlockNode::Root { children, .. } | BlockNode::Blockquote { children, .. } => {
                for child in children {
                    walk(child, out)
                }
            }
            BlockNode::Surface { children, .. }
            | BlockNode::List { children, .. }
            | BlockNode::ListItem { children, .. } => {
                for child in children {
                    walk(child, out)
                }
                return;
            }
            BlockNode::Table(table) => {
                for row in table.rows() {
                    for (i, cell) in row.enumerate() {
                        if i > 0 {
                            out.push(' ')
                        }
                        paragraph(cell, out);
                    }
                    out.push('\n');
                }
            }
            _ => {}
        }
        if out.len() > start {
            out.push('\n');
        }
    }
    let mut text = String::new();
    for block in nodes {
        walk(block, &mut text)
    }
    text
}
fn readable(md: &str) -> String {
    parse_markdown(md, Arc::new(MarkdownExtensions::default().raw_html(false)))
        .map(|nodes| extract_readable_text(&nodes))
        .unwrap_or_else(|_| md.to_owned())
}

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Markdown(BlockKey),
    Drawer(Key),
    Text,
}

struct SearchBlock {
    turn: TurnKey,
    target: Target,
    ancestors: Vec<Key>,
    text: String,
}

struct Hit {
    block: Arc<SearchBlock>,
    range: Range<usize>,
}

impl Hit {
    fn matched(&self) -> &str {
        &self.block.text[self.range.clone()]
    }
    fn excerpt(&self) -> Option<String> {
        let text = &self.block.text;
        (self.block.target == Target::Text).then(|| {
            let start = text[..self.range.start]
                .char_indices()
                .rev()
                .nth(25)
                .map_or(0, |(i, _)| i);
            text[start..]
                .chars()
                .take(80)
                .collect::<String>()
                .replace('\n', " ")
        })
    }
}

#[derive(Default)]
struct Index {
    markdown: HashMap<TextKey, (EventSeq, String)>,
}

fn strings(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                if !(key.ends_with("_id")
                    || matches!(key.as_str(), "kind" | "type" | "diff" | "output"))
                {
                    strings(value, out)
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                strings(item, out)
            }
        }
        serde_json::Value::String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        _ => {}
    }
}
fn details(event: &E) -> String {
    let mut text = String::new();
    if let Ok(value) = serde_json::to_value(event) {
        strings(&value, &mut text);
    }
    text
}

/// Extracts the copyable assistant response Markdown for a settled turn, preferring final answers
/// and falling back to commentary when no final answer exists.
pub(super) fn response_markdown(t: &ProjectedTurn) -> Option<String> {
    let mut finals = Vec::new();
    let mut commentaries = Vec::new();
    for key in &t.blocks {
        let Some(event) = t.block(key) else { continue };
        if let E::AssistantMessage(a) = &event.payload {
            let trimmed = a.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if a.phase == Some(harn_protocol::AssistantMessagePhase::Commentary) {
                commentaries.push(trimmed);
            } else {
                finals.push(trimmed);
            }
        }
    }
    let chosen = if !finals.is_empty() {
        finals
    } else if !commentaries.is_empty() {
        commentaries
    } else {
        return None;
    };
    Some(chosen.join("\n\n"))
}

fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return vec![];
    }
    if text.is_ascii() {
        return text
            .to_ascii_lowercase()
            .match_indices(&query.to_ascii_lowercase())
            .map(|(i, m)| i..i + m.len())
            .collect();
    }
    let lower = query.to_lowercase();
    let mut folded = String::new();
    let mut offsets = Vec::new();
    for (i, c) in text.char_indices() {
        let start = folded.len();
        folded.extend(c.to_lowercase());
        offsets.extend(std::iter::repeat_n(
            (i, i + c.len_utf8()),
            folded.len() - start,
        ));
    }
    folded
        .match_indices(&lower)
        .map(|(i, s)| offsets[i].0..offsets[i + s.len() - 1].1)
        .collect()
}
fn collect(
    hits: &mut Vec<Hit>,
    key: &TurnKey,
    text: &str,
    query: &str,
    target: Target,
    ancestors: &[Key],
) {
    let ranges = matches(text, query);
    if ranges.is_empty() {
        return;
    }
    // Frequent single-letter matches share the text and disclosure path.
    let block = Arc::new(SearchBlock {
        turn: key.clone(),
        target,
        ancestors: ancestors.to_vec(),
        text: text.to_owned(),
    });
    hits.extend(ranges.into_iter().map(|range| Hit {
        block: block.clone(),
        range,
    }));
}
impl Index {
    fn scan(&mut self, t: &ProjectedTurn, query: &str, hits: &mut Vec<Hit>) {
        let mut add =
            |s: &str, target: Target, keys: &[Key]| collect(hits, &t.key, s, query, target, keys);
        for key in &t.blocks {
            let Some(e) = t.block(key) else { continue };
            match &e.payload {
                E::UserMessage(m) => {
                    add(prompt_text(m), Target::Text, &[Key::Prompt]);
                    if let Some(c) = &m.context {
                        for (idx, a) in c.attachments.iter().enumerate() {
                            let meta = attachment_meta(a);
                            let mut keys = vec![Key::Prompt];
                            if idx >= 2 {
                                keys.push(Key::MoreAttachments);
                            }
                            if !meta.id.is_empty() {
                                keys.push(Key::Attachment(meta.id.to_owned()));
                            }
                            add(meta.label, Target::Text, &keys);
                            if let Some(path) = meta.file_path {
                                add(path, Target::Text, &keys);
                            }
                            add(meta.payload, Target::Text, &keys);
                        }
                    }
                }
                E::AssistantMessage(m) => {
                    let entry = self
                        .markdown
                        .entry((t.key.clone(), key.clone()))
                        .or_insert_with(|| (e.seq, readable(&m.text)));
                    if entry.0 != e.seq {
                        *entry = (e.seq, readable(&m.text));
                    }
                    add(&entry.1, Target::Markdown(key.clone()), &[]);
                }
                E::Reasoning(r) => add(
                    &r.summary_parts.join("\n"),
                    Target::Text,
                    &[Key::Work, Key::Reasoning(key.clone())],
                ),
                E::ToolCall(_) | E::ToolResult(_) => {
                    let BlockKey::Item(StreamItemKey::ToolOutput(id)) = key else {
                        continue;
                    };
                    let Some(tool) = t.tools.get(id) else {
                        continue;
                    };
                    let drawer = Key::Tool(key.clone());
                    let ancestors = [Key::Work, Key::Earlier, drawer.clone()];
                    if let Some(input) = tool_input(t, id) {
                        add(
                            &serde_json::to_string(input).unwrap_or_default(),
                            Target::Text,
                            &ancestors,
                        );
                    }
                    if let Some(s) = &tool.output {
                        add(s, Target::Drawer(drawer), &ancestors);
                    }
                    if let Some(E::ToolResult(r)) = tool.result.as_ref().map(|e| &e.payload)
                        && let Some(a) = &r.auto_review
                    {
                        add(
                            &serde_json::to_string(a).unwrap_or_default(),
                            Target::Text,
                            &ancestors,
                        );
                    }
                }
                E::PlanUpdated(_) if t.plan.as_ref().is_some_and(|plan| plan.seq == e.seq) => {
                    add(&details(&e.payload), Target::Text, &[Key::Plan])
                }
                E::PlanUpdated(_) => {}
                E::WorkerWake(wake) => {
                    for run in &wake.runs {
                        add(&run.summary, Target::Text, &[Key::WorkerWake(e.seq)]);
                    }
                }
                E::QuestionAsked(_)
                | E::ApprovalRequested(_)
                | E::AgentActivity(_)
                | E::QuestionAnswered(_)
                | E::ApprovalResolved(_) => add(&details(&e.payload), Target::Text, &[Key::Work]),
                other => add(&details(other), Target::Text, &[]),
            }
        }
        for (i, (path, files)) in t.edits.files.iter().enumerate() {
            let file = Key::File(path.clone());
            let mut keys = vec![Key::Edits];
            if i >= super::edits::FILE_LIMIT {
                keys.push(Key::MoreFiles);
            }
            add(path, Target::Text, &keys);
            keys.push(file.clone());
            add(
                &super::edits::captured_diff(files),
                Target::Drawer(file),
                &keys,
            );
        }
    }
}

/// Fences a driver-provided preview as literal code.
pub(crate) fn drawer_source(text: &str) -> String {
    // Outlength every embedded fence so tool output remains literal.
    let fence = "`".repeat(
        text.split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or(0)
            .max(2)
            + 1,
    );
    format!("{fence}\n{text}\n{fence}")
}

/// Selects plain tool output vs unified diff highlighting inside a virtualized drawer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DrawerKind {
    Output,
    Diff,
}

/// Keeps an independently scrolled output and its pending parse together.
pub(super) struct Drawer {
    text: String,
    view: Entity<TextViewState>,
    scroll: ScrollHandle,
    _parse: super::live::TextUpdate,
}

pub(super) struct FindSession {
    pub(super) before: ReadingPosition,
    pub(super) temporary_open: HashSet<(TurnKey, Key)>,
    input: Entity<InputState>,
    _subscription: Subscription,
    query: String,
    revisions: Option<(u64, u64)>,
    index: Option<Index>,
    hits: Vec<Hit>,
    current: usize,
    highlighted: Option<Entity<TextViewState>>,
    task: Option<Task<()>>,
}

fn affected_turns(keys: HashSet<(TurnKey, Key)>) -> HashSet<TurnKey> {
    keys.into_iter().map(|(turn, _)| turn).collect()
}

impl LiveReader {
    /// Begins a thread-local search, recording the pre-search anchor once.
    pub(crate) fn start_find(
        &mut self,
        input: Entity<InputState>,
        subscription: Subscription,
        cx: &App,
    ) {
        self.find = Some(FindSession {
            before: self.position(cx),
            temporary_open: HashSet::new(),
            input,
            _subscription: subscription,
            query: String::new(),
            revisions: None,
            index: None,
            hits: vec![],
            current: 0,
            highlighted: None,
            task: None,
        });
    }
    /// Returns the active search field for keyboard focus.
    pub(crate) fn find_input(&self) -> Option<&Entity<InputState>> {
        self.find.as_ref().map(|f| &f.input)
    }

    /// Returns the verified visible match without materializing a new text view.
    #[cfg(test)]
    pub(crate) fn highlighted(&self) -> Option<&Entity<TextViewState>> {
        self.find.as_ref()?.highlighted.as_ref()
    }

    fn clear_hit(&mut self, cx: &mut App) {
        let Some(f) = &mut self.find else { return };
        if let Some(view) = f.highlighted.take() {
            view.update(cx, |v, cx| v.clear_range_highlights(cx));
        }
        let old = std::mem::take(&mut f.temporary_open);
        for turn in affected_turns(old) {
            self.invalidate(&turn, cx);
        }
    }

    /// Dismisses only the temporary overlay and restores the original position.
    pub(crate) fn close_find(&mut self, cx: &mut App) {
        self.clear_hit(cx);
        if let Some(f) = self.find.take() {
            self.restore(&f.before, cx);
        }
    }

    /// Moves between hits without altering the user's disclosure choices.
    pub(crate) fn find_step(&mut self, forward: bool, cx: &mut App) {
        self.clear_hit(cx);
        let Some(f) = &mut self.find else { return };
        let count = f.hits.len();
        if count == 0 {
            return;
        }
        f.current = (f.current + if forward { 1 } else { count - 1 }) % count;
        let hit = &f.hits[f.current];
        let turn = hit.block.turn.clone();
        f.temporary_open.extend(
            hit.block
                .ancestors
                .iter()
                .map(|key| (turn.clone(), key.clone())),
        );
        self.invalidate(&turn, cx);
        self.jump(&turn, cx);
    }

    /// Starts cancellable indexing only when the query or the loaded revision changes.
    pub(crate) fn refresh_find<V: 'static>(
        &mut self,
        store: &ThreadTimelineStore,
        project: fn(&mut V) -> Option<&mut Self>,
        cx: &mut Context<V>,
    ) {
        let Some(f) = &self.find else { return };
        let query = f.input.read(cx).value().to_string();
        let changed = f.query != query;
        if !changed && (f.revisions == Some(self.revisions) || f.task.is_some()) {
            return;
        }
        if changed {
            self.clear_hit(cx);
        }
        let Some(f) = &mut self.find else { return };
        f.task = None;
        f.query = query.clone();
        f.revisions = Some(self.revisions);
        if changed {
            f.hits.clear();
        }
        if query.is_empty() {
            return;
        }
        let rows = self.rows.clone();
        let mut live = vec![];
        if let Some(a) = self
            .thread
            .as_ref()
            .and_then(|id| store.get(id))
            .and_then(|t| t.active(self.status.as_ref()?))
            && let Some(stream) = a.stream
        {
            for i in stream.items() {
                let key = BlockKey::Item(i.key.clone());
                let (text, target, keys) = match &i.content {
                    LiveContent::Assistant { text, .. } => {
                        (text.clone(), Target::Markdown(key), vec![])
                    }
                    LiveContent::Reasoning(parts) => (
                        parts.values().cloned().collect::<Vec<_>>().join("\n"),
                        Target::Text,
                        vec![Key::Work, Key::Reasoning(key)],
                    ),
                    LiveContent::Tool(out) => (
                        out.text().to_owned(),
                        Target::Drawer(Key::Tool(key.clone())),
                        vec![Key::Work, Key::Earlier, Key::Tool(key)],
                    ),
                };
                live.push((TurnKey::Turn(a.turn_id.clone()), text, target, keys));
            }
        }
        let mut index = f.index.take().unwrap_or_default();
        // Return control to the owner between chunks so dropping a search stops indexing.
        const INDEX_BATCH: usize = 32;
        f.task = Some(cx.spawn(async move |this, cx| {
            let mut hits = vec![];
            for batch in rows.chunks(INDEX_BATCH) {
                let batch = batch.to_vec();
                let query = query.clone();
                (index, hits) = cx
                    .background_executor()
                    .spawn(async move {
                        for t in batch {
                            index.scan(&t, &query, &mut hits);
                        }
                        (index, hits)
                    })
                    .await;
            }
            let hits = cx
                .background_executor()
                .spawn(async move {
                    for (turn, text, target, keys) in live {
                        let value = if matches!(target, Target::Markdown(_)) {
                            readable(&text)
                        } else {
                            text
                        };
                        collect(&mut hits, &turn, &value, &query, target, &keys);
                    }
                    hits
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let Some(reader) = project(view) else { return };
                let Some(f) = &mut reader.find else { return };
                f.task = None;
                f.index = Some(index);
                // A prepended page or new live fragment must not restart navigation.
                let current = f.hits.get(f.current).and_then(|old| {
                    hits.iter().position(|hit| {
                        hit.block.turn == old.block.turn
                            && hit.block.target == old.block.target
                            && hit.range == old.range
                            && hit.matched() == old.matched()
                            && hit.block.ancestors == old.block.ancestors
                    })
                });
                f.hits = hits;
                if let Some(current) = current {
                    f.current = current;
                } else {
                    f.current = f.hits.len().saturating_sub(1);
                    reader.find_step(true, cx);
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn highlight(
        &mut self,
        turn: &TurnKey,
        block: Option<&BlockKey>,
        drawer: Option<&Key>,
        view: &Entity<TextViewState>,
        cx: &mut App,
    ) {
        let Some(f) = &mut self.find else { return };
        let Some(hit) = f.hits.get(f.current) else {
            return;
        };
        if &hit.block.turn != turn || f.highlighted.as_ref() == Some(view) {
            return;
        }
        let matches = match &hit.block.target {
            Target::Markdown(key) => block == Some(key),
            Target::Drawer(key) => drawer == Some(key),
            Target::Text => false,
        };
        if !matches {
            return;
        }
        let range = hit.range.clone();
        let expected = hit.matched().to_owned();
        let view = view.clone();
        let rendered = view.read(cx).rendered_text();
        if rendered.as_str().get(range.clone()) != Some(expected.as_str()) {
            return;
        }
        f.highlighted = Some(view.clone());
        cx.defer(move |cx| {
            view.update(cx, |state, cx| {
                if state.rendered_text() == rendered
                    && state
                        .set_range_highlights(
                            [RangeHighlight::new(
                                range.clone(),
                                gpui_kit::rgba(0xebbc4877),
                            )],
                            cx,
                        )
                        .is_ok()
                {
                    let _ = state.reveal_range(range, cx);
                }
            })
        });
    }

    /// Updates a materialized drawer before list layout can borrow the scroller.
    pub(super) fn sync_drawer(&mut self, turn: &TurnKey, key: Key, text: &str, cx: &mut App) {
        let cache = (turn.clone(), key);
        let Some(drawer) = self.drawers.get(&cache) else {
            return;
        };
        if drawer.text == text {
            return;
        }
        let source = drawer_source(text);
        let view = drawer.view.clone();
        view.update(cx, |state, cx| state.set_text(&source, cx));
        let parse = self.track_parse(turn, &view, &source, cx);
        if let Some(drawer) = self.drawers.get_mut(&cache) {
            text.clone_into(&mut drawer.text);
            drawer._parse = parse;
        }
    }

    /// Exposes the only materialized drawer for a single-tool test.
    #[cfg(test)]
    pub(crate) fn drawer_view(&self) -> Option<&Entity<TextViewState>> {
        assert!(self.drawers.len() <= 1);
        self.drawers.values().next().map(|drawer| &drawer.view)
    }

    pub(super) fn drawer(
        &mut self,
        turn: &TurnKey,
        key: Key,
        text: &str,
        kind: DrawerKind,
        p: HarnPalette,
        cx: &mut App,
    ) -> AnyElement {
        let cache = (turn.clone(), key.clone());
        if !self.drawers.contains_key(&cache) {
            let source = drawer_source(text);
            let view = cx.new(|cx| TextViewState::markdown(&source, cx));
            let parse = self.track_parse(turn, &view, &source, cx);
            let scroll = ScrollHandle::new();
            self.drawers.insert(
                cache.clone(),
                Drawer {
                    text: text.into(),
                    view,
                    scroll,
                    _parse: parse,
                },
            );
        }
        let drawer = &self.drawers[&cache];
        let view = drawer.view.clone();
        let scroll = drawer.scroll.clone();
        self.highlight(turn, None, Some(&key), &view, cx);
        let text_view = match kind {
            DrawerKind::Output => crate::ui::read_only_code_drawer(&view, &p),
            DrawerKind::Diff => crate::ui::read_only_diff_drawer(&view, &p),
        };
        div()
            .id(gpui_kit::SharedString::from(format!("drawer-{key:?}")))
            .bg(p.code_bg)
            .w_full()
            .max_h(px(220.))
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .child(text_view.on_reveal(move |bounds, w, _| {
                let viewport = scroll.bounds();
                let mut offset = scroll.offset();
                offset.y += (viewport.top() - bounds.top()).min(viewport.size.height);
                scroll.set_offset(offset);
                w.refresh();
            }))
            .into_any_element()
    }

    /// Renders Web-aligned right-justified thread search and explicit history controls.
    pub(crate) fn find_bar(&self, searching: bool, p: HarnPalette, cx: &App) -> Option<AnyElement> {
        let f = self.find.as_ref()?;
        let count = f.hits.len();
        let mono_font = HarnFonts::global(cx).mono;
        let dispatch_prev = self.dispatch.clone();
        let dispatch_next = self.dispatch.clone();
        let dispatch_close = self.dispatch.clone();
        let has_hits = count > 0;

        let icon_btn = |id: &'static str,
                        aria: &'static str,
                        disabled: bool,
                        icon: AnyElement,
                        action: ReadingAction,
                        dispatch: super::navigation::Dispatch| {
            h_flex()
                .id(id)
                .test_support()
                .aria_label(aria)
                .size(px(22.))
                .flex_shrink_0()
                .justify_center()
                .rounded(px(4.))
                .when(disabled, |btn| btn.opacity(0.4))
                .when(!disabled, |btn| {
                    btn.cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.fg))
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            dispatch(action.clone(), w, cx);
                        })
                })
                .child(icon)
        };

        let bar = h_flex()
            .w_full()
            .justify_end()
            .items_center()
            .px_4()
            .py(px(6.))
            .gap_2()
            .text_size(px(12.))
            .child(
                Icon::new(IconName::Search)
                    .size(px(14.))
                    .text_color(p.fg_muted),
            )
            .child(
                div()
                    .id("thread-find")
                    .test_support()
                    .flex_1()
                    .max_w(px(384.))
                    .min_w(px(100.))
                    .child(Input::new(&f.input).appearance(false).bordered(false)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(p.fg_muted)
                    .child(format!(
                        "{} / {}",
                        if has_hits { f.current + 1 } else { 0 },
                        count
                    )),
            )
            .child(icon_btn(
                "find-prev",
                "Previous match",
                !has_hits,
                Icon::new(IconName::ChevronUp)
                    .size(px(15.))
                    .text_color(p.fg_2)
                    .into_any_element(),
                ReadingAction::FindStep(false),
                dispatch_prev,
            ))
            .child(icon_btn(
                "find-next",
                "Next match",
                !has_hits,
                Icon::new(IconName::ChevronDown)
                    .size(px(15.))
                    .text_color(p.fg_2)
                    .into_any_element(),
                ReadingAction::FindStep(true),
                dispatch_next,
            ))
            .child(icon_btn(
                "close-find",
                "Close search",
                false,
                Icon::new(LucideIcon::X)
                    .size(px(15.))
                    .text_color(p.fg_2)
                    .into_any_element(),
                ReadingAction::CloseFind,
                dispatch_close,
            ));

        let mut panel = v_flex()
            .w_full()
            .bg(p.elevated)
            .border_b_1()
            .border_color(p.border)
            .child(bar);

        if self.earlier {
            let history_pill =
                |id: &'static str,
                 label: &'static str,
                 action: ReadingAction,
                 dispatch: super::navigation::Dispatch| {
                    h_flex()
                        .id(id)
                        .test_support()
                        .aria_label(label)
                        .h(px(22.))
                        .px(px(8.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(p.border)
                        .text_size(px(11.5))
                        .text_color(p.fg_2)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover).text_color(p.fg))
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            dispatch(action.clone(), w, cx);
                        })
                        .child(label)
                };
            let history = h_flex()
                .w_full()
                .justify_end()
                .px_4()
                .pb(px(6.))
                .gap_2()
                .child(history_pill(
                    "find-earlier",
                    "Searching loaded history · Load earlier",
                    ReadingAction::Earlier,
                    self.dispatch.clone(),
                ))
                .child(if searching {
                    history_pill(
                        "cancel-search-all",
                        "Cancel",
                        ReadingAction::StopSearch,
                        self.dispatch.clone(),
                    )
                } else {
                    history_pill(
                        "search-all",
                        "Search all history",
                        ReadingAction::SearchAll,
                        self.dispatch.clone(),
                    )
                });
            panel = panel.child(history);
        }

        if let Some(excerpt) = f.hits.get(f.current).and_then(Hit::excerpt) {
            panel = panel.child(
                h_flex().w_full().justify_end().px_4().pb(px(6.)).child(
                    div()
                        .max_w(px(480.))
                        .truncate()
                        .font_family(mono_font)
                        .text_size(px(11.))
                        .text_color(p.fg_muted)
                        .child(excerpt),
                ),
            );
        }
        Some(panel.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clearing_a_search_overlay_invalidates_each_distinct_turn() {
        let first = TurnKey::Synthetic(EventSeq::new(1));
        let second = TurnKey::Synthetic(EventSeq::new(2));
        let keys = HashSet::from([
            (first.clone(), Key::Work),
            (first.clone(), Key::Plan),
            (second.clone(), Key::Prompt),
        ]);
        assert_eq!(affected_turns(keys), HashSet::from([first, second]));
    }

    #[test]
    fn response_markdown_prefers_final_answers_and_falls_back_to_commentary() {
        use harn_protocol::{EventSeq, ThreadEvent, ThreadEventCursor, ThreadEventsResult};
        let tid: harn_protocol::ThreadId = "t".parse().unwrap();
        let make = |seq: i64, kind: &str, payload: serde_json::Value| -> ThreadEvent {
            serde_json::from_value(serde_json::json!({
                "thread_id": "t",
                "turn_id": "turn1",
                "seq": seq,
                "created_at_ms": seq,
                "kind": kind,
                "payload": payload,
            }))
            .unwrap()
        };

        let mut store = ThreadTimelineStore::default();
        store
            .page(
                &tid,
                ThreadEventCursor::Latest,
                EventSeq::ZERO,
                ThreadEventsResult {
                    events: vec![
                        make(1, "user_message", serde_json::json!({"text": "hi"})),
                        make(
                            2,
                            "assistant_message",
                            serde_json::json!({"item_id": "c1", "text": "thinking note", "phase": "commentary"}),
                        ),
                        make(
                            3,
                            "assistant_message",
                            serde_json::json!({"item_id": "f1", "text": "final answer"}),
                        ),
                    ],
                    has_more: false,
                },
            )
            .unwrap();
        let turn = store.get(&tid).unwrap().turns().next().unwrap();
        assert_eq!(response_markdown(turn).as_deref(), Some("final answer"));

        let mut commentary_only = ThreadTimelineStore::default();
        commentary_only
            .page(
                &tid,
                ThreadEventCursor::Latest,
                EventSeq::ZERO,
                ThreadEventsResult {
                    events: vec![
                        make(1, "user_message", serde_json::json!({"text": "hi"})),
                        make(
                            2,
                            "assistant_message",
                            serde_json::json!({"item_id": "c1", "text": "only commentary", "phase": "commentary"}),
                        ),
                    ],
                    has_more: false,
                },
            )
            .unwrap();
        let turn2 = commentary_only.get(&tid).unwrap().turns().next().unwrap();
        assert_eq!(response_markdown(turn2).as_deref(), Some("only commentary"));

        let mut empty = ThreadTimelineStore::default();
        empty
            .page(
                &tid,
                ThreadEventCursor::Latest,
                EventSeq::ZERO,
                ThreadEventsResult {
                    events: vec![make(1, "user_message", serde_json::json!({"text": "hi"}))],
                    has_more: false,
                },
            )
            .unwrap();
        let turn3 = empty.get(&tid).unwrap().turns().next().unwrap();
        assert_eq!(response_markdown(turn3), None);
    }

    #[gpui_kit::test]
    fn readable_ast_equals_rendered_markdown(cx: &mut gpui_kit::TestAppContext) {
        let md = "# Heading\n\n*emphasis* **strong** [link](https://example.org) `code`\n\n```rust\nfn main() {}\n```\n\n- first\n- second\n\n> quoted\n\n| A | B |\n|---|---|\n| cat | dog |";
        cx.update(|cx| {
            gpui_kit::init(cx);
            let view = cx.new(|cx| TextViewState::markdown(md, cx));
            assert_eq!(readable(md), view.read(cx).rendered_text().as_str());
        });
    }
}
