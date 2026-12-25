//! Coordinates workbench navigation, layout, focus and domain controllers.

mod accounts;
mod bindings;
mod composing;
mod interaction;
mod layout;
mod lifecycle;
mod live;
mod navigation;
mod quota_hud;
mod review;
mod settings;
mod sidebar;
mod stage_header;
mod workers;

#[cfg(any(debug_assertions, test))]
use std::time::{Duration, Instant};

use gpui_kit::Entity;
#[cfg(test)]
use gpui_kit::base::TextViewState;
#[cfg(test)]
use gpui_kit::component::diff::DiffState;
use gpui_kit::component::input::{Enter as InputEnter, Escape as InputEscape};
#[cfg(test)]
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{WindowExt as _, dialog::DialogId};
use gpui_kit::{
    App, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    KeyUpEvent, MouseButton, ParentElement as _, Render, Styled as _, Subscription, Task,
    TestSupportExt as _, Window, div, px,
};
use harn_client::ClientConfig;
use harn_protocol::ClientKind;
#[cfg(test)]
use tokio::sync::watch;

pub(crate) use bindings::configure_app_bindings;
#[cfg(target_os = "macos")]
pub(crate) use bindings::{
    AddProject, NewThread, OpenDaemonSettings, OpenGeneralSettings, OpenPalette, OpenSettings,
};
use bindings::{CloseWindow, FocusComposer, ToggleDiff, ToggleSidebar, ToggleTheme};
use layout::{
    DiffPresentation, MAX_SIDEBAR_WIDTH_PX, MIN_DIFF_WIDTH_PX, MIN_SIDEBAR_WIDTH_PX,
    MIN_STAGE_WIDTH_PX, PaneId, WorkbenchLayout,
};

#[cfg(any(debug_assertions, test))]
use crate::conversation::{
    ConversationAction, ConversationState, StageChrome, SubmitTrigger, render_stage,
    render_turn_row,
};
#[cfg(test)]
use crate::daemon::DaemonStatusModel;
use crate::daemon::{DaemonBootstrap, DaemonController, DaemonErrorReport};
#[cfg(test)]
use crate::fixtures::DiffFixtureProfile;
#[cfg(any(debug_assertions, test))]
use crate::fixtures::{
    DEFAULT_BACKGROUND_DIFF_REFRESH_COUNT, ReplayEvent, ReplayScenario, ReplayTimingStats,
    SampleCatalog, SampleThread, StreamingReplayCursor, StreamingReplayScript, WorkbenchScenario,
    build_refreshed_diff, replay_interval_from_env,
};
#[cfg(test)]
use crate::review::DiffSelectionSnapshot;
use crate::review::OpenIntent;
#[cfg(any(debug_assertions, test))]
use crate::review::{
    DiffDocument, DiffPanelChrome, InlineCardAction, ReviewPanelAction, ReviewState,
    render_diff_panel,
};
use crate::ui::{HarnAppearance, HarnFonts, HarnPalette, apply_harn_theme};
#[cfg(any(debug_assertions, test))]
use gpui_kit::{AnyElement, ClipboardItem, component::input::InputEvent};

/// Historical turn count for the small control replay scenario.
#[cfg(any(debug_assertions, test))]
const SMALL_CONTROL_HISTORY_TURNS: usize = 6;

/// Controls whether a replay scenario advances automatically on a timer or manually in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(debug_assertions, test))]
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
    external_editor: crate::prefs::ExternalEditorPreference,
    fonts: HarnFonts,
    layout: WorkbenchLayout,
    diff_is_overlay: bool,
    diff_return_focus: Option<(PaneId, FocusHandle)>,
    settings: settings::Settings,
    quota_popover_open: bool,
    quota_clock: Option<Task<()>>,
    content: WorkbenchContent,
    daemon: DaemonController<Self>,
    navigation: navigation::ReturnStack,
    workers: workers::Workers,
    copy_feedback: Option<Task<()>>,
    modal: Option<(DialogId, Entity<lifecycle::Modal>)>,
    root_focus: FocusHandle,
    sidebar_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

enum WorkbenchContent {
    Live {
        decisions: Box<interaction::Decisions>,
        editor: Box<composing::Editor>,
        neutral_stage_focus: FocusHandle,
        reader: Box<crate::conversation::LiveReader>,
        review: Box<review::LiveReview>,
    },
    #[cfg(any(debug_assertions, test))]
    Fixture(Box<Fixture>),
}

#[cfg(any(debug_assertions, test))]
struct Fixture {
    catalog: SampleCatalog,
    active_workspace_id: String,
    active_thread_id: String,
    project_collapsed: bool,
    conversation: ConversationState,
    review: ReviewState,
    replay_cursor: Option<StreamingReplayCursor>,
    replay_timing: ReplayTimingStats,
    replay_task: Option<Task<()>>,
    diff_refresh_task: Option<Task<()>>,
}

impl crate::DesktopLifecycle {
    fn bootstrap(&self, config: Result<ClientConfig, harn_client::ClientError>) -> DaemonBootstrap {
        match config {
            Err(e) => DaemonBootstrap::ConfigurationError(DaemonErrorReport::from_client_error(&e)),
            Ok(config) if config.target().home().is_none() => DaemonBootstrap::ConnectOnly(config),
            Ok(config) if self.daemon_stopped_by_user => DaemonBootstrap::Manual(config),
            Ok(config) => DaemonBootstrap::EnsureLocal {
                config,
                launch_env: crate::env::LaunchEnvMode::detect(),
            },
        }
    }
}

