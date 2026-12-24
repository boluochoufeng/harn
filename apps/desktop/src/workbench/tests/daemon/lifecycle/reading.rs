//! Exercises reader-only controls and visible outcomes against a local socket peer.
use super::*;
use gpui_kit::component::message_scroller::MessageScrollerState;

pub(super) fn list(d: &mut Desktop) -> Entity<MessageScrollerState> {
    d.cx.update(|_, cx| {
        let crate::workbench::WorkbenchContent::Live { reader, .. } = &d.view.read(cx).content
        else {
            panic!("live reader")
        };
        reader.scroller().clone()
    })
}

pub(super) fn prompt(seq: i64) -> Value {
    let mut e = milestone(seq, "user_message", json!({"text":format!("Prompt {seq}")}));
    e["turn_id"] = json!(format!("turn{seq}"));
    e
}
fn history(d: &mut Desktop, events: Vec<Value>, more: bool) {
    let req = d.request("thread.events");
    d.ok(req, json!({"events":events,"has_more":more}));
}

#[gpui_kit::test]
fn disclosure_search_opens_one_hit_and_escape_keeps_manual_changes(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    history(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text":"question"})),
            milestone(
                2,
                "tool_call",
                json!({"tool_call_id":"x","kind":"command_execution","input":{"kind":"command","command":"pwd"}}),
            ),
            milestone(
                3,
                "tool_result",
                json!({"tool_call_id":"x","kind":"command_execution","status":"completed","output":"\u{1b}[31mneedle\u{1b}[0m"}),
            ),
            milestone(
                4,
                "assistant_message",
                json!({"item_id":"a","text":"only commentary","phase":"commentary"}),
            ),
            milestone(
                5,
                "plan_updated",
                json!({"steps":[{"step":"needle again needle","status":"in_progress"}]}),
            ),
            milestone(6, "turn_completed", json!({"turn_id":"t"})),
        ],
        false,
    );
    d.assistant("only commentary");
    d.wait("view-work");
    assert!(!d.has("tool-x"));
    d.primary("f");
    d.wait("thread-find");
    d.input("needle");
    d.wait("output-x");
    d.key("enter");
    d.wait("live-plan-steps");
    assert!(!d.has("output-x"));
    d.key("shift-enter");
    d.wait("output-x");
    d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            assert!(v.reader_mut().unwrap().highlighted().is_some())
        })
    });
    d.click("output-x");
    d.cx.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("needle")
        )
    });
    d.click("find-next");
    d.wait("live-plan-steps");
    assert!(!d.has("output-x"));
    d.click("live-plan");
    d.key("escape");
    assert!(!d.has("thread-find"));
    assert!(!d.has("tool-x"));
    d.click("view-work");
    d.wait("tool-x");
    assert!(!d.has("output-x"));
}

#[gpui_kit::test]
fn find_composition_wins_before_escape_and_search_all_is_cancellable(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    history(&mut d, vec![prompt(3)], true);
    d.wait("load-earlier");
    d.primary("f");
    d.wait("find-earlier");
    d.cx.update(|w, cx| {
        let input = w.focused_input(cx).unwrap().as_input().unwrap().clone();
        input.update(cx, |state, cx| {
            state.replace_and_mark_text_in_range(None, "拼", None, w, cx)
        });
    });
    d.primary("f");
    d.key("escape");
    assert!(d.has("thread-find"));
    d.click("search-all");
    let first = d.request("thread.events");
    assert_eq!(
        first.params.as_ref().unwrap()["cursor"],
        json!({"kind":"before","seq":3})
    );
    d.ok(first, json!({"events":[prompt(2)],"has_more":true}));
    let second = d.request("thread.events");
    assert_eq!(
        second.params.as_ref().unwrap()["cursor"],
        json!({"kind":"before","seq":2})
    );
    d.click("cancel-search-all");
    d.wait("search-all");
    d.key("escape");
    assert!(!d.has("thread-find"));
}

