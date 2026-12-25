//! Exercises fixture workbench interactions, IME composition, editing and selection.

use gpui_kit::base::Root;
use gpui_kit::component::input::{Backspace, Copy, Cut, Delete, Paste, Redo, SelectAll, Undo};
use gpui_kit::{
    AppContext as _, Bounds, ClipboardItem, Entity, EntityInputHandler as _, Focusable as _,
    KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, PlatformInput, Point, Size, TestAppContext, VisualTestContext, Window, px, size,
};

use super::super::WorkbenchView;
use super::super::bindings::configure_app_bindings;
use super::super::layout::PanelVisibility;
use crate::conversation::SubmitTrigger;
use crate::ui::{HarnAppearance, apply_harn_theme};

#[cfg(target_os = "macos")]
const PRIMARY_ENTER: &str = "cmd-enter";
#[cfg(not(target_os = "macos"))]
const PRIMARY_ENTER: &str = "ctrl-enter";

#[cfg(target_os = "macos")]
const PRIMARY_B: &str = "cmd-b";
#[cfg(not(target_os = "macos"))]
const PRIMARY_B: &str = "ctrl-b";

#[cfg(target_os = "macos")]
const PRIMARY_L: &str = "cmd-l";
#[cfg(not(target_os = "macos"))]
const PRIMARY_L: &str = "ctrl-l";

#[cfg(target_os = "macos")]
const PRIMARY_SHIFT_D: &str = "cmd-shift-d";
#[cfg(not(target_os = "macos"))]
const PRIMARY_SHIFT_D: &str = "ctrl-shift-d";

#[cfg(target_os = "macos")]
const PRIMARY_SHIFT_T: &str = "cmd-shift-t";
#[cfg(not(target_os = "macos"))]
const PRIMARY_SHIFT_T: &str = "ctrl-shift-t";

#[cfg(target_os = "macos")]
const PRIMARY_COMMA: &str = "cmd-,";
#[cfg(not(target_os = "macos"))]
const PRIMARY_COMMA: &str = "ctrl-,";

#[cfg(target_os = "macos")]
const PRIMARY_Z: &str = "cmd-z";
#[cfg(not(target_os = "macos"))]
const PRIMARY_Z: &str = "ctrl-z";

#[cfg(target_os = "macos")]
const PRIMARY_SHIFT_Z: &str = "cmd-shift-z";
#[cfg(not(target_os = "macos"))]
const PRIMARY_SHIFT_Z: &str = "ctrl-shift-z";

#[cfg(target_os = "macos")]
const PRIMARY_V: &str = "cmd-v";
#[cfg(not(target_os = "macos"))]
const PRIMARY_V: &str = "ctrl-v";

#[cfg(target_os = "macos")]
const PRIMARY_X: &str = "cmd-x";
#[cfg(not(target_os = "macos"))]
const PRIMARY_X: &str = "ctrl-x";

#[cfg(target_os = "macos")]
const PRIMARY_A: &str = "cmd-a";
#[cfg(not(target_os = "macos"))]
const PRIMARY_A: &str = "ctrl-a";

#[cfg(target_os = "macos")]
const PRIMARY_C: &str = "cmd-c";
#[cfg(not(target_os = "macos"))]
const PRIMARY_C: &str = "ctrl-c";

/// Reproducible mixed CJK, ASCII, full-width punctuation, skin-tone, flag, ZWJ, and combining-mark
/// fixture.
const MIXED_CJK_EMOJI_SAMPLE: &str = "你好 Rust，测试 mixed 文本 🚀👍🏽🇨🇳👨‍👩‍👧‍👦 👩‍💻 e\u{0301}！";

/// Builds a deterministic 60-line (> 4 KiB) CRLF paste payload with CJK prose, ASCII prose, a Rust
/// snippet, emoji, and a single line exceeding 160 characters.
fn build_long_paste_crlf() -> String {
    let mut lines = Vec::with_capacity(60);
    lines.push(
        "第一行：用于验证长文本 CRLF 粘贴在 GPUI TextareaState 里的自动换行、限高滚动与单步撤销行为 🚀。"
            .to_owned(),
    );
    lines.push(format!(
        "超长单行对照：{}",
        "long-segment-with-中文-and-emoji-👩‍💻-".repeat(8)
    ));
    lines.push("```rust".to_owned());
    lines.push("pub fn verify_long_paste_lines(count: usize) -> bool { count >= 60 }".to_owned());
    lines.push("```".to_owned());
    for idx in 6..=60 {
        lines.push(format!(
            "Line {idx:02}: 中文段落与 ASCII 混排验收样本，包含重复字段用以保证总字节数超过 4 KiB —— ok-{idx:02}."
        ));
    }
    let payload = lines.join("\r\n");
    assert_eq!(lines.len(), 60);
    assert!(
        payload.len() > 4096,
        "expected long paste > 4 KiB, got {} bytes",
        payload.len()
    );
    payload
}

