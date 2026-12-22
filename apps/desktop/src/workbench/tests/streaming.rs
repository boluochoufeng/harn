//! Headless GPUI integration tests covering streaming Markdown equivalence, scroll follow/detach
//! invariants, WorkRail step expansion persistence, cross-paragraph copy, and 1,000-turn stress.

use gpui_kit::base::{Root, TextSelection, TextView, TextViewState};
use gpui_kit::component::input::{Copy as InputCopy, SelectAll};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EntityInputHandler as _, Focusable as _,
    IntoElement, Keystroke, Modifiers, MouseButton, ParentElement as _, Pixels, Render,
    ScrollDelta, ScrollEvent, Size, Styled as _, TestAppContext, VisualTestContext, Window, div,
    point, px, size,
};

use super::super::bindings::configure_app_bindings;
use super::super::{ReplayDriver, WorkbenchView};
use crate::fixtures::{ReplayEvent, ReplayScenario, StreamingReplayScript};
use crate::ui::{HarnAppearance, apply_harn_theme};

#[cfg(target_os = "macos")]
const PRIMARY_C: &str = "cmd-c";
#[cfg(not(target_os = "macos"))]
const PRIMARY_C: &str = "ctrl-c";

fn init_desktop_app(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_harn_theme(HarnAppearance::Dark, cx);
        configure_app_bindings(cx);
    });
}

fn open_workbench_scenario(
    scenario: ReplayScenario,
    window_size: Size<Pixels>,
    cx: &mut TestAppContext,
) -> (Entity<WorkbenchView>, VisualTestContext) {
    init_desktop_app(cx);
    let mut content = None;
    let window = cx.open_window(window_size, |window, cx| {
        let view = cx
            .new(|cx| WorkbenchView::new_with_scenario(scenario, ReplayDriver::Manual, window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = content.expect("window builder should create WorkbenchView");
    let mut visual_cx = VisualTestContext::from_window(window.into(), cx);
    visual_cx.update(|window, _| {
        window.activate_window();
    });
    draw_frame(&mut visual_cx);
    (view, visual_cx)
}

fn draw_frame(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
}

fn drag_across(
    cx: &mut VisualTestContext,
    start: gpui_kit::Point<Pixels>,
    end: gpui_kit::Point<Pixels>,
) {
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    draw_frame(cx);
}

fn wheel_scroll(cx: &mut VisualTestContext, position: gpui_kit::Point<Pixels>, delta_y: Pixels) {
    cx.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), delta_y)),
        ..Default::default()
    });
    draw_frame(cx);
}

struct OneShotMarkdownHarness {
    state: Entity<TextViewState>,
}

impl Render for OneShotMarkdownHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().p(px(24.)).child(
            div()
                .w(px(760.))
                .text_size(px(14.))
                .line_height(px(23.))
                .child(TextView::new(&self.state).selectable(true)),
        )
    }
}

fn select_all_and_copy(cx: &mut VisualTestContext, focus_target: &Entity<TextViewState>) -> String {
    cx.update(|window, cx| {
        let handle = focus_target.read(cx).focus_handle().clone();
        window.focus(&handle, cx);
        window.dispatch_action(Box::new(SelectAll), cx);
    });
    draw_frame(cx);
    dispatch_copy_action(cx)
}

fn dispatch_copy_action(cx: &mut VisualTestContext) -> String {
    cx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        window.dispatch_action(Box::new(InputCopy), cx);
    });
    // `window.dispatch_action` defers delivery until the next turn of the executor.
    draw_frame(cx);
    cx.update(|_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    })
}

