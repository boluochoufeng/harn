//! Exercises window-level dialogs against an independently driven subscription socket.

mod annotations;
mod composing;
mod editor;
mod interaction;
mod navigation;
mod providers;
mod reading;
mod reconnect;
mod review;
mod workers;
use super::*;
use gpui_kit::{EntityInputHandler as _, component::WindowExt as _};
use harn_protocol::{RpcErrorKind, RpcNotification, WorkspaceId};
use serde_json::Value;
use tokio::sync::mpsc;

struct ManualReplies {
    history: bool,
    discovery: bool,
}

struct Desktop {
    view: Entity<WorkbenchView>,
    cx: VisualTestContext,
    requests: std_mpsc::Receiver<RpcRequest>,
    frames: mpsc::UnboundedSender<RpcFrame>,
    _server: MockServerHandle,
    _socket: TempSocket,
}

impl Desktop {
    fn open(cx: &mut TestAppContext) -> Self {
        Self::open_with_history(cx, false)
    }

    fn open_with_history(cx: &mut TestAppContext, manual: bool) -> Self {
        Self::open_with_queries(cx, manual, false)
    }

    fn open_with_queries(cx: &mut TestAppContext, manual: bool, discovery: bool) -> Self {
        Self::connected(
            cx,
            ManualReplies {
                history: manual,
                discovery,
            },
            Duration::from_secs(60),
        )
    }

    fn connected(cx: &mut TestAppContext, manual: ManualReplies, timeout: Duration) -> Self {
        let socket = TempSocket::new("form");
        let (tx, requests) = std_mpsc::channel();
        let (frames, mut rx) = mpsc::unbounded_channel::<RpcFrame>();
        let replies = frames.clone();
        let server = MockServerHandle::spawn(
            socket.path().to_path_buf(),
            move |listener| async move {
                let mut stream = accept_and_verify_desktop_hello(&listener).await;
                let (rh, mut wh) = stream.split();
                let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
                let status = subscribe_catalog(&mut reader, &mut wh, live_snapshot()).await;
                write_response(
                    &mut wh,
                    RpcResponse::ok(status.id, json!(sample_status(0, FocusCounts::default()))),
                )
                .await;

                tokio::select! {
                    () = async {
                        while let Some(req) = read_request(&mut reader).await {
                            if !manual.discovery && let Some(response) = discovery_response(&req) {
                                replies.send(RpcFrame::Response(response)).unwrap();
                                continue;
                            }
                            if !manual.history && req.method == harn_protocol::METHOD_THREAD_EVENTS {
                                replies.send(RpcFrame::Response(empty_history(req))).unwrap();
                                continue;
                            }
                            if tx.send(req).is_err() {
                                return;
                            }
                        }
                    } => {},
                    () = async {
                        while let Some(frame) = rx.recv().await {
                            wh.write_all(encode_ndjson_line(&frame).unwrap().as_bytes()).await.unwrap();
                        }
                    } => {}
                }
            },
        );
        let cfg = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop)
            .unwrap()
            .with_extended_rpc_timeout(timeout);
        let (view, mut cx, _) = open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);
        wait_until(&mut cx, WAIT_TIMEOUT, "live tabs", |cx| {
            cx.update(|w, _| w.try_find("tab-Build").is_some())
        });
        Self {
            view,
            cx,
            requests,
            frames,
            _server: server,
            _socket: socket,
        }
    }

    fn click(&mut self, id: &'static str) {
        self.cx.update(|w, cx| w.click(id, cx));
        draw_frame(&mut self.cx);
    }

    fn double_click(&mut self, id: &'static str) {
        self.cx.update(|w, cx| w.double_click(id, cx));
        draw_frame(&mut self.cx);
    }

    fn key(&mut self, spec: &str) {
        self.cx.update(|w, cx| w.press(spec, cx));
        draw_frame(&mut self.cx);
    }
    fn primary(&mut self, key: &str) {
        let modifier = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        self.key(&format!("{modifier}-{key}"));
    }
    fn input(&mut self, text: &str) {
        self.cx.update(|w, cx| w.input(text, cx));
        draw_frame(&mut self.cx);
    }
    fn has(&mut self, id: &'static str) -> bool {
        self.cx.update(|w, _| w.try_find(id).is_some())
    }
    fn assert_choice(&mut self, selected: &'static str, other: &'static str) {
        self.cx.update(|w, _| {
            assert_eq!(w.find(selected).checked(), Some(true), "{selected}");
            assert_eq!(w.find(other).checked(), Some(false), "{other}");
        });
    }
    fn wait(&mut self, id: &'static str) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, id, |cx| {
            cx.update(|w, _| w.try_find(id).is_some())
        });
    }
    fn assert_base_hint(&mut self, hint: &str) {
        self.click("base-ref");
        self.cx.update(|w, cx| {
            let input = w.focused_input(cx).unwrap();
            let state = input.as_input().unwrap().read(cx);
            assert_eq!(state.presentation().placeholder().as_str(), hint);
        });
    }
    fn wait_for_create_ready(&mut self) {
        // The summary can show the requested base before the daemon resolves it.
        wait_until(
            &mut self.cx,
            WAIT_TIMEOUT,
            "workspace preflight ready",
            |cx| {
                cx.update(|w, _| {
                    w.try_find("preflight").is_none()
                        && w.find("form-confirm").disabled() != Some(true)
                })
            },
        );
        assert!(!self.has("retry-preflight"));
    }
    fn wait_for_listing(&mut self) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, "folder listing ready", |cx| {
            cx.update(|w, _| {
                w.try_find("use-folder")
                    .is_some_and(|b| b.disabled() != Some(true))
            })
        });
    }
    fn contains(&mut self, id: &'static str, text: &str) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, text, |cx| {
            cx.update(|w, _| {
                w.try_find(id)
                    .and_then(|el| el.label().map(|v| v.contains(text)))
                    .unwrap_or(false)
            })
        });
    }
    fn active_thread(&mut self, text: &str) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, text, |cx| {
            cx.update(|w, cx| {
                let state = self.view.read(cx).daemon_state();
                let Some(id) = state.navigation.active_thread() else {
                    return false;
                };
                let Some(t) = state.catalog.as_ref().and_then(|c| c.thread(id)) else {
                    return false;
                };
                let summary = format!("{} · {}", t.title, t.status.as_str());
                summary.contains(text)
                    && w.try_find(gpui_kit::SharedString::from(format!("tab-{id}")))
                        .is_some()
            })
        });
    }
    fn active_workspace(&mut self, text: &str) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, text, |cx| {
            cx.update(|w, cx| {
                let state = self.view.read(cx).daemon_state();
                let Some(id) = state.navigation.active_workspace.as_ref() else {
                    return false;
                };
                let Some(ws) = state.catalog.as_ref().and_then(|c| c.workspace(id)) else {
                    return false;
                };
                let location = format!("{} · {} · {}", ws.name, ws.branch_or_change, ws.path);
                location.contains(text)
                    && w.try_find(gpui_kit::SharedString::from(format!("ws-row-{id}")))
                        .is_some()
            })
        });
    }
    fn closed(&mut self) {
        wait_until(&mut self.cx, WAIT_TIMEOUT, "dialog closed", |cx| {
            cx.update(|w, cx| !w.has_active_dialog(cx) && self.view.read(cx).modal.is_none())
        });
    }
    fn command(&mut self, text: &str) {
        self.primary("k");
        assert!(self.has("command-palette"));
        self.input(text);
        self.key("enter");
    }
    fn request(&mut self, method: &str) -> RpcRequest {
        let mut req = None;
        wait_until(&mut self.cx, WAIT_TIMEOUT, method, |_| {
            req = self.requests.try_recv().ok();
            req.is_some()
        });
        let req = req.unwrap();
        assert_eq!(req.method, method);
        req
    }
    fn push(&self, method: &str, value: Value) {
        self.frames
            .send(RpcFrame::Notification(RpcNotification::new(
                method,
                Some(value),
            )))
            .unwrap();
    }
    fn change(&self, value: Value) {
        self.push("catalog.changed", value);
    }
    fn ok(&self, req: RpcRequest, value: Value) {
        self.frames
            .send(RpcFrame::Response(RpcResponse::ok(req.id, value)))
            .unwrap();
    }
    fn error(&self, req: RpcRequest, kind: RpcErrorKind) {
        self.frames
            .send(RpcFrame::Response(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::from_kind(kind, "test error"),
            )))
            .unwrap();
    }
    fn composition(&mut self) {
        let input = self.cx.update(|w, cx| {
            let input = w.focused_input(cx).unwrap().as_input().unwrap().clone();
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "拼", None, w, cx)
            });
            input
        });
        draw_frame(&mut self.cx);
        for key in [
            "j", "k", "shift-n", "[", "1", "b", ",", "shift-d", "shift-t",
        ] {
            self.primary(key);
        }
        self.key("enter");
        self.cx.update(|w, cx| {
            assert!(input.read(cx).is_composing());
            assert_eq!(w.focused_input(cx).unwrap().as_input(), Some(&input));
        });
        self.key("escape");
        self.cx.update(|w, cx| {
            assert!(!input.read(cx).is_composing());
            assert!(w.has_active_dialog(cx));
            assert!(input.read(cx).value().contains('拼'));
        });
    }
}

#[gpui_kit::test]
fn navigation_resets_on_workspace_click_and_keeps_palette_selection_across_reorder(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    d.primary("j");
    d.active_thread("Review");
    d.cx.update(|w, cx| assert!(neutral(d.view.read(cx)).is_focused(w)));
    d.click("jump-back");
    d.active_thread("Build");
    assert!(!d.has("jump-back"));
    d.primary("2");
    d.active_thread("Review");
    d.primary("1");
    d.primary("k");
    d.key("down");
    let mut t = live_snapshot()["threads"][1].clone();
    t["status"] = json!({"state":"error","code":"oops","message":"oops"});
    d.change(json!({"kind":"thread_upserted","thread":t}));
    d.contains("tab-Review", "Error");
    d.key("enter");
    d.closed();
    d.active_thread("Review");
    d.primary("[");
    d.active_thread("Build");
    d.command("review");
    d.closed();
    d.active_thread("Review");
    d.click("ws-row-child");
    assert!(!d.has("jump-back"));
    d.primary("[");
    d.active_workspace("child");
}

