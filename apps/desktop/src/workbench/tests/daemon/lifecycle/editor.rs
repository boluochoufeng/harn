//! Exercises editor preferences, guarded navigation and literal launches from live menus and diffs.

use super::*;
use crate::DesktopLifecycle;
use crate::prefs::{EditorPreset, ExternalEditorPreference, PrefsStore};
use crate::review::ReviewPanelAction;
use gpui_kit::Focusable as _;
use gpui_kit::component::diff::{DiffEvent, DiffLineRange, DiffSide};
use std::os::unix::fs::PermissionsExt as _;

fn saved(d: &mut Desktop) -> ExternalEditorPreference {
    d.cx.update(|_, cx| {
        let app = cx.global::<DesktopLifecycle>();
        let saved = app.prefs_store.load().external_editor;
        assert_eq!(app.prefs.external_editor, saved);
        assert_eq!(d.view.read(cx).external_editor, saved);
        saved
    })
}

#[gpui_kit::test]
fn settings_preserve_edits_across_tabs_validate_and_restore_focus(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    d.input("unsubmitted");
    let prefs = d._socket.path().with_extension("editor-prefs");
    d.cx.update(|_, cx| {
        cx.global_mut::<DesktopLifecycle>().prefs_store =
            PrefsStore::at(prefs.join("preferences.json"));
    });
    d.cx.simulate_resize(size(px(820.), px(540.)));
    draw_frame(&mut d.cx);
    d.primary(",");
    d.click("settings-tab-general");
    for (id, preset) in [
        ("settings-editor-vscode", EditorPreset::VsCode),
        ("settings-editor-zed", EditorPreset::Zed),
        ("settings-editor-cursor", EditorPreset::Cursor),
    ] {
        d.click(id);
        assert_eq!(saved(&mut d), ExternalEditorPreference::Preset { preset });
    }
    d.click("settings-editor-custom");
    assert!(d.has("settings-editor-custom-error"));
    d.click("settings-editor-custom-input");
    d.input("code --goto '");
    d.cx.update(|w, _| {
        assert_eq!(w.find("settings-editor-custom-save").disabled(), Some(true));
        let frame = w.find("settings-modal").bounds();
        for id in [
            "settings-editor-custom-save",
            "settings-editor-custom-error",
            "settings-editor-custom-input",
        ] {
            let b = w.find(id).bounds();
            assert!(
                b.right() < frame.right() && b.bottom() < frame.bottom(),
                "{id} {b:?}"
            );
        }
    });
    d.click("settings-tab-workers");
    d.click("settings-tab-general");
    assert!(d.has("settings-editor-custom-error"));
    assert_eq!(
        saved(&mut d),
        ExternalEditorPreference::Preset {
            preset: EditorPreset::Cursor
        }
    );
    d.click("settings-editor-custom-input");
    d.primary("a");
    let command = "code --goto '{path}:{line}'";
    d.input(command);
    assert!(!d.has("settings-editor-custom-error"));
    d.click("settings-editor-custom-save");
    d.cx.update(|w, _| assert_eq!(w.find("settings-editor-custom-save").disabled(), Some(true)));
    d.click("settings-theme-light");
    assert_eq!(
        saved(&mut d),
        ExternalEditorPreference::Custom {
            command: command.into()
        }
    );
    d.key("escape");
    assert!(!d.has("settings-modal"));
    let editor = d.editor();
    d.cx.update(|w, cx| assert!(editor.focus_handle(cx).is_focused(w)));
    assert_eq!(d.text(), "unsubmitted");
    d.primary(",");
    d.click("settings-tab-general");
    d.contains("settings-editor-custom-input", command);
    d.click("settings-editor-custom-input");
    d.input("'");
    d.key("escape");
    assert!(d.has("settings-modal"));
    d.contains("settings-editor-custom-input", command);
    d.click("settings-editor-automatic");
    assert_eq!(saved(&mut d), ExternalEditorPreference::Automatic);
    fs::remove_dir_all(prefs).unwrap();
}

