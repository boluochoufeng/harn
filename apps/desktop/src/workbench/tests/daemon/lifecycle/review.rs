//! Drives live review navigation, projection changes, and reader visibility over a mock socket.

use super::*;
use crate::daemon::Brief;
use crate::review::DiffAnchorSide;
use crate::workbench::WorkbenchContent;
use gpui_kit::component::diff::{DiffLineRange, DiffSide};

const TREE: &str = "working_tree";
const BASE: &str = "against_base";
const FILE: &str = "src/lib.rs";
const PATCH: &str = "@@ -1 +1 @@\n-original line\n+updated line\n";

pub(super) fn snapshot(scope: &str, added: u32) -> Value {
    json!({
        "workspace_id":"main","scope":scope,"detail":"full","base_ref":"main",
        "files":[
            {"status":"modified","old_path":FILE,"new_path":FILE,"additions":1,"deletions":1,
            "is_binary":false,"is_truncated":false,"hunks":[{
                "header":"@@ -1 +1 @@","old_start":1,"old_count":1,"new_start":1,"new_count":1,
                "hunk_fingerprint":"fp","lines":[
                    {"kind":"deleted","old_line":1,"content":"original line"},
                    {"kind":"added","new_line":1,"content":"updated line"}
                ]
            }]},
            {"status":"added","new_path":"extra.rs","additions":added-1,"deletions":0,
             "is_binary":false,"is_truncated":false,"hunks":[]}
        ],
        "total_additions":added,"total_deletions":1,"is_truncated":false
    })
}

fn changes(seq: i64, entries: Value) -> Value {
    milestone(
        seq,
        "tool_result",
        json!({"tool_call_id":format!("tool{seq}"),"kind":"file_change","status":"completed","file_changes":entries}),
    )
}

pub(super) fn edits() -> Vec<Value> {
    vec![
        milestone(1, "user_message", json!({"text":"edit the file"})),
        changes(
            2,
            json!([
                {"path":"/repo/main/src/./lib.rs","change":{"kind":"update"},"diff":PATCH},
                {"path":"/repo/main/src/./lib.rs","change":{"kind":"update"},"diff":PATCH},
                {"path":"/repo/main-other/lib.rs","change":{"kind":"update"},"diff":PATCH},
                {"path":"../escape.rs","change":{"kind":"update"},"diff":PATCH}
            ]),
        ),
    ]
}

pub(super) fn attachments() -> Vec<Value> {
    let note = |id: &str, text: &str| {
        json!({
            "kind":"diff_note","id":id,"label":id,"payload":"Keep this explanation","file_path":FILE,
            "diff_note":{"annotation_id":id,"scope":BASE,"side":"old","start_line":1,"end_line":1,
                "hunk_fingerprint":"fp","origin":"manual","anchor":{"target_lines":[text],"before_context":[],"after_context":[]}}
        })
    };
    vec![milestone(
        1,
        "user_message",
        json!({"text":"review","context":{"body_text":"review","attachments":[
            note("original","original line"),
            {"kind":"file","id":"file","label":"Source","payload":"","file_path":"/repo/main/src/lib.rs"},
            note("changed","removed text")
        ]}}),
    )]
}

pub(super) fn open(cx: &mut TestAppContext, events: Vec<Value>) -> Desktop {
    let mut d = Desktop::open_with_queries(cx, true, true);
    let history = d.request("thread.events");
    d.ok(history, json!({"events":events,"has_more":false}));
    answer_probe(&mut d);
    d.ready_editor();
    assert!(d.requests.try_recv().is_err());
    d
}

pub(super) fn answer_probe(d: &mut Desktop) {
    let probe = d.request("provider.probe_health");
    d.frames
        .send(RpcFrame::Response(discovery_response(&probe).unwrap()))
        .unwrap();
}

