//! Root GPUI workbench shell coordinating sidebar navigation, split sizing, focus routing, and
//! domain controllers (`conversation`, `review`, `daemon`).

mod bindings;
mod layout;
mod sidebar;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

#[cfg(test)]
use gpui_kit::Entity;
#[cfg(test)]
use gpui_kit::base::TextViewState;
#[cfg(test)]
use gpui_kit::component::diff::DiffState;
use gpui_kit::component::input::{Enter as InputEnter, InputEvent};
#[cfg(test)]
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyDownEvent, KeyUpEvent, ParentElement as _, Render, Styled as _, Subscription,
    Task, Window, div, px,
};
use harn_client::ClientConfig;
use harn_protocol::ClientKind;
#[cfg(test)]
use tokio::sync::watch;

pub(crate) use bindings::configure_app_bindings;
use bindings::{
    CloseWindow, FocusComposer, ToggleDaemonStatus, ToggleDiff, ToggleSidebar, ToggleTheme,
};
use layout::{
    MAX_DIFF_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX, MIN_DIFF_WIDTH_PX, MIN_SIDEBAR_WIDTH_PX,
    MIN_STAGE_WIDTH_PX, PaneId, WorkbenchLayout,
};

use crate::conversation::{
    ConversationAction, ConversationState, StageChrome, SubmitTrigger, render_stage,
    render_turn_row,
};
#[cfg(test)]
use crate::daemon::DaemonStatusModel;
use crate::daemon::{
    DaemonBootstrap, DaemonController, DaemonPageAction, DaemonPageChrome, render_status_page,
};
#[cfg(test)]
use crate::fixtures::DiffFixtureProfile;
use crate::fixtures::{
    DEFAULT_BACKGROUND_DIFF_REFRESH_COUNT, ReplayEvent, ReplayScenario, ReplayTimingStats,
    SampleCatalog, SampleThread, StreamingReplayCursor, StreamingReplayScript, WorkbenchScenario,
    build_refreshed_diff, replay_interval_from_env,
};
#[cfg(test)]
use crate::review::DiffSelectionSnapshot;
use crate::review::{DiffDocument, ReviewPanelAction, ReviewState, render_diff_panel};
use crate::ui::{HarnAppearance, HarnFonts, HarnPalette, apply_harn_theme};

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
    conversation: ConversationState,
    review: ReviewState,
    daemon: DaemonController,
    replay_cursor: Option<StreamingReplayCursor>,
    replay_timing: ReplayTimingStats,
    replay_task: Option<Task<()>>,
    diff_refresh_task: Option<Task<()>>,
    root_focus: FocusHandle,
    sidebar_focus: FocusHandle,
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
                diff: DiffFixtureProfile::Baseline,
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
        daemon_bootstrap: DaemonBootstrap,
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

        let initial_palette = HarnPalette::for_appearance(HarnAppearance::Dark);
        let root_focus = cx.focus_handle();
        let sidebar_focus = cx.focus_handle();

        let (review, review_sub) = ReviewState::new(
            catalog.diff.clone(),
            initial_palette,
            |this: &mut Self| &mut this.review,
            cx,
        );

        let initial_placeholder =
            format_composer_placeholder(&catalog, &active_workspace_id, &active_thread_id);
        let (conversation, mut subscriptions) = ConversationState::new(
            initial_turn_count,
            initial_placeholder,
            Self::handle_composer_input_event,
            window,
            cx,
        );

        let (daemon, daemon_subs) = DaemonController::new(
            daemon_bootstrap,
            |this: &mut Self| &mut this.daemon,
            window,
            cx,
        );

        subscriptions.push(review_sub);
        subscriptions.extend(daemon_subs);
        subscriptions.push(cx.on_focus(&sidebar_focus, window, |this, _, cx| {
            this.layout.set_focused_pane(PaneId::Sidebar);
            cx.notify();
        }));
        subscriptions.push(
            cx.on_focus_in(conversation.stage_focus(), window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Stage);
                cx.notify();
            }),
        );
        subscriptions.push(
            cx.on_focus_in(review.focus_handle(), window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Diff);
                cx.notify();
            }),
        );
        subscriptions.push(
            cx.on_focus_in(daemon.focus_handle(), window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Stage);
                cx.notify();
            }),
        );

        let mut view = Self {
            appearance: HarnAppearance::Dark,
            fonts: HarnFonts::global(cx),
            layout: WorkbenchLayout::new(),
            stage_view: StageView::Conversation,
            catalog,
            active_workspace_id,
            active_thread_id,
            project_collapsed: false,
            conversation,
            review,
            daemon,
            replay_cursor,
            replay_timing: ReplayTimingStats::default(),
            replay_task: None,
            diff_refresh_task: None,
            root_focus,
            sidebar_focus,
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
                        diff_files = view.review.document().files.len(),
                        diff_lines = view.review.document().total_line_count(),
                        mode = "manual",
                        "initialized streaming replay scenario"
                    );
                }
                ReplayDriver::Auto { interval } => {
                    tracing::info!(
                        ?scenario,
                        history_turns,
                        total_events,
                        diff_files = view.review.document().files.len(),
                        diff_lines = view.review.document().total_line_count(),
                        interval_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX),
                        mode = "auto",
                        "starting streaming replay scenario"
                    );
                    view.replay_timing.start();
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
                            revision = view.review.document().revision.value(),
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
        self.review.apply_document(next_doc, cx);
        cx.notify();
    }

    /// Generates and installs a deterministic refreshed revision of the active Diff snapshot.
    fn refresh_diff_snapshot(&mut self, cx: &mut Context<Self>) {
        let next_revision = self.review.document().revision.next();
        let next_doc = build_refreshed_diff(self.review.document(), next_revision);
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

    fn project_conversation_for_observer(
        &mut self,
    ) -> (&mut ConversationState, Option<&SampleThread>) {
        let thread = self.catalog.thread(&self.active_thread_id);
        (&mut self.conversation, thread)
    }

    /// Applies one ordered [`ReplayEvent`] to the active thread and streaming `TextViewState`.
    fn apply_replay_event(&mut self, event: &ReplayEvent, cx: &mut Context<Self>) {
        let active_thread = self.catalog.thread_mut(&self.active_thread_id);
        self.conversation.apply_replay_event(
            active_thread,
            event,
            Self::project_conversation_for_observer,
            cx,
        );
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
            let following_tail = self
                .conversation
                .stage_scroller()
                .read(cx)
                .is_following_tail();
            tracing::info!(
                applied_events = applied,
                total_events = total,
                elapsed_ms = total_ms,
                apply_p50_us = p50_us,
                apply_p95_us = p95_us,
                apply_max_us = max_us,
                materialized_turn_views = self.conversation.materialized_turn_view_count(),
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
        self.conversation.stage_scroller()
    }

    /// Returns the materialized `TextViewState` for `turn_id`, if it has been created.
    #[cfg(test)]
    fn turn_view_for(&self, turn_id: &str) -> Option<Entity<TextViewState>> {
        self.conversation.turn_view_for(turn_id)
    }

    /// Returns how many `TextViewState` entities have been lazily instantiated.
    #[cfg(test)]
    fn materialized_turn_view_count(&self) -> usize {
        self.conversation.materialized_turn_view_count()
    }

    /// Returns the virtualized Diff viewer state entity.
    #[cfg(test)]
    fn diff_state(&self) -> &Entity<DiffState> {
        self.review.diff_state()
    }

    /// Returns the active revisioned Diff domain document.
    #[cfg(test)]
    fn diff_document(&self) -> &DiffDocument {
        self.review.document()
    }

    /// Returns the latest resolved dual-side Diff selection snapshot, if any.
    #[cfg(test)]
    fn diff_selection(&self) -> Option<&DiffSelectionSnapshot> {
        self.review.selection()
    }

    /// Returns the current daemon connection state model.
    #[cfg(test)]
    fn daemon_state(&self) -> &DaemonStatusModel {
        self.daemon.status()
    }

    /// Returns the active center-pane view.
    #[cfg(test)]
    fn stage_view(&self) -> StageView {
        self.stage_view
    }

    /// Returns whether the background daemon event consumer task is still retained.
    #[cfg(test)]
    fn has_daemon_event_task(&self) -> bool {
        self.daemon.has_event_task()
    }

    /// Returns a clone of the watch receiver tracking background daemon runtime shutdown.
    #[cfg(test)]
    fn daemon_stopped_watcher(&self) -> Option<watch::Receiver<bool>> {
        self.daemon.stopped_watcher()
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
                let focus_handle = self.daemon.focus_handle().clone();
                window.focus(&focus_handle, cx);
                cx.notify();
            }
        }
    }

    fn connect_daemon(&mut self, cx: &mut Context<Self>) {
        if self.daemon.connect() {
            cx.notify();
        }
    }

    fn refresh_daemon_status(&mut self, cx: &mut Context<Self>) {
        if self.daemon.refresh() {
            cx.notify();
        }
    }

    fn disconnect_daemon(&mut self, cx: &mut Context<Self>) {
        if self.daemon.disconnect() {
            cx.notify();
        }
    }

    fn cancel_replay(&mut self) {
        self.replay_task = None;
        self.replay_cursor = None;
        self.conversation.stop_streaming_observer();
    }

    fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.set_focused_pane(PaneId::Composer);
        let focus_handle = self.conversation.composer().focus_handle(cx);
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    fn open_diff_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout.diff().is_visible() {
            let _ = self.layout.toggle_diff();
        }
        self.layout.set_focused_pane(PaneId::Diff);
        let focus_handle = self.review.diff_state().focus_handle(cx);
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
        self.review.apply_palette(palette, cx);
        cx.notify();
    }

    fn toggle_turn_work(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        let active_thread = self.catalog.thread(&self.active_thread_id);
        self.conversation
            .toggle_turn_work(turn_id, active_thread, cx);
        cx.notify();
    }

    fn toggle_work_step(&mut self, turn_id: &str, step_id: &str, cx: &mut Context<Self>) {
        let active_thread = self.catalog.thread(&self.active_thread_id);
        self.conversation
            .toggle_work_step(turn_id, step_id, active_thread, cx);
        cx.notify();
    }

    fn toggle_turn_edits(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        let active_thread = self.catalog.thread(&self.active_thread_id);
        self.conversation
            .toggle_turn_edits(turn_id, active_thread, cx);
        cx.notify();
    }

    fn sync_composer_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = format_composer_placeholder(
            &self.catalog,
            &self.active_workspace_id,
            &self.active_thread_id,
        );
        self.conversation
            .sync_composer_placeholder(placeholder, window, cx);
    }

    fn reset_stage_for_active_thread(&mut self, cx: &mut Context<Self>) {
        self.cancel_replay();
        let turn_count = self
            .catalog
            .thread(&self.active_thread_id)
            .map_or(0, |thread| thread.turns.len());
        self.conversation.reset_for_thread(turn_count, cx);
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
        let active_thread = self.catalog.thread_mut(&self.active_thread_id);
        if self.conversation.submit_draft(
            active_thread,
            &self.active_thread_id,
            trigger,
            window,
            cx,
        ) {
            self.focus_composer(window, cx);
        }
    }

    fn handle_composer_input_event(
        &mut self,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Focus => {
                self.layout.set_focused_pane(PaneId::Composer);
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
                self.handle_composer_submit(trigger, window, cx);
            }
            InputEvent::Change => {
                self.conversation.input_guard_mut().on_draft_changed();
                cx.notify();
            }
            InputEvent::Blur => {
                self.conversation.input_guard_mut().on_blur();
                cx.notify();
            }
        }
    }

    fn handle_daemon_page_action(
        &mut self,
        action: DaemonPageAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            DaemonPageAction::ToggleSidebar => self.toggle_sidebar(window, cx),
            DaemonPageAction::ReturnToConversation => self.show_conversation_stage(window, cx),
            DaemonPageAction::Connect => self.connect_daemon(cx),
            DaemonPageAction::Refresh => self.refresh_daemon_status(cx),
            DaemonPageAction::Disconnect => self.disconnect_daemon(cx),
        }
    }

    fn handle_review_panel_action(
        &mut self,
        action: ReviewPanelAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ReviewPanelAction::Refresh => self.refresh_diff_snapshot(cx),
            ReviewPanelAction::Close => self.toggle_diff(window, cx),
        }
    }

    fn handle_conversation_action(
        &mut self,
        action: ConversationAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ConversationAction::ToggleSidebar => self.toggle_sidebar(window, cx),
            ConversationAction::ToggleDiff => self.toggle_diff(window, cx),
            ConversationAction::OpenDiffPanel => self.open_diff_panel(window, cx),
            ConversationAction::SelectThread(thread_id) => {
                let stage_focus = self.conversation.stage_focus().clone();
                window.focus(&stage_focus, cx);
                self.select_thread(&thread_id, window, cx);
            }
            ConversationAction::ToggleTurnWork(turn_id) => self.toggle_turn_work(&turn_id, cx),
            ConversationAction::ToggleWorkStep { turn_id, step_id } => {
                self.toggle_work_step(&turn_id, &step_id, cx);
            }
            ConversationAction::ToggleTurnEdits(turn_id) => self.toggle_turn_edits(&turn_id, cx),
            ConversationAction::CopyTurnMarkdown { turn_id, markdown } => {
                cx.write_to_clipboard(ClipboardItem::new_string(markdown));
                self.conversation.mark_turn_copied(turn_id);
                cx.notify();
            }
            ConversationAction::SubmitComposer(trigger) => {
                self.handle_composer_submit(trigger, window, cx);
            }
        }
    }

    fn render_stage_turn_row(
        &mut self,
        index: usize,
        palette: HarnPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(turn) = self
            .catalog
            .thread(&self.active_thread_id)
            .and_then(|thread| thread.turns.get(index))
            .cloned()
        else {
            return div().into_any_element();
        };
        let text_view = self
            .conversation
            .ensure_turn_view(&turn.id, &turn.response_markdown, cx);
        render_turn_row(
            &self.conversation,
            turn,
            text_view,
            palette,
            self.fonts.mono.clone(),
            Self::handle_conversation_action,
            cx,
        )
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
        let mono_font = self.fonts.mono.clone();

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
                    StageView::Conversation => {
                        let threads: Vec<_> = self
                            .catalog
                            .threads_for_workspace(&self.active_workspace_id)
                            .into_iter()
                            .cloned()
                            .collect();
                        let active_thread = self.catalog.thread(&self.active_thread_id);
                        let active_branch = self
                            .catalog
                            .workspace(&self.active_workspace_id)
                            .map_or("main", |ws| ws.branch.as_str());
                        let chrome = StageChrome {
                            project_name: &self.catalog.project_name,
                            active_branch,
                            threads,
                            active_thread_id: &self.active_thread_id,
                            active_thread,
                            diff_stats: self.review.total_stats(),
                            sidebar_collapsed: !sidebar_visible,
                            diff_visible,
                            composer_focused: self.layout.focused_pane() == PaneId::Composer,
                            min_width_px: MIN_STAGE_WIDTH_PX,
                        };
                        render_stage(
                            &self.conversation,
                            chrome,
                            palette,
                            mono_font.clone(),
                            Self::render_stage_turn_row,
                            Self::handle_conversation_action,
                            cx,
                        )
                        .into_any_element()
                    }
                    StageView::DaemonStatus => render_status_page(
                        &self.daemon,
                        DaemonPageChrome {
                            sidebar_collapsed: !sidebar_visible,
                            min_width_px: MIN_STAGE_WIDTH_PX,
                        },
                        palette,
                        mono_font.clone(),
                        Self::handle_daemon_page_action,
                        cx,
                    )
                    .into_any_element(),
                }),
        );
        if diff_visible {
            split = split.child(
                resizable_panel()
                    .size(px(self.layout.diff_width_px()))
                    .size_range(px(MIN_DIFF_WIDTH_PX)..px(MAX_DIFF_WIDTH_PX))
                    .child(render_diff_panel(
                        &self.review,
                        palette,
                        mono_font,
                        Self::handle_review_panel_action,
                        cx,
                    )),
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
                if !this
                    .conversation
                    .composer()
                    .focus_handle(cx)
                    .is_focused(window)
                {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                if this.conversation.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_sidebar",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDiff, window, cx| {
                if this.conversation.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_diff",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_diff(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                if this.conversation.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "focus_composer",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.show_conversation_stage(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTheme, window, cx| {
                if this.conversation.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_theme",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_theme(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDaemonStatus, window, cx| {
                if this.conversation.is_composer_composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_daemon_status",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_daemon_status(window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && !this.conversation.is_composer_composing(window, cx)
                {
                    if this.stage_view == StageView::DaemonStatus {
                        this.show_conversation_stage(window, cx);
                    } else if this.layout.escape_returns_to_composer() {
                        this.focus_composer(window, cx);
                    }
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if event.keystroke.key.eq_ignore_ascii_case("enter") {
                    this.conversation.input_guard_mut().on_enter_key_up();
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