#[gpui_kit::test]
fn streaming_replay_matches_one_shot_render_and_cross_paragraph_copy(cx: &mut TestAppContext) {
    let script = StreamingReplayScript::standard();
    let full_markdown = script.expected_full_markdown();
    let window_size = size(px(1280.), px(1400.));

    let (view, mut streamed_cx) =
        open_workbench_scenario(ReplayScenario::Stress { history_turns: 0 }, window_size, cx);

    let mut saw_unclosed_fence_render = false;
    let mut prefix = String::new();
    for event in script.events() {
        if let ReplayEvent::AppendMarkdown(chunk) = event {
            prefix.push_str(chunk);
        }
        streamed_cx.update(|_, cx| {
            view.update(cx, |wb, cx| wb.apply_replay_event(event, cx));
        });
        draw_frame(&mut streamed_cx);

        if prefix.matches("```").count() % 2 == 1 {
            let rendered = streamed_cx.update(|_, cx| {
                let tv = view
                    .read(cx)
                    .turn_view_for("replay-turn-stream")
                    .expect("streaming turn view should exist");
                let state = tv.read(cx);
                assert!(
                    !state.is_parsing(),
                    "streamed chunk should settle after parked draw"
                );
                state.rendered_text().as_str().to_owned()
            });
            assert!(
                !rendered.is_empty(),
                "unclosed code fence intermediate state should stay readable"
            );
            saw_unclosed_fence_render = true;
        }
    }
    assert!(saw_unclosed_fence_render);

    let streamed_tv = streamed_cx.update(|_, cx| {
        view.read(cx)
            .turn_view_for("replay-turn-stream")
            .expect("completed replay turn view should exist")
    });
    let streamed_rendered =
        streamed_cx.update(|_, cx| streamed_tv.read(cx).rendered_text().as_str().to_owned());
    let streamed_select_all = select_all_and_copy(&mut streamed_cx, &streamed_tv);
    let streamed_bounds = streamed_cx.update(|_, cx| streamed_tv.read(cx).bounds());
    assert!(
        f32::from(streamed_bounds.size.height) > 200.0,
        "expected full streamed turn bounds, got {streamed_bounds:?}"
    );
    drag_across(
        &mut streamed_cx,
        point(
            streamed_bounds.origin.x + px(4.),
            streamed_bounds.origin.y + px(8.),
        ),
        point(
            streamed_bounds.right() - px(4.),
            streamed_bounds.bottom() - px(6.),
        ),
    );
    let streamed_drag_copy = dispatch_copy_action(&mut streamed_cx);

    // Compare against a one-shot render of the exact full Markdown source.
    let mut oneshot_entity = None;
    let oneshot_window = cx.open_window(window_size, |window, cx| {
        let state = cx.new(|cx| TextViewState::markdown(&full_markdown, cx));
        oneshot_entity = Some(state.clone());
        let harness = cx.new(|_| OneShotMarkdownHarness { state });
        Root::new(harness, window, cx)
    });
    let oneshot_tv = oneshot_entity.expect("one-shot TextViewState should be created");
    let mut oneshot_cx = VisualTestContext::from_window(oneshot_window.into(), cx);
    oneshot_cx.update(|window, _| {
        window.activate_window();
    });
    draw_frame(&mut oneshot_cx);

    let oneshot_rendered =
        oneshot_cx.update(|_, cx| oneshot_tv.read(cx).rendered_text().as_str().to_owned());
    let oneshot_select_all = select_all_and_copy(&mut oneshot_cx, &oneshot_tv);
    let oneshot_bounds = oneshot_cx.update(|_, cx| oneshot_tv.read(cx).bounds());
    drag_across(
        &mut oneshot_cx,
        point(
            oneshot_bounds.origin.x + px(4.),
            oneshot_bounds.origin.y + px(8.),
        ),
        point(
            oneshot_bounds.right() - px(4.),
            oneshot_bounds.bottom() - px(6.),
        ),
    );
    let oneshot_drag_copy = dispatch_copy_action(&mut oneshot_cx);

    assert_eq!(streamed_rendered, oneshot_rendered);
    assert_eq!(streamed_select_all, oneshot_select_all);
    assert_eq!(streamed_drag_copy, oneshot_drag_copy);
    assert!(streamed_drag_copy.contains("流式阅读舞台已切换为"));
    assert!(streamed_drag_copy.contains("跟随底部"));
    assert!(streamed_drag_copy.contains("pub fn should_follow_tail"));
    assert!(streamed_drag_copy.contains("HARN_DESKTOP_SCENARIO=replay"));
}