#[gpui_kit::test]
fn manual_history_is_keyboard_accessible_and_restores_thread_anchor(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    history(&mut d, (4..=24).map(prompt).collect(), true);
    let list = list(&mut d);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "loaded list", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 21)
    });
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    d.wait("load-earlier");
    d.click("load-earlier");
    let req = d.request("thread.events");
    assert_eq!(
        req.params.as_ref().unwrap()["cursor"],
        json!({"kind":"before","seq":4})
    );
    d.ok(req, json!({"events":[prompt(3)],"has_more":true}));
    wait_until(
        &mut d.cx,
        WAIT_TIMEOUT,
        "shifted first visible turn",
        |cx| cx.update(|_, cx| list.read(cx).logical_scroll_top().item_ix == 1),
    );
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    d.wait("load-earlier");
    d.key("enter");
    let req = d.request("thread.events");
    d.ok(req, json!({"events":[prompt(2)],"has_more":true}));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "second prepend", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 23)
    });
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    d.wait("load-earlier");
    d.key("space");
    history(&mut d, vec![prompt(1)], false);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "all pages", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 24)
    });
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(5, cx)));
    draw_frame(&mut d.cx);
    let anchor = d.cx.update(|_, cx| list.read(cx).logical_scroll_top());
    d.wait("turn-rail");
    d.cx.update(|w, cx| w.hover("turn-rail", cx));
    draw_frame(&mut d.cx);
    d.contains("turn-summary-0", "Prompt 1");
    d.click("turn-summary-0");
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top().item_ix, 0));
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(5, cx)));
    draw_frame(&mut d.cx);
    d.click("tab-Review");
    history(&mut d, vec![], false);
    d.wait("live-empty-thread");
    d.click("tab-Build");
    draw_frame(&mut d.cx);
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top(), anchor));
}

#[gpui_kit::test]
fn completion_receipt_is_rechecked_and_superseded_once(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    history(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text":"question"})),
            milestone(2, "turn_completed", json!({"turn_id":"t"})),
        ],
        false,
    );
    d.wait("live-turn-t");
    d.cx.simulate_visibility_change(gpui_kit::WindowVisibility::Hidden);
    d.cx.update(|w, cx| {
        w.simulate_next_frame(cx);
    });
    assert!(d.requests.try_recv().is_err());
    d.cx.simulate_visibility_change(gpui_kit::WindowVisibility::Visible);
    draw_frame(&mut d.cx);
    d.cx.update(|w, cx| {
        assert!(w.is_window_active() && w.is_visible());
        w.simulate_next_frame(cx);
    });
    let req = d.request("thread.mark_read");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"thread_id":"Build","mode":{"kind":"visible_completion","completed_seq":2}})
    );
    d.ok(req, json!({"outcome":"superseded"}));
    for _ in 0..4 {
        draw_frame(&mut d.cx);
        d.cx.update(|w, cx| {
            w.simulate_next_frame(cx);
        });
    }
    assert!(d.requests.try_recv().is_err());
    let mut completed = milestone(4, "turn_completed", json!({"turn_id":"turn3"}));
    completed["turn_id"] = json!("turn3");
    d.push("event.appended", prompt(3));
    d.push("event.appended", completed);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "new receipt", |cx| {
        cx.update(|w, cx| {
            w.simulate_next_frame(cx);
            d.requests
                .try_recv()
                .is_ok_and(|r| r.params.unwrap()["mode"]["completed_seq"] == 4)
        })
    });
}

fn next_frame(d: &mut Desktop) {
    draw_frame(&mut d.cx);
    d.cx.update(|w, cx| w.simulate_next_frame(cx));
    d.cx.run_until_parked();
}