#[gpui_kit::test]
fn window_ime_escape_stops_at_marked_text_then_query_then_dialog(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.primary("k");
    d.composition();
    d.key("escape");
    assert!(d.has("command-palette"));
    d.cx.update(|w, cx| assert!(w.focused_input(cx).unwrap().value(cx).is_empty()));
    d.key("escape");
    d.closed();
    d.click("env-add-project");
    d.composition();
    d.primary("shift-n");
    d.primary("k");
    assert!(d.has("project-path"));
    d.key("escape");
    d.closed();
    d.primary("shift-n");
    d.request("workspace.preflight_create");
    d.click("advanced");
    d.click("workspace-name");
    d.composition();
    assert!(d.has("workspace-name"));
    assert!(d.requests.try_recv().is_err());
    d.key("escape");
    d.closed();
}

#[gpui_kit::test]
fn delete_thread_focus_tracks_blockers_and_not_found_dismisses(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.command("delete thread");
    d.cx.update(|w, _| assert_eq!(w.find("surface").bounds().size.width, px(460.)));
    assert_eq!(element_label(&mut d.cx, "form-confirm"), "Delete thread");
    d.cx.update(|w, _| assert_eq!(w.find("form-cancel").focused(), Some(true)));
    d.key("tab");
    d.cx.update(|w, _| assert_eq!(w.find("form-confirm").focused(), Some(true)));
    let mut t = live_snapshot()["threads"][0].clone();
    t["status"] = json!({"state":"running","turn_id":"active"});
    d.change(json!({"kind":"thread_upserted","thread":t}));
    d.wait("delete-blocker");
    d.cx.update(|w, _| {
        assert_eq!(w.find("form-cancel").focused(), Some(true));
        assert_eq!(w.find("form-confirm").disabled(), Some(true));
    });
    d.change(json!({"kind":"thread_upserted","thread":live_snapshot()["threads"][0]}));
    d.contains("tab-Build", "Ready");
    d.click("form-confirm");
    let req = d.request("thread.delete");
    assert_eq!(req.params.as_ref().unwrap()["thread_id"], "Build");
    d.error(req, RpcErrorKind::NotFound);
    d.closed();
}

fn workspace(id: &str) -> Value {
    let mut w = live_snapshot()["workspaces"][1].clone();
    w["id"] = json!(id);
    w["name"] = json!(format!("Worktree {id}"));
    w["path"] = json!(format!("/repo/{id}"));
    w["parent_workspace_id"] = json!("child");
    w
}

fn dirty() -> RpcErrorKind {
    RpcErrorKind::DirtyWorkspace {
        dirty_files: 4,
        dirty_workspace_ids: vec![WorkspaceId::try_new("child").unwrap()],
    }
}

#[gpui_kit::test]
fn project_removal_rechecks_differences_and_invalidates_force_on_push(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.command("remove project");
    d.contains("removal-scope", "main");
    d.contains("removal-scope", "delete records for all 2 workspace");
    assert_eq!(element_label(&mut d.cx, "form-confirm"), "Remove project");
    d.cx.update(|w, _| assert_eq!(w.find("surface").bounds().size.width, px(480.)));
    d.key("enter");
    assert!(d.requests.try_recv().is_err());
    if !d.has("form-confirm") {
        d.command("remove project");
    }
    d.click("form-confirm");
    let req = d.request("project.remove");
    assert_eq!(req.params.as_ref().unwrap()["remove_mode"], "safe");
    d.error(req, dirty());
    d.contains("dirty-warning", "4 uncommitted");
    assert_eq!(
        element_label(&mut d.cx, "form-confirm"),
        "Force remove project"
    );
    d.click("force-consent");
    let mut extra = workspace("extra");
    extra["id"] = json!("ws_extra");
    d.change(json!({"kind":"workspace_upserted","workspace":extra}));
    d.contains("scope-changes", "Added · Worktree extra");
    d.contains("removal-scope", "Worktree extra");
    assert!(!element_label(&mut d.cx, "removal-scope").contains("ws_"));
    assert!(!element_label(&mut d.cx, "scope-changes").contains("ws_"));
    assert_eq!(
        element_label(&mut d.cx, "form-confirm"),
        "Confirm updated scope"
    );
    assert!(!d.has("force-consent"));
    d.click("form-confirm");
    let req = d.request("project.remove");
    assert_eq!(req.params.as_ref().unwrap()["remove_mode"], "safe");
    assert_eq!(
        req.params.as_ref().unwrap()["expected_workspace_ids"],
        json!(["child", "main", "ws_extra"])
    );
    d.change(json!({"kind":"workspaces_removed","removed_workspace_ids":["ws_extra"],"detached_child_ids":[]}));
    d.error(
        req,
        RpcErrorKind::WorkspacesChanged {
            actual_workspace_ids: vec![
                WorkspaceId::try_new("main").unwrap(),
                WorkspaceId::try_new("child").unwrap(),
            ],
        },
    );
    d.contains("scope-changes", "Removed · Worktree extra");
    assert!(!element_label(&mut d.cx, "scope-changes").contains("ws_"));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "scope ready", |cx| {
        cx.update(|w, _| w.find("form-confirm").disabled() != Some(true))
    });
    d.click("form-confirm");
    let req = d.request("project.remove");
    assert_eq!(
        req.params.as_ref().unwrap()["expected_workspace_ids"],
        json!(["child", "main"])
    );
    d.error(
        req,
        RpcErrorKind::DirtyWorkspace {
            dirty_files: 1,
            dirty_workspace_ids: vec![],
        },
    );
    d.contains("dirty-warning", "not specified");
    d.click("force-consent");
    d.click("form-confirm");
    let req = d.request("project.remove");
    assert_eq!(req.params.as_ref().unwrap()["remove_mode"], "force");
    d.change(json!({"kind":"project_removed","project_id":"repo","removed_workspace_ids":["main","child"]}));
    d.closed();
    d.click("onboarding-add-project-btn");
    d.ok(
        req,
        json!({"project_id":"repo","removed_workspace_ids":["main","child"]}),
    );
    d.push("catalog.snapshot", live_snapshot());
    d.push("projection.snapshot_end", json!({}));
    d.wait("tab-Build");
    assert!(d.has("project-path"));
}

#[gpui_kit::test]
fn workspace_policy_revokes_force_and_submits_only_reviewed_descendants(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("ws-row-child");
    d.command("remove workspace");
    d.contains("removal-scope", "child");
    d.contains("removal-scope", "delete the selected workspace records");
    assert_eq!(element_label(&mut d.cx, "form-confirm"), "Remove workspace");
    d.cx.update(|w, _| assert_eq!(w.find("surface").bounds().size.width, px(480.)));
    assert!(!d.has("keep-children") && !d.has("remove-children"));
    d.change(json!({"kind":"workspace_upserted","workspace":workspace("grand")}));
    d.wait("ws-row-grand");
    d.contains("removal-scope", "Child worktrees");
    d.assert_choice("keep-children", "remove-children");
    d.click("remove-children");
    d.assert_choice("remove-children", "keep-children");
    assert!(!element_label(&mut d.cx, "removal-scope").contains("Child worktrees"));
    d.click("keep-children");
    d.assert_choice("keep-children", "remove-children");
    d.contains("removal-scope", "Child worktrees");
    d.click("form-confirm");
    let req = d.request("workspace.remove");
    assert_eq!(
        req.params.as_ref().unwrap()["child_policy"]["kind"],
        "keep_children"
    );
    d.error(req, dirty());
    d.wait("force-consent");
    assert_eq!(element_label(&mut d.cx, "form-confirm"), "Force remove");
    d.click("force-consent");
    d.click("keep-children");
    d.cx.update(|w, _| assert_eq!(w.find("force-consent").checked(), Some(true)));
    d.click("remove-children");
    assert!(!d.has("dirty-warning"));
    d.click("form-confirm");
    let req = d.request("workspace.remove");
    let params = req.params.as_ref().unwrap();
    assert_eq!(params["remove_mode"], "safe");
    assert_eq!(
        params["child_policy"],
        json!({"kind":"remove_children","expected_descendant_ids":["grand"]})
    );
    d.error(
        req,
        RpcErrorKind::WorkspacesChanged {
            actual_workspace_ids: vec![WorkspaceId::try_new("later").unwrap()],
        },
    );
    d.contains("scope-changes", "Added · later");
    d.contains("scope-changes", "Removed · Worktree grand");
    d.cx.update(|w, _| assert_eq!(w.find("form-confirm").disabled(), Some(true)));
    d.change(json!({"kind":"workspace_upserted","workspace":workspace("later")}));
    d.contains("removal-scope", "Worktree later");
    d.cx.update(|w, _| assert_ne!(w.find("form-confirm").disabled(), Some(true)));
    d.key("escape");
    d.closed();
}