#[gpui_kit::test]
fn follow_tail_detaches_on_upward_scroll_holds_anchor_and_resumes(cx: &mut TestAppContext) {
    let (view, mut visual_cx) = open_workbench_scenario(
        ReplayScenario::Stress { history_turns: 12 },
        size(px(1280.), px(720.)),
        cx,
    );

    visual_cx.update(|_, cx| {
        let scroller = view.read(cx).stage_scroller().read(cx);
        assert!(scroller.is_following_tail());
        assert!(!scroller.is_scrolled_up());
    });

    // Wheel upward over the center reading stage.
    wheel_scroll(&mut visual_cx, point(px(560.), px(320.)), px(220.));

    let anchor = visual_cx.update(|_, cx| {
        let scroller = view.read(cx).stage_scroller().read(cx);
        assert!(
            !scroller.is_following_tail(),
            "upward wheel scroll must immediately detach tail following"
        );
        assert!(scroller.is_scrolled_up());
        scroller.logical_scroll_top()
    });

    // Apply streaming turn start and many incremental chunks while scrolled up.
    for _ in 0..20 {
        let more = visual_cx.update(|_, cx| view.update(cx, |wb, cx| wb.step_replay(cx)));
        assert!(more, "expected replay to still have events remaining");
        draw_frame(&mut visual_cx);
    }

    visual_cx.update(|_, cx| {
        let scroller = view.read(cx).stage_scroller().read(cx);
        assert!(!scroller.is_following_tail());
        assert!(scroller.is_scrolled_up());
        assert_eq!(
            scroller.logical_scroll_top(),
            anchor,
            "streaming updates below the viewport must preserve the reader's scroll anchor"
        );
    });

    // Resume following tail (same action performed by the Jump to latest button).
    visual_cx.update(|_, cx| {
        let scroller = view.read(cx).stage_scroller().clone();
        scroller.update(cx, |state, cx| state.scroll_to_end(cx));
    });
    draw_frame(&mut visual_cx);

    while visual_cx.update(|_, cx| view.update(cx, |wb, cx| wb.step_replay(cx))) {
        draw_frame(&mut visual_cx);
    }
    draw_frame(&mut visual_cx);

    visual_cx.update(|_, cx| {
        let scroller = view.read(cx).stage_scroller().read(cx);
        assert!(scroller.is_following_tail());
        assert!(!scroller.is_scrolled_up());
    });
}

#[gpui_kit::test]
fn work_rail_and_tool_step_expansion_survives_streaming_updates(cx: &mut TestAppContext) {
    let script = StreamingReplayScript::standard();
    let (view, mut visual_cx) = open_workbench_scenario(
        ReplayScenario::Stress { history_turns: 8 },
        size(px(1280.), px(760.)),
        cx,
    );

    // Advance until the running Shell step has received its first output chunk.
    let mut saw_first_output = false;
    for _ in 0..15 {
        let _ = visual_cx.update(|_, cx| view.update(cx, |wb, cx| wb.step_replay(cx)));
        draw_frame(&mut visual_cx);
        let has_output = visual_cx.update(|_, cx| {
            view.read(cx)
                .fixture()
                .catalog
                .thread("th-window")
                .and_then(|thread| thread.turns.iter().find(|t| t.id == "replay-turn-stream"))
                .and_then(|turn| turn.work_steps.iter().find(|s| s.id == "replay-step-shell"))
                .and_then(|step| step.output.as_ref())
                .is_some()
        });
        if has_output {
            saw_first_output = true;
            break;
        }
    }
    assert!(saw_first_output);

    visual_cx.update(|_, cx| {
        view.update(cx, |wb, cx| {
            wb.toggle_turn_work("replay-turn-stream", cx);
            wb.toggle_work_step("replay-turn-stream", "replay-step-shell", cx);
        });
    });
    draw_frame(&mut visual_cx);

    // Finish the remaining replay events; expanded states must persist.
    while visual_cx.update(|_, cx| view.update(cx, |wb, cx| wb.step_replay(cx))) {
        draw_frame(&mut visual_cx);
    }
    draw_frame(&mut visual_cx);

    visual_cx.update(|_, cx| {
        let wb = view.read(cx);
        assert!(
            wb.fixture()
                .conversation
                .is_work_expanded("replay-turn-stream")
        );
        assert!(
            wb.fixture()
                .conversation
                .is_work_step_expanded("replay-turn-stream", "replay-step-shell")
        );
        let output = wb
            .fixture()
            .catalog
            .thread("th-window")
            .and_then(|thread| thread.turns.iter().find(|t| t.id == "replay-turn-stream"))
            .and_then(|turn| turn.work_steps.iter().find(|s| s.id == "replay-step-shell"))
            .and_then(|step| step.output.as_deref())
            .expect("shell step output should remain populated");
        assert_eq!(output, script.expected_tool_output("replay-step-shell"));
    });

    // Expanding an earlier historical turn's WorkRail while scrolled up preserves scroll top.
    visual_cx.update(|_, cx| {
        let scroller = view.read(cx).stage_scroller().clone();
        scroller.update(cx, |state, cx| {
            assert!(state.scroll_to_item(2, cx));
        });
    });
    draw_frame(&mut visual_cx);
    let anchor =
        visual_cx.update(|_, cx| view.read(cx).stage_scroller().read(cx).logical_scroll_top());
    visual_cx.update(|_, cx| {
        view.update(cx, |wb, cx| {
            wb.toggle_turn_work("hist-turn-0003", cx);
        });
    });
    draw_frame(&mut visual_cx);
    visual_cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).stage_scroller().read(cx).logical_scroll_top(),
            anchor
        );
    });
}