fn install_recorder(d: &mut Desktop) -> PathBuf {
    let root = d._socket.path().with_extension("checkout");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir(root.join("child")).unwrap();
    let root = root.canonicalize().unwrap();
    let recorder = root.join("record");
    fs::write(
        &recorder,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\n",
    )
    .unwrap();
    fs::set_permissions(&recorder, fs::Permissions::from_mode(0o700)).unwrap();
    let mut snapshot = live_snapshot();
    for (i, dir) in [root.clone(), root.join("child")].into_iter().enumerate() {
        let ws = &mut snapshot["workspaces"][i];
        ws["path"] = json!(dir);
        d.change(json!({"kind":"workspace_upserted","workspace":ws}));
    }
    d.active_workspace(root.to_str().unwrap());
    d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            v.external_editor = ExternalEditorPreference::Custom {
                command: format!(r#""{}" "{{path}}:{{line}}""#, recorder.display()),
            };
        })
    });
    root
}

fn received(d: &mut Desktop, root: &Path, expected: &Path) {
    let output = root.join("record.args");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "editor argv", |_| {
        fs::read_to_string(&output).is_ok_and(|s| s.ends_with('\n'))
    });
    assert_eq!(
        fs::read_to_string(&output).unwrap(),
        format!("{}\n", expected.display())
    );
    fs::remove_file(output).unwrap();
}

#[gpui_kit::test]
fn workspace_actions_target_the_clicked_or_active_checkout_even_during_resync(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    let root = install_recorder(&mut d);
    d.cx.update(|w, cx| w.right_click("ws-row-child", cx));
    draw_frame(&mut d.cx);
    d.key("down");
    d.key("down");
    d.key("enter");
    received(&mut d, &root, &root.join("child"));
    d.active_thread("Build");
    d.click("workspace-menu-child");
    d.key("down");
    d.key("down");
    d.key("enter");
    received(&mut d, &root, &root.join("child"));
    d.command("Open Workspace in Editor");
    d.closed();
    received(&mut d, &root, &root);
    d.click("quota-hud-card");
    d.wait("quota-hud-popover");
    d.primary("shift-o");
    assert!(!d.has("quota-hud-popover"));
    received(&mut d, &root, &root);
    d.push("catalog.snapshot", live_snapshot());
    d.wait("live-connection");
    d.command("Open Workspace in Editor");
    d.closed();
    received(&mut d, &root, &root);
    fs::remove_dir_all(root).unwrap();
}

#[gpui_kit::test]
fn diff_header_opens_the_current_file_or_new_line_and_rejects_unsafe_actions(
    cx: &mut TestAppContext,
) {
    let mut d = review::open(cx, review::edits());
    let root = install_recorder(&mut d);
    for path in [
        "src/lib.rs",
        "renamed.rs",
        "removed.rs",
        "duplicate.rs",
        "extra.rs",
    ] {
        fs::write(root.join(path), "").unwrap();
    }
    d.click("stage-toggle-diff");
    let req = d.diff_request("working_tree", "full");
    let mut doc = review::snapshot("working_tree", 2);
    let files = doc["files"].as_array_mut().unwrap();
    for (status, old, new) in [
        ("renamed", "old.rs", Some("renamed.rs")),
        ("deleted", "removed.rs", None),
        ("modified", "duplicate.rs", Some("duplicate.rs")),
        ("modified", "duplicate.rs", Some("duplicate.rs")),
    ] {
        files.push(json!({"status":status,"old_path":old,"new_path":new,"additions":0,"deletions":0,"is_binary":true,"is_truncated":false,"hunks":[]}));
    }
    d.ok(req, doc);
    d.empty_notes("live");
    d.wait("diff-open-file-src/lib.rs");
    assert!(d.has("diff-open-file-extra.rs"));
    assert!(d.has("diff-open-file-renamed.rs"));
    assert!(!d.has("diff-open-file-removed.rs"));
    d.cx.update(|w, cx| {
        for identity in &d.view.read(cx).diff_document().viewer_identities()[4..] {
            let id = format!("diff-open-file-{}", identity.primary_path.as_str());
            assert!(w.try_find(gpui_kit::SharedString::from(id)).is_none());
        }
    });
    d.primary("l");
    d.input("draft");
    d.click("diff-open-file-renamed.rs");
    received(&mut d, &root, &root.join("renamed.rs"));
    let editor = d.editor();
    d.cx.update(|w, cx| {
        assert!(editor.focus_handle(cx).is_focused(w));
        assert!(d.view.read(cx).diff_review().collapsed_keys().is_empty());
    });
    for side in [DiffSide::Original, DiffSide::Modified] {
        d.cx.update(|_, cx| {
            d.view.read(cx).diff_state().clone().update(cx, |_, cx| {
                cx.emit(DiffEvent::SelectionEnded(DiffLineRange::new(
                    "src/lib.rs",
                    side,
                    1,
                    1,
                )));
            })
        });
        draw_frame(&mut d.cx);
        assert_eq!(d.has("diff-open-selected-line"), side == DiffSide::Modified);
    }
    d.contains("diff-open-selected-line", "Open L1");
    d.click("diff-open-selected-line");
    received(&mut d, &root, &root.join("src/lib.rs:1"));
    assert_eq!(d.text(), "draft");
    for (i, index) in [0, 3, 4].into_iter().enumerate() {
        let action = d.cx.update(|_, cx| {
            let doc = d.view.read(cx).diff_document();
            ReviewPanelAction::OpenInEditor {
                revision: if index == 0 {
                    doc.revision.next()
                } else {
                    doc.revision
                },
                file_key: doc.files[index].file_key(),
                line: None,
            }
        });
        d.panel(action);
        d.cx.update(|w, cx| assert_eq!(w.notifications(cx).len(), i + 1));
    }
    assert!(!root.join("record.args").exists());
    fs::remove_file(root.join("src/lib.rs")).unwrap();
    d.click("diff-open-selected-line");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "missing file notification", |cx| {
        cx.update(|w, cx| w.notifications(cx).len() == 4)
    });
    d.cx.update(|w, cx| assert!(editor.focus_handle(cx).is_focused(w)));
    assert_eq!(d.text(), "draft");
    assert!(!root.join("record.args").exists());
    fs::remove_dir_all(root).unwrap();
}