#[gpui_kit::test]
fn directory_browser_rejects_stale_queries_and_preserves_canonical_spaces(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("env-add-project");
    d.input("/invalid ");
    d.click("browse");
    let req = d.request("fs.list_dir");
    assert_eq!(req.params.as_ref().unwrap()["path"], "/invalid ");
    d.error(req, RpcErrorKind::NotFound);
    d.contains("form-error", "Cannot open");
    d.click("home");
    let old = d.request("fs.list_dir");
    assert!(old.params.as_ref().unwrap()["path"].is_null());
    d.click("home");
    let req = d.request("fs.list_dir");
    let directory = json!({"current_path":"/home/me","parent_path":"/home","is_git_repo":false,
        "entries":[{"name":"Repo ","path":"/home/me/Repo ","is_git_repo":true},{"name":"Docs","path":"/home/me/Docs","is_git_repo":false}],"truncated":true});
    d.ok(req, directory.clone());
    d.wait("folder-/home/me/Repo ");
    d.error(old, RpcErrorKind::NotFound);
    d.click("hidden");
    let req = d.request("fs.list_dir");
    assert_eq!(req.params.as_ref().unwrap()["show_hidden"], true);
    d.ok(req, directory);
    d.wait_for_listing();
    assert!(d.has("folder-/home/me/Docs"));
    d.click("folder-filter");
    d.input("REp");
    assert!(!d.has("folder-/home/me/Docs"));
    d.cx.update(|w, cx| w.hover("folder-/home/me/Repo ", cx));
    draw_frame(&mut d.cx);
    d.click("open-folder-/home/me/Repo ");
    let req = d.request("fs.list_dir");
    assert_eq!(req.params.as_ref().unwrap()["path"], "/home/me/Repo ");
    d.ok(req,json!({"current_path":"/canonical/Repo ","parent_path":"/canonical","is_git_repo":true,"entries":[],"truncated":false}));
    d.wait_for_listing();
    d.click("use-folder");
    d.click("form-confirm");
    let req = d.request("project.add");
    assert!(req.params.as_ref().unwrap()["default_base_ref"].is_null());
    assert_eq!(
        req.params.as_ref().unwrap()["root_path"],
        "/canonical/Repo "
    );
    let mut p = live_snapshot()["projects"][0].clone();
    p["id"] = json!("new");
    p["root_workspace_id"] = json!("root");
    let mut root = live_snapshot()["workspaces"][0].clone();
    root["id"] = json!("root");
    root["project_id"] = json!("new");
    root["path"] = json!("/canonical/Repo ");
    d.change(json!({"kind":"project_upserted","project":p}));
    d.change(json!({"kind":"workspace_upserted","workspace":root}));
    d.ok(req, json!({"project":p,"workspace":root}));
    d.closed();
    d.active_workspace("/canonical/Repo ");
    d.cx.update(|w, _| assert_eq!(w.find_all("ws-row-root").len(), 1));
}

#[gpui_kit::test]
fn create_checks_every_preflight_outcome_and_jumps_to_existing_branch(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.primary("shift-n");
    let req = d.request("workspace.preflight_create");
    d.error(req, RpcErrorKind::InvalidStateTransition);
    d.contains("preflight", "test error");
    for (outcome, message) in [
        (json!({"kind":"not_git_repository"}), "Initialize"),
        (json!({"kind":"unborn_repository"}), "first commit"),
        (json!({"kind":"parent_not_in_repository"}), "outside"),
        (
            json!({"kind":"parent_head_unresolvable","reference":"HEAD"}),
            "HEAD",
        ),
        (
            json!({"kind":"base_ref_not_found","base_ref":"missing"}),
            "missing",
        ),
        (
            json!({"kind":"invalid_base_ref","base_ref":"bad","reason":"invalid name"}),
            "invalid name",
        ),
    ] {
        d.click("retry-preflight");
        let req = d.request("workspace.preflight_create");
        d.ok(req, outcome);
        d.contains("preflight", message);
        assert!(d.has("retry-preflight"));
    }
    d.click("retry-preflight");
    let req = d.request("workspace.preflight_create");
    d.ok(req, json!({"kind":"ready","resolved_base_ref":"main"}));
    d.wait_for_create_ready();
    d.contains("create-summary", "from main");
    assert!(d.has("base-ref") && d.has("branch-name") && d.has("workspace-name"));
    d.cx.update(|w, _| assert_eq!(w.find("surface").bounds().size.width, px(480.)));
    d.assert_base_hint("Default (main)");
    d.assert_choice("new-branch", "existing-branch");
    d.click("existing-branch");
    d.assert_choice("existing-branch", "new-branch");
    d.cx.update(|w, _| assert_eq!(w.find("form-confirm").disabled(), Some(true)));
    d.click("new-branch");
    d.assert_choice("new-branch", "existing-branch");
    d.cx.update(|w, _| assert_ne!(w.find("form-confirm").disabled(), Some(true)));
    d.click("existing-branch");
    d.click("branch-name");
    d.input("topic");
    d.contains(
        "create-summary",
        "existing branch topic. Diffs compare against main.",
    );
    d.click("form-confirm");
    let req = d.request("workspace.create");
    assert_eq!(
        req.params.as_ref().unwrap()["mode"]["kind"],
        "existing_branch_worktree"
    );
    d.error(
        req,
        RpcErrorKind::BranchInUse {
            conflict_path: "//repo//child/".into(),
        },
    );
    d.wait("jump-conflict");
    d.click("jump-conflict");
    d.closed();
    d.active_workspace("/repo/child");
}

#[gpui_kit::test]
fn ready_preflight_updates_the_summary_without_interrupting_advanced_edits(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    for field in ["workspace-name", "branch-name"] {
        d.primary("shift-n");
        let req = d.request("workspace.preflight_create");
        d.click("advanced");
        d.click(field);
        d.input("topic");
        d.ok(
            req,
            json!({"kind":"ready","resolved_base_ref":"origin/main"}),
        );
        d.wait_for_create_ready();
        d.contains("create-summary", "from origin/main");
        d.cx.update(|w, cx| assert_eq!(w.focused_input(cx).unwrap().value(cx), "topic"));
        d.key("escape");
        d.closed();
    }
}

#[gpui_kit::test]
fn child_base_edits_invalidate_pending_checks_and_defer_selection_until_commit(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    d.click("ws-row-child");
    d.command("create child");
    let old = d.request("workspace.preflight_create");
    assert_eq!(old.params.as_ref().unwrap()["parent_workspace_id"], "child");
    assert!(!d.has("workspace-name") && !d.has("base-ref"));
    d.contains("create-summary", "from child");
    d.click("advanced");
    assert!(!d.has("existing-branch"));
    d.assert_base_hint("Inherit (child)");
    d.input("dev");
    d.ok(old, json!({"kind":"ready","resolved_base_ref":"main"}));
    cx.executor().advance_clock(Duration::from_millis(250));
    draw_frame(&mut d.cx);
    assert!(d.requests.try_recv().is_err());
    d.cx.update(|w, _| assert_eq!(w.find("form-confirm").disabled(), Some(true)));
    d.input("el");
    cx.executor().advance_clock(Duration::from_millis(301));
    let req = d.request("workspace.preflight_create");
    assert_eq!(req.params.as_ref().unwrap()["base_ref"], "devel");
    d.ok(req, json!({"kind":"ready","resolved_base_ref":"devel"}));
    d.wait_for_create_ready();
    d.contains("create-summary", "from devel");
    d.cx.update(|w, cx| {
        assert_eq!(w.focused_input(cx).unwrap().value(cx), "devel");
        assert_ne!(w.find("form-confirm").focused(), Some(true));
    });
    d.click("form-confirm");
    let req = d.request("workspace.create");
    assert_eq!(
        req.params.as_ref().unwrap()["mode"]["parent_workspace_id"],
        "child"
    );
    let created = workspace("devel");
    let mut snapshot = live_snapshot();
    snapshot["workspaces"]
        .as_array_mut()
        .unwrap()
        .push(created.clone());
    d.push("catalog.snapshot", snapshot);
    d.ok(req, json!({"workspace":created}));
    d.wait("live-connection");
    assert!(!d.has("ws-row-devel"));
    d.push("projection.snapshot_end", json!({}));
    d.closed();
    d.active_workspace("/repo/devel");
}

#[gpui_kit::test]
fn menu_buttons_and_context_menus_preserve_selection_and_focus(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("project-menu-repo");
    assert!(d.has("popup-menu"));
    assert!(d.has("ws-row-main"));
    d.key("escape");
    d.click("workspace-menu-child");
    assert!(d.has("popup-menu"));
    assert!(d.has("tab-Build"));
    d.key("escape");
    d.cx.update(|w, cx| w.right_click("ws-row-child", cx));
    draw_frame(&mut d.cx);
    assert!(d.has("popup-menu"));
    d.key("down");
    d.key("enter");
    assert_eq!(
        d.request("workspace.preflight_create").params.unwrap()["parent_workspace_id"],
        "child"
    );
    d.key("escape");
    d.closed();
    d.click("thread-menu");
    assert!(d.has("popup-menu"));
    d.key("escape");
    d.cx.update(|w, cx| w.right_click("tab-Review", cx));
    draw_frame(&mut d.cx);
    d.key("down");
    d.key("enter");
    d.active_thread("Build");
    d.cx.update(|w, _| assert_eq!(w.find("form-cancel").focused(), Some(true)));
    d.click("form-confirm");
    let req = d.request("thread.delete");
    assert_eq!(req.params.as_ref().unwrap()["thread_id"], "Review");
    d.change(json!({"kind":"thread_removed","thread_id":"Review","workspace_id":"main","detached_child_ids":[]}));
    d.closed();
    d.primary("k");
    d.error(req, RpcErrorKind::NotFound);
    d.change(json!({"kind":"workspace_upserted","workspace":workspace("marker")}));
    d.wait("ws-row-marker");
    assert!(d.has("command-palette"));
}

