//! Drives the shared live composer through real keyboard, mouse and socket events.

use super::*;
use gpui_kit::{ClipboardItem, Modifiers, MouseButton, component::input::TextareaState, point};

impl Desktop {
    pub(super) fn editor(&mut self) -> Entity<TextareaState> {
        self.cx.update(|_, cx| {
            let crate::workbench::WorkbenchContent::Live { editor, .. } =
                &self.view.read(cx).content
            else {
                panic!("live editor")
            };
            editor.view.input.clone()
        })
    }
    pub(super) fn text(&mut self) -> String {
        let editor = self.editor();
        self.cx.update(|_, cx| editor.read(cx).value().to_string())
    }
    pub(super) fn ready_editor(&mut self) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, "healthy provider", |cx| {
            cx.update(|w, _| {
                w.try_find("provider-guidance").is_none()
                    && w.try_find("composer-send-circle").is_some()
            })
        });
        self.primary("l");
    }
    pub(super) fn running(&self, id: &str, turn: &str) {
        self.push("thread.status_changed",json!({"thread_id":id,"workspace_id":"main","status":{"state":"running","turn_id":turn}}));
    }
    pub(super) fn idle(&self, id: &str) {
        self.push(
            "thread.status_changed",
            json!({"thread_id":id,"workspace_id":"main","status":{"state":"idle"}}),
        );
    }
    pub(super) fn gone(&mut self, id: &'static str) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, "dismissed control", |cx| {
            cx.update(|w, _| w.try_find(id).is_none())
        });
    }
    pub(super) fn paste(&mut self, text: String) {
        self.cx
            .update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
        self.primary("v");
    }
}

#[gpui_kit::test]
fn new_draft_stays_pinned_and_correlates_each_write(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    d.input("other draft");
    d.click("stage-new-tab");
    d.wait("new-canvas-hero");
    assert!(!d.has("workspace-summary") && !d.has("new-canvas-open-diff"));
    let (canvas_bounds, hero_bounds) = d.cx.update(|w, _| {
        (
            w.find("live-empty-workspace").bounds(),
            w.find("new-canvas-hero").bounds(),
        )
    });
    assert!(
        hero_bounds.origin.y > canvas_bounds.origin.y + px(80.),
        "hero should be vertically centered inside empty canvas, not pinned to top: \
         canvas={canvas_bounds:?}, hero={hero_bounds:?}"
    );
    assert!(
        (hero_bounds.center().x - canvas_bounds.center().x).abs() < px(2.),
        "hero should be horizontally centered inside empty canvas: \
         canvas={canvas_bounds:?}, hero={hero_bounds:?}"
    );
    assert_eq!(d.text(), "");
    d.input("Run project tests and summarize any failures.");
    assert!(d.text().starts_with("Run project tests"));
    assert!(d.requests.try_recv().is_err());
    d.key("enter");
    let create = d.request("thread.create");
    let id = create.params.as_ref().unwrap()["client_request_id"].clone();
    assert!(id.is_string());
    d.contains("pending-prompt", "Creating thread");
    let mut t = live_snapshot()["threads"][0].clone();
    t["title"] = json!("First");
    t["id"] = json!("first");
    d.change(json!({"kind":"thread_upserted","thread":t}));
    d.wait("tab-first");
    assert!(d.has("pending-prompt"));
    assert!(d.cx.update(|_, cx| {
        d.view
            .read(cx)
            .daemon_state()
            .navigation
            .active_thread()
            .is_none()
    }));
    d.ok(create, json!({"thread":t}));
    let send = d.request("thread.send_message");
    let request = send.params.as_ref().unwrap()["client_request_id"].clone();
    assert!(request.is_string() && request != id);
    assert_eq!(send.params.as_ref().unwrap()["thread_id"], "first");
    d.running("first", "t");
    d.wait("composer-stop");
    d.contains("pending-prompt", "Sending");
    assert_eq!(d.text(), "");
    d.input("next draft");
    d.key("enter");
    assert_eq!(d.text(), "next draft");
    let mut msg = milestone(
        1,
        "user_message",
        json!({"text":send.params.as_ref().unwrap()["text"],"client_request_id":request}),
    );
    msg["thread_id"] = json!("first");
    d.push("event.appended", msg);
    d.gone("pending-prompt");
    d.wait("live-turn-t");
    d.ok(send, json!({"turn_id":"t","event_seq":1}));
    d.idle("first");
    d.wait("composer-send-circle");
    d.click("composer-send-circle");
    let second = d.request("thread.send_message");
    assert_eq!(second.params.as_ref().unwrap()["text"], "next draft");
    assert_ne!(
        second.params.as_ref().unwrap()["client_request_id"],
        request
    );
    d.click("tab-Build");
    assert_eq!(d.text(), "other draft");
}

