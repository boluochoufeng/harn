//! Exercises live Markdown updates and virtual row identity across page boundaries.

use super::*;
use crate::timeline::StreamItemKey;
use gpui_kit::TestAppContext;
use harn_protocol::{
    EventSeq, ThreadEventCursor, ThreadEventsResult, ThreadStreamDeltaNotification,
};
use serde_json::json;

fn thread() -> Thread {
    serde_json::from_value(json!({
        "id":"thread","workspace_id":"workspace","title":"Live","provider_instance_id":"provider",
        "hold_auto_wake":false,"role":{"kind":"user"},"status":{"state":"running","turn_id":"turn10"},
        "total_input_tokens":0,"total_output_tokens":0,"created_at_ms":1,"updated_at_ms":1
    })).unwrap()
}

fn page(
    store: &mut ThreadTimelineStore,
    thread: &Thread,
    cursor: ThreadEventCursor,
    seqs: std::ops::RangeInclusive<i64>,
) {
    let events = seqs
        .map(|seq| {
            serde_json::from_value(json!({
                "thread_id":"thread","turn_id":format!("turn{seq}"),"seq":seq,
                "created_at_ms":seq,"kind":"user_message","payload":{"text":"prompt"}
            }))
            .unwrap()
        })
        .collect();
    store
        .page(
            &thread.id,
            cursor,
            EventSeq::ZERO,
            ThreadEventsResult {
                events,
                has_more: true,
            },
        )
        .unwrap();
}

fn push(store: &mut ThreadTimelineStore, thread: &Thread, part: &str) {
    let delta: ThreadStreamDeltaNotification = serde_json::from_value(json!({
        "thread_id":"thread","workspace_id":"workspace","turn_id":"turn10","created_at_ms":11,
        "delta":{"kind":"assistant_message","item_id":"reply","delta":part}
    }))
    .unwrap();
    store.deltas(|_| Some(&thread.status), [delta]);
}

#[gpui_kit::test]
fn pending_markdown_parse_follows_the_turn_through_prepend(cx: &mut TestAppContext) {
    let chunk = "**long** answer\n\n".repeat(1024);
    let (reader, view, key) = cx.update(|cx| {
        gpui_kit::init(cx);
        let thread = thread();
        let mut store = ThreadTimelineStore::default();
        page(&mut store, &thread, ThreadEventCursor::Latest, 10..=10);
        push(&mut store, &thread, "start\n\n");
        let mut reader = LiveReader::new(cx);
        reader.sync(Some(&thread), &store, true, 700., cx);
        let key = (
            TurnKey::Turn("turn10".parse().unwrap()),
            BlockKey::Item(StreamItemKey::Assistant("reply".into())),
        );
        let scroller = reader.scroller.clone();
        scroller.update(cx, |_, cx| {
            drop(reader.markdown(key.clone(), "start\n\n", false, HarnPalette::dark(), cx));
        });
        let view = reader.assistant_view().unwrap();
        for part in [chunk.as_str(), "final"] {
            push(&mut store, &thread, part);
            reader.sync(Some(&thread), &store, true, 700., cx);
        }
        assert_eq!(view.read(cx).rendered_text().source(), "start\n\n");
        assert!(reader.sources[&key]._parsed.is_some());
        page(
            &mut store,
            &thread,
            ThreadEventCursor::Before {
                seq: EventSeq::new(10),
            },
            7..=9,
        );
        reader.sync(Some(&thread), &store, true, 700., cx);
        assert_eq!(reader.positions.borrow()[&key.0], 3);
        assert_eq!(scroller.read(cx).item_count(), 4);
        (reader, view, key)
    });
    let measured = Rc::new(std::cell::Cell::new(false));
    let _observer = cx.update(|cx| {
        let measured = measured.clone();
        cx.observe(&reader.scroller, move |_, _| measured.set(true))
    });
    cx.run_until_parked();
    assert!(
        measured.get(),
        "completed parsing must invalidate the shifted row"
    );
    cx.update(|cx| {
        let expected = format!("start\n\n{chunk}final");
        assert_eq!(view.read(cx).rendered_text().source(), expected);
        assert_eq!(reader.views[&key], view);
        assert_eq!(reader.active_row, Some(3));
    });
}

#[gpui_kit::test]
fn prepend_preserves_anchor_and_only_invalidates_the_old_boundary(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let mut thread = thread();
        thread.status = ThreadStatus::Ready;
        let mut store = ThreadTimelineStore::default();
        let mut reader = LiveReader::new(cx);
        page(&mut store, &thread, ThreadEventCursor::Latest, 4..=10);
        reader.sync(Some(&thread), &store, true, 700., cx);
        reader
            .scroller
            .update(cx, |list, cx| assert!(list.scroll_to_item(2, cx)));
        let anchor = reader.scroller.read(cx).logical_scroll_top();
        let previous = reader.rows.clone();
        page(
            &mut store,
            &thread,
            ThreadEventCursor::Before {
                seq: EventSeq::new(4),
            },
            1..=3,
        );
        reader.sync(Some(&thread), &store, true, 700., cx);
        let shifted = reader.scroller.read(cx).logical_scroll_top();
        assert_eq!(shifted.item_ix, anchor.item_ix + 3);
        assert_eq!(shifted.offset_in_item, anchor.offset_in_item);
        assert!(Arc::ptr_eq(
            &reader.rows[shifted.item_ix],
            &previous[anchor.item_ix]
        ));
        assert_eq!(
            changed_turns(&previous, &reader.rows, 3).collect::<Vec<_>>(),
            [3]
        );
    });
}

