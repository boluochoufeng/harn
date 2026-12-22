//! Root GPUI workbench coordinator owning view state, focus transitions, and three-pane splits.

mod bindings;
mod chrome;
mod composer;
mod daemon_status;
mod diff;
mod sidebar;
mod stage;
#[cfg(test)]
mod tests;
mod turn;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::TextViewState;
use gpui_kit::component::diff::{DiffEvent, DiffFile, DiffMode, DiffState};
use gpui_kit::component::input::{Enter as InputEnter, InputEvent, TextareaState};
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window, div, px,
};
use harn_client::ClientConfig;
use harn_protocol::ClientKind;
use tokio::sync::{mpsc, watch};

pub(crate) use bindings::configure_app_bindings;
use bindings::{
    CloseWindow, FocusComposer, ToggleDaemonStatus, ToggleDiff, ToggleSidebar, ToggleTheme,
};

use crate::composer_input::{
    ComposerInputGuard, CompositionShortcutAction, CompositionState, ShortcutModifiers,
    ShortcutPlatform, SubmitDecision, SubmitTrigger, classify_shortcut_during_composition,
};
use crate::daemon::{
    DaemonBootstrap, DaemonBridge, DaemonConnectionState, DaemonErrorReport, DaemonEvent,
    DaemonStatusModel,
};
use crate::diff_model::{DiffDocument, DiffSelectionSnapshot, resolve_selection_snapshot};
use crate::layout::{
    MAX_DIFF_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX, MIN_DIFF_WIDTH_PX, MIN_SIDEBAR_WIDTH_PX,
    MIN_STAGE_WIDTH_PX, PaneId, WorkbenchLayout,
};
use crate::sample::{
    SampleCatalog, SampleStepKind, SampleStepStatus, SampleTurn, SampleTurnStatus, SampleWorkStep,
    build_refreshed_diff,
};
use crate::streaming_replay::{
    DEFAULT_BACKGROUND_DIFF_REFRESH_COUNT, ReplayEvent, ReplayScenario, ReplayStepKind,
    StreamingReplayCursor, StreamingReplayScript, WorkbenchScenario, replay_interval_from_env,
};
use crate::theme::{HarnAppearance, HarnFonts, HarnPalette, apply_harn_theme};

/// Estimated height per unmeasured turn row (including inter-row spacing) for scrollbar sizing.
const STAGE_ROW_ESTIMATE_HEIGHT_PX: f32 = 220.0;

/// Historical turn count for the small control replay scenario.
const SMALL_CONTROL_HISTORY_TURNS: usize = 6;

/// Active content view rendered inside the center pane of the workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageView {
    /// Conversation reading stage and bottom composer.
    Conversation,
    /// Local `harnd` status and RPC diagnostics view.
    DaemonStatus,
}

/// Controls whether a replay scenario advances automatically on a timer or manually in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplayDriver {
    /// Tests step events explicitly via [`WorkbenchView::step_replay`] or
    /// [`WorkbenchView::apply_replay_event`].
    #[cfg(test)]
    Manual,
    /// Advances replay events asynchronously at the configured interval.
    Auto { interval: Duration },
}

#[derive(Default)]
struct ReplayTimingStats {
    started_at: Option<Instant>,
    event_durations_us: Vec<u64>,
}

impl ReplayTimingStats {
    fn record(&mut self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.event_durations_us.push(micros);
    }