#[gpui_kit::test]
fn sidebar_uses_two_level_workspace_tree_and_updates_counts_with_tab_actions(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    d.wait("ws-row-main");
    d.wait("ws-row-child");

    // 1. Sidebar stays strictly 2-level (Projects -> Workspaces) without Env or Thread rows.
    assert!(!d.has("sidebar-daemon-status"));
    assert!(!d.has("sidebar-thread-Build"));
    assert!(!d.has("sidebar-thread-Review"));
    assert_eq!(
        element_label(&mut d.cx, "ws-row-main"),
        "main · root · 2 threads · Ready"
    );
    assert_eq!(element_label(&mut d.cx, "ws-icon-main"), "branch");
    assert_eq!(element_label(&mut d.cx, "ws-row-child"), "child · Idle");
    assert_eq!(element_label(&mut d.cx, "ws-icon-child"), "branch");

    // 2. Named child worktree keeps L-connector centered on the first-line icon (not the subtitle).
    let mut named_ws = workspace("named");
    named_ws["parent_workspace_id"] = json!("main");
    named_ws["name"] = json!("Fix pool leak");
    named_ws["branch_or_change"] = json!("harn-62a5000000");
    d.change(json!({"kind":"workspace_upserted","workspace":named_ws}));
    d.wait("ws-row-named");
    assert_eq!(
        element_label(&mut d.cx, "ws-row-named"),
        "Fix pool leak · harn-62a5000000 · Idle"
    );
    assert_eq!(element_label(&mut d.cx, "ws-icon-named"), "branch");
    for (conn_id, icon_id) in [
        ("ws-connector-child", "ws-icon-child"),
        ("ws-connector-named", "ws-icon-named"),
    ] {
        d.cx.update(|w, _| {
            let conn = w.find(conn_id).bounds();
            let icon = w.find(icon_id).bounds();
            let icon_center_y = icon.origin.y + icon.size.height / 2.;
            let delta = (conn.bottom() - icon_center_y).abs();
            assert!(
                delta <= px(3.),
                "{conn_id} bottom ({:?}) should align with {icon_id} center ({:?})",
                conn.bottom(),
                icon_center_y
            );
        });
    }

    // 3. Git root checked out on branch literally named `local` keeps `branch` icon;
    //    only `plain_directory` roots receive the `folder` icon.
    d.change(json!({
        "kind": "project_upserted",
        "project": {
            "id": "git-local-proj",
            "environment_id": "local",
            "name": "git-on-local",
            "root_workspace_id": "ws-git-local",
            "root_path": "/tmp/git-on-local",
            "default_base_ref": "main",
            "created_at_ms": 2,
            "updated_at_ms": 2
        }
    }));
    d.change(json!({
        "kind": "workspace_upserted",
        "workspace": {
            "id": "ws-git-local",
            "project_id": "git-local-proj",
            "name": "git-on-local",
            "vcs_kind": "project_folder",
            "path": "/tmp/git-on-local",
            "branch_or_change": "local",
            "base_ref": "main",
            "sort_order": 0,
            "created_at_ms": 2,
            "updated_at_ms": 2
        }
    }));
    d.change(json!({
        "kind": "project_upserted",
        "project": {
            "id": "plain-proj",
            "environment_id": "local",
            "name": "notes",
            "root_workspace_id": "ws-plain",
            "root_path": "/tmp/notes",
            "default_base_ref": "main",
            "created_at_ms": 3,
            "updated_at_ms": 3
        }
    }));
    d.change(json!({
        "kind": "workspace_upserted",
        "workspace": {
            "id": "ws-plain",
            "project_id": "plain-proj",
            "name": "notes",
            "vcs_kind": "plain_directory",
            "path": "/tmp/notes",
            "branch_or_change": "local",
            "base_ref": "main",
            "sort_order": 0,
            "created_at_ms": 3,
            "updated_at_ms": 3
        }
    }));
    d.wait("ws-row-ws-git-local");
    d.wait("ws-row-ws-plain");
    assert_eq!(
        element_label(&mut d.cx, "ws-row-ws-git-local"),
        "local · root · Idle"
    );
    assert_eq!(element_label(&mut d.cx, "ws-icon-ws-git-local"), "branch");
    assert_eq!(
        element_label(&mut d.cx, "ws-row-ws-plain"),
        "local · root · Idle"
    );
    assert_eq!(element_label(&mut d.cx, "ws-icon-ws-plain"), "folder");

    // 4. Collapsing a project hides its rows, and Mod+J jumping into it re-expands it.
    d.click("project-row-repo");
    assert!(!d.has("ws-row-main"));
    d.click("ws-row-ws-plain");
    d.primary("j");
    d.wait("ws-row-main");
    d.wait("ws-row-child");

    let mut child_thread = live_snapshot()["threads"][0].clone();
    child_thread["id"] = json!("ChildTask");
    child_thread["workspace_id"] = json!("child");
    child_thread["title"] = json!("ChildTask");
    d.change(json!({"kind":"thread_upserted","thread":child_thread}));
    d.contains("ws-row-child", "child · Ready");

    // 5. Clicking a workspace row switches context and activates its thread tab in the stage header.
    d.click("ws-row-child");
    d.active_thread("ChildTask");
    assert!(!d.has("sidebar-thread-ChildTask"));

    // 6. Switching back to root and deleting one thread drops the >1 count from the workspace label.
    d.click("ws-row-main");
    d.wait("tab-Review");
    d.cx.update(|w, cx| w.right_click("tab-Review", cx));
    draw_frame(&mut d.cx);
    assert!(d.has("popup-menu"));
    d.key("down");
    d.key("enter");
    d.click("form-confirm");
    let req = d.request("thread.delete");
    assert_eq!(req.params.as_ref().unwrap()["thread_id"], "Review");
    d.ok(req, json!({"deleted":true}));
    d.change(json!({"kind":"thread_removed","thread_id":"Review","workspace_id":"main","detached_child_ids":[]}));
    d.closed();
    assert_eq!(
        element_label(&mut d.cx, "ws-row-main"),
        "main · root · Ready"
    );
}

#[gpui_kit::test]
fn project_plus_menu_starts_root_thread_and_blocks_worktree_for_plain_directories(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    d.wait("ws-row-main");
    d.wait("ws-row-child");

    // Register a plain non-Git directory project alongside the Git project.
    d.change(json!({
        "kind": "project_upserted",
        "project": {
            "id": "plain-proj",
            "environment_id": "local",
            "name": "notes",
            "root_workspace_id": "ws-plain",
            "root_path": "/tmp/notes",
            "default_base_ref": "main",
            "created_at_ms": 3,
            "updated_at_ms": 3
        }
    }));
    d.change(json!({
        "kind": "workspace_upserted",
        "workspace": {
            "id": "ws-plain",
            "project_id": "plain-proj",
            "name": "notes",
            "vcs_kind": "plain_directory",
            "path": "/tmp/notes",
            "branch_or_change": "local",
            "base_ref": "main",
            "sort_order": 0,
            "created_at_ms": 3,
            "updated_at_ms": 3
        }
    }));
    d.wait("ws-row-ws-plain");

    // 1. From a linked worktree while the project is collapsed, project '+' -> New Thread
    //    expands the project, targets the root workspace in draft mode, and focuses the composer.
    d.click("ws-row-child");
    d.cx.update(|_, cx| {
        assert_eq!(
            d.view
                .read(cx)
                .daemon_state()
                .navigation
                .active_workspace
                .as_ref()
                .map(WorkspaceId::as_str),
            Some("child")
        );
    });
    d.click("project-row-repo");
    assert!(!d.has("ws-row-main"));
    d.click("project-add-repo");
    assert!(d.has("popup-menu"));
    d.key("down");
    d.key("enter");
    d.wait("ws-row-main");
    d.cx.update(|w, cx| {
        let nav = &d.view.read(cx).daemon_state().navigation;
        assert_eq!(
            nav.active_workspace.as_ref().map(WorkspaceId::as_str),
            Some("main")
        );
        assert!(nav.active_thread().is_none());
        assert!(w.focused_input(cx).is_some());
    });

    // 2. Project '+' -> New Worktree still opens the isolated worktree dialog for Git projects.
    d.click("project-add-repo");
    assert!(d.has("popup-menu"));
    d.key("down");
    d.key("down");
    d.key("enter");
    assert_eq!(
        d.request("workspace.preflight_create").params.unwrap()["project_id"],
        "repo"
    );
    d.key("escape");
    d.closed();

    // 3. Navigating from a mounted blocking question via another project's '+' -> New Thread
    //    unmounts the question dock, focuses the composer on the target root, and preserves the question draft on return.
    d.click("ws-row-main");
    d.click("tab-Build");
    d.active_thread("Build");
    d.ask(json!([{
        "id": "confirm",
        "question": "Proceed?",
        "allow_other": true,
        "allow_multiple": false,
        "is_secret": false,
        "required": true
    }]));
    assert!(d.has("question-dock"));
    d.click("answer-0");
    d.input("keep draft");
    d.click("project-add-plain-proj");
    assert!(d.has("popup-menu"));
    d.key("down");
    d.key("enter");
    d.gone("question-dock");
    d.cx.update(|w, cx| {
        let nav = &d.view.read(cx).daemon_state().navigation;
        assert_eq!(
            nav.active_workspace.as_ref().map(WorkspaceId::as_str),
            Some("ws-plain")
        );
        assert!(nav.active_thread().is_none());
        assert!(w.focused_input(cx).is_some());
    });
    d.input("plain root draft");
    assert_eq!(d.text(), "plain root draft");
    d.click("ws-row-main");
    d.wait("question-dock");
    d.click("answer-0");
    d.cx.update(|w, cx| {
        assert_eq!(w.focused_input(cx).unwrap().value(cx), "keep draft");
    });

    // 4. Plan A on plain directory: Mod+Shift+N pushes a notification without opening Create;
    //    project '+' and workspace '...' menus open and dismiss cleanly (disabled states verified in commands::tests).
    d.click("ws-row-ws-plain");
    d.cx.update(|_, cx| {
        assert_eq!(
            d.view
                .read(cx)
                .daemon_state()
                .navigation
                .active_workspace
                .as_ref()
                .map(WorkspaceId::as_str),
            Some("ws-plain")
        );
    });
    d.primary("shift-n");
    draw_frame(&mut d.cx);
    assert!(!d.has("create-summary"));
    assert!(d.requests.try_recv().is_err());
    d.cx.update(|w, cx| assert_eq!(w.notifications(cx).len(), 1));

    d.click("project-add-plain-proj");
    assert!(d.has("popup-menu"));
    d.key("escape");
    d.click("workspace-menu-ws-plain");
    assert!(d.has("popup-menu"));
    d.key("escape");
    assert!(!d.has("create-summary"));
    assert!(d.requests.try_recv().is_err());

    // 5. From the plain project, clicking the Git project's '+' -> New Thread targets Git root (`main`).
    d.click("project-add-repo");
    assert!(d.has("popup-menu"));
    d.key("down");
    d.key("enter");
    d.cx.update(|w, cx| {
        let nav = &d.view.read(cx).daemon_state().navigation;
        assert_eq!(
            nav.active_workspace.as_ref().map(WorkspaceId::as_str),
            Some("main")
        );
        assert!(nav.active_thread().is_none());
        assert!(w.focused_input(cx).is_some());
    });
}