#[gpui_kit::test]
fn tall_turn_requires_the_outcome_and_breadcrumb_returns_to_prompt(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let md = "Long answer\n\n".repeat(65);
    history(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text":"Tall question"})),
            milestone(2, "assistant_message", json!({"item_id":"a","text":md})),
            milestone(3, "turn_completed", json!({"turn_id":"t"})),
        ],
        false,
    );
    d.assistant(&md);
    let list = list(&mut d);
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    next_frame(&mut d);
    assert!(d.requests.try_recv().is_err());
    d.cx.update(|_, cx| {
        list.update(cx, |s, cx| {
            let mut top = s.logical_scroll_top();
            top.offset_in_item = gpui_kit::px(350.);
            s.scroll_to_offset(top, cx)
        })
    });
    next_frame(&mut d);
    d.contains("live-breadcrumb", "Tall question");
    d.click("live-breadcrumb");
    next_frame(&mut d);
    d.cx.update(|_, cx| {
        assert_eq!(
            list.read(cx).logical_scroll_top().offset_in_item,
            gpui_kit::px(0.)
        )
    });
    assert!(d.requests.try_recv().is_err());
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_end(cx)));
    next_frame(&mut d);
    let req = d.request("thread.mark_read");
    d.ok(req, json!({"outcome":"marked_read"}));
    next_frame(&mut d);
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn activity_clock_only_notifies_its_owner_and_follows_the_tail(cx: &mut TestAppContext) {
    use std::{cell::Cell, rc::Rc};
    let mut d = Desktop::open_with_history(cx, true);
    let mut events: Vec<_> = (1..=24).map(prompt).collect();
    events.push(milestone(25, "user_message", json!({"text":"Active"})));
    history(&mut d, events, false);
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"running","turn_id":"t"}}));
    d.push("thread.stream_delta",json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","created_at_ms":42,"delta":{"kind":"assistant_message","item_id":"m","delta":"content"}}));
    d.contains("live-activity", "Writing");
    assert!(!d.has("live-jump"));
    let list = list(&mut d);
    let paints = Rc::new(Cell::new(0));
    let ticks = Rc::new(Cell::new(0));
    d.cx.run_until_parked();
    let _subscriptions = d.cx.update(|_, cx| {
        let paints = paints.clone();
        let view = d.view.clone();
        let obs = cx.observe(&view, move |_, _| paints.set(paints.get() + 1));
        let clock = view.update(cx, |v, cx| {
            v.reader_mut().unwrap().observe_clock(ticks.clone(), cx)
        });
        (obs, clock)
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    d.cx.run_until_parked();
    assert_eq!((paints.get(), ticks.get()), (0, 1));
    d.contains("live-activity", "Writing response · 1s");
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    d.wait("live-jump");
    d.click("live-jump");
    draw_frame(&mut d.cx);
    assert!(!d.has("live-jump"));
    d.push(
        "thread.status_changed",
        json!({"thread_id":"Build","workspace_id":"main","status":{"state":"idle"}}),
    );
    wait_until(&mut d.cx, WAIT_TIMEOUT, "idle", |cx| {
        cx.update(|w, _| w.try_find("live-activity").is_none())
    });
    let count = ticks.get();
    cx.executor().advance_clock(Duration::from_secs(2));
    d.cx.run_until_parked();
    assert_eq!(ticks.get(), count);
}

#[gpui_kit::test]
fn prompt_context_and_captured_edits_expand_independently(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let pills: Vec<_>=(0..3).map(|i|json!({"kind":"dom","id":i.to_string(),"label":format!("label{i}"),"payload":format!("excerpt{i}")})).collect();
    let changes:Vec<_>=(0..6).map(|i|json!({"path":format!("{i}.rs"),"change":{"kind":"create"},"diff":format!("+updated{i}")})).collect();
    history(
        &mut d,
        vec![
            milestone(
                1,
                "user_message",
                json!({"text":"short","context":{"body_text":"line\n".repeat(10),"attachments":pills}}),
            ),
            milestone(
                2,
                "tool_result",
                json!({"tool_call_id":"x","kind":"file_change","status":"completed","file_changes":changes}),
            ),
            milestone(3, "turn_completed", json!({"turn_id":"t"})),
        ],
        false,
    );
    d.contains("live-prompt-toggle", "Show all 10 lines");
    d.click("live-prompt-toggle");
    d.contains("live-prompt-toggle", "Collapse prompt");
    d.click("live-prompt-toggle");
    d.contains("edits-toggle", "Edited 6 files");
    assert!(!d.has("edit-file-5"));
    d.click("more-files");
    d.contains("edit-file-5", "5.rs");
    d.click("more-files");
    d.click("edits-toggle");
    assert!(!d.has("edit-file-0"));
    d.primary("f");
    d.input("updated5");
    d.contains("edit-file-5", "▾");
    d.key("escape");
    assert!(!d.has("edit-file-0"));
    d.primary("f");
    d.input("excerpt2");
    d.contains("live-prompt-toggle", "Collapse prompt");
    d.key("escape");
    d.contains("live-prompt-toggle", "Show all 10 lines");
}

#[gpui_kit::test]
fn active_work_limits_running_rows_and_never_hides_decisions(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let mut events = vec![
        milestone(1, "user_message", json!({"text":"Run commands"})),
        milestone(
            2,
            "reasoning",
            json!({"item_id":"r","summary_parts":["first","second"],"duration_ms":1500}),
        ),
        milestone(
            3,
            "tool_result",
            json!({"tool_call_id":"old","kind":"command_execution","status":"completed","output":"finished"}),
        ),
    ];
    for i in 4..8 {
        events.push(milestone(i,"tool_call",json!({"tool_call_id":i.to_string(),"kind":"command_execution","input":{"kind":"command","command":format!("task {i}")}})));
    }
    events.push(milestone(
        8,
        "approval_requested",
        json!({"approval_id":"a","action":{"kind":"file_change","changes":[]},"options":[]}),
    ));
    history(&mut d, events, false);
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"running","turn_id":"t"}}));
    d.contains("earlier-work", "2");
    d.contains("reasoning-toggle", "1.5s");
    assert!(d.has("tool-4") && d.has("tool-5") && d.has("tool-6"));
    assert!(!d.has("tool-7") && !d.has("tool-old"));
    d.click("tool-4");
    d.click("command-4");
    d.contains("command-4", "Copied");
    d.click("earlier-work");
    d.contains("tool-old", "Completed");
    d.click("work-toggle");
    assert!(!d.has("tool-4"));
    d.contains("approval-card", "Approval pending");
}