#[test]
fn tool_and_agent_labels_describe_the_outcome() {
    assert_eq!(tool_status(ToolCallStatus::Completed), "Completed");
    assert_eq!(tool_status(ToolCallStatus::Declined), "Declined");
    assert_eq!(tool_status(ToolCallStatus::Failed), "Failed");
    assert_eq!(tool_status(ToolCallStatus::Cancelled), "Cancelled");
    assert_eq!(
        agent_activity(SubAgentActivityKind::Started),
        "Agent started"
    );
    assert_eq!(
        agent_activity(SubAgentActivityKind::Interacted),
        "Message exchanged"
    );
    assert_eq!(
        agent_activity(SubAgentActivityKind::Interrupted),
        "Agent interrupted"
    );
    assert_eq!(
        agent_activity(SubAgentActivityKind::Completed),
        "Agent completed"
    );
}

#[gpui_kit::test]
fn a_live_append_does_not_consume_the_pending_prepend_anchor(cx: &mut TestAppContext) {
    cx.update(|cx|{
        let thread=thread();
        let mut store=ThreadTimelineStore::default();
        let mut reader=LiveReader::new(cx);
        page(&mut store,&thread,ThreadEventCursor::Latest,4..=10);
        reader.sync(Some(&thread),&store,true,700.,cx);
        reader.scroller.update(cx,|s,cx|s.scroll_to_item(1,cx));
        reader.remember_anchor(cx);
        let saved=reader.position(cx);
        store.appended(serde_json::from_value(json!({
            "thread_id":"thread","workspace_id":"workspace","turn_id":"turn10","created_at_ms":11,"seq":11,
            "kind":"turn_started","payload":{"turn_id":"turn10"}
        })).unwrap()).unwrap();
        reader.sync(Some(&thread),&store,true,700.,cx);
        assert_eq!(reader.anchor.as_ref(),Some(&saved));
        page(&mut store,&thread,ThreadEventCursor::Before{seq:EventSeq::new(4)},1..=3);
        reader.sync(Some(&thread),&store,true,700.,cx);
        assert_eq!(reader.position(cx),saved);
        assert!(reader.anchor.is_none());
    });
}

#[gpui_kit::test]
fn reasoning_preview_ignores_metadata_and_hidden_steps_but_yields_to_visible_activity(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        let reader = LiveReader::new(cx);
        let turn = TurnKey::Turn("active".parse().unwrap());
        let usage = EventPayload::UsageReported(harn_protocol::UsageReportedEvent {
            provider_session_id: None,
            usage: Default::default(),
            delta_input_tokens: 1,
            delta_output_tokens: 2,
        });
        let started = EventPayload::TurnStarted(harn_protocol::TurnStartedEvent {
            turn_id: "active".parse().unwrap(),
        });
        let mut blocks = vec![
            Block {
                key: BlockKey::Item(StreamItemKey::Reasoning("r".into())),
                live: None,
                event: None,
            },
            Block {
                key: BlockKey::Event(EventSeq::new(2)),
                live: None,
                event: Some(&usage),
            },
            Block {
                key: BlockKey::Event(EventSeq::new(3)),
                live: None,
                event: Some(&started),
            },
            Block {
                key: BlockKey::Item(StreamItemKey::ToolOutput("folded".into())),
                live: None,
                event: None,
            },
        ];
        let mut rail = Rail::new(&reader, &turn, None, &blocks, true);
        assert_eq!(rail.latest_activity(&blocks, None), Some(0));
        rail.show_earlier = true;
        assert_eq!(rail.latest_activity(&blocks, None), Some(3));
        blocks.push(Block {
            key: BlockKey::Item(StreamItemKey::Assistant("a".into())),
            live: None,
            event: None,
        });
        assert_eq!(rail.latest_activity(&blocks, None), Some(4));
    });
}

#[test]
fn error_cards_distinguish_login_actions_from_install_hints() {
    for (action, command) in [
        (
            json!({"kind":"run_command","command":"codex login"}),
            Some("codex login"),
        ),
        (json!({"kind":"open_cli","command":"qwen"}), Some("qwen")),
        (json!({"kind":"follow_provider_instructions"}), None),
    ] {
        let err = serde_json::from_value(json!({
            "code":"authentication_required","message":"Signed out","transient":false,
            "auth_guidance":{"instructions":"Sign in to this account.","action":action}
        }))
        .unwrap();
        let card = error_card_text(&err);
        assert_eq!(card.heading, "Login required");
        assert_eq!(card.instructions, Some("Sign in to this account."));
        assert_eq!(card.command, command);
    }

    let err = serde_json::from_value(json!({
        "code":"driver_unavailable","message":"CLI missing","transient":false,
        "install_hint":"Install the Codex CLI."
    }))
    .unwrap();
    let card = error_card_text(&err);
    assert_eq!(card.heading, "Agent CLI unavailable");
    assert_eq!(card.instructions, Some("Install the Codex CLI."));
    assert_eq!(card.command, None);
}