fn open_workbench(cx: &mut TestAppContext) -> (Entity<WorkbenchView>, VisualTestContext) {
    open_workbench_with_size(cx, size(px(1280.), px(800.)))
}

fn open_workbench_with_size(
    cx: &mut TestAppContext,
    window_size: Size<Pixels>,
) -> (Entity<WorkbenchView>, VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_harn_theme(HarnAppearance::Dark, cx);
        configure_app_bindings(cx);
    });

    let mut content = None;
    let window = cx.open_window(window_size, |window, cx| {
        let view = cx.new(|cx| WorkbenchView::new(window, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = content.expect("window builder should create WorkbenchView");
    let mut visual_cx = VisualTestContext::from_window(window.into(), cx);
    visual_cx.update(|window, _| {
        window.activate_window();
    });
    draw_frame(&mut visual_cx);

    visual_cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(
            wb.fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window),
            "initial focus should sit in composer"
        );
        assert!(!wb.has_daemon_event_task());
        assert!(wb.daemon_stopped_watcher().is_none());
        assert_eq!(wb.fixture().conversation.input_guard().sent_count(), 0);
    });

    (view, visual_cx)
}

fn draw_frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
}

fn dispatch_key(cx: &mut VisualTestContext, spec: &'static str) {
    let keystroke = Keystroke::parse(spec).expect("valid keystroke spec");
    cx.update(|window, cx| {
        let _ = window.dispatch_keystroke(keystroke, cx);
    });
    draw_frame(cx);
}

fn dispatch_enter_key_up(cx: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").expect("valid enter keystroke");
    cx.update(|window, cx| {
        let _ = window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    });
    draw_frame(cx);
}

fn dispatch_action<A: gpui_kit::Action>(cx: &mut VisualTestContext, action: A) {
    cx.dispatch_action(action);
    draw_frame(cx);
}

fn active_turn_count(view: &Entity<WorkbenchView>, cx: &mut VisualTestContext) -> usize {
    view.read_with(cx, |wb, _| {
        wb.fixture()
            .catalog
            .thread(&wb.fixture().active_thread_id)
            .expect("active thread should exist")
            .turns
            .len()
    })
}

fn last_turn_prompt(view: &Entity<WorkbenchView>, cx: &mut VisualTestContext) -> String {
    view.read_with(cx, |wb, _| {
        wb.fixture()
            .catalog
            .thread(&wb.fixture().active_thread_id)
            .expect("active thread should exist")
            .turns
            .last()
            .expect("expected at least one turn")
            .prompt
            .clone()
    })
}

fn update_composer(
    view: &Entity<WorkbenchView>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(
        &mut gpui_kit::component::input::TextareaState,
        &mut Window,
        &mut gpui_kit::Context<gpui_kit::component::input::TextareaState>,
    ),
) {
    cx.update(|window, cx| {
        let composer = view.read(cx).fixture().conversation.composer().clone();
        composer.update(cx, |state, cx| f(state, window, cx));
    });
}

fn composer_placeholder(view: &Entity<WorkbenchView>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |wb, cx| {
        wb.fixture()
            .conversation
            .composer()
            .read(cx)
            .presentation()
            .placeholder()
            .to_string()
    })
}

fn set_marked(
    view: &Entity<WorkbenchView>,
    text: &str,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    let composer = view.read(cx).fixture().conversation.composer().clone();
    composer.update(cx, |state, cx| {
        state.replace_and_mark_text_in_range(None, text, None, window, cx);
    });
}

fn commit_text(
    view: &Entity<WorkbenchView>,
    text: &str,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    let composer = view.read(cx).fixture().conversation.composer().clone();
    composer.update(cx, |state, cx| {
        state.replace_text_in_range(None, text, window, cx);
    });
}

#[gpui_kit::test]
fn ime_composition_blocks_enter_shortcuts_and_commits_cleanly(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    let initial_turns = active_turn_count(&view, &mut cx);

    cx.update(|window, cx| {
        set_marked(&view, "nihao", window, cx);
        let wb = view.read(cx);
        let composer = wb.fixture().conversation.composer().read(cx);
        assert!(composer.is_composing());
        assert_eq!(composer.value().as_ref(), "nihao");
    });
    draw_frame(&mut cx);

    // Every Enter variant, workbench toggle, Undo, and button click must be blocked while composing.
    for spec in [
        "enter",
        PRIMARY_ENTER,
        "shift-enter",
        PRIMARY_B,
        PRIMARY_SHIFT_D,
        PRIMARY_Z,
    ] {
        dispatch_key(&mut cx, spec);
    }
    cx.update(|window, cx| {
        view.update(cx, |wb, cx| {
            let revision = wb.fixture().conversation.input_guard().revision();
            wb.handle_composer_submit(SubmitTrigger::SendButton(revision), window, cx);
        });
    });
    draw_frame(&mut cx);

    cx.update(|_, cx| {
        let wb = view.read(cx);
        let composer = wb.fixture().conversation.composer().read(cx);
        assert_eq!(wb.fixture().conversation.input_guard().sent_count(), 0);
        assert_eq!(wb.layout.sidebar(), PanelVisibility::Visible);
        assert_eq!(wb.layout.diff(), PanelVisibility::Visible);
        assert!(composer.is_composing());
        assert_eq!(composer.value().as_ref(), "nihao");
    });

    // Committing the IME candidate clears composition and MUST NOT submit.
    cx.update(|window, cx| {
        commit_text(&view, "你好", window, cx);
        let wb = view.read(cx);
        let composer = wb.fixture().conversation.composer().read(cx);
        assert!(!composer.is_composing());
        assert_eq!(composer.value().as_ref(), "你好");
        assert_eq!(wb.fixture().conversation.input_guard().sent_count(), 0);
    });
    draw_frame(&mut cx);

    // Confirming with Enter after composition ends submits exactly once.
    dispatch_key(&mut cx, "enter");
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        1
    );
    assert_eq!(active_turn_count(&view, &mut cx), initial_turns + 1);
    assert_eq!(last_turn_prompt(&view, &mut cx), "你好");
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        ""
    );

    // Undo after submit must not resurrect the cleared message.
    dispatch_action(&mut cx, Undo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        ""
    );
}