    fn summary(&self) -> (u64, u64, u64, u64) {
        let total_ms = self.started_at.map_or(0, |start| {
            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        if self.event_durations_us.is_empty() {
            return (total_ms, 0, 0, 0);
        }
        let mut sorted = self.event_durations_us.clone();
        sorted.sort_unstable();
        let p50 = sorted[sorted.len() / 2];
        let p95 = sorted[(sorted.len().saturating_sub(1)) * 95 / 100];
        let max = *sorted.last().unwrap_or(&0);
        (total_ms, p50, p95, max)
    }
}

/// Top-level native workbench view mounted inside GPUI Kit's `Root`.
pub(crate) struct WorkbenchView {
    appearance: HarnAppearance,
    fonts: HarnFonts,
    layout: WorkbenchLayout,
    stage_view: StageView,
    catalog: SampleCatalog,
    active_workspace_id: String,
    active_thread_id: String,
    project_collapsed: bool,
    expanded_work_turns: HashSet<String>,
    expanded_work_steps: HashSet<(String, String)>,
    collapsed_edits_turns: HashSet<String>,
    diff_state: Entity<DiffState>,
    diff_file_meta: Rc<HashMap<String, diff::DiffFileMeta>>,
    diff_selection: Option<DiffSelectionSnapshot>,
    diff_refresh_task: Option<Task<()>>,
    copied_turn_id: Option<String>,
    input_guard: ComposerInputGuard,
    turn_views: HashMap<String, Entity<TextViewState>>,
    stage_scroller: Entity<MessageScrollerState>,
    streaming_turn_id: Option<String>,
    last_streaming_source_len: Option<usize>,
    streaming_text_subscription: Option<Subscription>,
    replay_cursor: Option<StreamingReplayCursor>,
    replay_timing: ReplayTimingStats,
    replay_task: Option<Task<()>>,
    composer: Entity<TextareaState>,
    daemon_target: Option<ClientConfig>,
    daemon_state: DaemonStatusModel,
    daemon_bridge: Option<DaemonBridge>,
    daemon_stopped_rx: Option<watch::Receiver<bool>>,
    daemon_event_task: Option<Task<()>>,
    root_focus: FocusHandle,
    sidebar_focus: FocusHandle,
    stage_focus: FocusHandle,
    diff_focus: FocusHandle,
    daemon_status_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl WorkbenchView {
    /// Creates a live workbench view configured from environment variables and auto-connects to
    /// the resolved local `harnd` Unix socket.
    #[must_use]
    pub(crate) fn new_live(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scenario = WorkbenchScenario::from_env();
        let driver = ReplayDriver::Auto {
            interval: replay_interval_from_env(),
        };
        let config = ClientConfig::resolve(None, ClientKind::Desktop);
        Self::new_with_config(
            scenario,
            driver,
            DaemonBootstrap::AutoConnect(config),
            window,
            cx,
        )
    }

    /// Creates an offline workbench view with daemon integration disabled for UI tests.
    #[cfg(test)]
    #[must_use]
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_config(
            WorkbenchScenario::baseline(),
            ReplayDriver::Manual,
            DaemonBootstrap::Disabled,
            window,
            cx,
        )
    }

    /// Creates a baseline workbench view wired to an explicit [`DaemonBootstrap`] for daemon tests.
    #[cfg(test)]
    #[must_use]
    fn new_with_daemon(
        daemon: DaemonBootstrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_config(
            WorkbenchScenario::baseline(),
            ReplayDriver::Manual,
            daemon,
            window,
            cx,
        )
    }

    /// Creates a workbench view for an explicit [`ReplayScenario`] using the baseline Diff
    /// fixture and daemon integration disabled.
    #[cfg(test)]
    #[must_use]
    fn new_with_scenario(
        scenario: ReplayScenario,
        driver: ReplayDriver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_workbench_scenario(
            WorkbenchScenario {
                replay: scenario,
                diff: crate::streaming_replay::DiffFixtureProfile::Baseline,
                diff_refresh_interval: None,
            },
            driver,
            window,
            cx,
        )
    }

    /// Creates a workbench view for an explicit [`WorkbenchScenario`] and [`ReplayDriver`] with
    /// daemon integration disabled.
    #[cfg(test)]
    #[must_use]
    fn new_with_workbench_scenario(
        scenario: WorkbenchScenario,
        driver: ReplayDriver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_config(scenario, driver, DaemonBootstrap::Disabled, window, cx)
    }

    #[must_use]
    fn new_with_config(
        scenario: WorkbenchScenario,
        driver: ReplayDriver,
        daemon: DaemonBootstrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (catalog, history_turns, replay_cursor) = match scenario.replay {
            ReplayScenario::Baseline => (SampleCatalog::baseline_with_diff(scenario.diff), 0, None),
            ReplayScenario::ReplaySmall => (
                SampleCatalog::with_history_and_diff(SMALL_CONTROL_HISTORY_TURNS, scenario.diff),
                SMALL_CONTROL_HISTORY_TURNS,
                Some(StreamingReplayCursor::new(StreamingReplayScript::standard())),
            ),
            ReplayScenario::Stress { history_turns } => (
                SampleCatalog::with_history_and_diff(history_turns, scenario.diff),
                history_turns,
                Some(StreamingReplayCursor::new(StreamingReplayScript::standard())),
            ),
        };
        let active_workspace_id = "ws-layout-focus".to_owned();
        let active_thread_id = "th-window".to_owned();
        let initial_turn_count = catalog
            .thread(&active_thread_id)
            .map_or(0, |thread| thread.turns.len());

        let parsed_diff = parse_diff_with_timing(&catalog.diff);
        let diff_file_meta = diff::build_diff_file_meta(&catalog.diff);
        let initial_inline_unit = catalog.diff.inline_diff_unit();
        let initial_palette = HarnPalette::for_appearance(HarnAppearance::Dark);
        let diff_state = cx.new(|cx| {
            DiffState::new(parsed_diff, cx)
                .with_mode(DiffMode::Unified)
                .with_context_lines(None)
                .with_inline_unit(initial_inline_unit)
                .with_syntax_highlighter(make_diff_syntax_highlighter(initial_palette))
        });

        let root_focus = cx.focus_handle();
        let sidebar_focus = cx.focus_handle();
        let stage_focus = cx.focus_handle();
        let diff_focus = cx.focus_handle();
        let daemon_status_focus = cx.focus_handle();

        let stage_scroller = cx.new(|cx| {
            MessageScrollerState::new(initial_turn_count, cx)
                .with_uniform_item_height(px(STAGE_ROW_ESTIMATE_HEIGHT_PX))
        });

        let initial_placeholder =
            format_composer_placeholder(&catalog, &active_workspace_id, &active_thread_id);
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

        let diff_event_sub =
            cx.subscribe(
                &diff_state,
                |this, _state, event: &DiffEvent, cx| match event {
                    DiffEvent::SelectionStarted(range)
                    | DiffEvent::SelectionChanged(Some(range))
                    | DiffEvent::SelectionEnded(range) => {
                        let snapshot = resolve_selection_snapshot(&this.catalog.diff, range);
                        tracing::debug!(
                            path = %range.path(),
                            anchor_path = snapshot
                                .as_ref()
                                .and_then(DiffSelectionSnapshot::anchor_path)
                                .unwrap_or(""),
                            revision = this.catalog.diff.revision.value(),
                            start_side = ?range.side(),
                            start_line = range.start(),
                            end_side = ?range.end_side(),
                            end_line = range.end(),
                            resolved_lines = snapshot.as_ref().map_or(0, |snap| snap.lines.len()),
                            "updated diff selection snapshot"
                        );
                        this.diff_selection = snapshot;
                        cx.notify();
                    }
                    DiffEvent::SelectionChanged(None) => {
                        if this.diff_selection.take().is_some() {
                            cx.notify();
                        }
                    }
                    DiffEvent::FileCollapsed(path) => {
                        tracing::debug!(path = %path, "collapsed diff file");
                    }
                    DiffEvent::FileExpanded(path) => {
                        tracing::debug!(path = %path, "expanded diff file");
                    }
                    _ => {}
                },
            );

        let mut subscriptions = vec![
            ime_interceptor,
            scroller_observer,
            diff_event_sub,
            cx.subscribe_in(
                &composer,
                window,
                |this, _state, event: &InputEvent, window, cx| match event {
                    InputEvent::Focus => {
                        this.layout.set_focused_pane(PaneId::Composer);
                        cx.notify();
                    }
                    InputEvent::PressEnter { secondary, shift } => {
                        let trigger = if *shift {
                            SubmitTrigger::ShiftEnter
                        } else if *secondary {
                            SubmitTrigger::SecondaryEnter
                        } else {
                            SubmitTrigger::Enter
                        };
                        this.handle_composer_submit(trigger, window, cx);
                    }
                    InputEvent::Change => {
                        this.input_guard.on_draft_changed();
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        this.input_guard.on_blur();
                        cx.notify();
                    }
                },
            ),
            cx.on_focus(&sidebar_focus, window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Sidebar);
                cx.notify();
            }),
            cx.on_focus_in(&stage_focus, window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Stage);
                cx.notify();
            }),
            cx.on_focus_in(&diff_focus, window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Diff);
                cx.notify();
            }),
            cx.on_focus_in(&daemon_status_focus, window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Stage);
                cx.notify();
            }),
        ];

        let (daemon_target, daemon_state, bridge_pair) = init_daemon_bootstrap(daemon);
        let (daemon_bridge, daemon_stopped_rx, daemon_event_task) = match bridge_pair {
            Some((bridge, mut event_rx)) => {
                let stopped_rx = bridge.stopped_watcher();
                let event_task = cx.spawn(async move |this, cx| {
                    while let Some(event) = event_rx.recv().await {
                        let ok = this
                            .update(cx, |view, cx| {
                                if view.daemon_state.apply_event(event) {
                                    cx.notify();
                                }
                            })
                            .is_ok();
                        if !ok {
                            break;
                        }
                    }
                });

                let this_window_id = window.window_handle().window_id();
                let weak_for_close = cx.entity().downgrade();
                subscriptions.push(cx.on_window_closed(move |cx, closed_window_id| {
                    if closed_window_id == this_window_id {
                        let _ = weak_for_close.update(cx, |view, _cx| {
                            let _ = view.shutdown_daemon_bridge();
                        });
                    }
                }));
                subscriptions.push(cx.on_app_quit(|this, _cx| {
                    let stopped_rx = this.shutdown_daemon_bridge();
                    async move {
                        if let Some(rx) = stopped_rx {
                            DaemonBridge::wait_stopped(rx).await;
                        }
                    }
                }));
                subscriptions.push(cx.on_release(|this, _cx| {
                    let _ = this.shutdown_daemon_bridge();
                }));

                (Some(bridge), Some(stopped_rx), Some(event_task))
            }
            None => (None, None, None),
        };

        let mut view = Self {
            appearance: HarnAppearance::Dark,
            fonts: HarnFonts::global(cx),
            layout: WorkbenchLayout::new(),
            stage_view: StageView::Conversation,
            catalog,
            active_workspace_id,
            active_thread_id,
            project_collapsed: false,
            expanded_work_turns: HashSet::new(),
            expanded_work_steps: HashSet::new(),
            collapsed_edits_turns: HashSet::new(),
            diff_state,
            diff_file_meta,
            diff_selection: None,
            diff_refresh_task: None,
            copied_turn_id: None,
            input_guard: ComposerInputGuard::new(),
            turn_views: HashMap::new(),
            stage_scroller,
            streaming_turn_id: None,
            last_streaming_source_len: None,
            streaming_text_subscription: None,
            replay_cursor,
            replay_timing: ReplayTimingStats::default(),
            replay_task: None,
            composer,
            daemon_target,
            daemon_state,
            daemon_bridge,
            daemon_stopped_rx,
            daemon_event_task,
            root_focus,
            sidebar_focus,
            stage_focus,
            diff_focus,
            daemon_status_focus,
            _subscriptions: subscriptions,
        };
        view.focus_composer(window, cx);

        if let Some(cursor) = view.replay_cursor.as_ref() {
            let total_events = cursor.total_events();
            match driver {
                #[cfg(test)]
                ReplayDriver::Manual => {
                    tracing::info!(
                        ?scenario,
                        history_turns,
                        total_events,
                        diff_files = view.catalog.diff.files.len(),
                        diff_lines = view.catalog.diff.total_line_count(),
                        mode = "manual",
                        "initialized streaming replay scenario"
                    );
                }
                ReplayDriver::Auto { interval } => {
                    tracing::info!(
                        ?scenario,
                        history_turns,
                        total_events,
                        diff_files = view.catalog.diff.files.len(),
                        diff_lines = view.catalog.diff.total_line_count(),
                        interval_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX),
                        mode = "auto",
                        "starting streaming replay scenario"
                    );
                    view.replay_timing.started_at = Some(Instant::now());
                    view.start_replay_timer(interval, cx);
                }
            }
        }

        if let (ReplayDriver::Auto { .. }, Some(refresh_interval)) =
            (driver, scenario.diff_refresh_interval)
        {
            view.start_diff_refresh_timer(
                refresh_interval,
                DEFAULT_BACKGROUND_DIFF_REFRESH_COUNT,
                cx,
            );
        }

        view
    }

    fn start_diff_refresh_timer(
        &mut self,
        interval: Duration,
        remaining_refreshes: usize,
        cx: &mut Context<Self>,
    ) {
        self.diff_refresh_task = Some(cx.spawn(async move |this, cx| {
            for step in 1..=remaining_refreshes {
                cx.background_executor().timer(interval).await;
                let ok = this
                    .update(cx, |view, cx| {
                        view.refresh_diff_snapshot(cx);
                        tracing::info!(
                            step,
                            total_steps = remaining_refreshes,
                            revision = view.catalog.diff.revision.value(),
                            "completed scheduled background diff refresh"
                        );
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        }));
    }

    /// Replaces the displayed Diff snapshot without stealing keyboard focus and clears any
    /// selection resolved against the previous revision.
    fn apply_diff_document(&mut self, next_doc: DiffDocument, cx: &mut Context<Self>) {
        let started = Instant::now();
        let file_count = next_doc.files.len();
        let line_count = next_doc.total_line_count();
        let revision = next_doc.revision.value();
        let parsed_files = parse_diff_with_timing(&next_doc);
        let next_inline_unit = next_doc.inline_diff_unit();

        // `DiffState::set_files` resets `selected_lines` without emitting `SelectionChanged(None)`.
        self.diff_selection = None;
        self.diff_file_meta = diff::build_diff_file_meta(&next_doc);
        self.catalog.diff = next_doc;
        self.diff_state.update(cx, |state, cx| {
            if next_inline_unit.is_none() {
                // Downgrade before `set_files` so installing a large snapshot never kicks off a
                // background word-diff pass for the new files.
                state.set_inline_unit(None, cx);
                state.set_files(parsed_files, cx);
            } else {
                // Replace files first when upgrading from a large snapshot to a small one so
                // `set_inline_unit` never starts a word-diff pass on the outgoing large snapshot.
                state.set_files(parsed_files, cx);
                state.set_inline_unit(next_inline_unit, cx);
            }
        });
        tracing::info!(
            revision,
            file_count,
            line_count,
            inline_diff = ?next_inline_unit,
            elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            "applied refreshed diff document"
        );
        cx.notify();
    }

    /// Generates and installs a deterministic refreshed revision of the active Diff snapshot.
    fn refresh_diff_snapshot(&mut self, cx: &mut Context<Self>) {
        let next_revision = self.catalog.diff.revision.next();
        let next_doc = build_refreshed_diff(&self.catalog.diff, next_revision);
        self.apply_diff_document(next_doc, cx);
    }

    fn start_replay_timer(&mut self, interval: Duration, cx: &mut Context<Self>) {
        self.replay_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let keep_going = this.update(cx, WorkbenchView::step_replay).unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    /// Applies one ordered [`ReplayEvent`] to the active thread and streaming `TextViewState`.
    fn apply_replay_event(&mut self, event: &ReplayEvent, cx: &mut Context<Self>) {
        match event {
            ReplayEvent::StartTurn {
                turn_id,
                prompt,
                work_summary,
            } => {
                self.stop_streaming_observer();
                if let Some(thread) = self.catalog.thread_mut(&self.active_thread_id) {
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
                    if this.last_streaming_source_len == Some(source_len) {
                        return;
                    }
                    this.last_streaming_source_len = Some(source_len);
                    let started = Instant::now();
                    if let Some(row_idx) = this.turn_index(&target_turn_id) {
                        this.stage_scroller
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
                if let Some(turn) = self.turn_mut(&turn_id) {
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
                    self.remeasure_turn(&turn_id, cx);
                }
                cx.notify();
            }
            ReplayEvent::AppendToolOutput { step_id, chunk } => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = self.turn_mut(&turn_id)
                    && let Some(step) = turn.work_steps.iter_mut().find(|step| step.id == *step_id)
                {
                    step.output.get_or_insert_with(String::new).push_str(chunk);
                }
                if self.expanded_work_turns.contains(&turn_id)
                    && self
                        .expanded_work_steps
                        .contains(&(turn_id.clone(), step_id.clone()))
                {
                    self.remeasure_turn(&turn_id, cx);
                }
                cx.notify();
            }
            ReplayEvent::CompleteWorkStep { step_id, detail } => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = self.turn_mut(&turn_id)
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
                if let Some(turn) = self.turn_mut(&turn_id) {
                    turn.work_summary = Some(summary.clone());
                }
                cx.notify();
            }
            ReplayEvent::AppendMarkdown(chunk) => {
                let Some(turn_id) = self.streaming_turn_id.clone() else {
                    return;
                };
                if let Some(turn) = self.turn_mut(&turn_id) {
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
                if let Some(turn) = self.turn_mut(&turn_id) {
                    turn.status = SampleTurnStatus::Completed;
                    turn.work_summary = Some(work_summary.clone());
                    turn.usage_label = Some(usage_label.clone());
                }
                self.stop_streaming_observer();
                self.remeasure_turn(&turn_id, cx);
                cx.notify();
            }
        }
    }

    /// Advances the active replay cursor by one event and returns whether more events remain.
    fn step_replay(&mut self, cx: &mut Context<Self>) -> bool {
        let next_event = self
            .replay_cursor
            .as_mut()
            .and_then(|cursor| cursor.next_event().cloned());
        let Some(event) = next_event else {
            self.replay_task = None;
            return false;
        };

        let started = Instant::now();
        self.apply_replay_event(&event, cx);
        self.replay_timing.record(started.elapsed());

        let (applied, total, finished) = self.replay_cursor.as_ref().map_or((0, 0, true), |c| {
            (c.applied_count(), c.total_events(), c.is_finished())
        });
        if finished {
            let (total_ms, p50_us, p95_us, max_us) = self.replay_timing.summary();
            let following_tail = self.stage_scroller.read(cx).is_following_tail();
            tracing::info!(
                applied_events = applied,
                total_events = total,
                elapsed_ms = total_ms,
                apply_p50_us = p50_us,
                apply_p95_us = p95_us,
                apply_max_us = max_us,
                materialized_turn_views = self.turn_views.len(),
                following_tail,
                "finished streaming replay scenario"
            );
            self.replay_task = None;
        }
        !finished
    }

    /// Returns the virtualized reading stage scroller entity.
    #[cfg(test)]
    fn stage_scroller(&self) -> &Entity<MessageScrollerState> {
        &self.stage_scroller
    }

    /// Returns the materialized `TextViewState` for `turn_id`, if it has been created.
    #[cfg(test)]
    fn turn_view_for(&self, turn_id: &str) -> Option<Entity<TextViewState>> {
        self.turn_views.get(turn_id).cloned()
    }

    /// Returns how many `TextViewState` entities have been lazily instantiated.
    #[cfg(test)]
    fn materialized_turn_view_count(&self) -> usize {
        self.turn_views.len()
    }

    /// Returns the virtualized Diff viewer state entity.
    #[cfg(test)]
    fn diff_state(&self) -> &Entity<DiffState> {
        &self.diff_state
    }

    /// Returns the active revisioned Diff domain document.
    #[cfg(test)]
    fn diff_document(&self) -> &DiffDocument {
        &self.catalog.diff
    }

    /// Returns the latest resolved dual-side Diff selection snapshot, if any.
    #[cfg(test)]
    fn diff_selection(&self) -> Option<&DiffSelectionSnapshot> {
        self.diff_selection.as_ref()
    }

    /// Returns the current daemon connection state model.
    #[cfg(test)]
    fn daemon_state(&self) -> &DaemonStatusModel {
        &self.daemon_state
    }

    /// Returns the active center-pane view.
    #[cfg(test)]
    fn stage_view(&self) -> StageView {
        self.stage_view
    }

    /// Returns whether the background daemon event consumer task is still retained.
    #[cfg(test)]
    fn has_daemon_event_task(&self) -> bool {
        self.daemon_event_task.is_some()
    }

    /// Returns a clone of the watch receiver tracking background daemon runtime shutdown.
    #[cfg(test)]
    fn daemon_stopped_watcher(&self) -> Option<watch::Receiver<bool>> {
        self.daemon_stopped_rx.clone()
    }

    /// Cancels the UI daemon event task and initiates non-blocking bridge shutdown.
    fn shutdown_daemon_bridge(&mut self) -> Option<watch::Receiver<bool>> {
        self.daemon_event_task = None;
        if let Some(mut bridge) = self.daemon_bridge.take() {
            bridge.initiate_shutdown();
            self.daemon_stopped_rx = Some(bridge.stopped_watcher());
        }
        self.daemon_stopped_rx.clone()
    }

    fn toggle_daemon_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.stage_view {
            StageView::Conversation => {
                self.stage_view = StageView::DaemonStatus;
                self.focus_active_center(window, cx);
            }
            StageView::DaemonStatus => self.show_conversation_stage(window, cx),
        }
    }

    fn show_conversation_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage_view = StageView::Conversation;
        self.focus_composer(window, cx);
    }

    fn focus_active_center(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.stage_view {
            StageView::Conversation => self.focus_composer(window, cx),
            StageView::DaemonStatus => {
                self.layout.set_focused_pane(PaneId::Stage);
                let focus_handle = self.daemon_status_focus.clone();
                window.focus(&focus_handle, cx);
                cx.notify();
            }
        }
    }

    fn connect_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(config) = self.daemon_target.clone() else {
            return;
        };
        let Some(bridge) = &self.daemon_bridge else {
            return;
        };
        let op_id = self.daemon_state.begin_connect();
        bridge.connect(op_id, config);
        cx.notify();
    }

    fn refresh_daemon_status(&mut self, cx: &mut Context<Self>) {
        let Some(config) = self.daemon_target.clone() else {
            return;
        };
        let Some(bridge) = &self.daemon_bridge else {
            return;
        };
        let op_id = self.daemon_state.begin_refresh();
        bridge.refresh(op_id, config);
        cx.notify();
    }

    fn disconnect_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(bridge) = &self.daemon_bridge else {
            return;
        };
        let op_id = self.daemon_state.begin_disconnect();
        bridge.disconnect(op_id);
        cx.notify();
    }

    fn stop_streaming_observer(&mut self) {
        self.streaming_turn_id = None;
        self.last_streaming_source_len = None;
        self.streaming_text_subscription = None;
    }

    fn cancel_replay(&mut self) {
        self.replay_task = None;
        self.replay_cursor = None;
        self.stop_streaming_observer();
    }

    fn ensure_turn_view(
        &mut self,
        turn_id: &str,
        response_markdown: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        if let Some(existing) = self.turn_views.get(turn_id) {
            return existing.clone();
        }
        let state = cx.new(|cx| TextViewState::markdown(response_markdown, cx));
        self.turn_views.insert(turn_id.to_owned(), state.clone());
        state
    }

    fn turn_index(&self, turn_id: &str) -> Option<usize> {
        self.catalog
            .thread(&self.active_thread_id)?
            .turns
            .iter()
            .position(|turn| turn.id == turn_id)
    }

    fn turn_mut(&mut self, turn_id: &str) -> Option<&mut SampleTurn> {
        self.catalog
            .thread_mut(&self.active_thread_id)?
            .turns
            .iter_mut()
            .find(|turn| turn.id == turn_id)
    }

    fn remeasure_turn(&self, turn_id: &str, cx: &mut Context<Self>) {
        if let Some(row_idx) = self.turn_index(turn_id) {
            self.stage_scroller.update(cx, |scroller, cx| {
                scroller.remeasure_items(row_idx..row_idx + 1, cx)
            });
        }
    }

    fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.set_focused_pane(PaneId::Composer);
        let focus_handle = self.composer.focus_handle(cx);
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    fn open_diff_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout.diff().is_visible() {
            let _ = self.layout.toggle_diff();
        }
        self.layout.set_focused_pane(PaneId::Diff);
        let focus_handle = self.diff_state.focus_handle(cx);
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let return_target = self.layout.toggle_sidebar();
        if return_target == Some(PaneId::Composer) {
            self.focus_active_center(window, cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let return_target = self.layout.toggle_diff();
        if return_target == Some(PaneId::Composer) {
            self.focus_active_center(window, cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.appearance = self.appearance.toggled();
        apply_harn_theme(self.appearance, cx);
        let palette = HarnPalette::for_appearance(self.appearance);
        self.diff_state.update(cx, |state, cx| {
            state.set_syntax_highlighter(make_diff_syntax_highlighter(palette), cx);
        });
        cx.notify();
    }

    fn toggle_turn_work(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_work_turns.remove(turn_id) {
            self.expanded_work_turns.insert(turn_id.to_owned());
        }
        self.remeasure_turn(turn_id, cx);
        cx.notify();
    }

    fn toggle_work_step(&mut self, turn_id: &str, step_id: &str, cx: &mut Context<Self>) {
        let key = (turn_id.to_owned(), step_id.to_owned());
        if !self.expanded_work_steps.remove(&key) {
            self.expanded_work_steps.insert(key);
        }
        self.remeasure_turn(turn_id, cx);
        cx.notify();
    }

    fn toggle_turn_edits(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_edits_turns.remove(turn_id) {
            self.collapsed_edits_turns.insert(turn_id.to_owned());
        }
        self.remeasure_turn(turn_id, cx);
        cx.notify();
    }

    fn composer_composition_state(&self, cx: &App) -> CompositionState {
        if self.composer.read(cx).is_composing() {
            CompositionState::Composing
        } else {
            CompositionState::Inactive
        }
    }

    fn is_composer_composing(&self, window: &Window, cx: &App) -> bool {
        self.composer.focus_handle(cx).is_focused(window)
            && self.composer_composition_state(cx).is_composing()
    }

    fn sync_composer_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = format_composer_placeholder(
            &self.catalog,
            &self.active_workspace_id,
            &self.active_thread_id,
        );
        self.composer.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
    }

    fn reset_stage_for_active_thread(&mut self, cx: &mut Context<Self>) {
        self.cancel_replay();
        self.turn_views.clear();
        let turn_count = self
            .catalog
            .thread(&self.active_thread_id)
            .map_or(0, |thread| thread.turns.len());
        self.stage_scroller
            .update(cx, |scroller, cx| scroller.reset(turn_count, cx));
    }

    fn select_workspace(
        &mut self,
        workspace_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let returning_to_stage = self.stage_view == StageView::DaemonStatus;
        self.stage_view = StageView::Conversation;
        if self.active_workspace_id == workspace_id {
            if returning_to_stage {
                cx.notify();
            }
            return;
        }
        self.active_workspace_id = workspace_id.to_owned();
        if let Some(first_thread) = self.catalog.threads_for_workspace(workspace_id).first() {
            self.active_thread_id = first_thread.id.clone();
            self.reset_stage_for_active_thread(cx);
        }
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    fn select_thread(&mut self, thread_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let returning_to_stage = self.stage_view == StageView::DaemonStatus;
        self.stage_view = StageView::Conversation;
        if self.active_thread_id == thread_id {
            if returning_to_stage {
                cx.notify();
            }
            return;
        }
        self.active_thread_id = thread_id.to_owned();
        self.reset_stage_for_active_thread(cx);
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    fn handle_composer_submit(
        &mut self,
        trigger: SubmitTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composition = self.composer_composition_state(cx);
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
            return;
        }

        let trimmed = draft.trim();
        let stats = self.input_guard.record_submission(trigger, trimmed);
        let sent_count = self.input_guard.sent_count();
        tracing::debug!(
            sent_count,
            chars = stats.chars,
            lines = stats.lines,
            bytes = stats.bytes,
            thread_id = %self.active_thread_id,
            "submitted local composer draft"
        );

        let turn_id = format!("local-turn-{sent_count}");
        let response_markdown = format!("> {}", trimmed.replace('\n', "\n> "));

        if let Some(thread) = self.catalog.thread_mut(&self.active_thread_id) {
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
        self.focus_composer(window, cx);
    }
}

impl Focusable for WorkbenchView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for WorkbenchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = HarnPalette::for_appearance(self.appearance);
        let sidebar_visible = self.layout.sidebar().is_visible();
        let diff_visible = self.layout.diff().is_visible();

        let view = cx.entity().downgrade();
        let mut split =
            h_resizable(self.layout.split_layout_key()).on_resize(move |state, _, cx| {
                let sizes: Vec<f32> = state
                    .read(cx)
                    .sizes()
                    .iter()
                    .map(|width| f32::from(*width))
                    .collect();
                let _ = view.update(cx, |this, cx| {
                    this.layout.record_split_sizes(&sizes);
                    cx.notify();
                });
            });

        if sidebar_visible {
            split = split.child(
                resizable_panel()
                    .size(px(self.layout.sidebar_width_px()))
                    .size_range(px(MIN_SIDEBAR_WIDTH_PX)..px(MAX_SIDEBAR_WIDTH_PX))
                    .child(self.render_sidebar(palette, cx)),
            );
        }
        split = split.child(
            resizable_panel()
                .size_range(px(MIN_STAGE_WIDTH_PX)..px(4000.))
                .child(match self.stage_view {
                    StageView::Conversation => self.render_stage(palette, cx).into_any_element(),
                    StageView::DaemonStatus => self
                        .render_daemon_status_page(palette, cx)
                        .into_any_element(),
                }),
        );
        if diff_visible {
            split = split.child(
                resizable_panel()
                    .size(px(self.layout.diff_width_px()))
                    .size_range(px(MIN_DIFF_WIDTH_PX)..px(MAX_DIFF_WIDTH_PX))
                    .child(self.render_diff_panel(palette, cx)),
            );
        }

        div()
            .id("harn-workbench-root")
            .track_focus(&self.root_focus)
            .on_action(cx.listener(|_, _: &CloseWindow, window, _| {
                window.remove_window();
            }))
            .on_action(cx.listener(|this, _: &InputEnter, window, cx| {
                // Consume `submit_on_enter`'s propagated Enter so macOS does not forward it back
                // through `NSTextInputContext` and test `dispatch_keystroke` does not inject `\n`.
                if !this.composer.focus_handle(cx).is_focused(window) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                if this.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_sidebar",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDiff, window, cx| {
                if this.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_diff",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_diff(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                if this.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "focus_composer",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.show_conversation_stage(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTheme, window, cx| {
                if this.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_theme",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_theme(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDaemonStatus, window, cx| {
                if this.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_daemon_status",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_daemon_status(window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !this.is_composer_composing(window, cx) {
                    if this.stage_view == StageView::DaemonStatus {
                        this.show_conversation_stage(window, cx);
                    } else if this.layout.escape_returns_to_composer() {
                        this.focus_composer(window, cx);
                    }
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if event.keystroke.key.eq_ignore_ascii_case("enter") {
                    this.input_guard.on_enter_key_up();
                }
            }))
            .size_full()
            .font_family(self.fonts.ui.clone())
            .bg(palette.canvas)
            .text_color(palette.fg)
            .child(split)
    }
}

fn format_composer_placeholder(
    catalog: &SampleCatalog,
    workspace_id: &str,
    thread_id: &str,
) -> String {
    let driver = catalog
        .thread(thread_id)
        .map_or("Codex", |thread| thread.driver_label.as_str());
    let branch = catalog
        .workspace(workspace_id)
        .map_or("main", |ws| ws.branch.as_str());
    format!("Ask {driver} in {branch}...")
}

const fn map_replay_step_kind(kind: ReplayStepKind) -> SampleStepKind {
    match kind {
        ReplayStepKind::Read => SampleStepKind::Read,
        ReplayStepKind::Shell => SampleStepKind::Shell,
    }
}

fn parse_diff_with_timing(doc: &DiffDocument) -> Vec<DiffFile> {
    let started = Instant::now();
    let file_count = doc.files.len();
    let line_count = doc.total_line_count();
    let revision = doc.revision.value();
    let inline_diff = doc.inline_diff_unit();
    match doc.parse_for_viewer() {
        Ok(files) => {
            tracing::info!(
                revision,
                file_count,
                line_count,
                inline_diff = ?inline_diff,
                parse_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "parsed structured diff snapshot"
            );
            files
        }
        Err(err) => {
            tracing::error!(
                revision,
                file_count,
                line_count,
                patch_line = err.line(),
                message = %err.message(),
                "failed to parse structured diff snapshot"
            );
            Vec::new()
        }
    }
}

type BridgePair = (DaemonBridge, mpsc::UnboundedReceiver<DaemonEvent>);

fn init_daemon_bootstrap(
    daemon: DaemonBootstrap,
) -> (Option<ClientConfig>, DaemonStatusModel, Option<BridgePair>) {
    match daemon {
        #[cfg(test)]
        DaemonBootstrap::Disabled => (None, DaemonStatusModel::new_disabled(), None),
        DaemonBootstrap::AutoConnect(config_res) => start_daemon_with_config(config_res, true),
        #[cfg(test)]
        DaemonBootstrap::Manual(config_res) => start_daemon_with_config(config_res, false),
    }
}

fn start_daemon_with_config(
    config_res: Result<ClientConfig, harn_client::ClientError>,
    auto_connect: bool,
) -> (Option<ClientConfig>, DaemonStatusModel, Option<BridgePair>) {
    let config = match config_res {
        Ok(cfg) => cfg,
        Err(err) => {
            return (
                None,
                DaemonStatusModel::new_with_target(
                    None,
                    DaemonConnectionState::Error(DaemonErrorReport::from_client_error(&err)),
                ),
                None,
            );
        }
    };
    let target_socket = config.socket_path().to_path_buf();
    let (bridge, event_rx) = match DaemonBridge::spawn() {
        Ok(pair) => pair,
        Err(err) => {
            return (
                Some(config),
                DaemonStatusModel::new_with_target(
                    Some(target_socket),
                    DaemonConnectionState::Error(DaemonErrorReport::configuration(
                        "Daemon bridge startup failed",
                        err.to_string(),
                    )),
                ),
                None,
            );
        }
    };

    let mut model = DaemonStatusModel::new_with_target(
        Some(target_socket),
        DaemonConnectionState::Disconnected,
    );
    if auto_connect {
        let op_id = model.begin_connect();
        bridge.connect(op_id, config.clone());
    }
    (Some(config), model, Some((bridge, event_rx)))
}

fn make_diff_syntax_highlighter(
    palette: HarnPalette,
) -> impl Fn(&str, &str) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync + 'static {
    move |lang, text| crate::markdown::highlight_code_4hue(Some(lang), text, palette)
}
