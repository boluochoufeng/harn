//! Exercises worker projection races, exact linked turns and parent-scoped commands.

use super::*;

fn running() -> Value {
    json!({"state":"running"})
}
fn changes() -> Value {
    json!({"kind":"summary","total_files":3,"total_additions":42,"total_deletions":5,"is_truncated":true,"files":[]})
}
fn settled(outcome: Value, delivery: Value) -> Value {
    json!({"state":"settled","outcome":outcome,"settled_at_ms":1,"delivery":delivery})
}
fn empty(delivery: Value) -> Value {
    settled(
        json!({"kind":"completed","summary":{"kind":"empty"},"changes":changes()}),
        delivery,
    )
}
fn pending() -> Value {
    empty(json!({"state":"pending"}))
}
fn uncertain(id: &str) -> Value {
    empty(json!({"state":"uncertain_delivery","parent_turn_id":id}))
}
pub(super) fn batch(id: &str, mode: &str, states: Vec<Value>) -> Value {
    let runs=states.into_iter().enumerate().map(|(i,status)|json!({
        "run_id":format!("{id}{i}"),"worker_thread_id":"Review","child_turn_id":"target",
        "workspace":{"mode":"isolated","workspace_id":"child","branch_or_change":"feature/worker","base_ref":"main"},
        "write_access":"read_write","provider":{"instance_id":"account","driver_kind":"codex","label":"Local"},
        "brief":"task","status":status,"created_at_ms":1
    })).collect::<Vec<_>>();
    json!({"batch_id":id,"workspace_id":"main","parent_thread_id":"Build","created_at_ms":1,
        "origin":{"kind":"explicit"},"wake_mode":mode,"runs":runs})
}
pub(super) fn dispatch(seq: i64, b: &Value) -> Value {
    let mut runs = b["runs"].clone();
    for r in runs.as_array_mut().unwrap() {
        let r = r.as_object_mut().unwrap();
        for key in ["status", "created_at_ms", "brief"] {
            r.remove(key);
        }
        r.insert("brief_preview".into(), json!("Review the changes"));
    }
    milestone(
        seq,
        "worker_dispatched",
        json!({"batch_id":b["batch_id"],"wake_mode":b["wake_mode"],"runs":runs}),
    )
}
impl Desktop {
    pub(super) fn workers(&self, b: &Value) {
        self.push(
            "worker.batch_changed",
            json!({"workspace_id":"main","parent_thread_id":"Build","batch":b}),
        );
    }
    fn assignments(&mut self, b: &Value) {
        self.workers(b);
        self.push("event.appended", dispatch(43, b));
        self.wait("worker-batch-a");
    }
    fn review_workspace(&self) {
        let mut t = live_snapshot()["threads"][1].clone();
        t["workspace_id"] = json!("child");
        t["status"] = json!({"state":"idle"});
        self.change(json!({"kind":"thread_upserted","thread":t}));
    }
    fn child_page(&mut self, events: Vec<Value>, more: bool, cursor: Value) {
        let r = self.request("thread.events");
        assert_eq!(r.params.as_ref().unwrap()["thread_id"], "Review");
        assert_eq!(r.params.as_ref().unwrap()["cursor"], cursor);
        self.ok(r, json!({"events":events,"has_more":more}));
    }
}
fn child(mut e: Value) -> Value {
    e["thread_id"] = json!("Review");
    e["workspace_id"] = json!("child");
    e
}