#[gpui_kit::test]
fn ime_commit_undo_and_redo_are_atomic_single_step(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);

    cx.update(|window, cx| {
        let composer = view.read(cx).fixture().conversation.composer().clone();
        composer.update(cx, |state, cx| {
            state.insert("前缀", window, cx);
            state.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            state.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
            state.replace_text_in_range(None, "你好", window, cx);
            assert!(!state.is_composing());
            assert_eq!(state.value().as_ref(), "前缀你好");
        });
    });
    draw_frame(&mut cx);

    dispatch_action(&mut cx, Undo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        "前缀"
    );

    dispatch_action(&mut cx, Redo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        "前缀你好"
    );
}

#[gpui_kit::test]
fn shift_enter_inserts_newline_and_repeat_enter_sends_once(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);

    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第一行", window, cx);
    });
    dispatch_key(&mut cx, "shift-enter");
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第二行", window, cx);
    });
    dispatch_key(&mut cx, "shift-enter");
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第三行 🚀", window, cx);
    });

    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        0
    );
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        "第一行\n第二行\n第三行 🚀"
    );

    // Undo and Redo around the final edit preserve the earlier Shift+Enter lines.
    dispatch_action(&mut cx, Undo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        "第一行\n第二行\n"
    );
    dispatch_action(&mut cx, Redo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        "第一行\n第二行\n第三行 🚀"
    );

    // Blank / whitespace-only drafts never submit.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.set_value("   \n  ", window, cx);
    });
    dispatch_key(&mut cx, "enter");
    dispatch_enter_key_up(&mut cx);
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        0
    );

    // First Enter submits and latches until Enter key-up, edit, or blur.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.set_value("第一行\n第二行", window, cx);
    });
    dispatch_key(&mut cx, "enter");
    cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.fixture().conversation.input_guard().sent_count(), 1);
        assert!(wb.fixture().conversation.input_guard().is_enter_latched());
    });

    // Programmatic `set_value` does not emit `InputEvent::Change`, simulating a draft kept on screen
    // while Enter is still held down (repeat must be ignored).
    cx.update(|window, cx| {
        let composer = view.read(cx).fixture().conversation.composer().clone();
        composer.update(cx, |state, cx| {
            state.set_value("仍按住回车", window, cx);
        });
        view.update(cx, |wb, cx| {
            wb.handle_composer_submit(SubmitTrigger::Enter, window, cx);
        });
    });
    draw_frame(&mut cx);
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        1
    );

    // Releasing Enter unlocks the latch so the next Cmd/Ctrl+Enter submits once.
    dispatch_enter_key_up(&mut cx);
    assert!(!view.read_with(&cx, |wb, _| {
        wb.fixture().conversation.input_guard().is_enter_latched()
    }));
    dispatch_key(&mut cx, PRIMARY_ENTER);
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        2
    );
    assert_eq!(last_turn_prompt(&view, &mut cx), "仍按住回车");
}

