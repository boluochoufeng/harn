//! Exercises live approval, question and queue controls through a controlled socket.

use super::*;
use gpui_kit::component::input::InputState;

impl Desktop {
    fn needs(&self, id: &str) {
        self.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"needs_decision","turn_id":"t","approval_id":id}}));
    }
    pub(super) fn ask(&mut self, questions: Value) {
        self.push(
            "event.appended",
            milestone(
                43,
                "question_asked",
                json!({"approval_id":"q","questions":questions,"is_blocking":true}),
            ),
        );
        self.needs("q");
        self.wait("question-dock");
        assert!(!self.has("composer-stop") && !self.has("live-activity"));
    }
    fn answer_field(&mut self, name: &'static str) -> Entity<InputState> {
        self.click(name);
        self.cx
            .update(|w, cx| w.focused_input(cx).unwrap().as_input().unwrap().clone())
    }
    fn answered(&self) {
        self.push(
            "event.appended",
            milestone(
                44,
                "question_answered",
                json!({"approval_id":"q","answers":{}}),
            ),
        );
    }
    pub(super) fn queue(&self, rev: u64, items: Value) {
        self.push("thread.queue_changed",json!({"thread_id":"Build","workspace_id":"main","queue":{"revision":rev,"items":items,"paused":false}}));
    }
    fn mutation(&mut self, kind: &str, rev: u64) -> RpcRequest {
        let req = self.request("thread.queue");
        let p = req.params.as_ref().unwrap();
        assert_eq!(p["action"]["kind"], kind);
        assert_eq!(p["revision"], rev);
        assert_eq!(p["thread_id"], "Build");
        req
    }
}

fn approval(seq: i64, id: &str, action: Value, kinds: &[&str]) -> Value {
    let options = kinds
        .iter()
        .map(|k| json!({"kind":k,"label":k,"option_id":format!("native-{k}")}))
        .collect::<Vec<_>>();
    milestone(
        seq,
        "approval_requested",
        json!({"approval_id":id,"action":action,"options":options,"tool_call_id":"cmd","auto_review":{"decision":"escalated","mode":"test","trigger":"risk","rationale":"Review access"}}),
    )
}

fn command() -> Value {
    json!({"kind":"command_execution","command":"echo proposal","cwd":"repo","reason":"check"})
}

#[gpui_kit::test]
fn approval_survives_folding_and_successor_ignores_late_failure(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    d.push("event.appended",milestone(43,"tool_call",json!({"tool_call_id":"cmd","kind":"command_execution","input":{"kind":"command","command":"echo proposal"}})));
    d.push(
        "event.appended",
        approval(
            44,
            "a",
            command(),
            &["allow_always", "allow_once", "deny_once"],
        ),
    );
    d.needs("a");
    d.contains("decision-card", "echo proposal");
    d.click("work-toggle");
    d.contains("approval-primary", "allow_once");
    d.key("enter");
    assert!(d.requests.try_recv().is_err());
    d.click("approval-primary");
    d.click("approval-primary");
    let first = d.request("thread.resolve_approval");
    assert_eq!(
        first.params.as_ref().unwrap()["decision"]["decision"],
        "allow_once"
    );
    d.running("Build", "t");
    d.gone("decision-card");
    d.push(
        "event.appended",
        approval(
            45,
            "b",
            json!({"kind":"permissions","requested":{"network":true},"reason":"review"}),
            &["deny_once", "allow_session"],
        ),
    );
    d.needs("b");
    d.contains("decision-card", "network");
    d.error(first, RpcErrorKind::InvalidStateTransition);
    d.click("approval-reason");
    d.input(" no network ");
    d.key("enter");
    d.click("approval-option-0");
    let second = d.request("thread.resolve_approval");
    assert_eq!(
        second.params.unwrap(),
        json!({"thread_id":"Build","approval_id":"b","decision":{"decision":"deny","reason":"no network"}})
    );
    d.push(
        "event.appended",
        milestone(
            46,
            "approval_resolved",
            json!({"approval_id":"b","resolution":{"by":"provider"}}),
        ),
    );
    d.gone("decision-card");
}