#[gpui_kit::test]
fn fenced_code_copy_has_temporary_feedback(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    history(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text":"sample"})),
            milestone(
                2,
                "assistant_message",
                json!({"item_id":"a","text":"```rust\nfn sample() {}\n```"}),
            ),
        ],
        false,
    );
    d.wait("copy-code");
    d.click("copy-code");
    d.contains("copy-code", "Copied");
    d.cx.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap().trim(),
            "fn sample() {}"
        )
    });
    cx.executor().advance_clock(Duration::from_millis(1201));
    d.contains("copy-code", "Copy code");
}

#[gpui_kit::test]
fn find_restores_pixel_offset_and_yields_to_the_palette(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let mut events = vec![
        milestone(1, "user_message", json!({"text":"Question"})),
        milestone(
            2,
            "assistant_message",
            json!({"item_id":"a","text":"**alpha** [beta](https://example.org)"}),
        ),
    ];
    events.extend((3..=35).map(prompt));
    history(&mut d, events, false);
    let list = list(&mut d);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "loaded list", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 34)
    });
    d.cx.update(|_, cx| {
        list.update(cx, |s, cx| {
            let mut top = s.logical_scroll_top();
            top.item_ix = 16;
            top.offset_in_item = gpui_kit::px(12.);
            s.scroll_to_offset(top, cx)
        })
    });
    draw_frame(&mut d.cx);
    let anchor = d.cx.update(|_, cx| list.read(cx).logical_scroll_top());
    d.primary("f");
    d.input("alpha beta");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "markdown hit", |cx| {
        cx.update(|_, cx| list.read(cx).logical_scroll_top().item_ix == 0)
    });
    let view = d.assistant("**alpha** [beta](https://example.org)");
    d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            assert_eq!(v.reader_mut().unwrap().highlighted(), Some(&view))
        })
    });
    d.primary("k");
    d.wait("command-palette");
    d.key("escape");
    d.closed();
    assert!(d.has("thread-find"));
    d.key("escape");
    assert!(!d.has("thread-find"));
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top(), anchor));
}

