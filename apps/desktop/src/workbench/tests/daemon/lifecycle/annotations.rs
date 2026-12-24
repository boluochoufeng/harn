//! Exercises protected review writes and delivery recovery over the live socket.

use super::*;
use crate::review::{InlineCardAction, InlineEditorKey, ReviewPanelAction};
use gpui_kit::component::diff::{DiffLineRange, DiffSide};
use harn_protocol::{AnnotationId, DiffScope};

const FILE: &str = "src/lib.rs";
const TREE: &str = "working_tree";
const BASE: &str = "against_base";

pub(super) fn note(id: &str) -> Value {
    json!({"id":id,"revision":1,"workspace_id":"main","scope":TREE,"side":"new","file_path":FILE,
        "start_line":1,"end_line":1,"hunk_fingerprint":"fp","body_md":format!("Text for {id}"),
        "status":"open","anchor":{"target_lines":["updated line"]},"created_at_ms":1,"updated_at_ms":1})
}

pub(super) fn open(cx: &mut TestAppContext, notes: Value) -> Desktop {
    let mut d = review::open(cx, review::edits());
    d.click("stage-toggle-diff");
    d.full(TREE, 2);
    d.notes("live", notes, json!([]));
    d
}

fn configured(cx: &mut TestAppContext, timeout: Duration) -> Desktop {
    let mut d = Desktop::connected(
        cx,
        ManualReplies {
            history: true,
            discovery: true,
        },
        timeout,
    );
    let req = d.request("thread.events");
    d.ok(req, json!({"events":review::edits(),"has_more":false}));
    let req = d.request("provider.probe_health");
    d.frames
        .send(RpcFrame::Response(discovery_response(&req).unwrap()))
        .unwrap();
    d.ready_editor();
    d
}

