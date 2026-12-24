//! Verifies return history and delivery navigation over an independently paged socket.

use super::*;
use crate::conversation::ReadingAnchor;
use crate::review::{DiffAnchorSide, ReviewPanelAction};
use crate::workbench::WorkbenchContent;
use annotations::{note, pending};

const TREE: &str = "working_tree";

fn receiving(mut event: Value) -> Value {
    event["thread_id"] = json!("Review");
    event
}

fn backlink(status: &str, scope: &str) -> Value {
    let mut a = note("link");
    a["status"] = json!(status);
    a["scope"] = json!(scope);
    a["sent_thread_id"] = json!("Review");
    a["sent_turn_id"] = json!("t");
    a
}

impl Desktop {
    fn page_request(&mut self, thread: &str, cursor: Value) -> RpcRequest {
        let req = self.request("thread.events");
        let params = req.params.as_ref().unwrap();
        assert_eq!(params["thread_id"], thread);
        assert_eq!(params["cursor"], cursor);
        req
    }

    pub(super) fn receipt_page(&mut self, turn: &str) {
        let page = self.page_request("Build", json!({"kind":"after","seq":42}));
        let mut message = milestone(43, "user_message", json!({"text":"Review these notes"}));
        message["turn_id"] = json!(turn);
        self.ok(page, json!({"events":[message],"has_more":false}));
        self.landed();
    }

    fn landed(&mut self) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, "receiving message", |cx| {
            cx.update(|_, cx| {
                let view = self.view.read(cx);
                view.navigation.target.is_none() && view.navigation.unavailable.is_none()
            })
        });
        draw_frame(&mut self.cx);
        assert!(!self.has("navigation-turn-error"));
    }

    fn pending_jump(&mut self) {
        self.cx
            .update(|_, cx| assert!(self.view.read(cx).navigation.target.is_some()));
        assert!(!self.has("navigation-turn-error"));
    }

    fn reading_anchor(&mut self) -> ReadingAnchor {
        self.cx.update(|_, cx| {
            let v = self.view.read(cx);
            let WorkbenchContent::Live { reader, .. } = &v.content else {
                panic!("live reader")
            };
            reader
                .capture_anchor(v.daemon_state().navigation.active_thread().unwrap(), cx)
                .unwrap()
        })
    }

    fn verify_origin(&mut self, anchor: ReadingAnchor) {
        self.active_thread("Build");
        self.gone("harn-diff-panel");
        draw_frame(&mut self.cx);
        assert_eq!(self.text(), "unfinished");
        self.wait("chip-0");
        assert_eq!(self.reading_anchor(), anchor);
        assert!(!self.has("jump-back"));
        self.cx
            .update(|w, cx| assert!(neutral(self.view.read(cx)).is_focused(w)));
    }

    fn partial_page(&mut self, request: RpcRequest) -> RpcRequest {
        // A newer complete turn suppresses automatic tail expansion.
        let mut events = vec![receiving(milestone(
            55,
            "assistant_message",
            json!({"item_id":"tail","text":"last block"}),
        ))];
        events.extend((56..80).map(|seq| receiving(reading::prompt(seq))));
        self.ok(request, json!({"events":events,"has_more":true}));
        let page = self.page_request("Review", json!({"kind":"before","seq":55}));
        self.pending_jump();
        page
    }

    fn deliver_prompt(&mut self, page: RpcRequest) {
        let mut prompt = receiving(review::attachments().remove(0));
        prompt["seq"] = json!(43);
        self.ok(page, json!({"events":[prompt],"has_more":true}));
        self.landed();
        self.wait("prompt-attachment-0");
        let list = reading::list(self);
        self.cx
            .update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top().item_ix, 0));
    }
}

fn reading_origin(cx: &mut TestAppContext) -> (Desktop, ReadingAnchor) {
    let mut events = review::edits();
    events.extend((3..32).map(reading::prompt));
    let mut d = review::open(cx, events);
    d.input("unfinished");
    d.paste("source".repeat(900));
    d.wait("chip-0");
    let list = reading::list(&mut d);
    d.cx.update(|_, cx| {
        list.update(cx, |s, cx| {
            let mut top = s.logical_scroll_top();
            top.item_ix = 0;
            top.offset_in_item = px(12.);
            s.scroll_to_offset(top, cx)
        })
    });
    d.wait("edits-review-btn");
    let anchor = d.reading_anchor();
    assert!(matches!(anchor, ReadingAnchor::Anchored { .. }));
    d.click("edits-review-btn");
    d.full(TREE, 2);
    d.contains("jump-back", "Back to Build");
    (d, anchor)
}