#[gpui_kit::test]
fn no_resurrection_or_stolen_selection_after_late_create(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    for close in [true, false] {
        d.primary("shift-n");
        let req = d.request("workspace.preflight_create");
        d.contains("preflight", "Checking project and base");
        d.cx.update(|w, _| assert_eq!(w.find("form-cancel").focused(), Some(true)));
        d.ok(req, json!({"kind":"ready","resolved_base_ref":"main"}));
        d.wait_for_create_ready();
        d.contains("create-summary", "from main");
        assert!(
            !d.has("workspace-name")
                && !d.has("branch-name")
                && !d.has("existing-branch")
                && !d.has("base-ref")
        );
        d.cx.update(|w, _| assert_eq!(w.find("form-confirm").focused(), Some(true)));
        d.key("enter");
        let req = d.request("workspace.create");
        assert_eq!(req.params.as_ref().unwrap()["mode"]["kind"], "new_worktree");
        let w = workspace("late");
        if close {
            d.key("escape");
            d.closed();
            d.click("ws-row-child");
            d.click("env-add-project");
        }
        d.change(json!({"kind":"workspace_upserted","workspace":w}));
        if !close {
            d.change(json!({"kind":"workspaces_removed","removed_workspace_ids":["late"],"detached_child_ids":[]}));
        }
        d.ok(req, json!({"workspace":w}));
        if close {
            d.wait("ws-row-late");
            assert!(d.has("project-path"));
            d.key("escape");
        }
        d.closed();
        d.active_workspace("/repo/child");
    }
    assert!(!d.has("ws-row-late"));
}

#[gpui_kit::test]
fn tabs_navigate_by_visible_order_and_deleted_origins_are_pruned(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    for i in 3..=10 {
        let mut t = live_snapshot()["threads"][0].clone();
        t["id"] = json!(format!("tab{i}"));
        t["title"] = t["id"].clone();
        d.change(json!({"kind":"thread_upserted","thread":t}));
    }
    d.wait("tab-tab10");
    for i in 3..=9 {
        d.primary(&i.to_string());
        d.active_thread(&format!("tab{i}"));
    }
    d.primary("j");
    d.active_thread("tab10");
    d.change(json!({"kind":"thread_removed","thread_id":"tab9","workspace_id":"main","detached_child_ids":[]}));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "origin removed", |cx| {
        cx.update(|w, _| w.try_find("jump-back").is_none())
    });
    d.primary("[");
    d.active_thread("tab10");
    d.command("toggle sidebar");
    d.closed();
    assert!(d.has("stage-breadcrumb"));
    d.command("toggle diff");
    d.wait("harn-diff-panel");
    d.command("toggle theme");
    d.cx.update(|_, cx| assert_eq!(d.view.read(cx).appearance, HarnAppearance::Light));
    d.command("settings");
    d.wait("settings-modal");
    d.primary("k");
    d.cx.update(|_, cx| assert!(d.view.read(cx).modal.is_none()));
    d.key("escape");
    d.cx.update(|_, cx| assert!(!d.view.read(cx).settings_open()));
    d.wait("tab-Build");
}

#[gpui_kit::test]
fn transient_scope_change_revokes_consent_even_when_membership_returns(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.command("remove project");
    d.click("form-confirm");
    let req = d.request("project.remove");
    d.error(req, dirty());
    d.wait("dirty-warning");
    d.click("force-consent");
    d.change(json!({"kind":"workspace_upserted","workspace":workspace("temporary")}));
    d.change(json!({"kind":"workspaces_removed","removed_workspace_ids":["temporary"],"detached_child_ids":[]}));
    d.contains("scope-changes", "Removed · Worktree temporary");
    assert!(!d.has("force-consent"));
    d.click("form-confirm");
    let req = d.request("project.remove");
    assert_eq!(req.params.as_ref().unwrap()["remove_mode"], "safe");
    d.error(req, dirty());
    d.wait("force-consent");
    d.click("force-consent");
    d.cx.update(|_, cx| d.view.update(cx, |view, cx| view.disconnect_daemon(cx)));
    d.closed();
    d.primary("shift-n");
    assert!(!d.has("create-summary"));
    d.command("delete thread");
    assert!(d.has("command-palette"));
}

#[gpui_kit::test]
fn no_attention_notifies_and_removal_locks_survive_cancel(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    for mut t in live_snapshot()["threads"].as_array().unwrap().clone() {
        t["status"] = json!({"state":"idle"});
        d.change(json!({"kind":"thread_upserted","thread":t}));
    }
    d.contains("tab-Review", "Idle");
    d.primary("j");
    d.cx.update(|w, cx| assert_eq!(w.notifications(cx).len(), 1));
    d.command("remove workspace");
    assert!(d.has("command-palette"));
    d.key("escape");
    d.key("escape");
    d.command("delete thread");
    d.contains("detached-threads", "1 nested");
    d.click("form-confirm");
    let req = d.request("thread.delete");
    d.click("form-cancel");
    d.command("remove project");
    assert!(d.has("command-palette"));
    d.key("escape");
    d.key("escape");
    d.error(req, RpcErrorKind::InvalidStateTransition);
    d.change(json!({"kind":"workspace_upserted","workspace":workspace("marker")}));
    d.wait("ws-row-marker");
    d.command("delete thread");
    d.wait("form-confirm");
    d.change(json!({"kind":"thread_removed","thread_id":"Build","workspace_id":"main","detached_child_ids":["Review"]}));
    d.closed();
    d.active_thread("Review");
    assert!(!element_label(&mut d.cx, "tab-Review").contains("Worker"));
}

#[gpui_kit::test]
fn thread_confirmation_reacts_to_queues_worker_runs_and_delivery(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.command("delete thread");
    let queue = |revision, items: Value| {
        json!({"thread_id":"Build","workspace_id":"main",
        "queue":{"revision":revision,"paused":false,"items":items}})
    };
    let batch = |status: Value| {
        json!({
            "workspace_id":"main","parent_thread_id":"Build","batch":{
                "batch_id":"one","workspace_id":"main","parent_thread_id":"Build","created_at_ms":1,
                "origin":{"kind":"explicit"},"wake_mode":"auto","runs":[{
                    "run_id":"run","worker_thread_id":"Review","child_turn_id":"turn",
                    "workspace":{"mode":"inherit"},"write_access":"read_only",
                    "provider":{"instance_id":"account","driver_kind":"codex","label":"Codex"},"brief":"test",
                    "status":status,"created_at_ms":1
                }]
            }
        })
    };
    d.push("thread.queue_changed", queue(2, json!([{"text":"next"}])));
    d.contains("delete-blocker", "Queued");
    d.push("worker.batch_changed", batch(json!({"state":"running"})));
    d.push("thread.queue_changed", queue(3, json!([])));
    d.contains("delete-blocker", "Worker running");
    d.key("escape");
    d.click("tab-Review");
    d.command("delete thread");
    assert!(d.has("command-palette"));
    d.key("escape");
    d.key("escape");
    d.click("tab-Build");
    let mut t = live_snapshot()["threads"][0].clone();
    t["hold_auto_wake"] = json!(true);
    let settled = |delivery: Value| {
        batch(
            json!({"state":"settled","outcome":{"kind":"failed","code":"error","message":"failed"},"settled_at_ms":2,"delivery":delivery}),
        )
    };
    d.push("worker.batch_changed", settled(json!({"state":"pending"})));
    d.change(json!({"kind":"thread_upserted","thread":t}));
    d.change(json!({"kind":"workspace_upserted","workspace":workspace("sync")}));
    d.wait("ws-row-sync");
    d.command("delete thread");
    d.contains("undelivered", "1 undelivered");
    assert!(!d.has("delete-blocker"));
    d.change(json!({"kind":"thread_upserted","thread":live_snapshot()["threads"][0]}));
    d.contains("delete-blocker", "pending");
    for (state, text) in [
        ("claimed", "in progress"),
        ("uncertain_delivery", "uncertain"),
    ] {
        d.push(
            "worker.batch_changed",
            settled(json!({"state":state,"parent_turn_id":"p"})),
        );
        d.contains("delete-blocker", text);
    }
    d.push("catalog.snapshot", live_snapshot());
    d.contains("delete-blocker", "synchronizing");
    d.push("projection.snapshot_end", json!({}));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "unblocked after resync", |cx| {
        cx.update(|w, _| w.try_find("delete-blocker").is_none())
    });
    d.click("form-confirm");
    d.request("thread.delete");
}