impl Desktop {
    pub(super) fn notes(&mut self, mode: &str, notes: Value, pending: Value) {
        let req = self.request("annotation.list");
        assert_eq!(req.params.as_ref().unwrap()["reconcile"], mode);
        let ws = WorkspaceId::try_new(
            req.params.as_ref().unwrap()["workspace_id"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        self.ok(req, json!({"annotations":notes,"pending_batches":pending}));
        wait_until(&mut self.cx, WAIT_TIMEOUT, "annotation snapshot", |cx| {
            cx.update(|_, cx| {
                self.view
                    .read(cx)
                    .live_review()
                    .unwrap()
                    .store
                    .annotation_cache(&ws)
                    .is_some_and(|c| {
                        c.in_flight_writes == 0
                            && (mode != "live" || c.live_reconciled)
                            && c.annotations
                                == serde_json::from_value::<Vec<harn_protocol::DiffAnnotation>>(
                                    notes.clone(),
                                )
                                .unwrap()
                            && c.pending_batches
                                == serde_json::from_value::<
                                    Vec<harn_protocol::PendingAnnotationBatch>,
                                >(pending.clone())
                                .unwrap()
                    })
            })
        });
        draw_frame(&mut self.cx);
    }

    pub(super) fn panel(&mut self, action: ReviewPanelAction) {
        self.cx.update(|w, cx| {
            self.view
                .update(cx, |v, cx| v.handle_review_panel_action(action, w, cx))
        });
        draw_frame(&mut self.cx);
    }

    fn add(&mut self, side: DiffSide) {
        self.panel(ReviewPanelAction::AddAnnotation(DiffLineRange::new(
            FILE, side, 1, 1,
        )));
    }

    fn selected(&mut self, range: DiffLineRange) {
        self.cx.update(|_, cx| {
            self.view
                .read(cx)
                .diff_state()
                .clone()
                .update(cx, |s, cx| s.set_selected_lines(Some(range), cx));
        });
        draw_frame(&mut self.cx);
    }

    fn refresh_notes(&mut self, rows: Value) {
        self.panel(ReviewPanelAction::Refresh);
        self.full(TREE, 2);
        self.notes("skip", rows, json!([]));
    }
}

#[gpui_kit::test]
fn new_and_old_creates_send_evidence_and_mismatch_preserves_the_draft(cx: &mut TestAppContext) {
    let mut d = open(cx, json!([]));
    d.add(DiffSide::Modified);
    d.wait("diff-draft-1");
    d.input("review this");
    d.primary("enter");
    let req = d.request("annotation.create");
    let p = req.params.as_ref().unwrap();
    assert_eq!(p["side"], "new");
    assert_eq!(p["body_md"], "review this");
    assert_eq!(
        p["expected_anchor"]["target_lines"],
        json!(["updated line"])
    );
    let a = note("saved");
    d.ok(req, json!({"annotation":a}));
    d.notes("skip", json!([a]), json!([]));
    d.gone("diff-draft-1");
    d.add(DiffSide::Original);
    d.input("preserve old");
    d.click("diff-draft-2-save");
    let req = d.request("annotation.create");
    let p = req.params.as_ref().unwrap();
    assert_eq!(p["side"], "old");
    assert_eq!(
        p["expected_anchor"]["target_lines"],
        json!(["original line"])
    );
    assert_eq!(p["hunk_fingerprint"], "fp");
    d.error(req, RpcErrorKind::AnchorMismatch);
    d.full(TREE, 2);
    d.notes("skip", json!([a]), json!([]));
    d.contains("diff-annotation-notice", "selected lines changed");
    d.cx.update(|_, cx| {
        let v = d.view.read(cx);
        let draft = v
            .live_review()
            .unwrap()
            .store
            .new_draft(
                &WorkspaceId::try_new("main").unwrap(),
                DiffScope::WorkingTree,
            )
            .unwrap();
        assert!(draft.stale);
        assert_eq!(draft.body_md, "preserve old");
    });
    d.panel(ReviewPanelAction::InlineCard(InlineCardAction::Save(
        InlineEditorKey::NewDraft(2),
    )));
    d.wire_barrier();
}

#[gpui_kit::test]
fn scope_drafts_keep_separate_inputs_and_missing_files_have_recovery_controls(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, json!([]));
    d.add(DiffSide::Original);
    d.input("first draft");
    d.scope("diff-scope-against-base");
    d.full(BASE, 2);
    d.add(DiffSide::Modified);
    d.input("second draft");
    d.scope("diff-scope-working-tree");
    let req = d.diff_request(TREE, "full");
    let mut missing = review::snapshot(TREE, 2);
    missing["files"] = json!([]);
    d.ok(req, missing);
    d.contains("diff-unmounted-draft-bar", "first draft");
    d.click("diff-copy-draft");
    d.click("diff-discard-draft");
    d.gone("diff-unmounted-draft-bar");
    d.scope("diff-scope-against-base");
    d.full(BASE, 2);
    d.wait("diff-draft-2");
    d.cx.update(|_, cx| {
        let v = d.view.read(cx);
        let text = v
            .diff_review()
            .editor_input(&InlineEditorKey::NewDraft(2))
            .unwrap();
        assert_eq!(text.read(cx).value(), "second draft");
    });
    d.wire_barrier();
}

#[gpui_kit::test]
fn shifted_edit_accepts_same_revision_and_late_save_retains_newer_typing(cx: &mut TestAppContext) {
    let mut a = note("saved");
    let mut d = open(cx, json!([a]));
    d.click("diff-note-saved-edit");
    d.primary("a");
    d.input("first version");
    a["start_line"] = json!(4);
    a["end_line"] = json!(4);
    d.refresh_notes(json!([a]));
    d.click("diff-note-saved-save");
    let req = d.request("annotation.update");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"annotation_id":"saved","expected_revision":1,"body_md":"first version"})
    );
    d.input(" continued");
    a["revision"] = json!(2);
    a["body_md"] = json!("first version");
    d.ok(req, json!({"annotation":a}));
    d.notes("skip", json!([a]), json!([]));
    d.wait("diff-note-saved-save");
    d.click("diff-note-saved-save");
    let req = d.request("annotation.update");
    assert_eq!(req.params.as_ref().unwrap()["expected_revision"], 2);
    assert_eq!(
        req.params.as_ref().unwrap()["body_md"],
        "first version continued"
    );
    d.error(
        req,
        RpcErrorKind::AnnotationConflict {
            annotation_ids: vec![AnnotationId::try_new("saved").unwrap()],
        },
    );
    a["revision"] = json!(3);
    a["body_md"] = json!("remote review");
    d.notes("skip", json!([a]), json!([]));
    d.contains("diff-recovery-saved", "first version continued");
    d.contains("diff-recovery-saved", "remote review");
    d.click("diff-recover-saved");
    let req = d.request("annotation.create");
    assert_eq!(req.params.unwrap()["body_md"], "first version continued");
}

