//! Root GPUI workbench coordinator owning view state, focus transitions, and three-pane splits.

mod bindings;
mod chrome;
mod composer;
mod diff;
mod sidebar;
mod stage;
mod turn;

use std::collections::HashSet;

use gpui_kit::base::TextViewState;
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Styled as _, Subscription, Window, div,
    px,
};

pub(crate) use bindings::configure_app_bindings;
use bindings::{CloseWindow, FocusComposer, ToggleDiff, ToggleSidebar, ToggleTheme};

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
    sent_count: usize,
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

        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("Ask Codex in feat/gpui-d0...")
                .submit_on_enter(true)
        });

        let subscriptions = vec![
            cx.subscribe_in(
                &composer,
                window,
                |this, state, event: &InputEvent, window, cx| match event {
                    InputEvent::Focus => {
                        this.layout.set_focused_pane(PaneId::Composer);
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: _,
                        shift,
                    } => {
                        if *shift {
                            return;
                        }
                        let draft = state.read(cx).value().to_string();
                        this.submit_local_draft(draft, window, cx);
                    }
                    InputEvent::Change => {
                        cx.notify();
                    }
                    InputEvent::Blur => {}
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
            sent_count: 0,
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

    fn select_workspace(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        if self.active_workspace_id == workspace_id {
            return;
        }
        self.active_workspace_id = workspace_id.to_owned();
        if let Some(first_thread) = self.catalog.threads_for_workspace(workspace_id).first() {
            self.active_thread_id = first_thread.id.clone();
            self.turn_views = build_turn_views(&self.catalog, &self.active_thread_id, cx);
        }
        cx.notify();
    }

    fn select_thread(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        if self.active_thread_id == thread_id {
            return;
        }
        self.active_thread_id = thread_id.to_owned();
        self.turn_views = build_turn_views(&self.catalog, &self.active_thread_id, cx);
        cx.notify();
    }

    fn submit_local_draft(&mut self, draft: String, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return;
        }
        self.sent_count += 1;
        let turn_id = format!("local-turn-{}", self.sent_count);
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
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDiff, window, cx| {
                this.toggle_diff(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                this.focus_composer(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTheme, _, cx| {
                this.toggle_theme(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && this.layout.escape_returns_to_composer() {
                    this.focus_composer(window, cx);
                }
            }))
            .size_full()
            .font_family(self.fonts.ui.clone())
            .bg(palette.canvas)
            .text_color(palette.fg)
            .child(split)
    }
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