#[gpui_kit::test]
fn linked_inspector_returns_to_the_detached_draft(cx: &mut TestAppContext) {
    let (mut d, anchor) = reading_origin(cx);
    d.click("jump-back");
    d.verify_origin(anchor);
    d.wire_barrier();
}

#[gpui_kit::test]
fn delivered_notes_and_attention_unwind_with_inspector_and_draft(cx: &mut TestAppContext) {
    let (mut d, anchor) = reading_origin(cx);
    let mut third = live_snapshot()["threads"][0].clone();
    third["id"] = json!("Next");
    third["title"] = json!("Next");
    d.change(json!({"kind":"thread_upserted","thread":third}));
    d.wait("tab-Next");
    d.panel(ReviewPanelAction::Refresh);
    d.full(TREE, 2);
    d.notes("live", json!([note("link")]), json!([]));
    d.click("diff-send-notes-btn");
    d.click("batch-target-Review");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    assert_eq!(req.params.as_ref().unwrap()["target_thread_id"], "Review");
    let a = backlink("sent", TREE);
    d.ok(
        req,
        json!({"turn_id":"t","event_seq":43,"sent_count":1,"annotations":[a]}),
    );
    let latest = d.page_request("Review", json!({"kind":"latest"}));
    d.notes("skip", json!([a]), json!([]));
    let page = d.partial_page(latest);
    d.deliver_prompt(page);
    d.click("prompt-attachment-0");
    d.click("prompt-attachment-open-diff");
    d.full(TREE, 2);
    d.click("diff-target-switch-scope");
    d.full("against_base", 4);
    d.check_highlight(Some(DiffAnchorSide::Old));
    d.contains("jump-back", "Back to Build");
    d.primary("j");
    d.active_thread("Next");
    let req = d.page_request("Next", json!({"kind":"latest"}));
    d.ok(req, json!({"events":[],"has_more":false}));
    d.gone("harn-diff-panel");
    d.contains("jump-back", "Back to Review");
    d.primary("[");
    d.active_thread("Review");
    d.full("against_base", 4);
    d.contains("diff-target-banner", "Target located");
    d.check_highlight(Some(DiffAnchorSide::Old));
    d.contains("jump-back", "Back to Build");
    d.primary("[");
    d.verify_origin(anchor);
    d.wire_barrier();
}

#[gpui_kit::test]
fn explicit_backlink_returns_to_the_linked_inspector_before_the_draft(cx: &mut TestAppContext) {
    let (mut d, anchor) = reading_origin(cx);
    d.panel(ReviewPanelAction::Refresh);
    d.full(TREE, 2);
    d.notes("live", json!([backlink("resolved", TREE)]), json!([]));
    d.click("diff-note-link-view");
    let latest = d.page_request("Review", json!({"kind":"latest"}));
    let page = d.partial_page(latest);
    d.deliver_prompt(page);
    d.primary("[");
    d.full(TREE, 2);
    d.wait("diff-note-link-view");
    d.click("jump-back");
    d.verify_origin(anchor);
    d.wire_barrier();
}

#[gpui_kit::test]
fn reconciled_send_follows_the_receipt_only_once(cx: &mut TestAppContext) {
    let mut d = annotations::open(cx, json!([note("held")]));
    d.click("diff-send-notes-btn");
    d.click("batch-send-submit");
    let send = d.request("annotation.send_batch");
    d.click("batch-check-status");
    let query = d.request("annotation.reconcile_batch");
    d.ok(
        query,
        json!({"state":"sent","turn_id":"received","event_seq":43,"annotation_ids":["held"]}),
    );
    d.empty_notes("skip");
    d.receipt_page("received");
    d.click("jump-back");
    d.full(TREE, 2);
    d.ok(
        send,
        json!({"turn_id":"received","event_seq":43,"sent_count":1,"annotations":[]}),
    );
    d.empty_notes("skip");
    d.wire_barrier();
    d.wait("harn-diff-panel");
    assert!(!d.has("jump-back"));
}