#[gpui_kit::test]
fn active_selection_persists_during_tail_streaming_and_copies_via_cmd_c_and_menu_copy(
    cx: &mut TestAppContext,
) {
    let script = StreamingReplayScript::standard();
    let (view, mut visual_cx) = open_workbench_scenario(
        ReplayScenario::Stress { history_turns: 0 },
        size(px(1280.), px(1000.)),
        cx,
    );

    // Feed through the first Chinese paragraph so it is fully rendered and selectable.
    let mut event_iter = script.events().iter();
    for event in event_iter.by_ref() {
        visual_cx.update(|_, cx| {
            view.update(cx, |wb, cx| wb.apply_replay_event(event, cx));
        });
        if matches!(event, ReplayEvent::AppendMarkdown(chunk) if chunk.contains("\n\n")) {
            break;
        }
    }
    draw_frame(&mut visual_cx);

    let tv_bounds = visual_cx.update(|_, cx| {
        view.read(cx)
            .turn_view_for("replay-turn-stream")
            .expect("turn view exists")
            .read(cx)
            .bounds()
    });
    drag_across(
        &mut visual_cx,
        point(tv_bounds.origin.x + px(4.), tv_bounds.origin.y + px(8.)),
        point(tv_bounds.right() - px(4.), tv_bounds.origin.y + px(28.)),
    );
    let selected_before = visual_cx.update(TextSelection::selected_text);
    assert!(
        selected_before.contains("流式阅读舞台"),
        "expected Chinese paragraph selection, got {selected_before:?}"
    );

    // Stream 8 more chunks at the tail while keeping the earlier selection active.
    for event in event_iter.take(8) {
        visual_cx.update(|_, cx| {
            view.update(cx, |wb, cx| wb.apply_replay_event(event, cx));
        });
        draw_frame(&mut visual_cx);
    }

    let selected_after = visual_cx.update(TextSelection::selected_text);
    assert_eq!(selected_after, selected_before);

    // Edit menu path (`input::Copy`) flows through composer (empty selection -> propagate) to
    // GPUI Base `Root::on_action_copy`.
    let menu_copied = dispatch_copy_action(&mut visual_cx);
    assert_eq!(menu_copied, selected_before.trim());

    // Keyboard shortcut path (`Cmd+C` / `Ctrl+C`).
    let keystroke = Keystroke::parse(PRIMARY_C).expect("valid copy keystroke");
    visual_cx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
        let _ = window.dispatch_keystroke(keystroke, cx);
    });
    draw_frame(&mut visual_cx);
    let shortcut_copied = visual_cx.update(|_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    });
    assert_eq!(shortcut_copied, selected_before.trim());
}

#[gpui_kit::test]
fn stress_1000_turns_lazy_views_scroll_and_composer_focus_stability(cx: &mut TestAppContext) {
    let (view, mut visual_cx) = open_workbench_scenario(
        ReplayScenario::Stress {
            history_turns: 1_000,
        },
        size(px(1280.), px(820.)),
        cx,
    );

    let initial_materialized =
        visual_cx.update(|_, cx| view.read(cx).materialized_turn_view_count());
    assert!(
        initial_materialized > 0 && initial_materialized < 50,
        "expected lazy TextViewState materialization for 1,000 turns, got {initial_materialized}"
    );

    // Type draft text in composer while scrolling through history and stepping streaming replay.
    visual_cx.update(|window, cx| {
        let composer = view.read(cx).fixture().conversation.composer().clone();
        composer.update(cx, |state, cx| {
            state.replace_text_in_range(None, "验证 1000 Turn 流式并发输入稳定性", window, cx);
        });
    });
    draw_frame(&mut visual_cx);

    wheel_scroll(&mut visual_cx, point(px(560.), px(320.)), px(360.));
    visual_cx.update(|_, cx| {
        let scroller = view.read(cx).stage_scroller().clone();
        scroller.update(cx, |state, cx| {
            assert!(state.scroll_to_item(500, cx));
        });
    });
    draw_frame(&mut visual_cx);

    for _ in 0..15 {
        let _ = visual_cx.update(|_, cx| view.update(cx, |wb, cx| wb.step_replay(cx)));
        draw_frame(&mut visual_cx);
    }

    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(
            wb.fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window),
            "background streaming and scrolling must not steal composer focus"
        );
        assert_eq!(
            wb.fixture()
                .conversation
                .composer()
                .read(cx)
                .value()
                .as_ref(),
            "验证 1000 Turn 流式并发输入稳定性"
        );
        let materialized = wb.materialized_turn_view_count();
        assert!(
            materialized < 100,
            "lazy cache should remain bounded to visited viewports, got {materialized}"
        );
    });
}