#[gpui_kit::test]
fn long_paste_clamps_height_scrolls_and_undoes_atomically(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    let payload = build_long_paste_crlf();

    cx.write_to_clipboard(ClipboardItem::new_string(payload));
    dispatch_action(&mut cx, Paste);

    let (value_after_paste, bounded_height_ok) = cx.update(|_, cx| {
        let composer = view.read(cx).fixture().conversation.composer().read(cx);
        let value = composer.value().to_string();
        let line_height = composer
            .line_height()
            .expect("layout should have line height");
        let text_height = composer
            .text_bounds()
            .expect("layout should have text bounds")
            .size
            .height;
        // `auto_grow(2, 8)` must clamp well below 60 lines (allow small padding margin above 8 lines).
        let clamped = text_height <= line_height * 10.5 && text_height >= line_height * 2.0;
        let offset = composer.scroll_offset();
        assert!(
            f32::from(offset.y).is_finite(),
            "scroll offset must remain finite"
        );
        (value, clamped)
    });

    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        0
    );
    assert_eq!(value_after_paste.split('\n').count(), 60);
    assert!(value_after_paste.contains("第一行：用于验证长文本 CRLF 粘贴"));
    assert!(value_after_paste.contains("ok-60."));
    assert!(value_after_paste.contains("🚀"));
    assert!(
        bounded_height_ok,
        "expected textarea height to stay clamped by auto_grow(2, 8)"
    );

    // Single Undo clears the entire pasted block; Redo restores all 60 lines.
    dispatch_action(&mut cx, Undo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        ""
    );
    dispatch_action(&mut cx, Redo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        value_after_paste
    );

    dispatch_key(&mut cx, PRIMARY_ENTER);
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        1
    );
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        ""
    );
}

#[gpui_kit::test]
fn mixed_cjk_emoji_selection_copy_cut_grapheme_backspace_and_post_emoji_ime(
    cx: &mut TestAppContext,
) {
    let (view, mut cx) = open_workbench(cx);

    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert(MIXED_CJK_EMOJI_SAMPLE, window, cx);
    });
    draw_frame(&mut cx);

    // SelectAll + Copy preserves the exact mixed CJK / emoji / combining-mark string.
    dispatch_action(&mut cx, SelectAll);
    dispatch_action(&mut cx, Copy);
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("clipboard should contain copied sample");
    assert_eq!(copied, MIXED_CJK_EMOJI_SAMPLE);

    // Backspace immediately after a ZWJ family emoji removes the whole cluster in one step.
    let zwj_family = "👨‍👩‍👧‍👦";
    let expected_after_family_bs = MIXED_CJK_EMOJI_SAMPLE.replacen(zwj_family, "", 1);
    let end = MIXED_CJK_EMOJI_SAMPLE
        .find(zwj_family)
        .expect("fixture contains ZWJ family")
        + zwj_family.len();
    update_composer(&view, &mut cx, |state, _, cx| {
        state.set_selected_range(end..end, cx);
    });
    dispatch_action(&mut cx, Backspace);
    let after_bs = view.read_with(&cx, |wb, cx| {
        wb.fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(after_bs, expected_after_family_bs);
    assert!(!after_bs.contains(zwj_family));

    // Cut across CJK + ASCII + Emoji and restore with Undo.
    let cut_target = "mixed 文本 🚀👍🏽🇨🇳";
    let cut_start = after_bs.find(cut_target).expect("cut target should exist");
    let cut_end = cut_start + cut_target.len();
    update_composer(&view, &mut cx, |state, _, cx| {
        state.set_selected_range(cut_start..cut_end, cx);
    });
    dispatch_action(&mut cx, Cut);
    let cut_clipboard = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("clipboard should contain cut slice");
    assert_eq!(cut_clipboard, cut_target);
    dispatch_action(&mut cx, Undo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        after_bs
    );

    // UTF-16 IME preedit and commit after multi-codepoint emoji must round-trip cleanly.
    cx.update(|window, cx| {
        let composer = view.read(cx).fixture().conversation.composer().clone();
        composer.update(cx, |state, cx| {
            let end = state.value().len();
            let utf16_before = state.value().encode_utf16().count();
            state.set_selected_range(end..end, cx);
            state.replace_and_mark_text_in_range(None, "ceshi", None, window, cx);
            assert_eq!(
                state.marked_text_range(window, cx),
                Some(utf16_before..(utf16_before + "ceshi".encode_utf16().count()))
            );
            state.replace_text_in_range(None, "测试", window, cx);
            assert!(!state.is_composing());
            assert!(state.value().ends_with("测试"));
        });
        assert_eq!(
            view.read(cx)
                .fixture()
                .conversation
                .input_guard()
                .sent_count(),
            0
        );
    });
}

#[gpui_kit::test]
fn fixture_quota_card_does_not_open_live_accounts(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    let (_, mut cx) = open_workbench(cx);
    cx.update(|w, cx| {
        assert_eq!(
            w.find("quota-hud-card").label(),
            Some("Codex (Local) · 42%")
        );
        w.click("quota-hud-card", cx);
    });
    draw_frame(&mut cx);
    cx.update(|w, _| assert!(w.try_find("quota-hud-popover").is_none()));
}

#[gpui_kit::test]
fn switching_workspace_and_thread_updates_composer_placeholder(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    assert_eq!(
        composer_placeholder(&view, &cx),
        "Ask Codex in feat/workbench-layout..."
    );

    cx.update(|window, cx| {
        view.update(cx, |wb, cx| {
            wb.select_workspace("ws-ime-check", window, cx);
        });
    });
    assert_eq!(
        composer_placeholder(&view, &cx),
        "Ask Codex in fix/ime-enter..."
    );

    cx.update(|window, cx| {
        view.update(cx, |wb, cx| {
            wb.select_workspace("ws-layout-focus", window, cx);
            wb.select_thread("th-review", window, cx);
        });
    });
    assert_eq!(
        composer_placeholder(&view, &cx),
        "Ask Agy in feat/workbench-layout..."
    );
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn utf16_range_for_substr(text: &str, needle: &str) -> std::ops::Range<usize> {
    let start_byte = text.find(needle).expect("needle should exist in sample");
    let start_utf16 = utf16_len(&text[..start_byte]);
    let end_utf16 = start_utf16 + utf16_len(needle);
    start_utf16..end_utf16
}

fn range_bounds(
    view: &Entity<WorkbenchView>,
    range_utf16: std::ops::Range<usize>,
    cx: &mut VisualTestContext,
) -> Bounds<Pixels> {
    cx.update(|window, cx| {
        let composer = view.read(cx).fixture().conversation.composer().clone();
        composer.update(cx, |state, cx| {
            let text_bounds = state
                .text_bounds()
                .expect("composer should have text bounds");
            state
                .bounds_for_range(range_utf16, text_bounds, window, cx)
                .expect("expected valid IME bounds for UTF-16 range")
        })
    })
}

fn dispatch_mouse_clicks(cx: &mut VisualTestContext, position: Point<Pixels>, click_count: usize) {
    cx.update(|window, cx| {
        let _ = window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            }),
            cx,
        );
        let _ = window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count,
            }),
            cx,
        );
    });
    draw_frame(cx);
}