#[gpui_kit::test]
fn remote_resolve_and_delete_recover_unsaved_edits_without_replacing_text(cx: &mut TestAppContext) {
    let mut a = note("saved");
    let mut d = open(cx, json!([a]));
    d.click("diff-note-saved-edit");
    d.input("mine");
    a["status"] = json!("resolved");
    a["revision"] = json!(2);
    d.refresh_notes(json!([a]));
    d.contains("diff-recovery-saved", "Resolved");
    d.contains("diff-recovery-saved", "mine");
    d.refresh_notes(json!([]));
    d.contains("diff-recovery-saved", "deleted");
    d.click("diff-copy-saved");
    d.cx.update(|_, cx| {
        assert!(
            cx.read_from_clipboard()
                .unwrap()
                .text()
                .unwrap()
                .contains("mine")
        )
    });
    d.click("diff-discard-saved");
    d.gone("diff-recovery-saved");
    d.wire_barrier();
}

#[gpui_kit::test]
fn detached_reanchor_rejects_unrelated_selections_then_submits_the_locked_range(
    cx: &mut TestAppContext,
) {
    let mut a = note("lost");
    a["status"] = json!("detached");
    let mut d = open(cx, json!([a]));
    d.panel(ReviewPanelAction::Refresh);
    let req = d.diff_request(TREE, "full");
    let mut doc = review::snapshot(TREE, 3);
    let h = &mut doc["files"][0]["hunks"][0];
    h["new_count"] = json!(2);
    h["header"] = json!("@@ -1 +1,2 @@");
    h["lines"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"added","new_line":2,"content":"another line"}));
    doc["files"][1] = doc["files"][0].clone();
    doc["files"][1]["old_path"] = json!("extra.rs");
    doc["files"][1]["new_path"] = json!("extra.rs");
    d.ok(req, doc);
    d.notes("skip", json!([a]), json!([]));
    d.wire_barrier();
    d.click("diff-note-lost-reanchor");
    d.wait("diff-reanchor-banner");
    for range in [
        DiffLineRange::new("extra.rs", DiffSide::Modified, 1, 1),
        DiffLineRange::new(FILE, DiffSide::Original, 1, 1),
        DiffLineRange::new(FILE, DiffSide::Original, 1, 2).with_end_side(DiffSide::Modified),
    ] {
        d.selected(range);
        d.click("diff-reanchor-confirm");
        d.wire_barrier();
    }
    d.key("escape");
    d.gone("diff-reanchor-banner");
    d.click("diff-note-lost-reanchor");
    d.selected(DiffLineRange::new(FILE, DiffSide::Modified, 1, 2));
    d.click("diff-reanchor-confirm");
    let req = d.request("annotation.update");
    let p = req.params.unwrap();
    assert_eq!(p["expected_revision"], 1);
    assert_eq!(p["status"], "open");
    assert_eq!(p["reanchor"]["start_line"], 1);
    assert_eq!(p["reanchor"]["end_line"], 2);
    assert_eq!(
        p["reanchor"]["expected_anchor"]["target_lines"],
        json!(["updated line", "another line"])
    );
}

#[gpui_kit::test]
fn batch_subset_stays_frozen_and_detachment_recovers_without_live_reconciliation(
    cx: &mut TestAppContext,
) {
    let mut other = note("other");
    other["scope"] = json!(BASE);
    other["file_path"] = json!("extra.rs");
    let mut a = note("main");
    let mut d = open(cx, json!([a, other]));
    d.click("edits-review-btn");
    d.full(TREE, 2);
    d.click("diff-send-notes-btn");
    d.wait("diff-batch-confirm");
    d.contains("batch-note-other", "Against main");
    d.contains("batch-note-other", "Outside turn filter");
    d.click("batch-note-other");
    d.input("keep this instruction");
    review::sibling(&d, milestone(43, "turn_completed", json!({"turn_id":"t"})));
    d.wire_barrier();
    cx.executor().advance_clock(Duration::from_millis(100));
    d.full(TREE, 2);
    d.notes("skip", json!([a, other, note("later")]), json!([]));
    d.contains("batch-note-later", "☐");
    d.contains("batch-send-submit", "Send 1");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    let p = req.params.as_ref().unwrap();
    assert_eq!(p["items"], json!([{"id":"main","expected_revision":1}]));
    assert_eq!(p["extra_note"], "keep this instruction");
    assert_eq!(p["target_thread_id"], "Build");
    d.error(
        req,
        RpcErrorKind::AnnotationDetached {
            annotation_ids: vec![AnnotationId::try_new("main").unwrap()],
        },
    );
    d.full(TREE, 2);
    a["status"] = json!("detached");
    a["revision"] = json!(2);
    d.notes("skip", json!([a, other, note("later")]), json!([]));
    d.contains("batch-error", "detached");
    d.contains("batch-note-main", "Detached");
    d.key("escape");
    d.gone("diff-batch-confirm");
    d.click("diff-note-main-resolve");
    let req = d.request("annotation.update");
    assert_eq!(req.params.as_ref().unwrap()["expected_revision"], 2);
    a["status"] = json!("resolved");
    a["revision"] = json!(3);
    d.ok(req, json!({"annotation":a}));
    d.notes("skip", json!([a, other, note("later")]), json!([]));
    d.click("diff-send-notes-btn");
    assert!(!d.has("batch-error"));
    d.click("batch-send-submit");
    let again = d.request("annotation.send_batch");
    assert_eq!(again.params.unwrap()["extra_note"], "keep this instruction");
}