#[gpui_kit::test]
fn shortcuts_respect_composition_settings_and_transient_layers(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.primary("j");
    d.active_thread("Review");
    d.primary(",");
    for key in ["1", "[", "shift-o"] {
        d.primary(key);
    }
    assert!(d.has("settings-modal"));
    d.key("escape");
    d.active_thread("Review");
    d.primary("l");
    let editor = d.editor();
    d.cx.update(|w, cx| {
        editor.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "拼", None, w, cx)
        })
    });
    for key in ["1", "[", "shift-o"] {
        d.primary(key);
    }
    d.cx.update(|w, cx| {
        assert!(editor.read(cx).is_composing());
        assert!(w.notifications(cx).is_empty());
    });
    d.active_thread("Review");
    d.key("escape");
    d.click("quota-hud-card");
    d.wait("quota-hud-popover");
    d.primary("k");
    assert!(!d.has("quota-hud-popover"));
    d.key("escape");
    d.closed();
    d.click("quota-hud-card");
    d.wait("quota-hud-popover");
    d.primary("n");
    assert!(!d.has("quota-hud-popover"));
}

#[gpui_kit::test]
fn new_thread_before_initial_catalog_opens_a_focused_draft(cx: &mut TestAppContext) {
    let socket = TempSocket::new("initial-draft");
    let (start, ready) = oneshot::channel();
    let _server = MockServerHandle::spawn(socket.path().to_owned(), move |listener| async move {
        let mut stream = accept_and_verify_desktop_hello(&listener).await;
        let (rh, mut wh) = stream.split();
        let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
        ready.await.unwrap();
        let status = subscribe_catalog(&mut reader, &mut wh, live_snapshot()).await;
        write_response(
            &mut wh,
            RpcResponse::ok(status.id, json!(sample_status(0, FocusCounts::default()))),
        )
        .await;
        while let Some(req) = read_request(&mut reader).await {
            if let Some(response) = discovery_response(&req) {
                write_response(&mut wh, response).await;
            } else if req.method == harn_protocol::METHOD_THREAD_EVENTS {
                write_response(&mut wh, empty_history(req)).await;
            }
        }
    });
    let config = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (view, mut visual, _) = open_daemon_workbench(DaemonBootstrap::ConnectOnly(config), cx);
    visual.update(|w, cx| w.dispatch_action(Box::new(crate::workbench::bindings::NewThread), cx));
    draw_frame(&mut visual);
    start.send(()).unwrap();
    wait_until(&mut visual, WAIT_TIMEOUT, "focused new draft", |cx| {
        cx.update(|w, cx| {
            let status = view.read(cx).daemon_state();
            status.synced
                && status.navigation.active_workspace.is_some()
                && status.navigation.active_thread().is_none()
                && w.has_focused_input(cx)
        })
    });
}