impl WorkbenchView {
    /// Opens a local subscription unless an explicit offline scenario was selected.
    pub(crate) fn startup(
        scenario: crate::Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        match scenario {
            #[cfg(any(debug_assertions, test))]
            crate::Startup::Fixture(scenario) => Self::new_with_workbench_scenario(
                scenario,
                ReplayDriver::Auto {
                    interval: replay_interval_from_env(),
                },
                window,
                cx,
            ),
            #[cfg(all(test, target_os = "macos"))]
            crate::Startup::Disconnected => {
                Self::new_with_daemon(DaemonBootstrap::Disabled, window, cx)
            }
            crate::Startup::Live => Self::new_with_daemon(
                cx.default_global::<crate::DesktopLifecycle>()
                    .bootstrap(ClientConfig::resolve(None, ClientKind::Desktop)),
                window,
                cx,
            ),
        }
    }

    #[cfg(any(debug_assertions, test))]
    fn fixture(&self) -> &Fixture {
        let WorkbenchContent::Fixture(f) = &self.content else {
            unreachable!("only fixture views register replay and composer callbacks")
        };
        f
    }
    #[cfg(any(debug_assertions, test))]
    fn fixture_mut(&mut self) -> &mut Fixture {
        let WorkbenchContent::Fixture(f) = &mut self.content else {
            unreachable!("only fixture views register replay and composer callbacks")
        };
        f
    }
    /// Creates an offline workbench view with daemon integration disabled for UI tests.
    #[cfg(test)]
    #[must_use]
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_workbench_scenario(
            WorkbenchScenario::baseline(),
            ReplayDriver::Manual,
            window,
            cx,
        )
    }

    fn new_with_daemon(
        bootstrap: DaemonBootstrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (editor, input) = composing::Editor::new(window, cx);
        let initial_palette = HarnPalette::for_appearance(
            cx.default_global::<crate::DesktopLifecycle>()
                .prefs
                .appearance,
        );
        let (review, review_sub) = review::LiveReview::new(initial_palette, cx);
        let review_focus = review.view.focus_handle().clone();
        let review_focus_sub = cx.on_focus_in(&review_focus, window, |this, _, cx| {
            this.layout.set_focused_pane(PaneId::Diff);
            cx.notify();
        });
        let mut view = Self::shell(
            WorkbenchContent::Live {
                decisions: Default::default(),
                editor,
                neutral_stage_focus: cx.focus_handle(),
                reader: Box::new(crate::conversation::LiveReader::new(cx)),
                review,
            },
            bootstrap,
            vec![input, review_sub, review_focus_sub],
            window,
            cx,
        );
        view.mount_editor(window, cx);
        view.mount_reader(window, cx);
        let _ = view.layout.close_diff();
        view.focus_active_center(window, cx);
        view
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

    #[cfg(any(debug_assertions, test))]
    fn new_with_workbench_scenario(
        scenario: WorkbenchScenario,
        driver: ReplayDriver,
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

        let initial_palette = HarnPalette::for_appearance(
            cx.default_global::<crate::DesktopLifecycle>()
                .prefs
                .appearance,
        );

        let (review, review_sub) = ReviewState::new(
            catalog.diff.clone(),
            initial_palette,
            |this: &mut Self| &mut this.fixture_mut().review,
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

        subscriptions.push(review_sub);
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
        let content = WorkbenchContent::Fixture(Box::new(Fixture {
            catalog,
            active_workspace_id,
            active_thread_id,
            project_collapsed: false,
            conversation,
            review,

            replay_cursor,
            replay_timing: ReplayTimingStats::default(),
            replay_task: None,
            diff_refresh_task: None,
        }));
        let mut view = Self::shell(
            content,
            DaemonBootstrap::Disabled,
            subscriptions,
            window,
            cx,
        );
        view.focus_composer(window, cx);

        if let Some(cursor) = view.fixture().replay_cursor.as_ref() {
            let total_events = cursor.total_events();
            match driver {
                #[cfg(test)]
                ReplayDriver::Manual => {
                    tracing::info!(
                        ?scenario,
                        history_turns,
                        total_events,
                        diff_files = view.fixture().review.document().files.len(),
                        diff_lines = view.fixture().review.document().total_line_count(),
                        mode = "manual",
                        "initialized streaming replay scenario"
                    );
                }
                ReplayDriver::Auto { interval } => {
                    tracing::info!(
                        ?scenario,
                        history_turns,
                        total_events,
                        diff_files = view.fixture().review.document().files.len(),
                        diff_lines = view.fixture().review.document().total_line_count(),
                        interval_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX),
                        mode = "auto",
                        "starting streaming replay scenario"
                    );
                    view.fixture_mut().replay_timing.start();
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

    fn shell(
        content: WorkbenchContent,
        daemon_bootstrap: DaemonBootstrap,
        mut subscriptions: Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let root_focus = cx.focus_handle();
        let sidebar_focus = cx.focus_handle();
        let (daemon, daemon_subs) = DaemonController::new(
            daemon_bootstrap,
            |this: &mut Self| &mut this.daemon,
            Self::reconcile_live_catalog,
            window,
            cx,
        );

        subscriptions.extend(daemon_subs);
        subscriptions.push(crate::ui::guard_input(window, cx));
        subscriptions.push(cx.on_focus_in(&sidebar_focus, window, |this, _, cx| {
            this.layout.set_focused_pane(PaneId::Sidebar);
            cx.notify();
        }));
        Self {
            appearance: cx.global::<crate::DesktopLifecycle>().prefs.appearance,
            external_editor: cx
                .global::<crate::DesktopLifecycle>()
                .prefs
                .external_editor
                .clone(),
            fonts: HarnFonts::global(cx),
            layout: WorkbenchLayout::new(),
            diff_is_overlay: false,
            diff_return_focus: None,
            settings: settings::Settings::new(cx),
            quota_popover_open: false,
            quota_clock: None,
            daemon,
            navigation: Default::default(),
            workers: Default::default(),
            copy_feedback: None,
            modal: None,
            content,
            root_focus,
            sidebar_focus,
            _subscriptions: subscriptions,
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl WorkbenchView {
    fn start_diff_refresh_timer(
        &mut self,
        interval: Duration,
        remaining_refreshes: usize,
        cx: &mut Context<Self>,
    ) {
        self.fixture_mut().diff_refresh_task = Some(cx.spawn(async move |this, cx| {
            for step in 1..=remaining_refreshes {
                cx.background_executor().timer(interval).await;
                let ok = this
                    .update(cx, |view, cx| {
                        view.refresh_diff_snapshot(cx);
                        tracing::info!(
                            step,
                            total_steps = remaining_refreshes,
                            revision = view.fixture().review.document().revision.value(),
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
        let fixture = self.fixture_mut();
        fixture.review.apply_document(next_doc, cx);
        cx.notify();
    }

    /// Generates and installs a deterministic refreshed revision of the active Diff snapshot.
    fn refresh_diff_snapshot(&mut self, cx: &mut Context<Self>) {
        let fixture = self.fixture_mut();
        let next_revision = fixture.review.document().revision.next();
        let next_doc = build_refreshed_diff(fixture.review.document(), next_revision);
        self.apply_diff_document(next_doc, cx);
    }

    fn start_replay_timer(&mut self, interval: Duration, cx: &mut Context<Self>) {
        self.fixture_mut().replay_task = Some(cx.spawn(async move |this, cx| {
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
        let fixture = self.fixture_mut();
        let thread = fixture.catalog.thread(&fixture.active_thread_id);
        (&mut fixture.conversation, thread)
    }

    /// Applies one ordered [`ReplayEvent`] to the active thread and streaming `TextViewState`.
    fn apply_replay_event(&mut self, event: &ReplayEvent, cx: &mut Context<Self>) {
        let fixture = self.fixture_mut();
        let active_thread = fixture.catalog.thread_mut(&fixture.active_thread_id);
        fixture.conversation.apply_replay_event(
            active_thread,
            event,
            Self::project_conversation_for_observer,
            cx,
        );
    }

    /// Advances the active replay cursor by one event and returns whether more events remain.
    fn step_replay(&mut self, cx: &mut Context<Self>) -> bool {
        let next_event = self
            .fixture_mut()
            .replay_cursor
            .as_mut()
            .and_then(|cursor| cursor.next_event().cloned());
        let Some(event) = next_event else {
            self.fixture_mut().replay_task = None;
            return false;
        };

        let started = Instant::now();
        self.apply_replay_event(&event, cx);
        self.fixture_mut().replay_timing.record(started.elapsed());

        let (applied, total, finished) = self
            .fixture()
            .replay_cursor
            .as_ref()
            .map_or((0, 0, true), |c| {
                (c.applied_count(), c.total_events(), c.is_finished())
            });
        if finished {
            let (total_ms, p50_us, p95_us, max_us) = self.fixture().replay_timing.summary();
            let following_tail = self
                .fixture()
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
                materialized_turn_views =
                    self.fixture().conversation.materialized_turn_view_count(),
                following_tail,
                "finished streaming replay scenario"
            );
            self.fixture_mut().replay_task = None;
        }
        !finished
    }
}

impl WorkbenchView {
    /// Returns the virtualized reading stage scroller entity.
    #[cfg(test)]
    fn stage_scroller(&self) -> &Entity<MessageScrollerState> {
        let fixture = self.fixture();
        fixture.conversation.stage_scroller()
    }

    /// Returns the materialized `TextViewState` for `turn_id`, if it has been created.
    #[cfg(test)]
    fn turn_view_for(&self, turn_id: &str) -> Option<Entity<TextViewState>> {
        let fixture = self.fixture();
        fixture.conversation.turn_view_for(turn_id)
    }

    /// Returns how many `TextViewState` entities have been lazily instantiated.
    #[cfg(test)]
    fn materialized_turn_view_count(&self) -> usize {
        let fixture = self.fixture();
        fixture.conversation.materialized_turn_view_count()
    }

    /// Returns the virtualized Diff viewer state entity.
    #[cfg(test)]
    fn diff_state(&self) -> &Entity<DiffState> {
        self.review_state().diff_state()
    }

    /// Returns the active revisioned Diff domain document.
    #[cfg(test)]
    fn diff_document(&self) -> &DiffDocument {
        self.review_state().document()
    }

    /// Returns the latest resolved dual-side Diff selection snapshot, if any.
    #[cfg(test)]
    fn diff_selection(&self) -> Option<&DiffSelectionSnapshot> {
        self.review_state().selection()
    }

    /// Returns the Diff inspector review state for headless GPUI verification.
    #[cfg(test)]
    fn diff_review(&self) -> &ReviewState {
        self.review_state()
    }

    /// Returns mutable access to the Diff inspector review state for tests.
    #[cfg(test)]
    fn diff_review_mut(&mut self) -> &mut ReviewState {
        self.review_state_mut()
    }

    /// Returns whether the Diff panel is currently rendered as a floating overlay drawer.
    pub(super) const fn diff_is_overlay(&self) -> bool {
        self.diff_is_overlay
    }

    /// Returns the current daemon connection state model.
    #[cfg(test)]
    fn daemon_state(&self) -> &DaemonStatusModel {
        self.daemon.status()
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

    fn focus_active_center(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let WorkbenchContent::Live {
            neutral_stage_focus,
            ..
        } = &self.content
        {
            self.layout.set_focused_pane(PaneId::Stage);
            window.focus(neutral_stage_focus, cx);
            cx.notify();
        } else {
            self.focus_composer(window, cx)
        }
    }

    fn connect_daemon(&mut self, cx: &mut Context<Self>) {
        if self.daemon.connect(cx) {
            cx.notify();
        }
    }

    fn refresh_daemon_status(&mut self, cx: &mut Context<Self>) {
        if self.daemon.refresh(cx) {
            cx.notify();
        }
    }

    fn disconnect_daemon(&mut self, cx: &mut Context<Self>) {
        if self.daemon.disconnect() {
            cx.notify();
        }
    }

    #[cfg(any(debug_assertions, test))]
    fn cancel_replay(&mut self) {
        let fixture = self.fixture_mut();
        fixture.replay_task = None;
        fixture.replay_cursor = None;
        fixture.conversation.stop_streaming_observer();
    }

    fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.content {
            WorkbenchContent::Live {
                neutral_stage_focus,
                editor,
                ..
            } => {
                if !self.has_questions()
                    && self.daemon.status().navigation.active_workspace.is_some()
                {
                    self.layout.set_focused_pane(PaneId::Composer);
                    window.focus(&editor.view.input.focus_handle(cx), cx);
                } else {
                    self.layout.set_focused_pane(PaneId::Stage);
                    window.focus(neutral_stage_focus, cx);
                }
            }
            #[cfg(any(debug_assertions, test))]
            WorkbenchContent::Fixture(f) => {
                self.layout.set_focused_pane(PaneId::Composer);
                window.focus(&f.conversation.composer().focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    #[cfg(any(debug_assertions, test))]
    fn open_diff_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quota_popover_open = false;
        let _ = self.layout.open_diff();
        self.layout.set_focused_pane(PaneId::Diff);
        let focus_handle = self.review_state().diff_state().focus_handle(cx);
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quota_popover_open = false;
        let sidebar_had_focus = self.sidebar_focus.contains_focused(window, cx);
        let return_target = self.layout.toggle_sidebar();
        if !self.layout.sidebar().is_visible()
            && (return_target == Some(PaneId::Composer) || sidebar_had_focus)
        {
            self.focus_active_center(window, cx);
        } else {
            cx.notify();
        }
    }

    fn enter_diff_overlay(&mut self, window: &Window, cx: &App) {
        self.diff_return_focus = window
            .focused(cx)
            .filter(|focus| !self.review_state().focus_handle().contains(focus, window))
            .map(|focus| (self.layout.focused_pane(), focus));
        self.disarm_composer_stop();
        self.diff_is_overlay = true;
    }

    fn toggle_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quota_popover_open = false;
        if !self.layout.diff().is_visible()
            && matches!(&self.content, WorkbenchContent::Live { .. })
        {
            self.open_live_diff_with_intent(OpenIntent::Review, window, cx);
            return;
        }
        let diff_had_focus = self
            .review_state()
            .focus_handle()
            .contains_focused(window, cx);
        let return_target = self.layout.toggle_diff();
        if !self.layout.diff().is_visible() {
            let was_overlay = self.diff_is_overlay;
            self.diff_is_overlay = false;
            if let Some(review) = self.live_review_mut() {
                review.dismiss_controls();
            }
            if let Some((pane, focus)) = self.diff_return_focus.take()
                && (was_overlay || diff_had_focus)
                && self.root_focus.contains(&focus, window)
            {
                self.layout.set_focused_pane(pane);
                window.focus(&focus, cx);
                cx.notify();
                return;
            }
            if return_target == Some(PaneId::Composer) || diff_had_focus {
                self.focus_active_center(window, cx);
                return;
            }
        }
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.set_appearance(self.appearance.toggled(), cx);
    }

    fn set_appearance(&mut self, appearance: HarnAppearance, cx: &mut Context<Self>) {
        self.appearance = appearance;
        cx.global_mut::<crate::DesktopLifecycle>().prefs.appearance = appearance;
        self.save_preferences(cx);
        apply_harn_theme(self.appearance, cx);
        let palette = HarnPalette::for_appearance(self.appearance);
        self.review_state().apply_palette(palette, cx);
        cx.notify();
    }

    fn save_preferences(&self, cx: &App) {
        let lifecycle = cx.global::<crate::DesktopLifecycle>();
        if matches!(self.content, WorkbenchContent::Live { .. })
            && let Err(error) = lifecycle.prefs_store.save(&lifecycle.prefs)
        {
            tracing::warn!(%error,"Failed to save desktop preferences");
        }
    }

    fn open_in_editor(
        &mut self,
        target: crate::editor::OpenTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quota_popover_open {
            self.quota_popover_open = false;
            cx.notify();
        }
        let pref = self.external_editor.clone();
        let cache = cx.global::<crate::DesktopLifecycle>().launch_env.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = crate::editor::launch(pref, target, cache).await {
                let _ = this.update_in(cx, |_, window, cx| {
                    window.push_notification(error.to_string(), cx)
                });
            }
        })
        .detach();
    }
}

#[cfg(any(debug_assertions, test))]
impl WorkbenchView {
    fn toggle_turn_work(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        let fixture = self.fixture_mut();
        let active_thread = fixture.catalog.thread(&fixture.active_thread_id);
        fixture
            .conversation
            .toggle_turn_work(turn_id, active_thread, cx);
        cx.notify();
    }

    fn toggle_work_step(&mut self, turn_id: &str, step_id: &str, cx: &mut Context<Self>) {
        let fixture = self.fixture_mut();
        let active_thread = fixture.catalog.thread(&fixture.active_thread_id);
        fixture
            .conversation
            .toggle_work_step(turn_id, step_id, active_thread, cx);
        cx.notify();
    }

    fn toggle_turn_edits(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        let fixture = self.fixture_mut();
        let active_thread = fixture.catalog.thread(&fixture.active_thread_id);
        fixture
            .conversation
            .toggle_turn_edits(turn_id, active_thread, cx);
        cx.notify();
    }

    fn sync_composer_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let fixture = self.fixture();
        let placeholder = format_composer_placeholder(
            &fixture.catalog,
            &fixture.active_workspace_id,
            &fixture.active_thread_id,
        );
        fixture
            .conversation
            .sync_composer_placeholder(placeholder, window, cx);
    }

    fn reset_stage_for_active_thread(&mut self, cx: &mut Context<Self>) {
        self.cancel_replay();
        let fixture = self.fixture_mut();
        let turn_count = fixture
            .catalog
            .thread(&fixture.active_thread_id)
            .map_or(0, |thread| thread.turns.len());
        fixture.conversation.reset_for_thread(turn_count, cx);
    }

    fn select_workspace(
        &mut self,
        workspace_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quota_popover_open = false;
        if self.fixture().active_workspace_id == workspace_id {
            return;
        }
        self.fixture_mut().active_workspace_id = workspace_id.to_owned();
        if let Some(id) = self
            .fixture()
            .catalog
            .threads_for_workspace(workspace_id)
            .first()
            .map(|t| t.id.clone())
        {
            self.fixture_mut().active_thread_id = id;
            self.reset_stage_for_active_thread(cx);
        }
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    fn select_thread(&mut self, thread_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.quota_popover_open = false;
        if self.fixture().active_thread_id == thread_id {
            return;
        }
        self.fixture_mut().active_thread_id = thread_id.to_owned();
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
        let fixture = self.fixture_mut();
        let active_thread = fixture.catalog.thread_mut(&fixture.active_thread_id);
        if fixture.conversation.submit_draft(
            active_thread,
            &fixture.active_thread_id,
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
                self.fixture_mut()
                    .conversation
                    .input_guard_mut()
                    .on_draft_changed();
                cx.notify();
            }
            InputEvent::Blur => {
                self.fixture_mut().conversation.input_guard_mut().on_blur();
                cx.notify();
            }
        }
    }
}

impl WorkbenchView {
    fn reconcile_live_catalog(&mut self) {
        self.reconcile_navigation();
        self.reconcile_draft_accounts();
        self.reconcile_provider_settings();
    }

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if crate::ui::composing(window, cx) || window.has_active_dialog(cx) || self.modal.is_some()
        {
            return false;
        }
        if self.settings_open() {
            self.dismiss_settings(window, cx);
            return true;
        }
        if self.quota_popover_open {
            self.quota_popover_open = false;
            cx.notify();
            return true;
        }
        if self.escape_review(window, cx) {
            return true;
        }
        #[cfg(any(debug_assertions, test))]
        if let WorkbenchContent::Fixture(fixture) = &mut self.content
            && fixture.review.escape_focused_inline_editor(window, cx)
        {
            self.layout.set_focused_pane(PaneId::Diff);
            cx.notify();
            return true;
        }
        // Close a narrow-window Diff overlay drawer before dismissing background conversation
        // overlays or arming/firing double-Esc Stop.
        if self.diff_is_overlay && self.layout.diff().is_visible() {
            self.disarm_composer_stop();
            self.toggle_diff(window, cx);
            return true;
        }
        if self.dismiss_editor(window, cx) {
            return true;
        }
        if self.reader_mut().is_some_and(|r| r.find_input().is_some()) {
            self.reading_action(crate::conversation::ReadingAction::CloseFind, window, cx);
            return true;
        }
        if self.escape_queue(window, cx) || self.escape_question(window, cx) {
            return true;
        }
        if self.interrupt(cx) {
            return true;
        }
        if self.layout.escape_returns_to_composer() {
            self.focus_composer(window, cx);
            return true;
        }
        false
    }

    #[cfg(any(debug_assertions, test))]
    fn handle_review_panel_action(
        &mut self,
        action: ReviewPanelAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(&self.content, WorkbenchContent::Live { .. }) {
            self.handle_live_review_action(action, window, cx);
            return;
        }
        match action {
            ReviewPanelAction::Refresh => self.refresh_diff_snapshot(cx),
            ReviewPanelAction::Close => self.toggle_diff(window, cx),
            ReviewPanelAction::AddAnnotation(range) => {
                let opened = self.fixture_mut().review.handle_add_annotation(
                    &range,
                    window,
                    cx,
                    Self::handle_fixture_inline_card_action,
                );
                if opened {
                    self.layout.set_focused_pane(PaneId::Diff);
                }
                cx.notify();
            }
            ReviewPanelAction::InlineCard(card_action) => {
                self.handle_fixture_inline_card_action(card_action, window, cx);
            }
            ReviewPanelAction::OpenInEditor { .. }
            | ReviewPanelAction::ToggleScopeMenu
            | ReviewPanelAction::SelectScope(_)
            | ReviewPanelAction::ClearTurnFilter
            | ReviewPanelAction::DismissTargetBanner
            | ReviewPanelAction::SwitchTargetScope(_)
            | ReviewPanelAction::ViewTargetCurrentFile => {}
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl WorkbenchView {
    fn handle_fixture_inline_card_action(
        &mut self,
        action: InlineCardAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(&self.content, WorkbenchContent::Fixture(_)) {
            return;
        }
        match action {
            InlineCardAction::StartEdit(note_id) => {
                if self.fixture_mut().review.start_inline_edit(
                    &note_id,
                    window,
                    cx,
                    Self::handle_fixture_inline_card_action,
                ) {
                    self.layout.set_focused_pane(PaneId::Diff);
                }
            }
            InlineCardAction::Save(key) => {
                if self
                    .fixture_mut()
                    .review
                    .save_inline_editor(&key, window, cx)
                {
                    self.layout.set_focused_pane(PaneId::Diff);
                }
            }
            InlineCardAction::Cancel(key) => {
                if self
                    .fixture_mut()
                    .review
                    .cancel_inline_editor(&key, window, cx)
                {
                    self.layout.set_focused_pane(PaneId::Diff);
                }
            }
            InlineCardAction::Status(..)
            | InlineCardAction::View(..)
            | InlineCardAction::Changed(_) => {}
            InlineCardAction::Delete(note_id) => {
                self.fixture_mut().review.delete_inline_note(&note_id);
            }
        }
        cx.notify();
    }

    fn handle_conversation_action(
        &mut self,
        action: ConversationAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ConversationAction::OpenDiffPanel => self.open_diff_panel(window, cx),
            ConversationAction::ToggleTurnWork(turn_id) => self.toggle_turn_work(&turn_id, cx),
            ConversationAction::ToggleWorkStep { turn_id, step_id } => {
                self.toggle_work_step(&turn_id, &step_id, cx);
            }
            ConversationAction::ToggleTurnEdits(turn_id) => self.toggle_turn_edits(&turn_id, cx),
            ConversationAction::CopyTurnMarkdown { turn_id, markdown } => {
                cx.write_to_clipboard(ClipboardItem::new_string(markdown));
                self.fixture_mut().conversation.mark_turn_copied(turn_id);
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
        #[cfg(any(debug_assertions, test))]
        let mono_font = self.fonts.mono.clone();
        let fixture = self.fixture_mut();
        let Some(turn) = fixture
            .catalog
            .thread(&fixture.active_thread_id)
            .and_then(|thread| thread.turns.get(index))
            .cloned()
        else {
            return div().into_any_element();
        };
        let text_view =
            fixture
                .conversation
                .ensure_turn_view(&turn.id, &turn.response_markdown, cx);
        render_turn_row(
            index,
            &fixture.conversation,
            turn,
            text_view,
            palette,
            mono_font,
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
        let viewport_width = f32::from(_window.viewport_size().width);
        let diff_presentation = self.layout.diff_presentation(viewport_width);
        if !diff_presentation.is_overlay() {
            self.diff_return_focus = None;
            self.diff_is_overlay = false;
        } else if !self.diff_is_overlay {
            self.enter_diff_overlay(_window, cx);
        }
        #[cfg(any(debug_assertions, test))]
        let mono_font = self.fonts.mono.clone();

        if matches!(&self.content, WorkbenchContent::Live { .. }) {
            self.sync_decisions(_window, cx);
            self.sync_review(cx);
            self.daemon.sync_providers(cx);
            self.sync_editor(_window, cx);
            self.sync_quota_clock(cx);
            if self.batch_visible() || _window.has_active_dialog(cx) {
                self.quota_popover_open = false;
            }
        }
        let questions = self.has_questions();
        if let WorkbenchContent::Live { reader, editor, .. } = &mut self.content {
            reader.set_pending(editor.has_pending());
            let mut width = viewport_width;
            if sidebar_visible {
                width -= self.layout.sidebar_width_px();
            }
            // Only docked Diff subtracts from the reading column; Overlay drawers float above.
            width -= diff_presentation.docked_width_px();
            let status = self.daemon.status();
            let workspace = status
                .navigation
                .active_workspace
                .as_ref()
                .and_then(|id| status.catalog.as_ref()?.workspace(id))
                .map(|ws| (ws.id.clone(), ws.path.clone()));
            reader.set_workspace(workspace);
            let thread = status
                .navigation
                .active_thread()
                .and_then(|id| status.catalog.as_ref()?.thread(id));
            reader.sync(thread, &status.timeline, status.synced, width, cx);
            reader.prepare(
                status,
                self.settings.tab.is_none() && !questions,
                palette,
                cx,
            );
            reader.refresh_find(&status.timeline, Self::reader_mut, cx);
        }
        self.sync_workers(cx);
        self.sync_navigation(_window, cx);
        let view = cx.entity().downgrade();
        // GPUI remembers the first measured width. A constrained dock needs a fresh split
        // when its budget changes so it can grow back to the preferred width.
        let split_key = self.layout.split_layout_key_for(diff_presentation);
        let split = match diff_presentation {
            DiffPresentation::Docked {
                effective_width_px, ..
            } if effective_width_px < self.layout.diff_width_px() => {
                h_resizable((split_key, effective_width_px.to_bits() as usize))
            }
            _ => h_resizable(split_key),
        };
        let mut split = split.on_resize(move |state, _, cx| {
            let sizes: Vec<f32> = state
                .read(cx)
                .sizes()
                .iter()
                .map(|width| f32::from(*width))
                .collect();
            let _ = view.update(cx, |this, cx| {
                this.layout
                    .record_split_sizes_for(diff_presentation, &sizes);
                cx.notify();
            });
        });

        if sidebar_visible {
            split = split.child(
                resizable_panel()
                    .size(px(self.layout.sidebar_width_px()))
                    .fixed()
                    .size_range(px(MIN_SIDEBAR_WIDTH_PX)..px(MAX_SIDEBAR_WIDTH_PX))
                    .child(self.render_sidebar(palette, cx)),
            );
        }
        split = split.child(
            resizable_panel()
                .size_range(px(MIN_STAGE_WIDTH_PX)..px(4000.))
                .child(match &self.content {
                    WorkbenchContent::Live {
                        neutral_stage_focus,
                        ..
                    } => self.render_live_stage(neutral_stage_focus, palette, cx),
                    #[cfg(any(debug_assertions, test))]
                    WorkbenchContent::Fixture(f) => {
                        let chrome = StageChrome {
                            header: self.render_stage_header(palette, cx),
                            active_thread: f.catalog.thread(&f.active_thread_id),
                            composer_focused: self.layout.focused_pane() == PaneId::Composer,
                            min_width_px: MIN_STAGE_WIDTH_PX,
                        };
                        render_stage(
                            &f.conversation,
                            chrome,
                            palette,
                            Self::render_stage_turn_row,
                            Self::handle_conversation_action,
                            cx,
                        )
                        .into_any_element()
                    }
                }),
        );
        if let DiffPresentation::Docked {
            effective_width_px,
            max_budget_px,
        } = diff_presentation
        {
            #[cfg(any(debug_assertions, test))]
            let fixture_chrome = DiffPanelChrome::fixture();
            split = split.child(
                resizable_panel()
                    .size(px(effective_width_px))
                    .fixed()
                    .size_range(px(MIN_DIFF_WIDTH_PX)..px(max_budget_px))
                    .child(match &self.content {
                        WorkbenchContent::Live { .. } => {
                            self.render_live_diff(diff_presentation, palette, cx)
                        }
                        #[cfg(any(debug_assertions, test))]
                        WorkbenchContent::Fixture(f) => render_diff_panel(
                            &f.review,
                            &fixture_chrome,
                            None,
                            palette,
                            mono_font.clone(),
                            Self::handle_review_panel_action,
                            cx,
                        )
                        .into_any_element(),
                    }),
            );
        }

        let overlay_drawer = if let DiffPresentation::Overlay { width_px } = diff_presentation {
            #[cfg(any(debug_assertions, test))]
            let fixture_chrome = DiffPanelChrome {
                is_overlay: true,
                ..DiffPanelChrome::fixture()
            };
            let drawer_panel = match &self.content {
                WorkbenchContent::Live { .. } => {
                    self.render_live_diff(diff_presentation, palette, cx)
                }
                #[cfg(any(debug_assertions, test))]
                WorkbenchContent::Fixture(f) => render_diff_panel(
                    &f.review,
                    &fixture_chrome,
                    None,
                    palette,
                    mono_font,
                    Self::handle_review_panel_action,
                    cx,
                )
                .into_any_element(),
            };
            Some(
                div()
                    .id("diff-overlay-layer")
                    .occlude()
                    .test_support()
                    .absolute()
                    .inset_0()
                    .flex()
                    .child(
                        div()
                            .id("diff-overlay-scrim")
                            .test_support()
                            .flex_1()
                            .h_full()
                            .bg(palette.canvas.opacity(0.45))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.disarm_composer_stop();
                                    this.toggle_diff(window, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("diff-overlay-drawer")
                            .test_support()
                            .w(px(width_px))
                            .h_full()
                            .flex_shrink_0()
                            .shadow_lg()
                            .child(drawer_panel),
                    ),
            )
        } else {
            None
        };

        div()
            .id("harn-workbench-root")
            .track_focus(&self.root_focus)
            .on_action(cx.listener(|this, _: &bindings::FindInThread, window, cx| {
                this.open_find(window, cx);
            }))
            .on_action(cx.listener(|this, _: &bindings::OpenPalette, window, cx| {
                this.open_palette(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &bindings::NextAttention, window, cx| {
                    if !this.settings_open() {
                        this.next_attention(window, cx)
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &bindings::JumpBack, window, cx| {
                if !window.has_focused_input(cx) && this.can_navigate(window, cx) {
                    this.jump_back(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &bindings::NewThread, w, cx| this.new_thread(w, cx)))
            .on_action(
                cx.listener(|this, _: &bindings::OpenWorkspaceInEditor, window, cx| {
                    this.open_workspace_in_editor(window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &bindings::NewWorkspace, window, cx| {
                this.new_workspace(window, cx)
            }))
            .on_action(cx.listener(|_, _: &CloseWindow, window, _| {
                window.remove_window();
            }))
            .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                if !this.handle_escape(window, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &InputEnter, window, cx| {
                // Consume propagated Enter from Composer (`submit_on_enter`) and inline Diff note
                // editors (`Mod+Enter`) so macOS does not forward it back through
                // `NSTextInputContext` and test `dispatch_keystroke` does not inject `\n`.
                let focused_composer = match &this.content {
                    WorkbenchContent::Live { editor, .. } => {
                        editor.view.input.focus_handle(cx).is_focused(window)
                    }
                    #[cfg(any(debug_assertions, test))]
                    WorkbenchContent::Fixture(f) => f
                        .conversation
                        .composer()
                        .focus_handle(cx)
                        .is_focused(window),
                };
                let focused_inline_review =
                    this.review_state().has_focused_inline_editor(window, cx);
                if !focused_composer && !focused_inline_review {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                if crate::ui::composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_sidebar",
                        "ignored action during IME composition"
                    );
                    return;
                }
                if !this.settings_open() {
                    this.toggle_sidebar(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleDiff, window, cx| {
                if this.settings_open() || this.batch_visible() {
                    return;
                }
                if crate::ui::composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_diff",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_diff(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                if this.settings_open() || this.batch_visible() {
                    return;
                }
                if crate::ui::composing(window, cx) {
                    tracing::debug!(
                        action = "focus_composer",
                        "ignored action during IME composition"
                    );
                    return;
                }
                if !matches!(this.content, WorkbenchContent::Live { .. })
                    || this.daemon.status().navigation.active_workspace.is_some()
                {
                    this.focus_composer(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleTheme, window, cx| {
                if crate::ui::composing(window, cx) {
                    tracing::debug!(
                        action = "toggle_theme",
                        "ignored action during IME composition"
                    );
                    return;
                }
                this.toggle_theme(cx);
            }))
            .on_action(
                cx.listener(|this, _: &bindings::OpenSettings, w, cx| this.toggle_settings(w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &bindings::OpenGeneralSettings, w, cx| {
                    this.open_settings(settings::Tab::General, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &bindings::OpenDaemonSettings, w, cx| {
                    this.open_settings(settings::Tab::Daemon, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &bindings::AddProject, w, cx| this.open_add_project(w, cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let mods = key.modifiers;
                let primary = if cfg!(target_os = "macos") {
                    mods.platform && !mods.control
                } else {
                    mods.control && !mods.platform
                };
                if primary
                    && !mods.alt
                    && !mods.shift
                    && let Ok(index @ 1..=9) = key.key.parse::<usize>()
                    && this.can_navigate(window, cx)
                {
                    this.select_tab(index - 1, window, cx);
                    cx.stop_propagation();
                }
                if event.keystroke.key == "escape" && this.handle_escape(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if event.keystroke.key.eq_ignore_ascii_case("enter") {
                    let guard = match &mut this.content {
                        WorkbenchContent::Live { editor, .. } => &mut editor.view.guard,
                        #[cfg(any(debug_assertions, test))]
                        WorkbenchContent::Fixture(f) => f.conversation.input_guard_mut(),
                    };
                    guard.on_enter_key_up();
                }
            }))
            .relative()
            .size_full()
            .font_family(self.fonts.ui.clone())
            .bg(palette.canvas)
            .text_color(palette.fg)
            .child(split)
            .children(overlay_drawer)
            .children(self.quota_popover(f32::from(_window.viewport_size().height), palette, cx))
            .children(self.render_batch_dialog(palette, cx))
            .children(self.render_settings(viewport_width, palette, cx))
    }
}

#[cfg(any(debug_assertions, test))]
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

#[cfg(test)]
mod tests;