fn dispatch_mouse_drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    cx.update(|window, cx| {
        let _ = window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: from,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        let _ = window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: to,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::none(),
            }),
            cx,
        );
        let _ = window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: to,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
    });
    draw_frame(cx);
}

fn build_heavy_200_line_paste() -> String {
    let mut lines = Vec::with_capacity(200);
    for idx in 1..=200 {
        lines.push(format!(
            "L{idx:03}\t中文压力测试段落 with ASCII & emoji 🚀👩‍💻 — payload padding segment {idx:03} abcdefghijklmnopqrstuvwxyz"
        ));
    }
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        out.push_str(line);
        if idx + 1 < lines.len() {
            if idx % 2 == 0 {
                out.push_str("\r\n");
            } else {
                out.push('\n');
            }
        }
    }
    assert!(
        out.len() > 20 * 1024,
        "expected heavy paste > 20 KiB, got {} bytes",
        out.len()
    );
    out
}

#[gpui_kit::test]
fn settings_menu_cannot_dismiss_during_composition(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    dispatch_key(&mut cx, PRIMARY_COMMA);
    cx.update(|w, cx| {
        let composer = view
            .read(cx)
            .fixture()
            .conversation
            .composer()
            .focus_handle(cx);
        w.focus(&composer, cx);
        set_marked(&view, "nihao", w, cx);
    });
    draw_frame(&mut cx);
    cx.update(|w, cx| assert!(crate::ui::composing(w, cx)));
    dispatch_action(&mut cx, super::super::bindings::OpenSettings);
    assert!(view.read_with(&cx, |wb, _| wb.settings_open()));
}

#[gpui_kit::test]
fn ime_composition_suppresses_all_editing_chords_and_escape_unmarks(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    cx.write_to_clipboard(ClipboardItem::new_string("SHOULD_NOT_PASTE".to_owned()));

    cx.update(|window, cx| {
        set_marked(&view, "nihao", window, cx);
    });
    draw_frame(&mut cx);

    let mut chords: Vec<&'static str> = vec![
        PRIMARY_L,
        PRIMARY_SHIFT_T,
        PRIMARY_COMMA,
        PRIMARY_V,
        PRIMARY_X,
        PRIMARY_A,
        PRIMARY_C,
        PRIMARY_SHIFT_Z,
        "tab",
        "shift-tab",
        "backspace",
        "delete",
    ];
    if cfg!(target_os = "macos") {
        chords.extend([
            "ctrl-h",
            "ctrl-k",
            "ctrl-a",
            "ctrl-e",
            "cmd-backspace",
            "alt-backspace",
            "cmd-left",
        ]);
    } else {
        chords.extend(["ctrl-y", "ctrl-h", "ctrl-backspace", "ctrl-delete"]);
    }

    for spec in chords {
        dispatch_key(&mut cx, spec);
        cx.update(|window, cx| {
            let wb = view.read(cx);
            let composer = wb.fixture().conversation.composer().read(cx);
            assert!(
                composer.is_composing(),
                "chord {spec} unexpectedly ended composition"
            );
            assert_eq!(
                composer.value().as_ref(),
                "nihao",
                "chord {spec} mutated composing text"
            );
            assert_eq!(
                wb.fixture().conversation.input_guard().sent_count(),
                0,
                "chord {spec} submitted"
            );
            assert!(
                wb.fixture()
                    .conversation
                    .composer()
                    .focus_handle(cx)
                    .is_focused(window),
                "chord {spec} stole composer focus"
            );
            assert_eq!(wb.layout.sidebar(), PanelVisibility::Visible);
            assert_eq!(wb.layout.diff(), PanelVisibility::Visible);
            assert_eq!(wb.appearance, HarnAppearance::Dark);
            assert!(!wb.settings_open());
        });
    }

    // Bare Escape remains allowed so `TextareaState::escape` unmarks cleanly without leaving focus.
    dispatch_key(&mut cx, "escape");
    cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(!wb.fixture().conversation.composer().read(cx).is_composing());
        assert_eq!(wb.fixture().conversation.input_guard().sent_count(), 0);
        assert!(
            wb.fixture()
                .conversation
                .composer()
                .focus_handle(cx)
                .is_focused(window)
        );
    });
}