#[gpui_kit::test]
fn proposal_patch_is_local_and_native_denials_are_audited(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let probe = d.request("provider.probe_health");
    d.error(probe, RpcErrorKind::NotFound);
    d.push("event.appended",approval(43,"a",json!({"kind":"file_change","changes":[{"path":"test.rs","change":{"kind":"update"},"diff":"@@ -1 +1 @@\n-old\n+proposed"}],"grant_root":"root","reason":"edit"}),&["deny_always","cancel_turn"]));
    d.needs("a");
    d.contains("decision-card", "test.rs");
    assert!(!d.has("approval-reason"));
    let height = |d: &mut Desktop| {
        d.cx.update(|w, _| w.find("decision-card").bounds().size.height)
    };
    let compact = height(&mut d);
    d.click("approval-patch-toggle");
    d.contains("approval-patch", "+proposed");
    assert!(height(&mut d) > compact);
    d.click("approval-patch-toggle");
    d.gone("approval-patch");
    assert_eq!(height(&mut d), compact);
    d.click("approval-option-0");
    let r = d.request("thread.resolve_approval");
    let decision = json!({"decision":"select_option","option_id":"native-deny_always"});
    assert_eq!(r.params.as_ref().unwrap()["decision"], decision);
    d.ok(r, json!({"ok":true}));
    d.push(
        "event.appended",
        milestone(
            44,
            "approval_resolved",
            json!({"approval_id":"a","resolution":{"by":"user","decision":decision}}),
        ),
    );
    d.gone("decision-card");
    d.contains("audit-a", "Denied");
    d.push("event.appended",approval(45,"b",json!({"kind":"tool_call","tool_call_id":"cmd","title":"Test call","raw_input":{"query":"raw"}}),&["cancel_turn"]));
    d.needs("b");
    d.wait("approval-raw");
    d.click("approval-raw");
    d.click("approval-option-0");
    let r = d.request("thread.resolve_approval");
    let decision = json!({"decision":"select_option","option_id":"native-cancel_turn"});
    assert_eq!(r.params.unwrap()["decision"], decision);
    d.push(
        "event.appended",
        milestone(
            46,
            "approval_resolved",
            json!({"approval_id":"b","resolution":{"by":"user","decision":decision}}),
        ),
    );
    d.contains("audit-b", "Cancelled");
}

#[gpui_kit::test]
fn only_matching_unsettled_decisions_can_be_acted_on(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.push(
        "event.appended",
        milestone(
            43,
            "question_asked",
            json!({"approval_id":"info","questions":[],"is_blocking":false}),
        ),
    );
    d.needs("info");
    d.wait("composer-stop");
    assert!(!d.has("question-dock"));
    d.push(
        "event.appended",
        approval(
            44,
            "a",
            json!({"kind":"file_change","changes":[]}),
            &["allow_once", "deny_once"],
        ),
    );
    d.wait("approval-card");
    assert!(!d.has("decision-card"));
    d.needs("a");
    d.wait("approval-no-patch");
    d.push(
        "event.appended",
        milestone(
            45,
            "approval_resolved",
            json!({"approval_id":"a","resolution":{"by":"provider"}}),
        ),
    );
    d.gone("decision-card");
    assert!(d.requests.try_recv().is_err());
}

fn fields() -> Value {
    json!([
        {"id":"value","question":"Private value","allow_other":false,"allow_multiple":false,"is_secret":true,"required":true,"constraint":{"kind":"text","min_length":7,"max_length":7}},
        {"id":"plain","question":"Public note","allow_other":false,"allow_multiple":false,"is_secret":false,"required":false}
    ])
}

#[gpui_kit::test]
fn masked_value_is_single_line_and_not_restored_after_navigation(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    d.input("saved draft");
    d.ask(fields());
    d.click("question-mode");
    let secret = d.answer_field("answer-0");
    d.input("  abc  ");
    for sep in ["\n", "\r", "\t"] {
        d.paste(format!("bad{sep}value"));
        d.contains("question-error-0", "single-line");
        d.cx.update(|_, cx| assert_eq!(secret.read(cx).value().len(), 7));
    }
    d.answer_field("answer-1");
    d.input("  note  ");
    d.primary("2");
    d.gone("question-dock");
    d.click("tab-Build");
    d.wait("answer-1");
    let restored = d.answer_field("answer-0");
    d.cx.update(|_, cx| {
        assert!(restored.read(cx).value().is_empty());
    });
    d.cx.update(|_, cx| assert!(secret.read(cx).value().is_empty()));
    d.input("  abc  ");
    d.key("enter");
    assert!(d.requests.try_recv().is_err());
    d.primary("enter");
    let req = d.request("thread.answer_question");
    assert_eq!(
        req.params.unwrap()["answers"],
        json!({"value":["  abc  "],"plain":["note"]})
    );
    d.cx.update(|_, cx| assert!(restored.read(cx).value().is_empty()));
    d.gone("answer-0");
    d.answered();
    d.gone("question-dock");
    assert_eq!(d.text(), "saved draft");
}

