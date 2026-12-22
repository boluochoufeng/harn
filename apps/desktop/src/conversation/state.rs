//! Conversation reading stage and Composer runtime state, IME interception, and turn view
//! cache.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use gpui_kit::base::TextViewState;
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, Subscription, Window, px,
};

use super::input_guard::{
    ComposerInputGuard, CompositionShortcutAction, CompositionState, ShortcutModifiers,
    ShortcutPlatform, SubmitDecision, SubmitTrigger, classify_shortcut_during_composition,
};
use crate::fixtures::{
    ReplayEvent, ReplayStepKind, SampleStepKind, SampleStepStatus, SampleThread, SampleTurn,
    SampleTurnStatus, SampleWorkStep,
};

/// Estimated height per unmeasured turn row (including inter-row spacing) for scrollbar sizing.
const STAGE_ROW_ESTIMATE_HEIGHT_PX: f32 = 220.0;

/// Encapsulated state for the center conversation reading stage and floating Composer input.
pub(crate) struct ConversationState {
    composer: Entity<TextareaState>,
    input_guard: ComposerInputGuard,
    stage_scroller: Entity<MessageScrollerState>,
    turn_views: HashMap<String, Entity<TextViewState>>,
    expanded_work_turns: HashSet<String>,
    expanded_work_steps: HashSet<(String, String)>,
    collapsed_edits_turns: HashSet<String>,
    copied_turn_id: Option<String>,
    streaming_turn_id: Option<String>,
    last_streaming_source_len: Option<usize>,
    streaming_text_subscription: Option<Subscription>,
    stage_focus: FocusHandle,
}