#[gpui_kit::test]
fn ime_over_selection_cancel_and_commit_restore_on_undo(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    let initial = "你好 Rust 世界";
    let rust_start = initial.find("Rust").expect("Rust present");
    let rust_range = rust_start..(rust_start + "Rust".len());

    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert(initial, window, cx);
        state.set_selected_range(rust_range.clone(), cx);
        state.replace_and_mark_text_in_range(None, "zhong", None, window, cx);
        state.replace_and_mark_text_in_range(None, "zhongguo", None, window, cx);
        state.replace_text_in_range(None, "中国", window, cx);
        assert!(!state.is_composing());
        assert_eq!(state.value().as_ref(), "你好 中国 世界");
    });
    draw_frame(&mut cx);
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        0
    );

    // Undo restores both original text and the replaced selection range.
    dispatch_action(&mut cx, Undo);
    cx.update(|_, cx| {
        let composer = view.read(cx).fixture().conversation.composer().read(cx);
        assert_eq!(composer.value().as_ref(), initial);
        assert_eq!(composer.selected_range(), rust_range);
    });

    dispatch_action(&mut cx, Redo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        "你好 中国 世界"
    );

    // Cancel an IME preedit over a selection and verify Undo restores the replaced text cleanly.
    let after_commit = "你好 中国 世界";
    let zh_start = after_commit.find("中国").expect("中国 present");
    let zh_range = zh_start..(zh_start + "中国".len());
    update_composer(&view, &mut cx, |state, window, cx| {
        state.set_selected_range(zh_range, cx);
        state.replace_and_mark_text_in_range(None, "temp", None, window, cx);
        assert!(state.is_composing());
        state.replace_and_mark_text_in_range(None, "", None, window, cx);
        assert!(!state.is_composing());
    });
    draw_frame(&mut cx);
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        0
    );

    dispatch_action(&mut cx, Undo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        after_commit
    );
}

#[gpui_kit::test]
fn mixed_cjk_emoji_keyboard_navigation_delete_mouse_selection_and_ime_bounds(
    cx: &mut TestAppContext,
) {
    let (view, mut cx) = open_workbench(cx);

    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert(MIXED_CJK_EMOJI_SAMPLE, window, cx);
    });
    draw_frame(&mut cx);

    // Verify IME candidate popup anchor bounds after multi-codepoint emoji and at end of text.
    let family_range_utf16 = utf16_range_for_substr(MIXED_CJK_EMOJI_SAMPLE, "👨‍👩‍👧‍👦");
    let end_utf16 = utf16_len(MIXED_CJK_EMOJI_SAMPLE);
    for probe in [
        family_range_utf16.end..family_range_utf16.end,
        end_utf16..end_utf16,
    ] {
        let bounds = range_bounds(&view, probe, &mut cx);
        assert!(
            bounds.size.width > px(0.) && bounds.size.height > px(0.),
            "invalid IME bounds: {bounds:?}"
        );
    }

    // Forward Delete removes each multi-codepoint grapheme cluster in a single press.
    for cluster in ["🚀", "👍🏽", "🇨🇳", "👨‍👩‍👧‍👦", "👩‍💻", "e\u{0301}"]
    {
        let start = MIXED_CJK_EMOJI_SAMPLE
            .find(cluster)
            .expect("cluster exists in fixture");
        let expected = MIXED_CJK_EMOJI_SAMPLE.replacen(cluster, "", 1);
        update_composer(&view, &mut cx, |state, _, cx| {
            state.set_selected_range(start..start, cx);
        });
        dispatch_action(&mut cx, Delete);
        let actual = view.read_with(&cx, |wb, cx| {
            wb.fixture()
                .conversation
                .composer()
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(actual, expected, "forward Delete split cluster {cluster:?}");
        dispatch_action(&mut cx, Undo);
        assert_eq!(
            view.read_with(&cx, |wb, cx| wb
                .fixture()
                .conversation
                .composer()
                .read(cx)
                .value()
                .to_string()),
            MIXED_CJK_EMOJI_SAMPLE
        );
    }

    // Keyboard stepping (`left` / `right` / `shift-left` / `shift-right`) keeps grapheme boundaries.
    let family = "👨‍👩‍👧‍👦";
    let family_start = MIXED_CJK_EMOJI_SAMPLE.find(family).expect("family present");
    let family_end = family_start + family.len();
    update_composer(&view, &mut cx, |state, _, cx| {
        state.set_selected_range(family_end..family_end, cx);
    });
    dispatch_key(&mut cx, "shift-left");
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .selected_range()),
        family_start..family_end
    );
    dispatch_action(&mut cx, Copy);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(family)
    );
    dispatch_key(&mut cx, "left");
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .selected_range()),
        family_start..family_start
    );
    dispatch_key(&mut cx, "right");
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .selected_range()),
        family_end..family_end
    );
    dispatch_key(&mut cx, "shift-left");
    dispatch_key(&mut cx, "shift-right");
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .selected_range()),
        family_end..family_end
    );

    // Mouse double-click inside "Rust" selects the whole word.
    let rust_utf16 = utf16_range_for_substr(MIXED_CJK_EMOJI_SAMPLE, "Rust");
    let rust_bounds = range_bounds(&view, rust_utf16, &mut cx);
    dispatch_mouse_clicks(&mut cx, rust_bounds.center(), 2);
    dispatch_action(&mut cx, Copy);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("Rust")
    );

    // Mouse drag from start of "你好" to end of "Rust" selects "你好 Rust".
    let drag_start_bounds = range_bounds(&view, 0..0, &mut cx);
    let drag_end_utf16 = utf16_range_for_substr(MIXED_CJK_EMOJI_SAMPLE, "你好 Rust").end;
    let drag_end_bounds = range_bounds(&view, drag_end_utf16..drag_end_utf16, &mut cx);
    let from = Point::new(drag_start_bounds.left(), drag_start_bounds.center().y);
    let to = Point::new(drag_end_bounds.left(), drag_end_bounds.center().y);
    dispatch_mouse_drag(&mut cx, from, to);
    dispatch_action(&mut cx, Copy);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("你好 Rust")
    );

    // Mouse triple-click selects the entire line.
    dispatch_mouse_clicks(&mut cx, rust_bounds.center(), 3);
    dispatch_action(&mut cx, Copy);
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(MIXED_CJK_EMOJI_SAMPLE)
    );
}