#[gpui_kit::test]
fn dirty_edits_block_send_and_busy_or_deciding_targets_cannot_be_selected(cx: &mut TestAppContext) {
    let mut d = open(cx, json!([note("dirty")]));
    d.click("diff-note-dirty-edit");
    d.input("work in progress");
    d.scope("diff-scope-against-base");
    d.full(BASE, 2);
    d.click("diff-send-notes-btn");
    d.wait("batch-dirty-edit");
    d.click("batch-send-submit");
    d.wire_barrier();
    d.click("batch-dirty-edit");
    d.full(TREE, 2);
    d.gone("diff-batch-confirm");
    d.wait("diff-note-dirty-cancel");
    d.click("diff-note-dirty-cancel");
    d.running("Build", "t");
    d.push("thread.status_changed",json!({"thread_id":"Review","workspace_id":"main","status":{"state":"needs_decision","turn_id":"u","approval_id":"q"}}));
    d.click("diff-send-notes-btn");
    d.contains("batch-target-Build", "Busy");
    d.contains("batch-target-Review", "Needs decision");
    d.click("batch-target-Build");
    d.click("batch-target-Review");
    d.click("batch-send-submit");
    assert!(!d.has("batch-attach-chips"));
    d.wire_barrier();
    d.click("batch-create-thread");
    let req = d.request("thread.create");
    assert_eq!(
        req.params.as_ref().unwrap()["provider_instance_id"],
        "account"
    );
    let mut t = live_snapshot()["threads"][0].clone();
    t["id"] = json!("fresh");
    t["title"] = json!("Fresh thread");
    d.ok(req, json!({"thread":t}));
    d.contains("batch-target-fresh", "◉");
    d.click("batch-send-submit");
    let send = d.request("annotation.send_batch");
    assert_eq!(send.params.unwrap()["target_thread_id"], "fresh");
}

#[gpui_kit::test]
fn empty_workspace_manual_chips_preserve_existing_draft_settings_and_anchor(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let req = d.request("provider.probe_health");
    d.ok(req,composing::health(json!([{"id":"a","display_name":"Alpha","is_default":true,"reasoning_efforts":{"state":"supported","options":[{"id":"low"},{"id":"high"}],"default":"low"}}])));
    d.click("ws-row-child");
    let req = d.request("workspace.diff");
    d.frames
        .send(RpcFrame::Response(discovery_response(&req).unwrap()))
        .unwrap();
    d.ready_editor();
    d.input("existing prompt");
    d.contains("composer-effort", "Low");
    d.click("composer-effort");
    d.click("choice-1");
    d.contains("composer-effort", "High");
    d.click("new-canvas-open-diff");
    let req = d.request("workspace.diff");
    let mut doc = review::snapshot(TREE, 2);
    doc["workspace_id"] = json!("child");
    d.ok(req, doc);
    let mut a = note("manual");
    a["workspace_id"] = json!("child");
    d.notes("live", json!([a]), json!([]));
    d.click("diff-send-notes-btn");
    d.wait("batch-create-thread");
    d.click("batch-attach-new-draft");
    d.wait("chip-0");
    assert_eq!(d.text(), "existing prompt");
    d.contains("composer-effort", "High");
    d.wire_barrier();
    d.key("enter");
    let create = d.request("thread.create");
    let mut t = live_snapshot()["threads"][0].clone();
    t["id"] = json!("target");
    t["workspace_id"] = json!("child");
    d.ok(create, json!({"thread":t}));
    let req = d.request("thread.send_message");
    let p = req.params.unwrap();
    let chip = &p["context"]["attachments"][0];
    assert_eq!(chip["diff_note"]["origin"], "manual");
    assert_eq!(
        chip["diff_note"]["anchor"]["target_lines"],
        json!(["updated line"])
    );
    assert_eq!(p["reasoning_effort"], "high");
}