impl Desktop {
    pub(super) fn empty_notes(&mut self, mode: &str) {
        let req = self.request("annotation.list");
        assert_eq!(
            req.params.as_ref().unwrap(),
            &json!({"workspace_id":"main","reconcile":mode})
        );
        self.ok(req, json!({"annotations":[],"pending_batches":[]}));
        if mode == "live" {
            wait_until(
                &mut self.cx,
                WAIT_TIMEOUT,
                "committed live reconciliation",
                |cx| {
                    cx.update(|_, cx| {
                        self.view
                            .read(cx)
                            .live_review()
                            .unwrap()
                            .store
                            .annotation_cache(&WorkspaceId::try_new("main").unwrap())
                            .is_some_and(|c| c.live_reconciled)
                    })
                },
            );
        }
    }

    pub(super) fn diff_request(&mut self, scope: &str, detail: &str) -> RpcRequest {
        let req = self.request("workspace.diff");
        assert_eq!(
            req.params.as_ref().unwrap(),
            &json!({"workspace_id":"main","detail":detail,"scope":scope})
        );
        req
    }

    pub(super) fn full(&mut self, scope: &str, additions: u32) {
        let req = self.diff_request(scope, "full");
        let revision = self.cx.update(|_, cx| {
            let doc = self.view.read(cx).diff_document();
            doc.meta.as_ref().map(|_| doc.revision)
        });
        self.ok(req, snapshot(scope, additions));
        wait_until(&mut self.cx, WAIT_TIMEOUT, "fresh diff", |cx| {
            cx.update(|_, cx| {
                let doc = self.view.read(cx).diff_document();
                Some(doc.revision) != revision
                    && doc.meta.as_ref().is_some_and(|meta| {
                        meta.scope.as_str() == scope && meta.total_additions == additions
                    })
            })
        });
        self.wait("diff-inspector-viewport");
        self.gone("diff-loading");
    }

    pub(super) fn check_highlight(&mut self, side: Option<DiffAnchorSide>) {
        self.cx.update(|_, cx| {
            let v = self.view.read(cx);
            assert_eq!(
                v.diff_review().target_highlight().map(|h| (
                    h.viewer_path.as_str(),
                    h.side,
                    h.start_line,
                    h.end_line
                )),
                side.map(|s| (FILE, s, 1, 1))
            );
        });
    }

    pub(super) fn scope(&mut self, option: &'static str) {
        self.click("diff-scope-trigger");
        self.click(option);
    }

    pub(super) fn check_empty_viewer(&mut self) {
        self.cx.update(|_, cx| {
            let v = self.view.read(cx);
            assert!(v.diff_document().files.is_empty());
            assert!(v.diff_state().read(cx).files().is_empty());
            assert!(v.diff_state().read(cx).selected_lines().is_none());
        });
        self.check_highlight(None);
    }

    fn check_brief(&mut self, detail: &str, added: u32) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, "working tree discovery", |cx| {
            cx.update(|_, cx| {
                let v = self.view.read(cx);
                let ws = WorkspaceId::try_new("main").unwrap();
                let Some(Brief::Ready(r)) = v.daemon.brief(&ws) else {
                    return false;
                };
                r.scope == harn_protocol::DiffScope::WorkingTree
                    && json!(r.detail) == detail
                    && r.total_additions == added
                    && v.live_working_tree_header_stats(&ws).unwrap().additions == added as usize
            })
        });
    }

    pub(super) fn wire_barrier(&mut self) {
        self.cx
            .update(|_, cx| self.view.update(cx, |v, cx| v.refresh_daemon_status(cx)));
        let status = self.request(METHOD_SYSTEM_STATUS);
        self.ok(status, json!(sample_status(0, FocusCounts::default())));
        wait_until(&mut self.cx, WAIT_TIMEOUT, "status response", |cx| {
            cx.update(|_, cx| self.view.read(cx).daemon.can_quick_refresh())
        });
        assert!(self.requests.try_recv().is_err());
    }
}