#[gpui_kit::test]
fn composing_secret_blocks_enter_mouse_and_escape_then_collapses(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ask(json!([{"id":"secret","question":"Code","allow_other":false,"allow_multiple":false,"is_secret":true,"required":true}]));
    let input = d.answer_field("answer-0");
    d.cx.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "拼", None, w, cx)
        })
    });
    draw_frame(&mut d.cx);
    d.key("enter");
    d.click("question-submit");
    d.key("escape");
    assert!(!d.has("stop-confirm") && d.has("answer-0"));
    d.cx.update(|w, cx| {
        assert!(!input.read(cx).is_composing());
        assert_eq!(w.focused_input(cx).unwrap().as_input(), Some(&input));
    });
    d.key("escape");
    d.cx.update(|w, cx| assert!(!w.has_focused_input(cx)));
    assert!(d.has("answer-0"));
    d.key("escape");
    assert!(!d.has("answer-0") && d.has("question-stop"));
    d.key("escape");
    d.wait("stop-confirm");
    d.key("escape");
    let stop = d.request("thread.cancel_turn");
    assert_eq!(
        stop.params.unwrap()["target"],
        json!({"kind":"turn","turn_id":"t"})
    );
}

pub(super) fn steps() -> Value {
    json!([{"id":"one","question":"Choose","options":[{"label":"One"},{"label":"Two"}],"allow_other":true,"allow_multiple":false,"is_secret":false},{"id":"two","question":"Explain","allow_other":false,"allow_multiple":false,"is_secret":false,"required":true}])
}