#[gpui_kit::test]
fn streaming_output_reuses_its_drawer_without_nested_copy_controls(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    history(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text":"check"})),
            milestone(
                2,
                "tool_call",
                json!({"tool_call_id":"x","kind":"command_execution","input":{"kind":"command","command":"pwd"}}),
            ),
        ],
        false,
    );
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"running","turn_id":"t"}}));
    let delta = |s: &str| json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","created_at_ms":42,"delta":{"kind":"tool_output","tool_call_id":"x","delta":s}});
    d.push("thread.stream_delta", delta("begin"));
    d.wait("tool-x");
    d.click("tool-x");
    d.wait("output-x");
    let view = d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            v.reader_mut().unwrap().drawer_view().unwrap().clone()
        })
    });
    assert!(!d.has("copy-code"));
    d.push("thread.stream_delta", delta(" end"));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "updated output", |cx| {
        cx.update(|_, cx| view.read(cx).rendered_text().as_str().contains("begin end"))
    });
    d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            assert_eq!(v.reader_mut().unwrap().drawer_view(), Some(&view))
        })
    });
    assert!(!d.has("copy-code"));
    d.push("event.appended",milestone(3,"tool_result",json!({"tool_call_id":"x","kind":"command_execution","status":"completed","output":"final output"})));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "persisted output", |cx| {
        cx.update(|_, cx| {
            view.read(cx)
                .rendered_text()
                .as_str()
                .contains("final output")
        })
    });
    assert!(!d.has("copy-code"));
}

#[gpui_kit::test]
fn simultaneously_visible_turns_have_separate_disclosure_scopes(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let mut first = prompt(1);
    let mut second = prompt(2);
    for e in [&mut first, &mut second] {
        e["payload"]["text"] = json!("line\n".repeat(9));
    }
    history(&mut d, vec![first, second], false);
    d.wait("live-turn-turn2");
    d.cx.update(|w, cx| w.within("live-turn-turn2").click("live-prompt-toggle", cx));
    draw_frame(&mut d.cx);
    d.cx.update(|w, _| {
        assert_eq!(
            w.within("live-turn-turn1")
                .find("live-prompt-toggle")
                .label(),
            Some("Show all 9 lines")
        );
        assert_eq!(
            w.within("live-turn-turn2")
                .find("live-prompt-toggle")
                .label(),
            Some("Collapse prompt")
        );
    });
}

#[gpui_kit::test]
fn scrolling_to_the_handoff_preamble_clears_a_tall_prompt_breadcrumb(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let mut handoff = milestone(1, "handoff_in", json!({"summary":"Handoff"}));
    handoff["turn_id"] = Value::Null;
    let md = "Long answer\n\n".repeat(55);
    history(
        &mut d,
        vec![
            handoff,
            milestone(2, "user_message", json!({"text":"Tall question"})),
            milestone(3, "assistant_message", json!({"item_id":"a","text":md})),
        ],
        false,
    );
    d.assistant(&md);
    let list = list(&mut d);
    d.cx.update(|_, cx| {
        list.update(cx, |s, cx| {
            let mut top = s.logical_scroll_top();
            top.item_ix = 1;
            top.offset_in_item = gpui_kit::px(350.);
            s.scroll_to_offset(top, cx)
        })
    });
    next_frame(&mut d);
    d.contains("live-breadcrumb", "Tall question");
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    next_frame(&mut d);
    assert!(!d.has("live-breadcrumb"));
}