#[gpui_kit::test]
fn persisted_inline_link_waits_through_history_errors_and_partial_turns(cx: &mut TestAppContext) {
    let mut d = annotations::open(cx, json!([backlink("sent", TREE)]));
    d.click("diff-note-link-view");
    let latest = d.page_request("Review", json!({"kind":"latest"}));
    let page = d.partial_page(latest);
    d.error(page, RpcErrorKind::NotFound);
    d.wait("live-history-error");
    d.pending_jump();
    d.click("live-history-retry");
    let retry = d.page_request("Review", json!({"kind":"before","seq":55}));
    let mid = receiving(milestone(
        48,
        "assistant_message",
        json!({"item_id":"mid","text":"middle"}),
    ));
    d.ok(retry, json!({"events":[mid],"has_more":true}));
    let earlier = d.page_request("Review", json!({"kind":"before","seq":48}));
    d.pending_jump();
    d.deliver_prompt(earlier);
    d.click("jump-back");
    d.active_thread("Build");
    d.full(TREE, 2);
    d.wait("diff-note-link-view");
    d.wire_barrier();
}

#[gpui_kit::test]
fn resolved_outside_link_reports_only_exhausted_history(cx: &mut TestAppContext) {
    let mut d = annotations::open(cx, json!([backlink("resolved", "against_base")]));
    d.wait("diff-outside-link");
    d.click("diff-note-link-view");
    let latest = d.page_request("Review", json!({"kind":"latest"}));
    let page = d.partial_page(latest);
    d.ok(page, json!({"events":[],"has_more":false}));
    d.contains(
        "navigation-turn-error",
        "Receiving message is no longer available.",
    );
    d.click("navigation-dismiss-error");
    d.gone("navigation-turn-error");
    d.wire_barrier();
}

#[gpui_kit::test]
fn search_and_tab_selection_cancel_pending_links(cx: &mut TestAppContext) {
    let mut d = annotations::open(cx, json!([backlink("resolved", TREE)]));
    d.click("diff-note-link-view");
    let latest = d.page_request("Review", json!({"kind":"latest"}));
    let page = d.partial_page(latest);
    d.primary("f");
    d.wait("thread-find");
    d.cx.update(|_, cx| assert!(d.view.read(cx).navigation.target.is_none()));
    d.ok(
        page,
        json!({"events":[receiving(reading::prompt(47))],"has_more":true}),
    );
    d.key("escape");
    d.primary("[");
    d.full(TREE, 2);
    d.click("diff-note-link-view");
    let page = d.page_request("Review", json!({"kind":"before","seq":47}));
    d.click("tab-Build");
    d.cx.update(|_, cx| assert!(d.view.read(cx).navigation.target.is_none()));
    d.ok(page, json!({"events":[],"has_more":false}));
    d.wire_barrier();
    assert!(!d.has("jump-back") && !d.has("navigation-turn-error"));
}

#[gpui_kit::test]
fn foreign_inspection_aligns_receipt_and_handles_deleted_threads(cx: &mut TestAppContext) {
    let mut d = annotations::open(cx, json!([]));
    let mut deleted = pending("uncertain", "deleted");
    deleted["target_thread_id"] = json!("deleted");
    let mut inspect = pending("uncertain", "inspect");
    inspect["turn_id"] = json!("received");
    d.panel(ReviewPanelAction::Refresh);
    d.full(TREE, 2);
    d.notes("skip", json!([note("held")]), json!([deleted, inspect]));
    d.click("batch-inspect-deleted");
    d.contains(
        "diff-annotation-notice",
        "The target thread is no longer available.",
    );
    d.click("batch-inspect-inspect");
    d.wait("live-recovery");
    d.pending_jump();
    d.receipt_page("received");
    d.wait("live-turn-received");
    d.contains("jump-back", "Back to Build");
    d.wire_barrier();
}

#[gpui_kit::test]
fn manual_selection_and_catalog_pruning_update_recovery_priority(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    let mut next = live_snapshot()["threads"][0].clone();
    next["id"] = json!("Next");
    next["title"] = json!("Next");
    d.change(json!({"kind":"thread_upserted","thread":next}));
    d.wait("tab-Next");
    d.primary("j");
    d.primary("j");
    d.active_thread("Next");
    d.contains("jump-back", "Back to Review");
    d.change(json!({"kind":"thread_removed","thread_id":"Review","workspace_id":"main","detached_child_ids":[]}));
    d.contains("jump-back", "Back to Build");
    d.cx.update(|_, cx| {
        assert_eq!(
            d.view
                .read(cx)
                .daemon_state()
                .navigation
                .jump_thread()
                .unwrap()
                .as_str(),
            "Build"
        )
    });
    d.primary("1");
    assert!(!d.has("jump-back"));
    d.primary("j");
    d.click("ws-row-child");
    assert!(!d.has("jump-back"));
    d.cx.update(|_, cx| {
        assert!(
            d.view
                .read(cx)
                .daemon_state()
                .navigation
                .jump_thread()
                .is_none()
        )
    });
}