#[gpui_kit::test]
fn receipt_before_push_keeps_the_prompt_until_history_catches_up(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let history = d.request("thread.events");
    d.ok(history, json!({"events": [], "has_more": false}));
    d.ready_editor();
    d.input("check history");
    d.key("enter");
    let send = d.request("thread.send_message");
    let id = send.params.as_ref().unwrap()["client_request_id"].clone();
    d.ok(send, json!({"turn_id":"t","event_seq":43}));
    let page = d.request("thread.events");
    assert_eq!(
        page.params.as_ref().unwrap()["cursor"],
        json!({"kind":"after","seq":42})
    );
    d.contains("pending-prompt", "check history");
    let event = milestone(
        43,
        "user_message",
        json!({"text":"check history","client_request_id":id}),
    );
    d.ok(page, json!({"events":[event],"has_more":false}));
    d.wait("live-turn-t");
    d.gone("pending-prompt");
    d.running("Build", "t");
    d.wait("composer-stop");
    d.click("composer-stop");
    let stop = d.request("thread.cancel_turn");
    assert_eq!(
        stop.params.unwrap(),
        json!({"thread_id":"Build","target":{"kind":"turn","turn_id":"t"}})
    );
}

#[gpui_kit::test]
fn history_recall_handoff_and_attachment_editing(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let history = d.request("thread.events");
    d.ok(history,json!({"events":[milestone(1,"user_message",json!({"text":"encoded","context":{"body_text":"recalled","attachments":[{"kind":"quote","id":"quote","label":"quote","payload":"original"}]}}))],"has_more":false}));
    d.wait("live-turn-t");
    d.ready_editor();
    d.key("up");
    assert_eq!(d.text(), "recalled");
    d.wait("chip-0");
    d.key("down");
    assert_eq!(d.text(), "");
    assert!(!d.has("chip-0"));
    d.input("/handoff now");
    d.key("enter");
    d.contains("composer-notice", "Hand Off");
    assert_eq!(d.text(), "/handoff now");
    assert!(d.requests.try_recv().is_err());
    d.primary("a");
    d.key("backspace");
    d.paste("x".repeat(4095));
    assert_eq!(d.text().len(), 4095);
    d.primary("a");
    d.key("backspace");
    d.paste("z".repeat(4096));
    d.wait("chip-0");
    assert_eq!(d.text(), "");
    d.click("chip-0");
    d.click("edit-paste");
    d.primary("a");
    d.input("replacement");
    d.click("save-paste");
    d.paste(["x"; 50].join("\r\n"));
    d.wait("chip-1");
    d.click("delete-chip-1");
    d.key("enter");
    let req = d.request("thread.send_message");
    assert_eq!(
        req.params.unwrap()["context"]["attachments"][0]["payload"],
        "replacement"
    );
}

pub(super) fn health(models: Value) -> Value {
    json!({"instance_id":"account","health":{"state":"healthy","auth":{"state":"authenticated","auth_mode":"test"},"models":models,"allowed_permission_modes":[{"id":"dangerous","label":"Allow all"}]}})
}