#[gpui_kit::test]
fn preset_advances_only_after_delay_and_never_submits(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ask(steps());
    d.key("1");
    cx.executor().advance_clock(Duration::from_millis(149));
    draw_frame(&mut d.cx);
    assert!(d.has("question-0"));
    cx.executor().advance_clock(Duration::from_millis(1));
    d.wait("question-1");
    d.key("enter");
    d.click("question-submit");
    d.contains("question-error-1", "required");
    d.click("question-back");
    d.click("question-choice-0-1");
    d.click("question-toggle");
    cx.executor().advance_clock(Duration::from_millis(151));
    d.click("question-toggle");
    assert!(d.has("question-0"));
    d.key("1");
    d.primary("2");
    d.gone("question-dock");
    cx.executor().advance_clock(Duration::from_millis(151));
    d.click("tab-Build");
    d.wait("question-0");
    d.key("1");
    d.answered();
    d.gone("question-dock");
    cx.executor().advance_clock(Duration::from_millis(151));
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn queue_edits_pin_revision_and_isolate_question_keys(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.queue(4, json!([{"text":"first"},{"text":"second"}]));
    d.ask(steps());
    d.wait("queue-toggle");
    d.click("queue-edit-0");
    d.primary("a");
    d.input("my changes");
    d.key("1");
    d.key("right");
    d.primary("enter");
    assert!(d.has("question-0"));
    d.queue(5, json!([{"text":"changed"}]));
    d.wait("queue-conflict");
    d.click("queue-save");
    d.key("escape");
    assert!(d.has("queue-conflict") && d.has("question-0"));
    d.cx.update(|w, cx| {
        assert!(
            w.focused_input(cx)
                .unwrap()
                .value(cx)
                .contains("my changes")
        )
    });
    d.click("queue-cancel");
    d.click("queue-edit-0");
    d.key("escape");
    assert!(d.has("question-0") && !d.has("queue-save"));
    d.click("queue-edit-0");
    d.primary("a");
    d.input("replacement");
    d.click("queue-save");
    let save = d.mutation("edit", 5);
    assert_eq!(
        save.params.as_ref().unwrap()["action"]["text"],
        "replacement"
    );
    d.error(save, RpcErrorKind::InvalidStateTransition);
    let get = d.mutation("get", 0);
    d.ok(get, json!({"revision":6,"paused":false,"items":[]}));
    d.wait("queue-conflict");
    d.click("queue-cancel");
    d.gone("queue-toggle");
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn queue_mutations_use_latest_revision_after_delayed_reply(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.running("Build", "t");
    d.queue(4, json!([{"text":"old"}]));
    d.contains("queue-toggle", "Next after this turn");
    d.click("queue-pause");
    let pause = d.mutation("pause", 4);
    let items = json!([{"text":"one"},{"text":"two"}]);
    d.push("thread.queue_changed",json!({"thread_id":"Build","workspace_id":"main","queue":{"revision":6,"paused":true,"items":items}}));
    d.contains("queue-toggle", "Queue paused · 2");
    d.ok(
        pause,
        json!({"revision":5,"paused":false,"items":[{"text":"late"}]}),
    );
    d.contains("composer-queue", "paused");
    d.click("queue-pause");
    let resume = d.mutation("resume", 6);
    d.ok(resume, json!({"revision":7,"paused":false,"items":items}));
    d.contains("queue-toggle", "Next after this turn");
    d.click("queue-toggle");
    d.click("queue-down-0");
    let mv = d.mutation("move", 7);
    assert_eq!(mv.params.as_ref().unwrap()["action"]["to"], 1);
    d.ok(
        mv,
        json!({"revision":8,"paused":false,"items":[{"text":"two"},{"text":"one"}]}),
    );
    d.contains("queued-0", "two");
    d.click("queue-remove-0");
    let remove = d.mutation("remove", 8);
    d.ok(
        remove,
        json!({"revision":9,"paused":false,"items":[{"text":"one"}]}),
    );
    d.gone("queued-1");
    d.click("composer-stop");
    let stop = d.request("thread.cancel_turn");
    d.push("thread.queue_changed",json!({"thread_id":"Build","workspace_id":"main","queue":{"revision":10,"paused":true,"items":[{"text":"one"}]}}));
    d.contains("queue-toggle", "Queue paused");
    assert!(!d.has("composer-queue"));
    d.ok(stop, json!({"ok":true}));
    d.idle("Build");
    d.click("queue-remove-0");
    let remove = d.mutation("remove", 10);
    d.ok(remove, json!({"revision":11,"paused":false,"items":[]}));
    d.gone("queue-toggle");
    d.cx.update(|_, cx| {
        let s = d.view.read(cx).daemon_state();
        let q = s
            .catalog
            .as_ref()
            .unwrap()
            .queue(s.navigation.active_thread().unwrap())
            .unwrap();
        assert!(!q.paused && q.items.is_empty());
    });
}

#[gpui_kit::test]
fn enqueue_freezes_inherited_effort_and_keeps_attachments_on_edit(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let stale = d.request("provider.probe_health");
    let mut snapshot = live_snapshot();
    snapshot["provider_instances"][0]["driver_kind"] = json!("qwen");
    d.push("catalog.snapshot", snapshot);
    d.push("projection.snapshot_end", json!({}));
    d.error(stale, RpcErrorKind::NotFound);
    let health = d.request("provider.probe_health");
    d.ok(health,json!({"instance_id":"account","health":{"state":"healthy","allowed_permission_modes":[],"auth":{"state":"authenticated","auth_mode":"test"},"models":[{"id":"model","display_name":"Model","is_default":true,"reasoning_efforts":{"state":"supported","options":[{"id":"high"}],"default":"high"}}]}}));
    d.ready_editor();
    d.running("Build", "t");
    d.wait("composer-queue");
    d.paste(["long"; 50].join("\n"));
    d.input("follow up");
    d.key("enter");
    let req = d.mutation("enqueue", 0);
    let action = &req.params.as_ref().unwrap()["action"];
    assert!(action["client_request_id"].is_string());
    assert_eq!(action["turn_id"], "t");
    assert_eq!(action["message"]["reasoning_effort"], "high");
    let message = action["message"].clone();
    assert!(!d.has("pending-prompt"));
    d.ok(req, json!({"revision":1,"paused":false,"items":[message]}));
    d.contains("queued-0", "follow up");
    d.click("queue-edit-0");
    d.primary("a");
    d.input("new body");
    d.click("queue-save");
    let req = d.mutation("edit", 1);
    let action = &req.params.as_ref().unwrap()["action"];
    assert_eq!(action["context"]["body_text"], "new body");
    assert_eq!(
        action["context"]["attachments"],
        message["context"]["attachments"]
    );
    assert!(action["text"].as_str().unwrap().ends_with("new body"));
    assert!(action.get("reasoning_effort").is_none());
}

#[gpui_kit::test]
fn compact_stage_keeps_queue_and_question_actions_reachable(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.cx.simulate_resize(size(px(820.), px(540.)));
    d.queue(4, json!([{"text":"first"},{"text":"second"}]));
    d.ask(steps());
    d.click("queue-toggle");
    d.wait("queued-1");
    d.key("down");
    d.key("enter");
    d.click("question-mode");
    cx.executor().advance_clock(Duration::from_millis(151));
    draw_frame(&mut d.cx);
    d.cx.update(|w, _| {
        for id in ["question-submit", "question-stop", "queue-pause"] {
            let b = w.find(id).bounds();
            assert!(
                b.top() >= px(0.) && b.bottom() <= px(540.) && b.right() <= px(820.),
                "{id} {b:?}"
            );
        }
    });
    d.click("question-mode");
    assert!(d.has("question-0"));
    d.click("question-toggle");
    d.cx.update(|w, _| assert!(w.find("question-dock").bounds().size.height <= px(44.)));
    d.click("question-stop");
    let req = d.request("thread.cancel_turn");
    assert_eq!(
        req.params.unwrap()["target"],
        json!({"kind":"turn","turn_id":"t"})
    );
}