pub(super) fn pending(state: &str, id: &str) -> Value {
    json!({"client_request_id":id,"target_thread_id":"Build","turn_id":"turn","event_seq":43,"state":state,"annotation_ids":["held"],"created_at_ms":1})
}

#[gpui_kit::test]
fn uncertain_delivery_from_another_window_locks_only_its_own_notes_and_requires_confirmation(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, json!([]));
    let rows = json!([note("free"), note("held")]);
    for (action, resolution) in [
        ("batch-release-foreign", "release_to_open"),
        ("batch-mark-sent-foreign", "mark_sent"),
    ] {
        d.panel(ReviewPanelAction::Refresh);
        d.full(TREE, 2);
        d.notes(
            "skip",
            rows.clone(),
            json!([pending("uncertain", "foreign")]),
        );
        d.contains("diff-pending-batches", "Delivery outcome uncertain");
        assert!(!d.has("diff-note-held-edit") && !d.has("diff-note-held-delete"));
        d.wait("diff-note-free-edit");
        d.contains("diff-send-notes-btn", "Send 1");
        d.wait("batch-inspect-foreign");
        d.click(action);
        d.wire_barrier();
        d.click("batch-confirm-foreign");
        let req = d.request("annotation.settle_batch");
        assert_eq!(
            req.params.as_ref().unwrap(),
            &json!({"client_request_id":"foreign","workspace_id":"main","resolution":resolution})
        );
        d.ok(req,json!({"receipt":{"state":if resolution=="mark_sent"{"sent"}else{"released"},"turn_id":"turn","event_seq":43,"annotation_ids":["held"]},"annotations":[]}));
        d.notes("skip", rows.clone(), json!([]));
        d.gone("diff-pending-batches");
    }
}

#[gpui_kit::test]
fn a_pending_receipt_check_does_not_queue_behind_an_outstanding_send(cx: &mut TestAppContext) {
    let mut d = open(cx, json!([note("held")]));
    d.click("diff-send-notes-btn");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    let id = req.params.as_ref().unwrap()["client_request_id"]
        .as_str()
        .unwrap();
    d.click("batch-check-status");
    let query = d.request("annotation.reconcile_batch");
    assert_eq!(query.params.unwrap()["client_request_id"], id);
    d.wire_barrier();
}

#[gpui_kit::test]
fn online_timeout_polls_persisted_receipt_with_a_fixed_budget_and_never_resends(
    cx: &mut TestAppContext,
) {
    let mut d = configured(cx, Duration::from_millis(600));
    d.click("stage-toggle-diff");
    d.full(TREE, 2);
    let rows = json!([note("held")]);
    d.notes("live", rows.clone(), json!([]));
    d.click("diff-send-notes-btn");
    d.input("do this once");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    let id = req.params.as_ref().unwrap()["client_request_id"]
        .as_str()
        .unwrap();
    let batches = json!([pending("persisted", id)]);
    d.notes("skip", rows.clone(), batches.clone());
    for attempt in 0..5 {
        if attempt > 0 {
            cx.executor().advance_clock(Duration::from_secs(2));
        }
        let q = d.request("annotation.reconcile_batch");
        assert_eq!(
            q.params.as_ref().unwrap(),
            &json!({"workspace_id":"main","target_thread_id":"Build","client_request_id":id})
        );
        d.ok(
            q,
            json!({"state":"persisted","turn_id":"turn","event_seq":43}),
        );
        if attempt < 4 {
            d.wire_barrier();
        }
    }
    d.notes("skip", rows.clone(), batches);
    d.contains("diff-pending-batches", "Still processing");
    d.contains("batch-check-status", "Check status");
    d.cx.update(|w, _| {
        assert!(
            w.try_find(gpui_kit::SharedString::from(format!("batch-release-{id}")))
                .is_none()
        );
        assert!(
            w.try_find(gpui_kit::SharedString::from(format!(
                "batch-mark-sent-{id}"
            )))
            .is_none()
        );
    });
    cx.executor().advance_clock(Duration::from_secs(15));
    d.wire_barrier();
    d.click("batch-check-status");
    let q = d.request("annotation.reconcile_batch");
    d.ok(q, json!({"state":"not_committed"}));
    d.notes("skip", rows, json!([]));
    d.gone("diff-pending-batches");
    d.contains("batch-error", "Nothing was dispatched");
    d.wire_barrier();
}