#[gpui_kit::test]
fn model_probe_and_partial_summary_preserve_other_choices_and_utf8_mentions(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let probe = d.request("provider.probe_health");
    assert_eq!(
        probe.params.as_ref().unwrap()["freshness"],
        "cached_or_probe"
    );
    d.primary("n");
    let diff = d.request("workspace.diff");
    d.wait("new-canvas-hero");
    assert!(!d.has("workspace-summary"));
    assert!(d.requests.try_recv().is_err());
    d.error(probe, RpcErrorKind::NotFound);
    d.wait("provider-retry");
    d.click("provider-retry");
    let retry = d.request("provider.probe_health");
    assert_eq!(retry.params.as_ref().unwrap()["freshness"], "force_refresh");
    d.ok(retry,health(json!([{"id":"a","display_name":"Alpha","is_default":true,"reasoning_efforts":{"state":"requires_model_probe"}},{"id":"b","display_name":"Beta","is_default":false,"reasoning_efforts":{"state":"unsupported"}}])));
    let model = d.request("provider.probe_health");
    assert_eq!(model.params.as_ref().unwrap()["model_id"], "a");
    d.contains("composer-effort", "Loading");
    d.error(model, RpcErrorKind::NotFound);
    d.contains("composer-effort", "Retry");
    d.click("composer-effort");
    let model = d.request("provider.probe_health");
    assert_eq!(model.params.as_ref().unwrap()["freshness"], "force_refresh");
    d.ok(model,health(json!([{"id":"a","display_name":"Alpha","is_default":true,"reasoning_efforts":{"state":"supported","options":[{"id":"low"},{"id":"high"}],"default":"low"}}])));
    d.contains("composer-effort", "Low");
    d.contains("composer-permission", "Driver default");
    d.click("composer-model");
    d.contains("choice-1", "Beta");
    d.key("escape");
    assert!(!d.has("composer-popover"));
    d.click("composer-effort");
    d.click("choice-1");
    d.contains("composer-effort", "High");
    d.error(diff, RpcErrorKind::NotFound);
    d.contains("workspace-summary", "unavailable");
    assert!(!d.has("new-canvas-open-diff"));
    d.click("retry-summary");
    let diff = d.request("workspace.diff");
    d.ok(diff,json!({"workspace_id":"main","detail":"summary","scope":"working_tree","base_ref":"main","files":[{"status":"modified","new_path":"目录/测试.rs","additions":2,"deletions":1,"is_binary":false,"is_truncated":false,"hunks":[]}],"total_additions":2,"total_deletions":1,"is_truncated":true}));
    d.contains("workspace-summary", "Partial");
    d.wait("new-canvas-open-diff");
    d.primary("l");
    d.input("请看 @目录");
    d.wait("mention-0");
    d.key("tab");
    assert_eq!(d.text(), "请看 ");
    d.contains("chip-0", "目录/测试.rs");
    d.primary("z");
    assert_eq!(d.text(), "请看 @目录");
    d.key("escape");
    assert!(!d.has("mention-0"));
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn escape_layers_and_cancel_target_survive_turn_changes(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    d.running("Build", "a");
    d.wait("composer-stop");
    d.primary("f");
    d.key("escape");
    assert!(!d.has("thread-find") && !d.has("stop-confirm"));
    d.primary("l");
    let input = d.editor();
    d.cx.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "拼", None, w, cx)
        })
    });
    d.paste("z".repeat(4096));
    assert!(!d.has("chip-0"));
    d.key("escape");
    assert!(!d.has("stop-confirm"));
    d.key("escape");
    d.wait("stop-confirm");
    cx.executor().advance_clock(Duration::from_millis(651));
    d.gone("stop-confirm");
    d.key("escape");
    d.wait("stop-confirm");
    d.running("Build", "b");
    d.gone("stop-confirm");
    d.key("escape");
    d.wait("stop-confirm");
    cx.executor().advance_clock(Duration::from_millis(649));
    d.key("escape");
    let req = d.request("thread.cancel_turn");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"thread_id":"Build","target":{"kind":"turn","turn_id":"b"}})
    );
    assert!(d.requests.try_recv().is_err());
}

fn drag(d: &mut Desktop, view: &Entity<gpui_kit::base::TextViewState>) {
    let bounds = d.cx.update(|_, cx| view.read(cx).bounds());
    let a = bounds.origin + point(px(2.), px(9.));
    let b = a + point(px(100.), px(0.));
    d.cx.simulate_mouse_down(a, MouseButton::Left, Modifiers::default());
    d.cx.simulate_mouse_move(b, MouseButton::Left, Modifiers::default());
    draw_frame(&mut d.cx);
    d.cx.simulate_mouse_up(b, MouseButton::Left, Modifiers::default());
    draw_frame(&mut d.cx);
    d.wait("selection-actions");
}