#[gpui_kit::test]
fn captured_entries_open_filtered_files_hunks_and_each_side_without_listing_notes(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, edits());
    d.wait("edits-review-btn");
    d.contains("edit-file-1", "/repo/main-other/lib.rs");
    d.contains("edit-file-0", "../escape.rs");
    for (row, badge, jump) in [
        ("edit-file-1", "edit-file-outside-1", "edit-file-open-1"),
        ("edit-file-0", "edit-file-outside-0", "edit-file-open-0"),
    ] {
        assert!(d.has(badge) && !d.has(jump));
        d.click(row);
        assert!(!d.has("edit-hunk-open-1-0-0") && !d.has("edit-hunk-open-0-0-0"));
        d.click(row);
    }
    d.click("edits-review-btn");
    d.full(TREE, 7);
    d.contains("diff-turn-filter-chip", "Turn files: showing 1 of 2");
    d.cx.update(|_, cx| assert_eq!(d.view.read(cx).diff_document().total_stats(), (7, 1)));
    d.click("diff-turn-filter-clear");
    d.cx.update(|_, cx| assert_eq!(d.view.read(cx).diff_document().files.len(), 2));
    d.click("diff-collapse-btn");
    d.click("edit-file-open-2");
    d.full(TREE, 7);
    d.gone("diff-target-banner");
    d.check_highlight(None);
    d.click("diff-collapse-btn");
    d.click("edit-file-2");
    d.wait("edit-hunk-open-2-1-0");
    for (id, side) in [
        ("edit-hunk-open-2-0-0", DiffAnchorSide::New),
        ("edit-line-2-1-0-0", DiffAnchorSide::Old),
        ("edit-line-2-0-0-1", DiffAnchorSide::New),
    ] {
        d.click(id);
        d.contains("diff-target-banner", "Locating target");
        d.full(TREE, 7);
        d.contains("diff-target-banner", "Target located");
        d.check_highlight(Some(side));
        d.click("diff-collapse-btn");
    }
    d.wire_barrier();
}

#[gpui_kit::test]
fn reported_edit_line_opens_on_unmodified_key_down(cx: &mut TestAppContext) {
    use gpui_kit::{InputEvent as _, KeyDownEvent, Keystroke};

    let mut d = open(cx, edits());
    d.wait("edit-file-2");
    d.click("edit-file-2");
    d.wait("edit-line-2-0-0-0");
    d.key("space");
    assert!(!d.has("edit-line-2-0-0-0"));
    d.key("space");
    assert!(d.has("edit-line-2-0-0-0"));
    // Tab from the expanded row through the file and hunk jumps to the deletion.
    for _ in 0..3 {
        d.cx.update(|w, cx| w.focus_next(cx));
        draw_frame(&mut d.cx);
    }
    d.key("shift-enter");
    assert!(!d.has("harn-diff-panel"));
    d.cx.update(|w, cx| {
        w.dispatch_event(
            KeyDownEvent {
                keystroke: Keystroke::parse("enter").unwrap(),
                is_held: false,
                prefer_character_input: false,
            }
            .to_platform_input(),
            cx,
        );
    });
    draw_frame(&mut d.cx);
    d.full(TREE, 2);
    d.check_highlight(Some(DiffAnchorSide::Old));
    d.wire_barrier();
}