#[gpui_kit::test]
fn writes_serialize_and_overlapping_skip_cannot_overwrite_a_committed_change(
    cx: &mut TestAppContext,
) {
    let a = note("saved");
    let mut d = open(cx, json!([a]));
    d.click("diff-reconcile-btn");
    d.full(TREE, 2);
    let live = d.request("annotation.list");
    assert_eq!(live.params.as_ref().unwrap()["reconcile"], "live");
    d.panel(ReviewPanelAction::InlineCard(InlineCardAction::Delete(
        "saved".into(),
    )));
    d.panel(ReviewPanelAction::Refresh);
    d.full(TREE, 2);
    let skip = d.request("annotation.list");
    assert_eq!(skip.params.as_ref().unwrap()["reconcile"], "skip");
    d.wire_barrier();
    d.ok(live, json!({"pending_batches":[],"annotations":[a]}));
    let delete = d.request("annotation.delete");
    assert_eq!(
        delete.params.as_ref().unwrap(),
        &json!({"annotation_id":"saved","expected_revision":1})
    );
    d.ok(delete, json!({"ok":true}));
    d.notes("skip", json!([]), json!([]));
    d.ok(skip, json!({"pending_batches":[],"annotations":[a]}));
    d.wire_barrier();
    assert!(!d.has("diff-note-saved"));
}

#[gpui_kit::test]
fn budget_and_conflict_errors_preserve_the_batch_until_explicit_reconfirmation(
    cx: &mut TestAppContext,
) {
    let mut a = note("saved");
    let mut d = open(cx, json!([a]));
    d.click("diff-send-notes-btn");
    d.input("review once");
    d.click("batch-send-submit");
    let first = d.request("annotation.send_batch");
    let id = first.params.as_ref().unwrap()["client_request_id"].clone();
    d.error(first, RpcErrorKind::InvalidStateTransition);
    d.notes("skip", json!([a]), json!([]));
    d.contains("batch-error", "test error");
    assert!(!d.has("diff-detached-notes"));
    d.click("batch-send-submit");
    let second = d.request("annotation.send_batch");
    assert_ne!(second.params.as_ref().unwrap()["client_request_id"], id);
    d.error(
        second,
        RpcErrorKind::AnnotationConflict {
            annotation_ids: vec![AnnotationId::try_new("saved").unwrap()],
        },
    );
    a["body_md"] = json!("remote revision");
    a["revision"] = json!(2);
    d.notes("skip", json!([a]), json!([]));
    d.wait("batch-review-updates");
    d.click("batch-send-submit");
    d.wire_barrier();
    d.click("batch-review-updates");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    let p = req.params.as_ref().unwrap();
    assert_eq!(p["items"][0]["expected_revision"], 2);
    assert_eq!(p["extra_note"], "review once");
    a["status"] = json!("sent");
    a["revision"] = json!(3);
    a["sent_thread_id"] = json!("Build");
    a["sent_turn_id"] = json!("turn");
    d.ok(
        req,
        json!({"turn_id":"turn","event_seq":43,"sent_count":1,"annotations":[a]}),
    );
    d.notes("skip", json!([a]), json!([]));
    d.receipt_page("turn");
    d.gone("diff-batch-confirm");
    d.active_thread("Build");
    d.wire_barrier();
}

#[gpui_kit::test]
fn same_session_resync_waits_for_the_active_write_and_ignores_its_stale_snapshot(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, json!([note("saved")]));
    d.click("diff-reconcile-btn");
    d.full(TREE, 2);
    let stale = d.request("annotation.list");
    d.push("catalog.snapshot", live_snapshot());
    d.wait("diff-disconnected-banner");
    d.push("projection.snapshot_end", json!({}));
    d.full(TREE, 3);
    review::answer_probe(&mut d);
    d.click("diff-reconcile-btn");
    d.full(TREE, 4);
    d.wire_barrier();
    d.ok(
        stale,
        json!({"pending_batches":[],"annotations":[note("stale")]}),
    );
    let skip = d.request("annotation.list");
    assert_eq!(skip.params.as_ref().unwrap()["reconcile"], "skip");
    d.ok(
        skip,
        json!({"pending_batches":[],"annotations":[note("stale")]}),
    );
    d.notes("live", json!([note("fresh")]), json!([]));
    d.wait("diff-note-fresh");
    assert!(!d.has("diff-note-stale"));
    d.wire_barrier();
}