#[gpui_kit::test]
fn selection_actions_survive_a_press_repaint_and_expire_on_scroll(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let r = d.request("thread.events");
    let text = "A selectable answer with useful context";
    let mut events = vec![milestone(
        1,
        "assistant_message",
        json!({"item_id":"a","text":text}),
    )];
    events.extend((2..=40).map(reading::prompt));
    d.ok(r, json!({"events":events,"has_more":false}));
    let list = reading::list(&mut d);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "history", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 40)
    });
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    draw_frame(&mut d.cx);
    let view = d.assistant(text);
    drag(&mut d, &view);
    let button =
        d.cx.update(|w, _| w.find("selection-quote").bounds().center());
    d.cx.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
    draw_frame(&mut d.cx);
    d.cx.update(|_, cx| assert!(!view.read(cx).selected_text().is_empty()));
    assert!(d.has("selection-actions"));
    d.cx.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
    draw_frame(&mut d.cx);
    d.wait("chip-0");
    assert!(!d.has("chip-1"));
    drag(&mut d, &view);
    d.cx.update(|_, cx| {
        list.update(cx, |s, cx| {
            assert!(s.is_scrolled_up());
            let mut offset = s.logical_scroll_top();
            offset.offset_in_item += px(4.);
            s.scroll_to_offset(offset, cx)
        })
    });
    draw_frame(&mut d.cx);
    assert!(!d.has("selection-actions"));
    drag(&mut d, &view);
    d.primary("2");
    assert!(!d.has("selection-actions"));
}

#[gpui_kit::test]
fn stale_discovery_is_ignored_and_native_effort_is_consumed_by_revision(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let stale = d.request("provider.probe_health");
    let mut snapshot = live_snapshot();
    snapshot["provider_instances"][0]["driver_kind"] = json!("qwen");
    snapshot["provider_instances"][0]["settings"]["label"] = json!("Local");
    d.push("catalog.snapshot", snapshot);
    d.push("projection.snapshot_end", json!({}));
    let latest = d.request("provider.probe_health");
    let current = health(
        json!([{"id":"q","display_name":"Current","is_default":true,"reasoning_efforts":{"state":"supported","options":[{"id":"low"},{"id":"high"}],"default":"low"}}]),
    );

    d.ok(latest, current);
    d.contains("composer-model", "Current");
    d.ok(
        stale,
        health(json!([{"id":"stale","display_name":"Old","is_default":true,"reasoning_efforts":{"state":"unsupported"}}])),
    );
    d.click("composer-effort");
    d.click("choice-1");
    d.input("first");
    d.key("enter");
    let send = d.request("thread.send_message");
    assert_eq!(send.params.as_ref().unwrap()["reasoning_effort"], "high");
    d.click("composer-effort");
    d.click("choice-0");
    d.ok(send, json!({"turn_id":"turn","event_seq":10}));
    d.gone("pending-prompt");
    d.contains("composer-model", "Current");
    d.input("second");
    d.key("enter");
    let second = d.request("thread.send_message");
    assert_eq!(second.params.as_ref().unwrap()["reasoning_effort"], "low");
    d.ok(second, json!({"turn_id":"turn2","event_seq":11}));
    d.gone("pending-prompt");
    d.input("third");
    d.key("enter");
    let third = d.request("thread.send_message");
    assert!(third.params.unwrap().get("reasoning_effort").is_none());
}

#[gpui_kit::test]
fn provider_guidance_and_narrow_editor_stay_actionable(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let req = d.request("provider.probe_health");
    let mut response = health(json!([]));
    response["health"] = json!({"state":"unavailable","error":RpcErrorObject::from_kind(RpcErrorKind::DriverUnavailable{install_hint:Some("install test driver".into())},"missing")});
    d.ok(req, response);
    d.contains("provider-guidance", "install test driver");
    d.click("provider-retry");
    let req = d.request("provider.probe_health");
    let mut response = health(json!([]));
    response["health"]["auth"] = json!({"state":"unauthenticated","guidance":{"instructions":"sign in here","action":{"kind":"follow_provider_instructions"}}});
    d.ok(req, response);
    d.contains("provider-guidance", "sign in here");
    d.primary("n");
    let summary = d.request("workspace.diff");
    d.ok(summary,json!({"workspace_id":"main","detail":"summary","scope":"working_tree","base_ref":"main","files":[],"total_additions":0,"total_deletions":0,"is_truncated":false}));
    d.change(json!({"kind":"provider_instance_removed","instance_id":"account"}));
    d.contains("provider-guidance", "No provider");
    let req = d.request("provider.discover_drivers");
    d.ok(req,json!([{"driver_kind":"codex","availability":{"state":"available","executable_path":"/bin/codex"}}]));
    d.contains("new-canvas-add-provider", "Codex");
    d.cx.simulate_resize(size(px(820.), px(540.)));
    d.paste(["x"; 49].join("\n"));
    assert!(!d.has("chip-0"));
    for _ in 0..5 {
        d.paste(["x"; 50].join("\r"));
    }
    d.wait("more-chips");
    assert!(!d.has("chip-4"));
    d.click("more-chips");
    d.wait("chip-4");
    d.key("enter");
    assert!(d.requests.try_recv().is_err());
    d.cx.update(|w, _| {
        let bounds = w.find("composer-send-circle").bounds();
        assert!(
            bounds.bottom() <= px(540.)
                && bounds.right() <= px(820.)
                && bounds.size.width == px(30.)
        );
    });
}