impl ConversationState {
    /// Initializes the Composer, stage virtual scroller, IME shortcut interceptor, and scroller
    /// telemetry observer, returning the state alongside its active subscriptions.
    pub(crate) fn new<V: 'static>(
        initial_turn_count: usize,
        initial_placeholder: String,
        on_input_event: fn(&mut V, &InputEvent, &mut Window, &mut Context<V>),
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> (Self, Vec<Subscription>) {
        let stage_focus = cx.focus_handle();
        let stage_scroller = cx.new(|cx| {
            MessageScrollerState::new(initial_turn_count, cx)
                .with_uniform_item_height(px(STAGE_ROW_ESTIMATE_HEIGHT_PX))
        });

        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder(initial_placeholder)
                .submit_on_enter(true)
        });

        let composer_for_ime = composer.clone();
        let ime_interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            if !composer_for_ime.focus_handle(cx).is_focused(window)
                || !composer_for_ime.read(cx).is_composing()
            {
                return;
            }
            let modifiers = ShortcutModifiers {
                platform: event.keystroke.modifiers.platform,
                control: event.keystroke.modifiers.control,
                shift: event.keystroke.modifiers.shift,
                alt: event.keystroke.modifiers.alt,
            };
            if classify_shortcut_during_composition(
                &event.keystroke.key,
                modifiers,
                ShortcutPlatform::current(),
            ) == CompositionShortcutAction::Suppress
            {
                tracing::debug!(
                    key = %event.keystroke.key,
                    platform = modifiers.platform,
                    control = modifiers.control,
                    shift = modifiers.shift,
                    alt = modifiers.alt,
                    "suppressed shortcut during IME composition"
                );
                cx.stop_propagation();
            }
        });

        let scroller_observer = cx.observe(&stage_scroller, |_this, scroller, cx| {
            let state = scroller.read(cx);
            let top = state.logical_scroll_top();
            tracing::debug!(
                following_tail = state.is_following_tail(),
                scrolled_up = state.is_scrolled_up(),
                top_item = top.item_ix,
                top_offset_px = f32::from(top.offset_in_item),
                "stage scroller state changed"
            );
        });

        let input_sub =
            cx.subscribe_in(&composer, window, move |this, _state, event, window, cx| {
                on_input_event(this, event, window, cx);
            });

        (
            Self {
                composer,
                input_guard: ComposerInputGuard::new(),
                stage_scroller,
                turn_views: HashMap::new(),
                expanded_work_turns: HashSet::new(),
                expanded_work_steps: HashSet::new(),
                collapsed_edits_turns: HashSet::new(),
                copied_turn_id: None,
                streaming_turn_id: None,
                last_streaming_source_len: None,
                streaming_text_subscription: None,
                stage_focus,
            },
            vec![ime_interceptor, scroller_observer, input_sub],
        )
    }

    /// Returns the Composer `TextareaState` entity.
    #[must_use]
    pub(crate) const fn composer(&self) -> &Entity<TextareaState> {
        &self.composer
    }

    /// Returns a read-only reference to the Composer submission guard.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn input_guard(&self) -> &ComposerInputGuard {
        &self.input_guard
    }

    /// Returns a mutable reference to the Composer submission guard.
    pub(crate) fn input_guard_mut(&mut self) -> &mut ComposerInputGuard {
        &mut self.input_guard
    }

    /// Returns the virtualized stage scroller entity.
    #[must_use]
    pub(crate) const fn stage_scroller(&self) -> &Entity<MessageScrollerState> {
        &self.stage_scroller
    }

    /// Returns the stage reading-container focus handle.
    #[must_use]
    pub(crate) const fn stage_focus(&self) -> &FocusHandle {
        &self.stage_focus
    }

    /// Returns whether the Composer input currently holds an active IME composition.
    #[must_use]
    pub(crate) fn is_composer_composing(&self, window: &Window, cx: &App) -> bool {
        self.composer.focus_handle(cx).is_focused(window)
            && self.composition_state(cx).is_composing()
    }

    /// Returns whether `turn_id`'s work rail is currently expanded.
    #[must_use]
    pub(crate) fn is_work_expanded(&self, turn_id: &str) -> bool {
        self.expanded_work_turns.contains(turn_id)
    }

    /// Returns whether tool step `(turn_id, step_id)` output is currently expanded.
    #[must_use]
    pub(crate) fn is_work_step_expanded(&self, turn_id: &str, step_id: &str) -> bool {
        self.expanded_work_steps
            .iter()
            .any(|(tid, sid)| tid == turn_id && sid == step_id)
    }

    /// Returns whether `turn_id`'s `Edited N files` card is expanded.
    #[must_use]
    pub(super) fn is_edits_open(&self, turn_id: &str) -> bool {
        !self.collapsed_edits_turns.contains(turn_id)
    }

    /// Returns whether `turn_id` is currently marked as copied.
    #[must_use]
    pub(super) fn is_turn_copied(&self, turn_id: &str) -> bool {
        self.copied_turn_id.as_deref() == Some(turn_id)
    }

    /// Updates the Composer placeholder text.
    pub(crate) fn sync_composer_placeholder(
        &self,
        placeholder: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.composer.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
    }

    /// Clears lazy turn views, stops streaming observers, and resets the scroller for `turn_count`.
    pub(crate) fn reset_for_thread(&mut self, turn_count: usize, cx: &mut App) {
        self.stop_streaming_observer();
        self.turn_views.clear();
        self.stage_scroller
            .update(cx, |scroller, cx| scroller.reset(turn_count, cx));
    }

    /// Clears the active streaming turn tracking state and observer subscription.
    pub(crate) fn stop_streaming_observer(&mut self) {
        self.streaming_turn_id = None;
        self.last_streaming_source_len = None;
        self.streaming_text_subscription = None;
    }

    /// Lazily instantiates or returns the cached `TextViewState` for `turn_id`.
    pub(crate) fn ensure_turn_view(
        &mut self,
        turn_id: &str,
        response_markdown: &str,
        cx: &mut App,
    ) -> Entity<TextViewState> {
        if let Some(existing) = self.turn_views.get(turn_id) {
            return existing.clone();
        }
        let state = cx.new(|cx| TextViewState::markdown(response_markdown, cx));
        self.turn_views.insert(turn_id.to_owned(), state.clone());
        state
    }

    /// Requests item remeasurement for `turn_id` in the virtualized stage scroller.
    pub(crate) fn remeasure_turn(
        &self,
        turn_id: &str,
        active_thread: Option<&SampleThread>,
        cx: &mut App,
    ) {
        if let Some(row_idx) = turn_index(active_thread, turn_id) {
            self.stage_scroller.update(cx, |scroller, cx| {
                scroller.remeasure_items(row_idx..row_idx + 1, cx);
            });
        }
    }

    /// Toggles `turn_id`'s work-rail expansion state and remeasures its virtualized row.
    pub(crate) fn toggle_turn_work(
        &mut self,
        turn_id: &str,
        active_thread: Option<&SampleThread>,
        cx: &mut App,
    ) {
        if !self.expanded_work_turns.remove(turn_id) {
            self.expanded_work_turns.insert(turn_id.to_owned());
        }
        self.remeasure_turn(turn_id, active_thread, cx);
    }

    /// Toggles a tool step output block inside `turn_id`'s work rail and remeasures the row.
    pub(crate) fn toggle_work_step(
        &mut self,
        turn_id: &str,
        step_id: &str,
        active_thread: Option<&SampleThread>,
        cx: &mut App,
    ) {
        let key = (turn_id.to_owned(), step_id.to_owned());
        if !self.expanded_work_steps.remove(&key) {
            self.expanded_work_steps.insert(key);
        }
        self.remeasure_turn(turn_id, active_thread, cx);
    }

    /// Toggles `turn_id`'s `Edited N files` accordion card and remeasures the row.
    pub(crate) fn toggle_turn_edits(
        &mut self,
        turn_id: &str,
        active_thread: Option<&SampleThread>,
        cx: &mut App,
    ) {
        if !self.collapsed_edits_turns.remove(turn_id) {
            self.collapsed_edits_turns.insert(turn_id.to_owned());
        }
        self.remeasure_turn(turn_id, active_thread, cx);
    }

    /// Records the most recently copied turn identifier for feedback badge styling.
    pub(crate) fn mark_turn_copied(&mut self, turn_id: String) {
        self.copied_turn_id = Some(turn_id);
    }

    /// Applies submit/IME guards and appends a local completed turn when accepted, returning `true`
    /// when a turn was submitted.
    pub(crate) fn submit_draft(
        &mut self,
        active_thread: Option<&mut SampleThread>,
        active_thread_id: &str,
        trigger: SubmitTrigger,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let composition = self.composition_state(cx);
        let draft = self.composer.read(cx).value().to_string();
        let decision = self.input_guard.decide_submit(trigger, composition, &draft);
        tracing::debug!(
            ?trigger,
            ?composition,
            ?decision,
            sent_count = self.input_guard.sent_count(),
            "composer enter decision"
        );

        if decision != SubmitDecision::Submit {
            return false;
        }

        let trimmed = draft.trim();
        let stats = self.input_guard.record_submission(trigger, trimmed);
        let sent_count = self.input_guard.sent_count();
        tracing::debug!(
            sent_count,
            chars = stats.chars,
            lines = stats.lines,
            bytes = stats.bytes,
            thread_id = %active_thread_id,
            "submitted local composer draft"
        );

        let turn_id = format!("local-turn-{sent_count}");
        let response_markdown = format!("> {}", trimmed.replace('\n', "\n> "));

        if let Some(thread) = active_thread {
            thread.turns.push(SampleTurn {
                id: turn_id.clone(),
                status: SampleTurnStatus::Completed,
                prompt: trimmed.to_owned(),
                work_summary: None,
                work_steps: Vec::new(),
                response_markdown: response_markdown.clone(),
                edited_files: Vec::new(),
                usage_label: None,
            });
        }
        let view_state = cx.new(|cx| TextViewState::markdown(&response_markdown, cx));
        self.turn_views.insert(turn_id, view_state);
        self.stage_scroller.update(cx, |scroller, cx| {
            scroller.append(1, cx);
            scroller.scroll_to_end(cx);
        });

        self.composer.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        true
    }

    /// Applies one ordered [`ReplayEvent`] to `active_thread` and streaming `TextViewState`.
    pub(crate) fn apply_replay_event<V: 'static>(
        &mut self,
        mut active_thread: Option<&mut SampleThread>,
        event: &ReplayEvent,
        project: fn(&mut V) -> (&mut Self, Option<&SampleThread>),
        cx: &mut Context<V>,
    ) {
        match event {
            ReplayEvent::StartTurn {
                turn_id,
                prompt,
                work_summary,
            } => {
                self.stop_streaming_observer();
                if let Some(thread) = active_thread {
                    thread.turns.push(SampleTurn {
                        id: turn_id.clone(),
                        status: SampleTurnStatus::Streaming,
                        prompt: prompt.clone(),
                        work_summary: Some(work_summary.clone()),
                        work_steps: Vec::new(),
                        response_markdown: String::new(),
                        edited_files: Vec::new(),
                        usage_label: None,
                    });
                }
                let state = cx.new(|cx| TextViewState::markdown("", cx));
                let target_turn_id = turn_id.clone();
                let subscription = cx.observe(&state, move |this, observed, cx| {
                    let source_len = observed.read(cx).rendered_text().source().len();
                    let (conversation, observed_thread) = project(this);
                    if conversation.last_streaming_source_len == Some(source_len) {
                        return;
                    }
                    conversation.last_streaming_source_len = Some(source_len);
                    let started = Instant::now();
                    if let Some(row_idx) = turn_index(observed_thread, &target_turn_id) {
                        conversation
                            .stage_scroller
                            .update(cx, |scroller, cx| scroller.remeasure_items(row_idx..row_idx + 1, cx));
                        tracing::debug!(
                            turn_id = %target_turn_id,
                            row_idx,
                            source_len,
                            elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                            "remeasured active streaming turn"
                        );
                    }
                });
                self.turn_views.insert(turn_id.clone(), state);
                self.streaming_turn_id = Some(turn_id.clone());
                self.last_streaming_source_len = Some(0);
                self.streaming_text_subscription = Some(subscription);
                self.stage_scroller.update(cx, |scroller, cx| {
                    scroller.append(1, cx);
                });
                cx.notify();
            }
            ReplayEvent::AddWorkStep {
                step_id,
                kind,
                summary,
                detail,
            } => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = turn_mut(active_thread.as_deref_mut(), &turn_id) {
                    turn.work_steps.push(SampleWorkStep {
                        id: step_id.clone(),
                        kind: map_replay_step_kind(*kind),
                        status: SampleStepStatus::Running,
                        summary: summary.clone(),
                        detail: detail.clone(),
                        output: None,
                    });
                }
                if self.expanded_work_turns.contains(&turn_id) {
                    self.remeasure_turn(&turn_id, active_thread.as_deref(), cx);
                }
                cx.notify();
            }
            ReplayEvent::AppendToolOutput { step_id, chunk } => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = turn_mut(active_thread.as_deref_mut(), &turn_id)
                    && let Some(step) = turn.work_steps.iter_mut().find(|step| step.id == *step_id)
                {
                    step.output.get_or_insert_with(String::new).push_str(chunk);
                }
                if self.expanded_work_turns.contains(&turn_id)
                    && self
                        .expanded_work_steps
                        .contains(&(turn_id.clone(), step_id.clone()))
                {
                    self.remeasure_turn(&turn_id, active_thread.as_deref(), cx);
                }
                cx.notify();
            }
            ReplayEvent::CompleteWorkStep { step_id, detail } => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = turn_mut(active_thread.as_deref_mut(), &turn_id)
                    && let Some(step) = turn.work_steps.iter_mut().find(|step| step.id == *step_id)
                {
                    step.status = SampleStepStatus::Completed;
                    step.detail.clone_from(detail);
                }
                cx.notify();
            }
            ReplayEvent::UpdateWorkSummary(summary) => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = turn_mut(active_thread.as_deref_mut(), &turn_id) {
                    turn.work_summary = Some(summary.clone());
                }
                cx.notify();
            }
            ReplayEvent::AppendMarkdown(chunk) => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = turn_mut(active_thread.as_deref_mut(), &turn_id) {
                    turn.response_markdown.push_str(chunk);
                }
                if let Some(view_state) = self.turn_views.get(&turn_id).cloned() {
                    view_state.update(cx, |state, cx| {
                        state.push_str(chunk, cx);
                    });
                }
            }
            ReplayEvent::FinishTurn {
                work_summary,
                usage_label,
            } => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = turn_mut(active_thread.as_deref_mut(), &turn_id) {
                    turn.status = SampleTurnStatus::Completed;
                    turn.work_summary = Some(work_summary.clone());
                    turn.usage_label = Some(usage_label.clone());
                }
                self.stop_streaming_observer();
                self.remeasure_turn(&turn_id, active_thread.as_deref(), cx);
                cx.notify();
            }
        }
    }

    /// Returns the materialized `TextViewState` for `turn_id`, if it has been created.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn turn_view_for(&self, turn_id: &str) -> Option<Entity<TextViewState>> {
        self.turn_views.get(turn_id).cloned()
    }

    /// Returns how many `TextViewState` entities have been lazily instantiated.
    #[must_use]
    pub(crate) fn materialized_turn_view_count(&self) -> usize {
        self.turn_views.len()
    }

    fn composition_state(&self, cx: &App) -> CompositionState {
        if self.composer.read(cx).is_composing() {
            CompositionState::Composing
        } else {
            CompositionState::Inactive
        }
    }
}

fn turn_index(active_thread: Option<&SampleThread>, turn_id: &str) -> Option<usize> {
    active_thread?
        .turns
        .iter()
        .position(|turn| turn.id == turn_id)
}

fn turn_mut<'a>(
    active_thread: Option<&'a mut SampleThread>,
    turn_id: &str,
) -> Option<&'a mut SampleTurn> {
    active_thread?
        .turns
        .iter_mut()
        .find(|turn| turn.id == turn_id)
}

const fn map_replay_step_kind(kind: ReplayStepKind) -> SampleStepKind {
    match kind {
        ReplayStepKind::Read => SampleStepKind::Read,
        ReplayStepKind::Shell => SampleStepKind::Shell,
    }
}