#[gpui_kit::test]
fn successful_send_keeps_newer_confirmation_text_for_the_next_selection(cx: &mut TestAppContext) {
    let mut a = note("sent");
    let b = note("next");
    let mut d = open(cx, json!([a, b]));
    d.click("diff-send-notes-btn");
    d.click("batch-note-next");
    d.input("original");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    d.input(" plus newer text");
    a["revision"] = json!(2);
    a["status"] = json!("sent");
    d.ok(
        req,
        json!({"turn_id":"t","event_seq":43,"sent_count":1,"annotations":[a]}),
    );
    d.notes("skip", json!([a, b]), json!([]));
    d.receipt_page("t");
    d.gone("diff-batch-confirm");
    d.click("stage-toggle-diff");
    d.full(TREE, 2);
    d.notes("skip", json!([a, b]), json!([]));
    d.click("diff-send-notes-btn");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    let p = req.params.unwrap();
    assert_eq!(p["extra_note"], "original plus newer text");
    assert_eq!(p["items"], json!([{"id":"next","expected_revision":1}]));
}

#[gpui_kit::test]
fn outside_backlinks_survive_resolution_and_pending_inspection_opens_the_target_thread(
    cx: &mut TestAppContext,
) {
    let mut a = note("outside");
    a["scope"] = json!(BASE);
    a["status"] = json!("resolved");
    a["sent_thread_id"] = json!("missing");
    a["sent_turn_id"] = json!("t");
    let mut d = open(cx, json!([a]));
    d.contains("diff-outside-outside", "Against main");
    d.click("diff-note-outside-view");
    d.contains("diff-annotation-notice", "no longer available");
    d.click("diff-note-outside-reopen");
    let req = d.request("annotation.update");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"annotation_id":"outside","expected_revision":1,"status":"open"})
    );
    d.error(
        req,
        RpcErrorKind::AnnotationConflict {
            annotation_ids: vec![AnnotationId::try_new("outside").unwrap()],
        },
    );
    let mut batch = pending("uncertain", "inspect");
    batch["target_thread_id"] = json!("Review");
    d.notes("skip", json!([note("held")]), json!([batch]));
    d.contains("diff-annotation-notice", "changed elsewhere");
    d.click("batch-inspect-inspect");
    d.active_thread("Review");
    d.gone("harn-diff-panel");
}

#[gpui_kit::test]
fn manual_thread_chips_append_to_existing_text_without_sending_or_consuming_notes(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, json!([note("manual")]));
    d.primary("l");
    d.input("existing");
    d.click("diff-send-notes-btn");
    d.click("batch-attach-chips");
    d.wait("chip-0");
    assert_eq!(d.text(), "existing");
    d.wait("stage-diff-notes");
    d.wire_barrier();
    d.key("enter");
    let req = d.request("thread.send_message");
    let p = req.params.unwrap();
    assert_eq!(p["thread_id"], "Build");
    assert_eq!(
        p["context"]["attachments"][0]["diff_note"]["origin"],
        "manual"
    );
}

#[gpui_kit::test]
fn filtered_draft_can_reveal_its_file_without_an_annotation_read(cx: &mut TestAppContext) {
    let mut d = open(cx, json!([]));
    let mut doc = review::snapshot(TREE, 2);
    doc["files"][1] = doc["files"][0].clone();
    doc["files"][1]["old_path"] = json!("extra.rs");
    doc["files"][1]["new_path"] = json!("extra.rs");
    d.panel(ReviewPanelAction::Refresh);
    let req = d.diff_request(TREE, "full");
    d.ok(req, doc.clone());
    d.empty_notes("skip");
    d.wire_barrier();
    d.panel(ReviewPanelAction::AddAnnotation(DiffLineRange::new(
        "extra.rs",
        DiffSide::Modified,
        1,
        1,
    )));
    d.input("hidden draft");
    d.click("edits-review-btn");
    let req = d.diff_request(TREE, "full");
    d.ok(req, doc);
    d.contains("diff-unmounted-draft-bar", "hidden draft");
    d.click("diff-show-all-draft");
    d.gone("diff-unmounted-draft-bar");
    d.wait("diff-draft-1");
    d.wire_barrier();
}