#[gpui_kit::test]
fn attachment_preview_is_exclusive_and_historical_scope_and_fallback_are_read_only(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, attachments());
    d.wait("prompt-attachment-0");
    d.click("prompt-attachment-0");
    d.contains("prompt-attachment-excerpt", "- original line");
    d.click("prompt-attachment-1");
    assert!(!d.has("prompt-attachment-excerpt"));
    d.click("prompt-attachment-open-diff");
    d.full(TREE, 3);
    d.gone("diff-target-banner");
    d.click("diff-collapse-btn");
    d.click("prompt-attachment-0");
    d.contains("prompt-attachment-excerpt", "- original line");
    d.click("prompt-attachment-open-diff");
    d.full(TREE, 3);
    d.contains("diff-target-switch-scope", "Switch to Against main");
    d.check_highlight(None);
    d.click("diff-target-switch-scope");
    d.check_empty_viewer();
    d.full(BASE, 9);
    d.contains("diff-target-banner", "Target located");
    d.check_highlight(Some(DiffAnchorSide::Old));
    d.check_brief("full", 3);
    d.click("diff-collapse-btn");
    d.click("prompt-attachments-more");
    d.click("prompt-attachment-2");
    d.click("prompt-attachment-open-diff");
    d.full(BASE, 9);
    d.contains("diff-target-banner", "Target lines changed");
    d.contains("diff-target-snippet", "- removed text");
    d.contains("diff-target-note", "Keep this explanation");
    d.check_highlight(None);
    let state = d.cx.update(|_, cx| d.view.read(cx).diff_state().clone());
    d.cx.update(|_, cx| state.update(cx, |s, cx| s.set_file_collapsed(FILE, true, cx)));
    draw_frame(&mut d.cx);
    d.cx.update(|_, cx| assert!(state.read(cx).is_file_collapsed(FILE)));
    d.click("diff-target-view-file");
    d.cx.update(|_, cx| assert!(!state.read(cx).is_file_collapsed(FILE)));
    d.check_highlight(None);
    d.wire_barrier();
}

#[gpui_kit::test]
fn scope_switch_and_resync_clear_selection_and_reject_old_success_and_error(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, edits());
    d.wait("edit-file-2");
    d.click("edit-file-2");
    d.click("edit-line-2-0-0-1");
    d.full(TREE, 4);
    d.contains("diff-target-banner", "Target located");
    d.check_highlight(Some(DiffAnchorSide::New));
    d.scope("diff-scope-against-base");
    d.check_empty_viewer();
    assert!(!d.has("diff-target-banner"));
    let old_base = d.diff_request(BASE, "full");
    d.scope("diff-scope-working-tree");
    let stale = d.diff_request(TREE, "full");
    d.scope("diff-scope-against-base");
    let failed = d.diff_request(BASE, "full");
    d.scope("diff-scope-working-tree");
    let current = d.diff_request(TREE, "full");
    d.ok(stale, snapshot(TREE, 99));
    d.error(old_base, RpcErrorKind::NotFound);
    d.wire_barrier();
    d.check_empty_viewer();
    d.ok(current, snapshot(TREE, 5));
    d.check_brief("full", 5);
    d.error(failed, RpcErrorKind::NotFound);
    d.wire_barrier();
    assert!(!d.has("diff-error") && !d.has("diff-target-banner"));
    d.click("edit-line-2-0-0-1");
    let old_line = d.diff_request(TREE, "full");
    d.click("edit-line-2-0-0-0");
    let old_error = d.diff_request(TREE, "full");
    d.click("edit-line-2-0-0-1");
    d.full(TREE, 5);
    d.contains("diff-target-banner", "Target located");
    d.ok(old_line, snapshot(TREE, 90));
    d.error(old_error, RpcErrorKind::NotFound);
    d.wire_barrier();
    d.check_highlight(Some(DiffAnchorSide::New));
    assert!(!d.has("diff-error"));
    d.cx.update(|_, cx| assert_eq!(d.view.read(cx).diff_document().total_stats(), (5, 1)));
    d.check_brief("full", 5);
    let state = d.cx.update(|_, cx| d.view.read(cx).diff_state().clone());
    d.cx.update(|_, cx| {
        state.update(cx, |s, cx| {
            s.set_selected_lines(Some(DiffLineRange::new(FILE, DiffSide::Modified, 1, 1)), cx)
        })
    });
    let scope = d.cx.update(|_, cx| {
        assert!(state.read(cx).selected_lines().is_some());
        d.view.read(cx).daemon.scope()
    });
    d.push("catalog.snapshot", live_snapshot());
    d.contains("diff-target-banner", "Offline");
    d.check_highlight(None);
    d.cx.update(|_, cx| {
        assert_eq!(d.view.read(cx).daemon.scope(), scope);
        assert!(state.read(cx).selected_lines().is_none());
    });
    d.push("projection.snapshot_end", json!({}));
    d.wait("diff-loading");
    d.check_empty_viewer();
    d.full(TREE, 6);
    answer_probe(&mut d);
    d.contains("diff-target-banner", "Target located");
    d.check_highlight(Some(DiffAnchorSide::New));
    d.wire_barrier();
}