#[gpui_kit::test]
fn collapsed_dispatch_reacts_to_child_decisions_and_rejects_late_lookup(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let b = batch("a", "auto", vec![running()]);
    let page = d.request("thread.events");
    let events = vec![
        reading::prompt(1),
        milestone(
            2,
            "tool_call",
            json!({"tool_call_id":"x","kind":"command_execution","input":{"kind":"command","command":"pwd"}}),
        ),
        dispatch(3, &b),
        milestone(4, "turn_completed", json!({"turn_id":"t"})),
    ];
    d.idle("Build");
    d.ok(page, json!({"events":events,"has_more":false}));
    d.wait("view-work");
    d.contains("worker-batch-a", "Loading");
    d.contains("worker-run-a0", "Review");
    let status = d.request("worker.status");
    assert_eq!(
        status.params.as_ref().unwrap(),
        &json!({"parent_thread_id":"Build","batch_id":"a"})
    );
    draw_frame(&mut d.cx);
    assert!(d.requests.try_recv().is_err());
    d.workers(&b);
    d.contains("worker-status", "Waiting for workers (0/1)");
    d.wait("worker-cancel-a0");
    d.push(
        "focus.counts_changed",
        json!({"needs_decision":1,"ready":0,"error":0}),
    );
    d.push("thread.status_changed",json!({"thread_id":"Review","workspace_id":"main","status":{"state":"needs_decision","turn_id":"target","approval_id":"decision"}}));
    d.contains("worker-open-a0", "Needs approval");
    d.cx.update(|_, cx| {
        let c = d.view.read(cx).daemon_state().catalog.as_ref().unwrap();
        assert_eq!(c.focus_counts().needs_decision, 1);
    });
    d.ok(
        status,
        json!({"batches":[batch("a","auto",vec![pending()])]}),
    );
    d.running("Review", "target");
    d.active_thread("Build");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "regular worker link", |cx| {
        cx.update(|w, _| w.find("worker-open-a0").label() == Some("Open worker"))
    });
    assert!(d.has("worker-cancel-a0") && !d.has("worker-outcome-a0"));
    let before =
        d.cx.update(|w, _| w.find("worker-batch-a").bounds().size.height);
    d.workers(&batch("a", "auto", vec![pending()]));
    d.contains("worker-outcome-a0", "Completed (no output)");
    d.contains("worker-changes", "3 files (+42 / -5) · Truncated");
    assert!(d.cx.update(|w, _| w.find("worker-batch-a").bounds().size.height) > before);
    d.change(json!({"kind":"thread_removed","thread_id":"Review","workspace_id":"main","detached_child_ids":[]}));
    d.gone("tab-Review");
    d.click("worker-open-a0");
    assert!(d.has("worker-outcome-a0") && d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn standalone_dispatch_retries_status_and_cancels_once(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    let b = batch("a", "auto", vec![running()]);
    let mut event = dispatch(43, &b);
    event["turn_id"] = Value::Null;
    d.push("event.appended", event);
    let req = d.request("worker.status");
    d.error(req, RpcErrorKind::NotFound);
    d.contains("worker-batch-a", "Status unavailable");
    d.click("worker-reload-a");
    let req = d.request("worker.status");
    d.ok(req, json!({"batches":[b]}));
    d.wait("worker-cancel-a0");
    d.click("worker-cancel-a0");
    d.click("worker-cancel-a0");
    let req = d.request("worker.cancel");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"parent_thread_id":"Build","run_id":"a0"})
    );
    let cancelled = batch(
        "a",
        "auto",
        vec![settled(
            json!({"kind":"cancelled","reason":"user_stop_all"}),
            json!({"state":"pending"}),
        )],
    );
    d.workers(&cancelled);
    d.contains("worker-outcome-a0", "Stopped by user");
    d.ok(req, json!({"run":cancelled["runs"][0]}));
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn manual_results_stay_out_of_auto_progress_and_preserve_each_outcome(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.idle("Build");
    d.queue(2, json!([{"text":"task"}]));
    let b = batch("a", "manual", vec![running()]);
    d.assignments(&b);
    d.contains("queue-toggle", "Next after this turn");
    assert!(!d.has("worker-status"));
    let delivery = json!({"state":"pending"});
    let push = |d: &Desktop, outcome| {
        d.workers(&batch(
            "a",
            "manual",
            vec![settled(outcome, delivery.clone())],
        ))
    };
    push(
        &d,
        json!({"kind":"failed","message":"Broken pipe","code":"EIO"}),
    );
    d.contains("worker-outcome-a0", "Broken pipe (EIO)");
    push(
        &d,
        json!({"kind":"completed","summary":{"kind":"empty_after_denial","denied_tool_count":1},"changes":{"kind":"unavailable","reason":"missing"}}),
    );
    d.contains("worker-outcome-a0", "approval denied");
    d.contains("worker-changes", "Changes unavailable");
    push(
        &d,
        json!({"kind":"completed","summary":{"kind":"text","text":"summary\nlonger text","truncated":true},"changes":{"kind":"not_tracked"}}),
    );
    d.contains("worker-answer-a0", "Truncated");
    d.click("worker-answer-a0");
    d.click("batch-a-wake");
    let req = d.request("worker.wake_now");
    assert_eq!(
        req.params.unwrap(),
        json!({"parent_thread_id":"Build","batch_id":"a"})
    );
}

#[gpui_kit::test]
fn parent_stop_reviews_manual_workers_queue_and_active_turn_before_rpc(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.running("Build", "t");
    d.queue(1, json!([{"text":"follow up"}]));
    d.workers(&batch("m", "manual", vec![running()]));
    let b = batch("a", "auto", vec![running(), pending()]);
    d.assignments(&b);
    assert!(!d.has("worker-status"));
    d.click("batch-a-stop");
    d.contains("worker-scope", "1 Auto · 1 Manual");
    d.contains("worker-scope", "active parent turn (t)");
    d.contains("worker-scope", "Pause the parent queue");
    assert!(d.requests.try_recv().is_err());
    d.click("worker-confirm");
    d.closed();
    let req = d.request("worker.stop_all");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"parent_thread_id":"Build"})
    );
    d.error(req, RpcErrorKind::InvalidStateTransition);
    d.wait("worker-error");
    assert!(d.has("worker-cancel-a0"));
    for _ in 0..2 {
        let r = d.request("worker.status");
        let id = r.params.as_ref().unwrap()["batch_id"].as_str().unwrap();
        let result = if id == "m" {
            batch("m", "manual", vec![pending()])
        } else {
            b.clone()
        };
        d.ok(r, json!({"batches":[result]}));
    }
    d.idle("Build");
    d.contains("worker-status", "Waiting for workers (1/2)");
    d.click("batch-a-wake");
    let req = d.request("worker.wake_now");
    assert_eq!(
        req.params.unwrap(),
        json!({"parent_thread_id":"Build","batch_id":"a"})
    );
}