#[gpui_kit::test]
fn escape_dismisses_only_the_topmost_review_surface(cx: &mut TestAppContext) {
    let mut lost = note("lost");
    lost["status"] = json!("detached");
    let rows = json!([note("free"), note("held"), lost]);
    let mut d = open(cx, rows.clone());
    d.cx.simulate_resize(size(px(820.), px(900.)));
    d.wait("diff-overlay-drawer");
    d.panel(ReviewPanelAction::Refresh);
    d.full(TREE, 2);
    d.click("diff-note-lost-reanchor");
    d.notes("skip", rows, json!([pending("uncertain", "foreign")]));
    d.panel(ReviewPanelAction::InlineCard(InlineCardAction::StartEdit(
        "free".into(),
    )));
    d.click("batch-release-foreign");
    d.panel(ReviewPanelAction::ToggleScopeMenu);
    d.click("diff-send-notes-btn");
    d.wait("diff-batch-confirm");

    d.key("escape");
    d.gone("diff-batch-confirm");
    d.wait("batch-confirm-foreign");
    d.wait("diff-scope-working-tree");
    d.wait("diff-note-free-save");
    d.wait("diff-reanchor-banner");

    // Closing the modal restores Diff focus. Refocus the original editor under the menu.
    d.cx.update(|w, cx| {
        use gpui_kit::Focusable as _;
        let view = d.view.read(cx);
        assert!(view.diff_state().focus_handle(cx).is_focused(w));
        let input = view
            .diff_review()
            .editor_input(&InlineEditorKey::EditNote("free".into()))
            .unwrap();
        w.focus(&input.focus_handle(cx), cx);
    });
    draw_frame(&mut d.cx);
    d.key("escape");
    d.gone("batch-confirm-foreign");
    d.wait("diff-scope-working-tree");
    d.key("escape");
    d.gone("diff-scope-working-tree");
    d.wait("diff-note-free-save");
    d.key("escape");
    d.gone("diff-note-free-save");
    d.wait("diff-note-free-edit");
    d.wait("diff-reanchor-banner");
    d.key("escape");
    d.gone("diff-reanchor-banner");
    d.wait("diff-overlay-drawer");
    d.key("escape");
    d.gone("diff-overlay-drawer");
    d.wire_barrier();
}

#[gpui_kit::test]
fn switching_workspaces_refreshes_visible_notes_and_pending_deliveries(cx: &mut TestAppContext) {
    let mut d = open(cx, json!([note("previous")]));
    d.click("ws-row-child");
    let req = d.request("workspace.diff");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"workspace_id":"child","scope":TREE,"detail":"full"})
    );
    let mut doc = review::snapshot(TREE, 2);
    doc["workspace_id"] = json!("child");
    d.ok(req, doc);
    let mut held = note("held");
    held["workspace_id"] = json!("child");
    d.notes(
        "skip",
        json!([held]),
        json!([pending("uncertain", "foreign")]),
    );
    d.wait("diff-note-held");
    d.gone("diff-note-previous");
    d.contains("diff-pending-batches", "Delivery outcome uncertain");
    d.wire_barrier();
}

#[gpui_kit::test]
fn terminal_receipt_survives_a_late_send_timeout(cx: &mut TestAppContext) {
    let mut d = configured(cx, Duration::from_secs(1));
    d.click("stage-toggle-diff");
    d.full(TREE, 2);
    let rows = json!([note("held")]);
    d.notes("live", rows.clone(), json!([]));
    d.click("diff-send-notes-btn");
    d.click("batch-send-submit");
    let send = d.request("annotation.send_batch");
    d.click("batch-check-status");
    let query = d.request("annotation.reconcile_batch");
    assert_eq!(
        query.params.as_ref().unwrap()["client_request_id"],
        send.params.unwrap()["client_request_id"]
    );
    d.ok(query, json!({"state":"not_committed"}));
    // This snapshot overlaps the outstanding send and cannot advance the cache.
    d.empty_notes("skip");
    d.contains("batch-error", "Nothing was dispatched");
    d.gone("batch-check-status");
    d.notes("skip", rows, json!([]));
    d.wire_barrier();
    d.contains("batch-error", "Nothing was dispatched");
    d.contains("diff-annotation-notice", "Nothing was dispatched");
    d.gone("diff-pending-batches");
}

#[gpui_kit::test]
fn foreign_pending_delivery_unchecks_only_the_occupied_selection(cx: &mut TestAppContext) {
    let rows = json!([note("free"), note("held")]);
    let mut d = open(cx, rows.clone());
    d.click("diff-send-notes-btn");
    d.contains("batch-send-submit", "Send 2");
    review::sibling(&d, milestone(43, "turn_completed", json!({"turn_id":"t"})));
    d.wire_barrier();
    cx.executor().advance_clock(Duration::from_millis(100));
    d.full(TREE, 2);
    d.notes("skip", rows, json!([pending("persisted", "foreign")]));
    d.contains("batch-note-held", "☐");
    d.contains("batch-send-submit", "Send 1");
    d.click("batch-send-submit");
    let req = d.request("annotation.send_batch");
    assert_eq!(
        req.params.unwrap()["items"],
        json!([{"id":"free","expected_revision":1}])
    );
}