#[gpui_kit::test]
fn new_thread_and_header_share_working_tree_stats_across_out_of_order_results(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, vec![]);
    d.click("stage-new-tab");
    let summary = d.diff_request(TREE, "summary");
    d.wait("new-canvas-hero");
    assert!(!d.has("new-canvas-open-diff"));
    d.click("stage-toggle-diff");
    let full = d.diff_request(TREE, "full");
    d.empty_notes("live");
    let mut partial = snapshot(TREE, 6);
    partial["is_truncated"] = json!(true);
    d.ok(full, partial);
    d.wait("stage-diff-truncated");
    d.wait("new-canvas-open-diff");
    d.contains("workspace-summary", "2 changed files · Partial");
    d.ok(summary,json!({"workspace_id":"main","detail":"summary","scope":TREE,"base_ref":"main","files":[],"total_additions":0,"total_deletions":0,"is_truncated":false}));
    d.scope("diff-scope-against-base");
    d.full(BASE, 9);
    d.check_brief("full", 6);
    d.contains("workspace-summary", "2 changed files · Partial");
    assert!(d.has("stage-diff-truncated") && !d.has("stage-open-editor"));
    d.primary("shift-t");
    d.click("diff-refresh-btn");
    d.full(BASE, 10);
    let list = d.request("annotation.list");
    assert_eq!(list.params.as_ref().unwrap()["reconcile"], "skip");
    d.ok(
        list,
        json!({"pending_batches":[],"annotations":[{
            "id":"note","workspace_id":"main","revision":1,"file_path":FILE,"scope":TREE,
            "side":"new","start_line":1,"end_line":1,"hunk_fingerprint":"fp",
            "status":"open","body_md":"Review","created_at_ms":1,"updated_at_ms":1
        }]}),
    );
    d.click("diff-collapse-btn");
    d.wait("stage-diff-notes");
    d.contains("new-canvas-review-notes", "Review 1 note");
    d.click("new-canvas-review-notes");
    d.full(BASE, 10);
    d.empty_notes("skip");
    d.check_brief("full", 6);
    d.wire_barrier();
}

pub(super) fn sibling(d: &Desktop, mut event: Value) {
    event["thread_id"] = json!("Review");
    d.push("event.appended", event);
}

#[gpui_kit::test]
fn sibling_updates_coalesce_and_refresh_only_existing_discovery_when_hidden(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, edits());
    let change = |seq| {
        changes(
            seq,
            json!([{"path":FILE,"change":{"kind":"update"},"diff":PATCH}]),
        )
    };
    let done = |seq| milestone(seq, "turn_completed", json!({"turn_id":"t"}));
    cx.executor().advance_clock(Duration::from_secs(1));
    d.wire_barrier();
    d.click("stage-toggle-diff");
    d.full(TREE, 2);
    d.empty_notes("live");
    sibling(&d, change(43));
    sibling(&d, change(44));
    d.wire_barrier();
    cx.executor().advance_clock(Duration::from_millis(100));
    d.full(TREE, 7);
    d.empty_notes("skip");
    d.check_brief("full", 7);
    d.click("diff-collapse-btn");
    sibling(&d, done(45));
    d.wire_barrier();
    cx.executor().advance_clock(Duration::from_millis(100));
    let summary = d.diff_request(TREE, "summary");
    d.empty_notes("skip");
    let mut result = snapshot(TREE, 12);
    result["detail"] = json!("summary");
    result["files"][0]["hunks"] = json!([]);
    d.ok(summary, result);
    d.check_brief("summary", 12);
    d.cx.update(|_, cx| {
        let v = d.view.read(cx);
        let cache = v
            .live_review()
            .unwrap()
            .store
            .working_tree_diff(&WorkspaceId::try_new("main").unwrap())
            .unwrap();
        assert!(cache.is_dirty());
        assert_eq!(cache.detail, Some(harn_protocol::DiffDetail::Full));
        assert_eq!(v.diff_document().total_stats(), (7, 1));
    });
    d.wire_barrier();
}