#[gpui_kit::test]
fn diff_focus_isolates_the_background_question(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ask(interaction::steps());
    d.click("stage-toggle-diff");
    d.wait("harn-diff-panel");
    d.cx.update(|_, cx| assert_eq!(d.view.read(cx).layout.focused_pane(), PaneId::Diff));
    for key in ["down", "up", "right", "left", "1", "2", "9", "enter"] {
        d.key(key);
    }
    d.primary("enter");
    cx.executor().advance_clock(Duration::from_millis(200));
    d.wait("question-0");
    d.contains("question-choice-0-0", "1  One");
    d.contains("question-choice-0-1", "2  Two");
    assert!(!d.has("question-error-0"));
    d.wire_barrier();
}

#[gpui_kit::test]
fn returning_to_a_long_turn_realigns_the_visible_block_after_reflow(cx: &mut TestAppContext) {
    let mut events = vec![milestone(
        1,
        "user_message",
        json!({"text":"Explain the changes."}),
    )];
    for seq in 2..=14 {
        events.push(milestone(seq, "assistant_message", json!({
            "item_id":format!("part-{seq}"),"text":format!("Section {seq}\n\n{}", "A change in the reading width should preserve this paragraph. ".repeat(7))
        })));
    }
    let mut d = review::open(cx, events);
    let list = reading::list(&mut d);
    d.wait("live-turn-t");
    d.cx.update(|_, cx| {
        list.update(cx, |s, cx| {
            let mut top = s.logical_scroll_top();
            top.item_ix = 0;
            top.offset_in_item = px(715.);
            s.scroll_to_offset(top, cx)
        })
    });
    draw_frame(&mut d.cx);
    let ReadingAnchor::Anchored {
        block: Some(original),
        offset_in_item: before,
        ..
    } = d.reading_anchor()
    else {
        panic!("a tall turn must expose a visible block");
    };
    d.primary("j");
    let page = d.request("thread.events");
    d.ok(page, json!({"events":[],"has_more":false}));
    d.wait("live-empty-thread");
    d.cx.simulate_resize(size(px(820.), px(640.)));
    d.primary("[");
    d.active_thread("Build");
    d.cx.update(|w, cx| w.simulate_next_frame(cx));
    draw_frame(&mut d.cx);
    let ReadingAnchor::Anchored {
        block: Some(restored),
        offset_in_item: after,
        ..
    } = d.reading_anchor()
    else {
        panic!("return must retain the detached reading block");
    };
    assert_eq!(restored.0, original.0);
    assert!((restored.1 - original.1).abs() < 1.);
    assert_ne!(before, after);
}

#[gpui_kit::test]
fn draft_canvas_restores_local_input_and_resets_on_explicit_creation(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("stage-new-tab");
    d.ready_editor();
    d.input("local draft");
    d.primary("j");
    d.contains("jump-back", "Back to New thread");
    d.primary("[");
    assert_eq!(d.text(), "local draft");
    d.cx.update(|w, cx| {
        assert!(
            d.view
                .read(cx)
                .daemon_state()
                .navigation
                .active_thread()
                .is_none()
        );
        assert!(w.has_focused_input(cx));
    });
    d.primary("j");
    d.click("stage-new-tab");
    assert!(!d.has("jump-back"));
}

#[gpui_kit::test]
fn nested_attention_restores_turn_file_filter_and_input_shortcut_guard(cx: &mut TestAppContext) {
    let (mut d, _) = reading_origin(cx);
    d.primary("j");
    let page = d.request("thread.events");
    d.ok(page, json!({"events":[],"has_more":false}));
    d.ready_editor();
    d.primary("[");
    d.active_thread("Review");
    d.click("jump-back");
    d.full(TREE, 2);
    d.contains("diff-turn-filter-chip", "Turn files: showing 1 of 2");
    d.primary("[");
    d.gone("harn-diff-panel");
}