#[gpui_kit::test]
fn distinct_retry_attempts_require_consent_even_on_ready_parent(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    let b = batch("a", "auto", vec![uncertain("first"), uncertain("second")]);
    d.assignments(&b);
    d.contains("worker-status", "Worker wake needs retry");
    d.click("auto-retry-first");
    d.contains("worker-scope", "Attempt first");
    d.click("worker-dismiss");
    d.closed();
    assert!(d.requests.try_recv().is_err());
    d.click("batch-a-retry-second");
    d.contains("worker-scope", "Delivery unconfirmed");
    d.contains("worker-scope", "Attempt second");
    d.click("worker-confirm");
    let req = d.request("worker.wake_now");
    assert_eq!(
        req.params.unwrap(),
        json!({"parent_thread_id":"Build","batch_id":"a","retry_parent_turn_id":"second"})
    );
}

#[gpui_kit::test]
fn cross_workspace_assignment_pages_to_exact_turn_and_restores_origin(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    d.idle("Build");
    d.review_workspace();
    let b = batch("a", "auto", vec![running()]);
    d.workers(&b);
    let r = d.request("thread.events");
    let mut parent = (1..=40).map(reading::prompt).collect::<Vec<_>>();
    parent[8] = dispatch(9, &b);
    d.ok(r, json!({"events":parent,"has_more":false}));
    let list = reading::list(&mut d);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "parent page", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 40)
    });
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(8, cx)));
    d.wait("worker-open-a0");
    d.ready_editor();
    d.input("original draft");
    let origin = d.cx.update(|_, cx| list.read(cx).logical_scroll_top());
    d.click("worker-open-a0");
    d.active_workspace("child");
    d.child_page(
        (30..=42).map(reading::prompt).map(child).collect(),
        true,
        json!({"kind":"latest"}),
    );
    d.child_page(
        vec![child(reading::prompt(20))],
        true,
        json!({"kind":"before","seq":30}),
    );
    let mut brief = child(milestone(
        10,
        "worker_brief",
        json!({"batch_id":"a","run_id":"a0","parent_thread_id":"Build","brief":"Original instructions","paths":["src/main.rs"],"workspace":{"mode":"inherit"},"write_access":"read_only"}),
    ));
    brief["turn_id"] = json!("target");
    d.child_page(vec![brief], true, json!({"kind":"before","seq":20}));
    d.contains("worker-task", "Original instructions");
    d.wait("worker-parent");
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top().item_ix, 0));
    d.primary("[");
    d.active_workspace("main");
    assert_eq!(d.text(), "original draft");
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top(), origin));
    d.click("worker-open-a0");
    d.wait("worker-parent");
    d.click("worker-parent");
    d.active_thread("Build");
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn wake_find_expands_summary_and_missing_turn_does_not_fall_back(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    d.review_workspace();
    let wake = milestone(
        42,
        "worker_wake",
        json!({"runs":[{"batch_id":"a","run_id":"a0","worker_thread_id":"Review","child_turn_id":"gone","outcome_kind":"completed","summary":"distinct delivery text","workspace":{"mode":"inherit"},"changes":changes()}]}),
    );
    let r = d.request("thread.events");
    d.ok(r, json!({"events":[wake],"has_more":false}));
    d.contains("worker-wake-42", "1 worker result delivered");
    assert!(!d.has("delivered-a0"));
    d.primary("f");
    d.input("distinct delivery");
    d.contains("delivered-a0", "distinct delivery");
    d.key("escape");
    d.gone("delivered-a0");
    d.click("worker-wake-42");
    d.click("delivered-open-a0");
    d.child_page(
        vec![child(reading::prompt(30))],
        false,
        json!({"kind":"latest"}),
    );
    d.contains("worker-error", "Target turn is no longer available");
    d.primary("[");
    d.active_thread("Build");
    d.gone("worker-error");
}