#[gpui_kit::test]
fn stale_scope_error_after_round_trip_keeps_latest_review_actionable(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.command("remove project");
    d.click("form-confirm");
    let req = d.request("project.remove");
    d.change(json!({"kind":"workspace_upserted","workspace":workspace("temporary")}));
    d.change(json!({"kind":"workspaces_removed","removed_workspace_ids":["temporary"],"detached_child_ids":[]}));
    d.contains("scope-changes", "Removed · Worktree temporary");
    d.error(
        req,
        RpcErrorKind::WorkspacesChanged {
            actual_workspace_ids: ["child", "main", "temporary"]
                .map(|id| WorkspaceId::try_new(id).unwrap())
                .into(),
        },
    );
    wait_until(
        &mut d.cx,
        WAIT_TIMEOUT,
        "confirmation re-enabled after stale scope response",
        |cx| cx.update(|w, _| w.find("form-confirm").disabled() != Some(true)),
    );
    assert!(element_label(&mut d.cx, "scope-changes").contains("Removed · Worktree temporary"));
    d.click("form-confirm");
    let params = d.request("project.remove").params.unwrap();
    assert_eq!(params["remove_mode"], "safe");
    assert_eq!(params["expected_workspace_ids"], json!(["child", "main"]));
}

#[gpui_kit::test]
fn project_browser_scrolls_many_folders_without_shrinking_rows(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("env-add-project");
    d.click("browse");
    let req = d.request("fs.list_dir");
    let entries = (0..35)
        .map(|i| json!({"name":format!("dir{i}"),"path":format!("/home/dir{i}"),"is_git_repo":false}))
        .collect::<Vec<_>>();
    d.ok(req, json!({"current_path":"/home","parent_path":"/","entries":entries,"is_git_repo":false,"truncated":false}));
    d.wait("folder-/home/dir0");
    d.cx.update(|w, cx| {
        let list = w.find("folder-entries").bounds();
        assert!(
            (px(120.)..=px(204.)).contains(&list.size.height),
            "{list:?}"
        );
        for id in ["folder-/home/dir0", "folder-/home/dir1"] {
            let row = w.find(id).bounds();
            assert!(row.size.height >= px(24.), "{id} shrank to {row:?}");
        }
        w.scroll(
            "folder-entries",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-2000.))),
            cx,
        );
        let last = w.find("folder-/home/dir34").bounds();
        assert!(
            last.top() >= list.top() && last.bottom() <= list.bottom(),
            "{last:?} outside {list:?}"
        );
    });
}

#[gpui_kit::test]
fn project_browser_selects_a_folder_and_submits_while_browsing(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("env-add-project");
    d.input("   ");
    d.cx.update(|w, _| {
        assert_eq!(w.find("surface").bounds().size.width, px(460.));
        assert_eq!(w.find("form-confirm").disabled(), Some(true));
    });
    d.click("browse");
    let req = d.request("fs.list_dir");
    assert!(req.params.as_ref().unwrap()["path"].is_null());
    d.ok(req, json!({"current_path":"/home","parent_path":"/","entries":[{"name":"Repo ","path":"/home/Repo ","is_git_repo":true}],"is_git_repo":false,"truncated":false}));
    d.wait("folder-/home/Repo ");
    d.cx.update(|w, _| assert_eq!(w.find("surface").bounds().size.width, px(540.)));
    d.click("folder-/home/Repo ");
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use selected");
    assert_eq!(element_label(&mut d.cx, "folder-target"), "/home/Repo ");
    d.cx.update(|w, _| assert_eq!(w.find("folder-/home/Repo ").selected(), Some(true)));
    assert!(d.requests.try_recv().is_err());
    d.click("use-folder");
    assert!(!d.has("folder-entries"));
    d.cx.update(|w, _| assert_eq!(w.find("surface").bounds().size.width, px(460.)));
    d.click("browse");
    let pending = d.request("fs.list_dir");
    assert_eq!(pending.params.as_ref().unwrap()["path"], "/home/Repo ");
    d.cx.update(|w, _| assert_ne!(w.find("form-confirm").disabled(), Some(true)));
    d.click("form-confirm");
    assert!(!d.has("folder-entries"));
    let add = d.request("project.add");
    assert_eq!(add.params.as_ref().unwrap()["root_path"], "/home/Repo ");
    d.error(pending, RpcErrorKind::NotFound);
    d.error(add, RpcErrorKind::NotFound);
    d.wait("form-error");
    assert!(!d.has("picker-go-home"));
}

#[gpui_kit::test]
fn project_browser_opens_on_double_click_and_only_confirms_visible_selections(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    d.click("env-add-project");
    d.click("browse");
    let req = d.request("fs.list_dir");
    d.ok(
        req,
        json!({
            "current_path":"/home", "parent_path":"/", "is_git_repo":false, "truncated":false,
            "entries":[{"name":"me", "path":"/home/me", "is_git_repo":false}]
        }),
    );
    d.wait_for_listing();
    assert!(!d.has("clear-folder-selection"));
    d.click("folder-/home/me");
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use selected");
    d.cx.update(|w, _| assert_ne!(w.find("crumb-0").role(), Some(gpui_kit::Role::Button)));
    d.click("crumb-0");
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use selected");
    assert_eq!(element_label(&mut d.cx, "folder-target"), "/home/me");
    assert!(d.requests.try_recv().is_err());

    d.click("clear-folder-selection");
    assert!(!d.has("clear-folder-selection"));
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use current folder");
    assert_eq!(element_label(&mut d.cx, "folder-target"), "/home");

    d.click("folder-/home/me");
    assert!(d.has("clear-folder-selection"));
    d.cx.update(|w, cx| {
        let list = w.find("folder-entries").bounds();
        w.click_at(
            "folder-entries",
            gpui_kit::point(px(20.), list.size.height - px(8.)),
            cx,
        );
    });
    draw_frame(&mut d.cx);
    assert!(!d.has("clear-folder-selection"));
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use current folder");
    assert_eq!(element_label(&mut d.cx, "folder-target"), "/home");

    d.double_click("folder-/home/me");
    let req = d.request("fs.list_dir");
    assert_eq!(req.params.as_ref().unwrap()["path"], "/home/me");
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use current folder");
    d.ok(req, json!({
        "current_path":"/home/me", "parent_path":"/home", "is_git_repo":false, "truncated":false,
        "entries":[
            {"name":"Docs", "path":"/home/me/Docs", "is_git_repo":false},
            {"name":"Repo", "path":"/home/me/Repo", "is_git_repo":true}
        ]
    }));
    d.wait_for_listing();
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use current folder");
    d.click("folder-/home/me/Repo");
    assert_eq!(element_label(&mut d.cx, "folder-target"), "/home/me/Repo");
    d.click("folder-filter");
    d.input("  REp ");
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use selected");
    d.primary("a");
    d.input("docs");
    assert!(d.has("folder-/home/me/Docs"));
    assert!(!d.has("folder-/home/me/Repo"));
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use current folder");
    assert_eq!(element_label(&mut d.cx, "folder-target"), "/home/me");
    d.primary("a");
    d.key("backspace");
    d.cx.update(|w, _| assert_eq!(w.find("folder-/home/me/Repo").selected(), Some(false)));
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use current folder");
    assert!(!d.has("clear-folder-selection"));
    d.click("use-folder");
    d.click("form-confirm");
    assert_eq!(
        d.request("project.add").params.unwrap()["root_path"],
        "/home/me"
    );
}

#[gpui_kit::test]
fn project_browser_recovers_from_inline_error_at_home(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("env-add-project");
    d.input("/missing");
    d.click("browse");
    let req = d.request("fs.list_dir");
    d.error(req, RpcErrorKind::NotFound);
    d.contains("form-error", "Cannot open");
    d.cx.update(|w, _| {
        let list = w.find("folder-entries").bounds();
        assert!(list.contains(&w.find("form-error").bounds().center()));
        assert_eq!(w.find("use-folder").disabled(), Some(true));
    });
    d.click("picker-go-home");
    let req = d.request("fs.list_dir");
    assert!(req.params.as_ref().unwrap()["path"].is_null());
    d.ok(req, json!({"current_path":"/home/me","parent_path":"/home","entries":[],"is_git_repo":false,"truncated":false}));
    d.wait_for_listing();
    assert!(!d.has("form-error"));
    d.click("close-browser");
    assert!(!d.has("folder-entries"));
}

#[gpui_kit::test]
fn project_browser_closes_without_losing_manual_path_or_base(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("env-add-project");
    d.input("/manual ");
    assert!(!d.has("project-base-ref"));
    d.click("project-advanced");
    d.click("project-base-ref");
    d.input("  origin/main  ");
    d.click("browse");
    let req = d.request("fs.list_dir");
    d.error(req, RpcErrorKind::NotFound);
    d.wait("form-error");
    d.click("browse");
    assert!(!d.has("home"));
    assert!(!d.has("form-error"));
    d.click("browse");
    let old = d.request("fs.list_dir");
    d.click("browse");
    assert!(!d.has("home"));
    d.click("browse");
    let req = d.request("fs.list_dir");
    d.error(old, RpcErrorKind::NotFound);
    d.ok(req,json!({"current_path":"/home/me","parent_path":"/home","entries":[],"is_git_repo":false,"truncated":false}));
    d.wait_for_listing();
    d.cx.update(|w, _| {
        assert_eq!(w.find("crumb-root").label(), Some("/"));
        assert_eq!(w.find("crumb-0").label(), Some("home"));
        assert_eq!(w.find("crumb-1").label(), Some("me"));
    });
    d.click("crumb-root");
    let req = d.request("fs.list_dir");
    assert_eq!(req.params.as_ref().unwrap()["path"], "/");
    d.ok(req,json!({"current_path":"/","parent_path":null,"entries":[],"is_git_repo":false,"truncated":false}));
    d.wait_for_listing();
    assert!(!d.has("crumb-0"));
    d.cx.update(|w, _| {
        assert_eq!(w.find("crumb-root").label(), Some("/"));
        assert_ne!(w.find("crumb-root").role(), Some(gpui_kit::Role::Button));
    });
    d.click("crumb-root");
    assert!(d.requests.try_recv().is_err());
    d.click("browse");
    assert!(!d.has("home"));
    d.click("form-confirm");
    let params = d.request("project.add").params.unwrap();
    assert_eq!(params["root_path"], "/manual ");
    assert_eq!(params["default_base_ref"], "origin/main");
}