#[gpui_kit::test]
fn quiet_clock_resumes_on_a_delta_with_the_same_provider_time(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    history(
        &mut d,
        vec![milestone(1, "user_message", json!({"text":"start"}))],
        false,
    );
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"running","turn_id":"t"}}));
    let fragment = |s: &str| json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","created_at_ms":42,"delta":{"kind":"assistant_message","item_id":"m","delta":s}});
    d.push("thread.stream_delta", fragment("content"));
    d.contains("live-activity", "Writing response · 0s");
    cx.executor().advance_clock(Duration::from_secs(10));
    d.cx.run_until_parked();
    d.contains(
        "live-activity",
        "Waiting for agent · Last update 10s ago · 10s",
    );
    d.push("thread.stream_delta", fragment(" again"));
    d.contains("live-activity", "Writing response · 10s");
    cx.executor().advance_clock(Duration::from_secs(9));
    d.cx.run_until_parked();
    d.contains("live-activity", "Writing response · 19s");
}

#[gpui_kit::test]
fn manual_page_error_and_empty_completion_release_the_saved_anchor(cx: &mut TestAppContext) {
    fn has_anchor(d: &mut Desktop) -> bool {
        d.cx.update(|_, cx| {
            d.view
                .update(cx, |v, _| v.reader_mut().unwrap().has_anchor())
        })
    }
    let mut d = Desktop::open_with_history(cx, true);
    history(&mut d, vec![prompt(5)], true);
    d.wait("load-earlier");
    d.click("load-earlier");
    let req = d.request("thread.events");
    assert!(has_anchor(&mut d));
    d.error(req, RpcErrorKind::NotFound);
    d.wait("live-history-error");
    assert!(!has_anchor(&mut d));
    d.click("live-history-retry");
    history(&mut d, vec![prompt(4)], true);
    d.contains("load-earlier", "Load earlier history");
    d.click("load-earlier");
    assert!(has_anchor(&mut d));
    history(&mut d, vec![], false);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "exhausted history", |cx| {
        cx.update(|w, _| w.try_find("load-earlier").is_none())
    });
    assert!(!has_anchor(&mut d));
}

#[gpui_kit::test]
fn stress_thousand_step_sliding_window_keeps_output_drawers_lazy(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let mut events = vec![milestone(
        1,
        "user_message",
        json!({"text":"many commands"}),
    )];
    for i in 0..1000 {
        events.push(milestone(i+2,"tool_result",json!({"tool_call_id":i.to_string(),"kind":"command_execution","status":"completed","output":"captured"})));
    }
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"running","turn_id":"t"}}));
    history(&mut d, events, false);
    d.contains("earlier-work", "1000");
    assert!(!d.has("tool-0") && !d.has("tool-999"));
    let has_drawer = |d: &mut Desktop| {
        d.cx.update(|_, cx| {
            d.view
                .update(cx, |v, _| v.reader_mut().unwrap().drawer_view().is_some())
        })
    };
    assert!(!has_drawer(&mut d));
    let start = Instant::now();
    d.click("earlier-work");
    let elapsed = start.elapsed();
    assert!(!has_drawer(&mut d));
    assert!(elapsed < Duration::from_secs(3));
    eprintln!("1000 settled steps expanded in {elapsed:?}, zero materialized drawers");
    let list = list(&mut d);
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(0, cx)));
    d.wait("tool-0");
    d.click("tool-0");
    d.wait("output-0");
    assert!(has_drawer(&mut d));
    assert!(!d.has("output-1"));
}