#[gpui_kit::test]
fn copy_and_new_tab_consume_only_the_selected_text(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let r = d.request("thread.events");
    let text = "A selectable answer with useful context";
    d.ok(r,json!({"events":[milestone(1,"assistant_message",json!({"item_id":"a","text":text}))],"has_more":false}));
    let view = d.assistant(text);
    drag(&mut d, &view);
    let selected = d.cx.update(|_, cx| view.read(cx).selected_text());
    d.click("selection-copy");
    d.cx.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            selected.trim()
        )
    });
    drag(&mut d, &view);
    d.click("selection-tab");
    d.wait("live-empty-workspace");
    d.wait("chip-0");
    assert!(!d.has("selection-actions"));
    assert!(d.requests.try_recv().is_err());
    d.click("tab-Build");
    assert!(!d.has("chip-0"));
    d.primary("n");
    d.wait("chip-0");
}

#[gpui_kit::test]
fn stop_press_cannot_follow_a_turn_change_before_release(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    d.running("Build", "a");
    d.wait("composer-stop");
    let button =
        d.cx.update(|w, _| w.find("composer-stop").bounds().center());
    d.cx.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
    d.running("Build", "b");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "replacement turn", |cx| {
        cx.update(|_, cx| {
            let state = d.view.read(cx).daemon_state();
            state
                .navigation
                .active_thread()
                .and_then(|id| state.catalog.as_ref()?.thread(id))
                .and_then(|t| t.status.active_turn_id())
                .is_some_and(|id| id.as_str() == "b")
        })
    });
    draw_frame(&mut d.cx);
    d.cx.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
    draw_frame(&mut d.cx);
    assert!(d.has("composer-stop"));
    d.click("composer-stop");
    let stop = d.request("thread.cancel_turn");
    assert_eq!(
        stop.params.unwrap()["target"],
        json!({"kind":"turn","turn_id":"b"})
    );
}