#[gpui_kit::test]
fn shift_enter_replaces_selection_and_multiline_narrow_window_wrapping(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench_with_size(cx, size(px(820.), px(540.)));

    let text = "甲乙丙丁 戊己庚辛";
    let sel_start = text.find("丙丁 戊己").expect("selection present");
    let sel_end = sel_start + "丙丁 戊己".len();
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert(text, window, cx);
        state.set_selected_range(sel_start..sel_end, cx);
    });
    dispatch_key(&mut cx, "shift-enter");
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        "甲乙\n庚辛"
    );
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        0
    );

    // Vertical navigation & selection across 4 mixed CJK/emoji lines never triggers submit.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.set_value(
            "第一行 中文 🚀\n第二行 mixed text\n第三行 👍🏽🇨🇳\n第四行 结束",
            window,
            cx,
        );
        let end = state.value().len();
        state.set_selected_range(end..end, cx);
    });
    draw_frame(&mut cx);
    for spec in ["up", "up", "down", "shift-up", "shift-down"] {
        dispatch_key(&mut cx, spec);
        assert_eq!(
            view.read_with(&cx, |wb, _| wb
                .fixture()
                .conversation
                .input_guard()
                .sent_count()),
            0
        );
    }
}

#[gpui_kit::test]
fn heavy_200_line_paste_into_selection_clamps_and_undoes_atomically(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    let payload = build_heavy_200_line_paste();
    let initial = "HEAD [REPLACE] TAIL";
    let sel_start = initial.find("[REPLACE]").expect("marker present");
    let sel_end = sel_start + "[REPLACE]".len();

    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert(initial, window, cx);
        state.set_selected_range(sel_start..sel_end, cx);
    });
    cx.write_to_clipboard(ClipboardItem::new_string(payload));
    dispatch_action(&mut cx, Paste);

    let (value_after_paste, bounded_height_ok) = cx.update(|_, cx| {
        let composer = view.read(cx).fixture().conversation.composer().read(cx);
        let value = composer.value().to_string();
        let line_height = composer
            .line_height()
            .expect("layout should have line height");
        let text_height = composer
            .text_bounds()
            .expect("layout should have text bounds")
            .size
            .height;
        let clamped = text_height <= line_height * 10.5 && text_height >= line_height * 2.0;
        (value, clamped)
    });

    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        0
    );
    assert!(value_after_paste.starts_with("HEAD L001\t"));
    assert!(value_after_paste.ends_with(" TAIL"));
    assert_eq!(value_after_paste.split('\n').count(), 200);
    assert!(bounded_height_ok, "expected 200-line paste height clamped");

    // Single Undo restores exact original text around the replaced marker.
    dispatch_action(&mut cx, Undo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        initial
    );
    dispatch_action(&mut cx, Redo);
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        value_after_paste
    );
    dispatch_key(&mut cx, "enter");
    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        1
    );
    assert_eq!(
        view.read_with(&cx, |wb, cx| wb
            .fixture()
            .conversation
            .composer()
            .read(cx)
            .value()
            .to_string()),
        ""
    );
}