#[gpui_kit::test]
fn project_browser_is_read_only_during_resync(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("env-add-project");
    d.click("browse");
    let req = d.request("fs.list_dir");
    d.ok(req, json!({
        "current_path":"/home/me", "parent_path":"/home", "is_git_repo":false, "truncated":false,
        "entries":[
            {"name":"docs", "path":"/home/me/docs", "is_git_repo":false},
            {"name":"src", "path":"/home/me/src", "is_git_repo":false}
        ]
    }));
    d.wait_for_listing();
    d.click("folder-/home/me/src");
    assert!(d.has("clear-folder-selection"));
    d.push("catalog.snapshot", live_snapshot());
    d.wait("live-connection");
    d.cx.update(|w, _| {
        for id in [
            "home",
            "parent",
            "hidden",
            "crumb-root",
            "crumb-0",
            "open-folder-/home/me/src",
            "clear-folder-selection",
            "close-browser",
            "use-folder",
        ] {
            assert_eq!(w.find(id).disabled(), Some(true), "{id}");
        }
    });
    d.click("folder-/home/me/docs");
    d.double_click("folder-/home/me/src");
    d.click("open-folder-/home/me/src");
    d.click("clear-folder-selection");
    d.cx.update(|w, cx| w.click_at("folder-entries", gpui_kit::point(px(20.), px(100.)), cx));
    assert_eq!(element_label(&mut d.cx, "use-folder"), "Use selected");
    assert_eq!(element_label(&mut d.cx, "folder-target"), "/home/me/src");
    assert!(d.requests.try_recv().is_err());
    d.push("projection.snapshot_end", json!({}));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "browser enabled", |cx| {
        cx.update(|w, _| w.find("home").disabled() != Some(true))
    });
    d.click("parent");
    assert_eq!(d.request("fs.list_dir").params.unwrap()["path"], "/home");
}

#[gpui_kit::test]
fn palette_toggles_and_recovers_after_highlighted_thread_disappears(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.primary("k");
    d.input("build");
    d.primary("k");
    assert!(!d.has("command-palette"));
    d.primary("k");
    d.key("down");
    d.change(json!({"kind":"thread_removed","thread_id":"Review","workspace_id":"main","detached_child_ids":[]}));
    wait_until(
        &mut d.cx,
        WAIT_TIMEOUT,
        "highlighted thread removed",
        |cx| cx.update(|w, _| w.try_find("tab-Review").is_none()),
    );
    d.key("enter");
    assert!(!d.has("command-palette"));
    assert!(d.has("project-path"));
}

#[gpui_kit::test]
fn project_actions_use_first_project_without_an_active_workspace(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.change(json!({"kind":"workspaces_removed","removed_workspace_ids":["main","child"],"detached_child_ids":[]}));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "workspaces removed", |cx| {
        cx.update(|_, cx| {
            d.view
                .read(cx)
                .daemon_state()
                .navigation
                .active_workspace
                .is_none()
        })
    });
    d.primary("shift-n");
    assert!(d.has("create-summary"));
    assert_eq!(
        d.request("workspace.preflight_create").params.unwrap()["project_id"],
        "repo"
    );
    d.key("escape");
    d.command("new worktree");
    assert_eq!(
        d.request("workspace.preflight_create").params.unwrap()["project_id"],
        "repo"
    );
    d.key("escape");
    d.command("remove project");
    d.wait("removal-scope");
}

#[gpui_kit::test]
fn short_dialog_keeps_header_and_actions_visible_as_review_grows(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.cx.simulate_resize(size(px(820.), px(540.)));
    draw_frame(&mut d.cx);
    d.command("remove project");
    let check_layout = |d: &mut Desktop| {
        d.cx.update(|w, _| {
            let surface = w.find("surface").bounds();
            let body = w.find("lifecycle-form").bounds();
            let confirm = w.find("form-confirm").bounds();
            let cancel = w.find("form-cancel").bounds();
            assert!(
                body.top() >= surface.top() + px(32.),
                "header squeezed: {surface:?}, {body:?}"
            );
            assert!(confirm.bottom() <= surface.bottom() && cancel.bottom() <= surface.bottom());
            assert!(surface.top() >= px(0.) && surface.bottom() <= px(540.));
        });
    };
    let mut snapshot = live_snapshot();
    snapshot["workspaces"]
        .as_array_mut()
        .unwrap()
        .extend((0..60).map(|i| workspace(&format!("topic-{i}"))));
    d.push("catalog.snapshot", snapshot);
    d.push("projection.snapshot_end", json!({}));
    d.contains("scope-changes", "topic-59");
    check_layout(&mut d);
    d.click("form-confirm");
    let req = d.request("project.remove");
    d.error(req, dirty());
    d.wait("dirty-warning");
    check_layout(&mut d);
    d.cx.update(|w, cx| {
        assert_eq!(w.find("form-confirm").disabled(), Some(true));
        let confirm = w.find("form-confirm").bounds();
        let body = w.find("lifecycle-form").bounds();
        assert!(body.bottom() > confirm.bottom());
        w.scroll(
            "surface",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-5000.))),
            cx,
        );
        assert!(w.find("lifecycle-form").bounds().top() < body.top());
        assert_eq!(w.find("form-confirm").bounds(), confirm);
        assert!(w.find("force-consent").bounds().bottom() < confirm.top());
    });
    d.click("force-consent");
    d.cx.update(|w, _| assert_ne!(w.find("form-confirm").disabled(), Some(true)));
    d.click("form-cancel");
    d.closed();
}

#[gpui_kit::test]
fn closing_menu_dialog_keeps_workbench_shortcuts_reachable(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    for cancel in [true, false] {
        let transient = d.cx.update(|w, cx| {
            let handle = cx.focus_handle();
            w.focus(&handle, cx);
            handle
        });
        d.cx.update(|w, cx| w.right_click("tab-Review", cx));
        draw_frame(&mut d.cx);
        d.key("down");
        d.key("enter");
        d.wait("form-confirm");
        drop(transient);
        if cancel {
            d.click("form-cancel");
        } else {
            d.key("escape");
        }
        d.closed();
        d.cx.update(|w, cx| assert!(neutral(d.view.read(cx)).is_focused(w), "cancel: {cancel}"));
        d.primary("k");
        assert!(d.has("command-palette"));
        d.key("escape");
        d.closed();
    }
}

#[gpui_kit::test]
fn collapsing_focused_sidebar_returns_focus_so_shortcuts_keep_working(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.click("ws-row-child");
    d.primary("b");
    assert!(!d.has("ws-row-child"));
    assert!(d.has("stage-breadcrumb"));
    d.cx.update(|w, cx| assert!(neutral(d.view.read(cx)).is_focused(w)));
    d.primary("b");
    assert!(d.has("ws-row-child"));
}

impl Desktop {
    fn assistant(&mut self, text: &str) -> Entity<gpui_kit::base::TextViewState> {
        let mut view = None;
        wait_until(&mut self.cx, WAIT_TIMEOUT, text, |cx| {
            cx.update(|_, cx| {
                let crate::workbench::WorkbenchContent::Live { reader, .. } =
                    &self.view.read(cx).content
                else {
                    panic!("expected live stage")
                };
                view = reader.assistant_view();
                view.as_ref()
                    .is_some_and(|v| v.read(cx).rendered_text().source() == text)
            })
        });
        view.unwrap()
    }
}

fn milestone(seq: i64, kind: &str, payload: Value) -> Value {
    json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","created_at_ms":seq,"seq":seq,"kind":kind,"payload":payload})
}

#[gpui_kit::test]
fn live_reader_retries_latest_and_backfills_the_partial_tail(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    let req = d.request("thread.events");
    d.wait("live-history-loading");
    d.error(req, RpcErrorKind::NotFound);
    d.wait("live-history-error");
    d.click("live-history-retry");
    let req = d.request("thread.events");
    assert_eq!(
        req.params.as_ref().unwrap(),
        &json!({"thread_id":"Build","cursor":{"kind":"latest"},"limit":100})
    );
    d.ok(
        req,
        json!({"events":[milestone(3,"turn_completed",json!({"turn_id":"t"}))],"has_more":true}),
    );
    let before = d.request("thread.events");
    assert_eq!(
        before.params.as_ref().unwrap()["cursor"],
        json!({"kind":"before","seq":3})
    );
    d.ok(before,json!({"events":[milestone(1,"user_message",json!({"text":"question"})),milestone(2,"assistant_message",json!({"item_id":"answer","text":"saved"}))],"has_more":true}));
    d.assistant("saved");
    assert!(d.has("composer-send-circle"));
    d.primary("l");
    d.cx.update(|w, cx| {
        assert!(matches!(
            w.focused_input(cx),
            Some(gpui_kit::component::input::AnyInputState::Textarea(_))
        ))
    });
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn live_reader_preserves_assistant_across_cold_stream_snapshot_and_commit(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.wait("live-empty-thread");
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"running","turn_id":"t"}}));
    let delta = |s: &str| json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","created_at_ms":5,"delta":{"kind":"assistant_message","item_id":"a","delta":s}});
    d.push("thread.stream_delta", delta("a"));
    d.contains("live-activity", "Writing");
    let original = d.assistant("a");
    d.push(
        "event.appended",
        milestone(1, "user_message", json!({"text":"start"})),
    );
    d.push("thread.stream_delta", delta("b"));
    assert_eq!(original, d.assistant("ab"));
    d.push("thread.stream_snapshot",json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","updated_at_ms":6,"items":[{"kind":"assistant_message","item_id":"a","started_at_ms":4,"text":"xy"}]}));
    assert_eq!(original, d.assistant("xy"));
    d.push(
        "event.appended",
        milestone(2, "assistant_message", json!({"text":"xyz","item_id":"a"})),
    );
    d.push("thread.stream_delta", delta("late"));
    d.push(
        "event.appended",
        milestone(3, "turn_completed", json!({"turn_id":"t"})),
    );
    assert_eq!(original, d.assistant("xyz"));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "terminal turn", |cx| {
        cx.update(|w, _| w.try_find("live-activity").is_none())
    });
    d.push("catalog.snapshot", live_snapshot());
    d.push("projection.snapshot_end", json!({}));
    d.active_thread("ready");
    assert_eq!(original, d.assistant("xyz"));
    d.change(json!({"kind":"thread_removed","thread_id":"Build","workspace_id":"main","detached_child_ids":["Review"]}));
    d.active_thread("Review");
    d.wait("live-empty-thread");
    d.cx.update(|_, cx| {
        assert!(
            d.view
                .read(cx)
                .daemon_state()
                .timeline
                .get(&"Build".parse().unwrap())
                .is_none()
        )
    });
}