#[gpui_kit::test]
fn stage_header_places_new_tab_and_thread_menu_beside_tabs_across_empty_and_overflow_states(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    d.wait("tab-Build");
    d.wait("tab-Review");
    draw_frame(&mut d.cx);

    // 1. Standard multi-tab layout: [ Build ] [ Review ] [ + ] [ ⋯ ]  <spacer>  [ Diff ]
    let (build, review, new_tab, thread_menu, diff_toggle) = d.cx.update(|w, _| {
        (
            w.find("tab-Build").bounds(),
            w.find("tab-Review").bounds(),
            w.find("stage-new-tab").bounds(),
            w.find("thread-menu").bounds(),
            w.find("stage-toggle-diff").bounds(),
        )
    });
    assert!(
        build.right() <= review.left() && review.right() <= new_tab.left(),
        "new-tab (+) should sit right of the last tab: build={build:?}, review={review:?}, new_tab={new_tab:?}"
    );
    assert!(
        new_tab.left() - review.right() <= px(16.),
        "new-tab (+) should be adjacent to the last tab: review={review:?}, new_tab={new_tab:?}"
    );
    assert!(
        new_tab.right() <= thread_menu.left() && thread_menu.left() - new_tab.right() <= px(16.),
        "thread-menu (⋯) should sit immediately right of (+): new_tab={new_tab:?}, menu={thread_menu:?}"
    );
    assert!(
        thread_menu.right() + px(40.) < diff_toggle.left(),
        "thread-menu (⋯) should stay beside tabs rather than pinned next to Diff: menu={thread_menu:?}, diff={diff_toggle:?}"
    );

    // 2. Composing a new thread keeps (+) right of the last tab and hides (⋯).
    d.click("stage-new-tab");
    d.wait("new-canvas-hero");
    assert!(!d.has("thread-menu"));
    let (review_draft, new_tab_draft) = d.cx.update(|w, _| {
        (
            w.find("tab-Review").bounds(),
            w.find("stage-new-tab").bounds(),
        )
    });
    assert!(
        review_draft.right() <= new_tab_draft.left()
            && new_tab_draft.left() - review_draft.right() <= px(16.),
        "new-tab (+) should stay beside the last tab in draft mode: review={review_draft:?}, new_tab={new_tab_draft:?}"
    );

    // 3. Overflowing tabs on a narrow viewport with docked Diff keep (+) and (⋯) visible left of Diff.
    d.click("tab-Build");
    d.wait("thread-menu");
    for idx in 0..8 {
        let mut extra = live_snapshot()["threads"][0].clone();
        extra["id"] = json!(format!("extra-{idx}"));
        extra["title"] = json!(format!("Overflowing Thread Title {idx}"));
        d.change(json!({"kind":"thread_upserted","thread":extra}));
    }
    d.wait("tab-extra-7");
    d.click("stage-toggle-diff");
    d.cx.simulate_resize(size(px(1040.), px(640.)));
    draw_frame(&mut d.cx);
    let (new_tab_narrow, menu_narrow, diff_narrow) = d.cx.update(|w, _| {
        (
            w.find("stage-new-tab").bounds(),
            w.find("thread-menu").bounds(),
            w.find("stage-toggle-diff").bounds(),
        )
    });
    assert!(
        new_tab_narrow.right() <= menu_narrow.left() && menu_narrow.right() <= diff_narrow.left(),
        "overflowing tabs must keep (+) and (⋯) unclipped left of Diff: new_tab={new_tab_narrow:?}, menu={menu_narrow:?}, diff={diff_narrow:?}"
    );

    // 4. Empty workspace (0 tabs): (+) sits cleanly at the left edge without a stray gap, and (⋯) is hidden.
    d.click("stage-toggle-diff");
    d.click("ws-toggle-main");
    d.click("ws-row-child");
    d.wait("new-canvas-hero");
    assert!(!d.has("thread-menu"));
    let (stage_bounds, empty_new_tab) = d.cx.update(|w, _| {
        (
            w.find("live-stage").bounds(),
            w.find("stage-new-tab").bounds(),
        )
    });
    assert!(
        empty_new_tab.left() - stage_bounds.left() <= px(20.),
        "empty workspace (+) should sit near the stage's left padding without an empty strip gap: stage={stage_bounds:?}, new_tab={empty_new_tab:?}"
    );

    // 5. Minimum supported stage width with collapsed sidebar, long breadcrumb, docked Diff, and tabs.
    let mut long_ws = live_snapshot()["workspaces"][1].clone();
    long_ws["id"] = json!("long-branch-ws");
    long_ws["name"] = json!("very-long-feature-workspace-name");
    long_ws["branch_or_change"] = json!("feat/very-long-branch-name-that-must-truncate");
    d.change(json!({"kind":"workspace_upserted","workspace":long_ws}));
    let mut long_thr = live_snapshot()["threads"][0].clone();
    long_thr["id"] = json!("LongTab");
    long_thr["workspace_id"] = json!("long-branch-ws");
    long_thr["title"] = json!("LongTab");
    d.change(json!({"kind":"thread_upserted","thread":long_thr}));
    d.wait("sidebar-thread-LongTab");
    d.click("sidebar-thread-LongTab");
    d.wait("tab-LongTab");
    d.primary("b");
    d.wait("stage-breadcrumb");
    d.click("stage-toggle-diff");
    d.cx.simulate_resize(size(px(820.), px(640.)));
    draw_frame(&mut d.cx);
    let (stage_min, breadcrumb, new_tab_min, menu_min, diff_min) = d.cx.update(|w, _| {
        (
            w.find("live-stage").bounds(),
            w.find("stage-breadcrumb").bounds(),
            w.find("stage-new-tab").bounds(),
            w.find("thread-menu").bounds(),
            w.find("stage-toggle-diff").bounds(),
        )
    });
    assert!(
        breadcrumb.right() <= new_tab_min.left()
            && new_tab_min.right() <= menu_min.left()
            && menu_min.right() <= diff_min.left()
            && diff_min.right() <= stage_min.right(),
        "collapsed-sidebar header must stay within minimum stage bounds: \
         stage={stage_min:?}, breadcrumb={breadcrumb:?}, new_tab={new_tab_min:?}, menu={menu_min:?}, diff={diff_min:?}"
    );
}
