//! Root GPUI workbench coordinator owning view state, focus transitions, and three-pane splits.

mod bindings;
mod chrome;
mod composer;
mod diff;
#[cfg(test)]
mod ime_tests;
mod sidebar;
mod stage;
mod turn;

use std::collections::HashSet;

use gpui_kit::base::TextViewState;
use gpui_kit::component::input::{Enter as InputEnter, InputEvent, TextareaState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyDownEvent, KeyUpEvent, ParentElement as _, Render, Styled as _, Subscription,
    Window, div, px,
};

pub(crate) use bindings::configure_app_bindings;
use bindings::{CloseWindow, FocusComposer, ToggleDiff, ToggleSidebar, ToggleTheme};

use crate::composer_input::{
    ComposerInputGuard, CompositionShortcutAction, CompositionState, ShortcutModifiers,
    ShortcutPlatform, SubmitDecision, SubmitTrigger, classify_shortcut_during_composition,
};

use crate::layout::{
    MAX_DIFF_WIDTH_PX, MAX_SIDEBAR_WIDTH_PX, MIN_DIFF_WIDTH_PX, MIN_SIDEBAR_WIDTH_PX,
    MIN_STAGE_WIDTH_PX, PaneId, WorkbenchLayout,
};
use crate::sample::{SampleCatalog, SampleTurn};
use crate::theme::{HarnAppearance, HarnFonts, HarnPalette, apply_harn_theme};

/// Top-level native workbench view mounted inside GPUI Kit's `Root`.
pub(crate) struct WorkbenchView {
    appearance: HarnAppearance,
    fonts: HarnFonts,
    layout: WorkbenchLayout,
    catalog: SampleCatalog,
    active_workspace_id: String,
    active_thread_id: String,
    project_collapsed: bool,
    expanded_work_turns: HashSet<String>,
    collapsed_edits_turns: HashSet<String>,
    collapsed_diff_files: HashSet<String>,
    selected_diff_row: Option<(String, usize)>,
    copied_turn_id: Option<String>,
    input_guard: ComposerInputGuard,
    turn_views: Vec<(String, Entity<TextViewState>)>,
    composer: Entity<TextareaState>,
    root_focus: FocusHandle,
    sidebar_focus: FocusHandle,
    stage_focus: FocusHandle,
    diff_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl WorkbenchView {
    /// Creates a new local-fixture workbench view and places initial keyboard focus in the
    /// bottom composer.
    #[must_use]
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let catalog = SampleCatalog::d0_baseline();
        let active_workspace_id = "ws-gpui-d0".to_owned();
        let active_thread_id = "th-window".to_owned();

        let root_focus = cx.focus_handle();
        let sidebar_focus = cx.focus_handle();
        let stage_focus = cx.focus_handle();
        let diff_focus = cx.focus_handle();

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

        let subscriptions = vec![
            ime_interceptor,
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
            cx.on_focus(&stage_focus, window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Stage);
                cx.notify();
            }),
            cx.on_focus(&diff_focus, window, |this, _, cx| {
                this.layout.set_focused_pane(PaneId::Diff);
                cx.notify();
            }),
        ];

        let turn_views = build_turn_views(&catalog, &active_thread_id, cx);

        let mut view = Self {
            appearance: HarnAppearance::Dark,
            fonts: HarnFonts::global(cx),
            layout: WorkbenchLayout::new(),
            catalog,
            active_workspace_id,
            active_thread_id,
            project_collapsed: false,
            expanded_work_turns: HashSet::new(),
            collapsed_edits_turns: HashSet::new(),
            collapsed_diff_files: HashSet::new(),
            selected_diff_row: None,
            copied_turn_id: None,
            input_guard: ComposerInputGuard::new(),
            turn_views,
            composer,
            root_focus,
            sidebar_focus,
            stage_focus,
            diff_focus,
            _subscriptions: subscriptions,
        };
        view.focus_composer(window, cx);
        view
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
        window.focus(&self.diff_focus, cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let return_target = self.layout.toggle_sidebar();
        if return_target == Some(PaneId::Composer) {
            self.focus_composer(window, cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let return_target = self.layout.toggle_diff();
        if return_target == Some(PaneId::Composer) {
            self.focus_composer(window, cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.appearance = self.appearance.toggled();
        apply_harn_theme(self.appearance, cx);
        cx.notify();
    }

    fn toggle_turn_work(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_work_turns.remove(turn_id) {
            self.expanded_work_turns.insert(turn_id.to_owned());
        }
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

    fn select_workspace(
        &mut self,
        workspace_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_workspace_id == workspace_id {
            return;
        }
        self.active_workspace_id = workspace_id.to_owned();
        if let Some(first_thread) = self.catalog.threads_for_workspace(workspace_id).first() {
            self.active_thread_id = first_thread.id.clone();
            self.turn_views = build_turn_views(&self.catalog, &self.active_thread_id, cx);
        }
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    fn select_thread(&mut self, thread_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_thread_id == thread_id {
            return;
        }
        self.active_thread_id = thread_id.to_owned();
        self.turn_views = build_turn_views(&self.catalog, &self.active_thread_id, cx);
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    pub(super) fn handle_composer_submit(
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
                prompt: trimmed.to_owned(),
                work_summary: None,
                work_steps: Vec::new(),
                response_markdown: response_markdown.clone(),
                edited_files: Vec::new(),
                usage_label: None,
            });
        }
        let view_state = cx.new(|cx| TextViewState::markdown(&response_markdown, cx));
        self.turn_views.push((turn_id, view_state));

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
                .child(self.render_stage(palette, cx)),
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
                this.focus_composer(window, cx);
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
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && !this.composer_composition_state(cx).is_composing()
                    && this.layout.escape_returns_to_composer()
                {
                    this.focus_composer(window, cx);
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

fn build_turn_views(
    catalog: &SampleCatalog,
    thread_id: &str,
    cx: &mut Context<WorkbenchView>,
) -> Vec<(String, Entity<TextViewState>)> {
    catalog
        .thread(thread_id)
        .map(|thread| {
            thread
                .turns
                .iter()
                .map(|turn| {
                    let state = cx.new(|cx| TextViewState::markdown(&turn.response_markdown, cx));
                    (turn.id.clone(), state)
                })
                .collect()
        })
        .unwrap_or_default()
}