fn reader_width(d: &mut Desktop) -> f32 {
    d.cx.update(|_, cx| {
        let WorkbenchContent::Live { reader, .. } = &d.view.read(cx).content else {
            panic!("expected live reader")
        };
        reader.reading_width()
    })
}

#[gpui_kit::test]
fn resizing_diff_preserves_sidebar_and_restores_composer_on_overlay_escape(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, edits());
    d.cx.simulate_resize(size(px(820.), px(540.)));
    d.primary("shift-d");
    d.wait("diff-overlay-drawer");
    d.full(TREE, 2);
    d.empty_notes("live");
    d.cx.simulate_resize(size(px(1380.), px(540.)));
    d.gone("diff-overlay-drawer");
    d.cx.update(|w, cx| w.focus(&d.view.read(cx).sidebar_focus.clone(), cx));
    draw_frame(&mut d.cx);
    d.click("stage-toggle-diff");
    d.gone("harn-diff-panel");
    d.cx.update(|w, cx| assert!(d.view.read(cx).sidebar_focus.is_focused(w)));

    d.primary("shift-d");
    d.full(TREE, 3);
    d.empty_notes("skip");
    d.primary("l");
    let composer = d.cx.update(|w, cx| {
        assert!(w.focused_input(cx).is_some());
        w.focused(cx).unwrap()
    });
    d.cx.simulate_resize(size(px(820.), px(540.)));
    d.wait("diff-overlay-drawer");
    d.key("escape");
    d.gone("harn-diff-panel");
    d.cx.update(|w, _| assert!(composer.is_focused(w)));
    d.wire_barrier();
}

#[gpui_kit::test]
fn overlay_restores_focus_disarms_stop_and_gates_completion_until_uncovered(
    cx: &mut TestAppContext,
) {
    let mut d = open(
        cx,
        vec![milestone(1, "user_message", json!({"text":"question"}))],
    );
    d.cx.simulate_resize(size(px(820.), px(540.)));
    d.running("Build", "t");
    d.wait("composer-stop");
    let width = reader_width(&mut d);
    d.key("escape");
    d.wait("stop-confirm");
    d.primary("shift-d");
    d.wait("diff-overlay-drawer");
    assert!(!d.has("stop-confirm"));
    assert_eq!(reader_width(&mut d), width);
    d.full(TREE, 2);
    d.empty_notes("live");
    d.key("escape");
    assert!(!d.has("diff-overlay-drawer") && !d.has("stop-confirm"));
    d.cx.update(|w, cx| assert!(w.focused_input(cx).is_some()));
    d.wire_barrier();
    d.primary("shift-d");
    d.full(TREE, 3);
    d.empty_notes("skip");
    d.push(
        "event.appended",
        milestone(43, "turn_completed", json!({"turn_id":"t"})),
    );
    d.push(
        "thread.status_changed",
        json!({"thread_id":"Build","workspace_id":"main","status":{"state":"ready"}}),
    );
    d.active_thread("ready");
    for _ in 0..3 {
        d.cx.update(|w, cx| w.simulate_next_frame(cx));
        draw_frame(&mut d.cx);
    }
    d.wire_barrier();
    d.key("escape");
    d.cx.update(|w, cx| w.simulate_next_frame(cx));
    let receipt = d.request("thread.mark_read");
    assert_eq!(
        receipt.params.as_ref().unwrap()["mode"]["completed_seq"],
        43
    );
    d.ok(receipt, json!({"outcome":"marked_read"}));
    d.primary("b");
    d.primary("shift-d");
    d.full(TREE, 4);
    d.empty_notes("skip");
    assert!(!d.has("diff-overlay-drawer"));
    assert!(reader_width(&mut d) >= 440.);
    d.cx.update(|w, cx| {
        assert!(w.find("live-stage").bounds().size.width >= px(440.));
        assert_eq!(d.view.read(cx).layout.diff_width_px(), 448.);
    });
    for width in [850., 820., 1380.] {
        d.cx.simulate_resize(size(px(width), px(540.)));
        draw_frame(&mut d.cx);
        d.cx.update(|w, cx| {
            assert_eq!(d.view.read(cx).layout.diff_width_px(), 448.);
            assert!(w.find("live-stage").bounds().size.width >= px(440.));
            let actual = f32::from(w.find("harn-diff-panel").bounds().size.width);
            assert!(
                (actual - 448_f32.min(width - 442.)).abs() < 1.,
                "unexpected width {actual} at {width}"
            );
        });
    }
    d.wire_barrier();
}