#[gpui_kit::test]
fn live_reader_bounds_automatic_pages_even_when_trigger_is_missing(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_history(cx, true);
    for seq in (5..=10).rev() {
        let page = d.request("thread.events");
        let cursor = if seq == 10 {
            json!({"kind":"latest"})
        } else {
            json!({"kind":"before","seq":seq+1})
        };
        assert_eq!(page.params.as_ref().unwrap()["cursor"], cursor);
        d.ok(page,json!({"events":[milestone(seq,"assistant_message",json!({"item_id":format!("m{seq}"),"text":"partial"}))],"has_more":true}));
    }
    wait_until(&mut d.cx, WAIT_TIMEOUT, "bounded history", |cx| {
        cx.update(|_, cx| {
            let timeline = &d.view.read(cx).daemon_state().timeline;
            timeline.get(&"Build".parse().unwrap()).is_some_and(|t| {
                t.turns().next().is_some_and(|t| t.blocks.len() == 6)
                    && t.expand_tail().is_none()
                    && t.earlier().is_some()
            })
        })
    });
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn live_reader_keeps_detached_scroll_anchor_through_appends(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, ScrollEvent, point};
    let mut d = Desktop::open_with_history(cx, true);
    let req = d.request("thread.events");
    let events = (1..=40)
        .map(|seq| {
            let mut event = milestone(
                seq,
                "user_message",
                json!({"text":format!("message {seq}")}),
            );
            event["turn_id"] = json!(format!("turn{seq}"));
            event
        })
        .collect::<Vec<_>>();
    d.ok(req, json!({"events":events,"has_more":false}));
    let list = d.cx.update(|_, cx| {
        let crate::workbench::WorkbenchContent::Live { reader, .. } = &d.view.read(cx).content
        else {
            panic!("expected live reader")
        };
        reader.scroller().clone()
    });
    wait_until(&mut d.cx, WAIT_TIMEOUT, "initial tail", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 40 && list.read(cx).is_following_tail())
    });
    d.cx.simulate_event(ScrollEvent {
        position: point(px(560.), px(420.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(320.))),
        ..Default::default()
    });
    draw_frame(&mut d.cx);
    let anchor = d.cx.update(|_, cx| {
        assert!(list.read(cx).is_scrolled_up());
        list.read(cx).logical_scroll_top()
    });
    d.push("thread.status_changed",json!({"thread_id":"Build","workspace_id":"main","status":{"state":"running","turn_id":"t"}}));
    d.push(
        "event.appended",
        milestone(41, "user_message", json!({"text":"next"})),
    );
    d.push("thread.stream_delta",json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","created_at_ms":42,"delta":{"kind":"assistant_message","item_id":"m","delta":"next line\n".repeat(60)}}));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "visible stream in model", |cx| {
        cx.update(|_, cx| {
            let status = d.view.read(cx).daemon_state();
            let id = status.navigation.active_thread().unwrap();
            let thread = status.catalog.as_ref().unwrap().thread(id).unwrap();
            status
                .timeline
                .get(id)
                .unwrap()
                .active(&thread.status)
                .is_some_and(|t| t.stream.is_some())
        })
    });
    d.cx.update(|_, cx| {
        assert_eq!(list.read(cx).item_count(), 41);
        assert!(!list.read(cx).is_following_tail());
        assert_eq!(list.read(cx).logical_scroll_top(), anchor);
        list.update(cx, |list, cx| list.scroll_to_end(cx));
    });
    d.contains("live-activity", "Writing");
}

#[gpui_kit::test]
fn live_stage_preserves_text_focus_and_accepts_empty_space_clicks(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, point};
    let mut d = Desktop::open_with_history(cx, true);
    let req = d.request("thread.events");
    let source = "A selectable answer";
    d.ok(req,json!({"events":[milestone(1,"assistant_message",json!({"item_id":"a","text":source}))],"has_more":false}));
    let view = d.assistant(source);
    let bounds = d.cx.update(|w, cx| {
        w.focus(&d.view.read(cx).sidebar_focus.clone(), cx);
        view.read(cx).bounds()
    });
    d.cx.simulate_click(bounds.origin + point(px(7.), px(9.)), Modifiers::default());
    draw_frame(&mut d.cx);
    d.cx.update(|w, cx| {
        assert!(view.read(cx).focus_handle().is_focused(w));
        assert_eq!(d.view.read(cx).layout.focused_pane(), PaneId::Stage);
    });
    d.primary("a");
    d.primary("c");
    d.cx.update(|w, cx| {
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(source)
        );
        w.focus(&d.view.read(cx).sidebar_focus.clone(), cx);
    });
    d.cx.simulate_click(
        point(bounds.origin.x + px(7.), bounds.bottom() + px(75.)),
        Modifiers::default(),
    );
    draw_frame(&mut d.cx);
    d.cx.update(|w, cx| {
        assert!(neutral(d.view.read(cx)).is_focused(w));
        assert_eq!(d.view.read(cx).layout.focused_pane(), PaneId::Stage);
    });
}

#[gpui_kit::test]
fn history_chains_and_switches_threads_without_drawing_a_frame(cx: &mut TestAppContext) {
    fn next_page(d: &mut Desktop) -> RpcRequest {
        let start = Instant::now();
        loop {
            d.cx.run_until_parked();
            if let Ok(req) = d.requests.try_recv() {
                assert_eq!(req.method, "thread.events");
                return req;
            }
            assert!(start.elapsed() < WAIT_TIMEOUT, "history waited for a paint");
            thread::sleep(Duration::from_millis(5));
        }
    }
    let mut d = Desktop::open_with_history(cx, true);
    let latest = next_page(&mut d);
    d.ok(
        latest,
        json!({"events":[milestone(2,"turn_completed",json!({"turn_id":"t"}))],"has_more":true}),
    );
    let page = next_page(&mut d);
    assert_eq!(
        page.params.as_ref().unwrap()["cursor"],
        json!({"kind":"before","seq":2})
    );
    d.cx.update(|_, cx| {
        d.view.update(cx, |wb, cx| {
            wb.daemon.select_thread(&"Review".parse().unwrap(), cx)
        })
    });
    let req = next_page(&mut d);
    assert_eq!(req.params.as_ref().unwrap()["thread_id"], "Review");
    d.ok(req, json!({"events":[],"has_more":false}));
    d.wait("live-empty-thread");
    d.active_thread("Review");
}

#[gpui_kit::test]
fn settings_narrow_window_arbitrates_navigation_and_persists_theme(cx: &mut TestAppContext) {
    use crate::{DesktopLifecycle, prefs::PrefsStore};
    let mut d = Desktop::open(cx);
    let path = d._socket.path().with_extension("prefs");
    d.cx.update(|_, cx| {
        cx.global_mut::<DesktopLifecycle>().prefs_store =
            PrefsStore::at(path.join("preferences.json"))
    });
    d.cx.simulate_resize(size(px(820.), px(540.)));
    draw_frame(&mut d.cx);
    d.click("quota-settings-btn");
    d.cx.update(|w, cx| {
        assert!(matches!(
            d.view.read(cx).settings.tab,
            Some(crate::workbench::settings::Tab::Providers)
        ));
        let frame = w.find("settings-modal").bounds();
        assert_eq!(frame.size, size(px(788.), px(508.)));
        assert_eq!(frame.left(), px(16.));
        assert_eq!(frame.top(), px(16.));
        assert_eq!(w.find("settings-rail").bounds().size.width, px(152.));
        assert!(w.find("settings-close-btn").bounds().right() < frame.right());
    });
    for id in [
        "settings-tab-workers",
        "settings-tab-providers",
        "settings-tab-general",
    ] {
        d.click(id);
    }
    d.click("settings-theme-light");
    d.cx.update(|_, cx| {
        let app = cx.global::<DesktopLifecycle>();
        assert_eq!(app.prefs_store.load().appearance, HarnAppearance::Light);
        assert_eq!(app.prefs.appearance, HarnAppearance::Light);
        assert_eq!(d.view.read(cx).appearance, HarnAppearance::Light);
    });
    d.primary("shift-t");
    d.cx.update(|_, cx| {
        assert_eq!(
            cx.global::<DesktopLifecycle>()
                .prefs_store
                .load()
                .appearance,
            HarnAppearance::Dark
        )
    });
    d.click("settings-tab-daemon");
    assert!(d.has("daemon-external-socket"));
    assert!(d.has("daemon-row-instance"));
    for id in ["daemon-start-btn", "daemon-stop-btn", "daemon-restart-btn"] {
        assert!(!d.has(id));
    }
    d.primary("k");
    d.primary("n");
    d.cx.update(|w, cx| {
        assert!(!w.has_active_dialog(cx));
        assert!(d.view.read(cx).settings.focus.is_focused(w));
    });
    d.primary(",");
    assert!(!d.has("settings-modal"));
    d.primary(",");
    d.click("settings-close-btn");
    assert!(!d.has("settings-modal"));
    fs::remove_dir_all(path).unwrap();
}