#[gpui_kit::test]
fn focus_return_blur_unlock_and_multi_turn_send_count_accuracy(cx: &mut TestAppContext) {
    let (view, mut cx) = open_workbench(cx);
    let initial_turns = active_turn_count(&view, &mut cx);

    // Focus sidebar, collapse it via shortcut, and verify focus deterministically returns.
    cx.update(|window, cx| {
        let sidebar_focus = view.read(cx).sidebar_focus.clone();
        window.focus(&sidebar_focus, cx);
    });
    draw_frame(&mut cx);
    cx.update(|window, cx| {
        let wb = view.read(cx);
        assert!(
            wb.sidebar_focus.is_focused(window),
            "sidebar should be focused before collapsing; layout={:?}",
            wb.layout.focused_pane()
        );
        assert_eq!(
            wb.layout.focused_pane(),
            super::super::layout::PaneId::Sidebar
        );
    });
    dispatch_key(&mut cx, PRIMARY_B);
    cx.update(|window, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.layout.sidebar(), PanelVisibility::Collapsed);
        assert!(
            wb.fixture().conversation.composer().focus_handle(cx).is_focused(window),
            "composer should regain focus; layout={:?}, sidebar_focused={}, stage_focused={}, diff_focused={}, root_focused={}",
            wb.layout.focused_pane(),
            wb.sidebar_focus.is_focused(window),
            wb.fixture().conversation.stage_focus().is_focused(window),
            wb.fixture().review.focus_handle().is_focused(window),
            wb.root_focus.is_focused(window)
        );
    });

    // Turn 1 via Enter latches repeat protection.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第一轮", window, cx);
    });
    dispatch_key(&mut cx, "enter");
    cx.update(|_, cx| {
        let wb = view.read(cx);
        assert_eq!(wb.fixture().conversation.input_guard().sent_count(), 1);
        assert!(wb.fixture().conversation.input_guard().is_enter_latched());
    });

    // Blurring composer (focusing stage) unlocks the Enter latch cleanly.
    cx.update(|window, cx| {
        let stage_focus = view.read(cx).fixture().conversation.stage_focus().clone();
        window.focus(&stage_focus, cx);
    });
    draw_frame(&mut cx);
    assert!(!view.read_with(&cx, |wb, _| {
        wb.fixture().conversation.input_guard().is_enter_latched()
    }));

    // Refocus composer and send 4 more varied turns.
    cx.update(|window, cx| {
        view.update(cx, |wb, cx| wb.focus_composer(window, cx));
    });
    draw_frame(&mut cx);

    // Turn 2: multiline Chinese via Shift+Enter + Enter.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第二轮第一行", window, cx);
    });
    dispatch_key(&mut cx, "shift-enter");
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第二轮第二行", window, cx);
    });
    dispatch_key(&mut cx, "enter");
    dispatch_enter_key_up(&mut cx);

    // Turn 3: Cmd/Ctrl+Enter.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第三轮快捷键提交", window, cx);
    });
    dispatch_key(&mut cx, PRIMARY_ENTER);
    dispatch_enter_key_up(&mut cx);

    // Turn 4: Send button click.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert("第四轮按钮提交", window, cx);
    });
    cx.update(|window, cx| {
        view.update(cx, |wb, cx| {
            let revision = wb.fixture().conversation.input_guard().revision();
            wb.handle_composer_submit(SubmitTrigger::SendButton(revision), window, cx);
        });
    });
    draw_frame(&mut cx);

    // Turn 5: mixed CJK + emoji.
    update_composer(&view, &mut cx, |state, window, cx| {
        state.insert(MIXED_CJK_EMOJI_SAMPLE, window, cx);
    });
    dispatch_key(&mut cx, "enter");

    assert_eq!(
        view.read_with(&cx, |wb, _| wb
            .fixture()
            .conversation
            .input_guard()
            .sent_count()),
        5
    );
    assert_eq!(active_turn_count(&view, &mut cx), initial_turns + 5);

    let prompts: Vec<String> = view.read_with(&cx, |wb, _| {
        let turns = &wb
            .fixture()
            .catalog
            .thread(&wb.fixture().active_thread_id)
            .expect("active thread")
            .turns;
        turns[initial_turns..]
            .iter()
            .map(|turn| turn.prompt.clone())
            .collect()
    });
    assert_eq!(
        prompts,
        vec![
            "第一轮".to_owned(),
            "第二轮第一行\n第二轮第二行".to_owned(),
            "第三轮快捷键提交".to_owned(),
            "第四轮按钮提交".to_owned(),
            MIXED_CJK_EMOJI_SAMPLE.to_owned(),
        ]
    );
}