#[gpui_kit::test]
fn target_retry_relocates_and_ambiguous_matches_never_offer_a_guessed_file(
    cx: &mut TestAppContext,
) {
    let mut d = open(cx, attachments());
    d.wait("prompt-attachment-0");
    d.click("prompt-attachment-0");
    d.click("prompt-attachment-open-diff");
    let req = d.diff_request(TREE, "full");
    d.error(req, RpcErrorKind::NotFound);
    d.contains("diff-target-banner", "Diff load failed");
    d.contains("diff-target-note", "Keep this explanation");
    d.contains("diff-target-snippet", "- original line");
    d.check_highlight(None);
    assert!(!d.has("diff-target-view-file"));
    d.click("diff-error-retry");
    d.full(TREE, 4);
    d.empty_notes("live");
    d.click("diff-target-switch-scope");
    let req = d.diff_request(BASE, "full");
    let mut shifted = snapshot(BASE, 5);
    let hunk = &mut shifted["files"][0]["hunks"][0];
    hunk["header"] = json!("@@ -8 +8 @@");
    hunk["old_start"] = json!(8);
    hunk["new_start"] = json!(8);
    hunk["lines"][0]["old_line"] = json!(8);
    hunk["lines"][1]["new_line"] = json!(8);
    d.ok(req, shifted.clone());
    d.contains("diff-target-banner", "Relocated");
    d.contains("diff-target-banner", "Old L8");
    d.cx.update(|_, cx| {
        assert_eq!(
            d.view
                .read(cx)
                .diff_review()
                .target_highlight()
                .unwrap()
                .start_line,
            8
        )
    });
    d.click("diff-refresh-btn");
    let req = d.diff_request(BASE, "full");
    d.empty_notes("skip");
    shifted["files"][1] = shifted["files"][0].clone();
    d.ok(req, shifted);
    d.contains("diff-target-banner", "Ambiguous match");
    d.contains("diff-target-note", "Keep this explanation");
    d.contains("diff-target-snippet", "- original line");
    d.check_highlight(None);
    assert!(!d.has("diff-target-view-file"));
    d.wire_barrier();
}

#[gpui_kit::test]
fn restoring_working_tree_on_the_draft_canvas_shares_one_full_fetch(cx: &mut TestAppContext) {
    let mut d = open(cx, vec![]);
    d.primary("n");
    let initial = d.diff_request(TREE, "summary");
    d.frames
        .send(RpcFrame::Response(discovery_response(&initial).unwrap()))
        .unwrap();
    d.wait("new-canvas-hero");
    assert!(!d.has("workspace-summary") && !d.has("new-canvas-open-diff"));
    d.click("stage-toggle-diff");
    d.full(TREE, 3);
    d.empty_notes("live");
    d.push("catalog.snapshot", live_snapshot());
    d.wait("diff-disconnected-banner");
    d.push("projection.snapshot_end", json!({}));
    d.wait("diff-loading");
    d.check_empty_viewer();
    d.full(TREE, 8);
    d.empty_notes("skip");
    answer_probe(&mut d);
    d.wait("new-canvas-open-diff");
    d.contains("workspace-summary", "2 changed files");
    d.check_brief("full", 8);
    d.wire_barrier();
}