#[gpui_kit::test]
fn escape_from_focused_find_input_cancels_ime_first_then_closes_find_and_restores_anchor(
    cx: &mut TestAppContext,
) {
    use gpui_kit::EntityInputHandler as _;

    let mut d = Desktop::open_with_history(cx, true);
    let mut assistant = milestone(
        2,
        "assistant_message",
        json!({"item_id":"a","text":"needle target"}),
    );
    assistant["turn_id"] = json!("turn1");
    let mut events = vec![prompt(1), assistant];
    events.extend((3..=30).map(prompt));
    history(&mut d, events, false);
    let list = list(&mut d);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "loaded list", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 29)
    });
    d.cx.update(|_, cx| {
        list.update(cx, |s, cx| {
            let mut top = s.logical_scroll_top();
            top.item_ix = 15;
            top.offset_in_item = gpui_kit::px(10.);
            s.scroll_to_offset(top, cx)
        })
    });
    draw_frame(&mut d.cx);
    let anchor = d.cx.update(|_, cx| list.read(cx).logical_scroll_top());

    d.primary("f");
    d.input("needle");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "find jumped to hit", |cx| {
        cx.update(|_, cx| list.read(cx).logical_scroll_top().item_ix == 0)
    });

    // While the find input holds an active IME composition, Escape only unmarks text.
    let input = d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            v.reader_mut().unwrap().find_input().unwrap().clone()
        })
    });
    d.cx.update(|w, cx| {
        input.update(cx, |state, cx| {
            state.replace_and_mark_text_in_range(None, "zhong", None, w, cx);
        });
    });
    d.key("escape");
    assert!(d.has("thread-find"));
    assert!(!d.cx.update(|_, cx| input.read(cx).is_composing()));

    // Once composition ends, Escape while focused inside the find input closes find and restores anchor.
    d.key("escape");
    assert!(!d.has("thread-find"));
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top(), anchor));
}

#[gpui_kit::test]
fn empty_tool_output_skips_drawer_allocation_and_footer_copy_uses_assistant_reply(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open_with_history(cx, true);
    history(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text": "run quiet check"})),
            milestone(
                2,
                "tool_call",
                json!({"tool_call_id": "quiet", "kind": "command_execution", "input": {"kind": "command", "command": "true"}}),
            ),
            milestone(
                3,
                "tool_result",
                json!({"tool_call_id": "quiet", "kind": "command_execution", "status": "completed", "output": ""}),
            ),
            milestone(
                4,
                "assistant_message",
                json!({"item_id": "c1", "text": "checking", "phase": "commentary"}),
            ),
            milestone(
                5,
                "assistant_message",
                json!({"item_id": "f1", "text": "All checks passed."}),
            ),
            milestone(6, "turn_completed", json!({"turn_id": "t"})),
        ],
        false,
    );
    d.wait("view-work");
    d.click("view-work");
    d.wait("tool-quiet");
    d.click("tool-quiet");
    d.wait("command-quiet");
    assert!(!d.has("output-quiet"));
    let has_drawer = d.cx.update(|_, cx| {
        d.view
            .update(cx, |v, _| v.reader_mut().unwrap().drawer_view().is_some())
    });
    assert!(
        !has_drawer,
        "expanding a tool with empty output must not materialize an empty TextView drawer"
    );

    d.wait("copy-turn-1");
    d.click("copy-turn-1");
    d.cx.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
            Some("All checks passed.")
        );
    });
}

#[gpui_kit::test]
fn settings_suspends_visible_completion_receipts_until_dismissal(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    d.primary(",");
    history(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text":"question"})),
            milestone(2, "turn_completed", json!({"turn_id":"t"})),
        ],
        false,
    );
    d.wait("live-turn-t");
    next_frame(&mut d);
    assert!(d.requests.try_recv().is_err());
    d.key("escape");
    next_frame(&mut d);
    let req = d.request("thread.mark_read");
    assert_eq!(req.params.unwrap()["mode"]["completed_seq"], 2);
}