#[gpui_kit::test]
fn automatic_footer_yields_to_running_and_questions_then_wakes_only_auto(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    let mut t = live_snapshot()["threads"][0].clone();
    t["status"] = json!({"state":"idle"});
    t["hold_auto_wake"] = json!(true);
    d.change(json!({"kind":"thread_upserted","thread":t}));
    d.workers(&batch("m", "manual", vec![pending()]));
    d.workers(&batch("a", "auto", vec![pending(), running()]));
    d.contains(
        "worker-status",
        "Waiting for workers (1/2) · auto-wake held",
    );
    d.running("Build", "t");
    d.wait("composer-queue");
    assert!(!d.has("worker-status"));
    d.push("event.appended",milestone(43,"question_asked",json!({"approval_id":"ask","is_blocking":true,"questions":[{"id":"q","question":"Choose","allow_other":false,"allow_multiple":false,"is_secret":false}]})));
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"needs_decision","turn_id":"t","approval_id":"ask"}}));
    d.wait("question-dock");
    assert!(!d.has("worker-status") && !d.has("live-activity"));
    d.workers(&batch("a", "auto", vec![pending(), pending()]));
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"error","code":"failed","message":"Retry"}}));
    d.contains("worker-status", "Workers ready (2) · held");
    d.click("auto-wake");
    let r = d.request("worker.wake_now");
    assert_eq!(r.params.unwrap(), json!({"parent_thread_id":"Build"}));
}

#[gpui_kit::test]
fn stop_consent_expires_when_a_different_parent_turn_starts(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.running("Build", "first");
    d.assignments(&batch("a", "auto", vec![running()]));
    d.click("batch-a-stop");
    d.contains("worker-scope", "first");
    d.running("Build", "second");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "successor turn", |cx| {
        cx.update(|_, cx| {
            let s = d.view.read(cx).daemon_state();
            let c = s.catalog.as_ref().unwrap();
            c.thread(s.navigation.active_thread().unwrap())
                .unwrap()
                .status
                .active_turn_id()
                .unwrap()
                .as_str()
                == "second"
        })
    });
    d.click("worker-confirm");
    d.contains("worker-error", "state changed");
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn leaving_the_assignment_cancels_backward_scroll_and_discards_late_pages(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    d.review_workspace();
    let b = batch("a", "auto", vec![running()]);
    d.workers(&b);
    let r = d.request("thread.events");
    d.ok(r, json!({"events":[dispatch(40,&b)],"has_more":false}));
    d.wait("worker-open-a0");
    d.click("worker-open-a0");
    d.child_page(
        vec![child(reading::prompt(20))],
        true,
        json!({"kind":"latest"}),
    );
    let r = d.request("thread.events");
    d.primary("[");
    d.active_thread("Build");
    d.ok(
        r,
        json!({"events":[child(reading::prompt(10))],"has_more":true}),
    );
    d.workers(&batch("a", "auto", vec![pending()]));
    d.wait("worker-outcome-a0");
    d.cx.update(|_, cx| assert!(d.view.read(cx).navigation.target.is_none()));
    assert!(!d.has("worker-error") && d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn narrow_status_retry_selects_one_attempt_across_automatic_batches(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.cx.simulate_resize(size(px(820.), px(540.)));
    d.workers(&batch("m", "manual", vec![uncertain("other")]));
    d.workers(&batch("a", "auto", vec![uncertain("first")]));
    d.workers(&batch(
        "b",
        "auto",
        vec![uncertain("first"), uncertain("second")],
    ));
    d.wait("auto-retry-second");
    assert!(!d.has("auto-retry-other"));
    d.cx.update(|w, _| {
        for id in [
            "auto-retry-first",
            "auto-retry-second",
            "composer-send-circle",
        ] {
            let b = w.find(id).bounds();
            assert!(
                b.left() >= px(0.)
                    && b.top() >= px(0.)
                    && b.right() <= px(820.)
                    && b.bottom() <= px(540.),
                "{id}: {b:?}"
            );
        }
    });
    d.click("auto-retry-first");
    d.contains("worker-scope", "All automatic batches");
    d.click("worker-confirm");
    let req = d.request("worker.wake_now");
    assert_eq!(
        req.params.unwrap(),
        json!({"parent_thread_id":"Build","retry_parent_turn_id":"first"})
    );
}

#[gpui_kit::test]
fn earlier_projection_cannot_supply_a_new_snapshot_with_worker_status(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let b = batch("a", "auto", vec![running()]);
    let page = d.request("thread.events");
    d.ok(page, json!({"events":[dispatch(42,&b)],"has_more":false}));
    let old = d.request("worker.status");
    d.push("catalog.snapshot", live_snapshot());
    d.push("projection.snapshot_end", json!({}));
    let fresh = d.request("worker.status");
    d.ok(old, json!({"batches":[b]}));
    d.ok(
        fresh,
        json!({"batches":[batch("a","auto",vec![pending()])]}),
    );
    d.contains("worker-outcome-a0", "Completed");
    assert!(!d.has("worker-cancel-a0") && d.requests.try_recv().is_err());
}
