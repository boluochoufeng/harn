//! Drives onboarding, revision conflicts, account removal and quota surfaces on the live socket.

use super::*;

fn account() -> Value {
    live_snapshot()["provider_instances"][0].clone()
}

fn other() -> Value {
    let mut b = account();
    b["id"] = json!("other");
    b["settings"]["label"] = json!("Work");
    b["isolation"] = json!({"mode":"managed","home_dir":"/private/work"});
    b
}

fn push_account(d: &Desktop, instance: &Value) {
    d.change(json!({"kind":"provider_instance_upserted","instance":instance}));
}

fn conflict(d: &Desktop, req: RpcRequest, current: &Value) {
    d.error(
        req,
        RpcErrorKind::ProviderConflict {
            current: Box::new(serde_json::from_value(current.clone()).unwrap()),
        },
    );
}

fn assert_actions(d: &mut Desktop, submit: &'static str, cancel: &'static str) {
    d.cx.update(|w, _| {
        let frame = w.find("settings-modal").bounds();
        for id in [submit, cancel] {
            let b = w.find(id).bounds();
            assert!(
                b.top() > frame.top()
                    && b.bottom() < frame.bottom()
                    && b.left() > frame.left()
                    && b.right() < frame.right()
                    && b.size.height > px(16.),
                "{id}: {b:?} in {frame:?}"
            );
        }
    });
}

#[gpui_kit::test]
fn onboarding_configures_detected_driver_and_forces_first_probe(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let first = d.request("provider.probe_health");
    d.ok(first, composing::health(json!([])));
    d.push(
        "catalog.snapshot",
        json!({"projects":[],"workspaces":[],"threads":[],"provider_instances":[]}),
    );
    d.push("projection.snapshot_end", json!({}));
    let req = d.request("provider.discover_drivers");
    d.ok(req, json!([
        {"driver_kind":"codex","availability":{"state":"available","executable_path":"/bin/codex","version":"1.0"}},
        {"driver_kind":"qwen","availability":{"state":"not_installed"}}
    ]));
    d.contains("driver-row-codex", "Installed 1.0");
    assert!(d.has("onboarding-project-card") && d.has("onboarding-provider-card"));
    d.click("driver-install-qwen");
    d.cx.update(|_, cx| {
        assert!(
            cx.read_from_clipboard()
                .unwrap()
                .text()
                .unwrap()
                .contains("qwen")
        )
    });
    d.click("onboarding-configure-codex");
    d.contains("provider-add-label", "Codex");
    d.click("provider-add-submit-btn");
    let req = d.request("provider.add_instance");
    let params = req.params.as_ref().unwrap();
    assert_eq!(params["driver_kind"], "codex");
    assert_eq!(params["isolation"]["mode"], "host_default");
    assert_eq!(params["settings"]["label"], "Codex");
    d.ok(req, account());
    let req = d.request("provider.probe_health");
    assert_eq!(req.params.as_ref().unwrap()["freshness"], "force_refresh");
    d.ok(req, composing::health(json!([])));
    d.wait("provider-card-account");
    d.key("escape");
    d.wait("onboarding-manage-btn");
    d.click("onboarding-add-project-btn");
    d.wait("project-path");
}

#[gpui_kit::test]
fn add_defaults_and_edit_actions_fit_both_sizes_and_themes(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    d.primary(",");
    for appearance in [HarnAppearance::Dark, HarnAppearance::Light] {
        d.cx.update(|_, cx| {
            apply_harn_theme(appearance, cx);
            d.view.update(cx, |v, cx| {
                v.appearance = appearance;
                cx.notify()
            });
        });
        for (width, height) in [(1380., 880.), (820., 540.)] {
            d.cx.simulate_resize(size(px(width), px(height)));
            draw_frame(&mut d.cx);
            d.click("providers-add-btn");
            assert_actions(&mut d, "provider-add-submit-btn", "provider-add-cancel-btn");
            d.key("escape");
            d.click("provider-edit-account");
            assert_actions(&mut d, "provider-edit-save-btn", "provider-edit-cancel-btn");
            d.key("escape");
        }
    }
    d.cx.simulate_resize(size(px(1380.), px(880.)));
    draw_frame(&mut d.cx);
    d.click("providers-add-btn");
    d.contains("provider-add-label", "Codex #2");
    d.cx.update(|w, _| assert_eq!(w.find("provider-add-host").disabled(), Some(true)));
    d.click("provider-add-host");
    d.click("provider-add-submit-btn");
    let req = d.request("provider.add_instance");
    assert_eq!(req.params.as_ref().unwrap()["isolation"]["mode"], "managed");
    assert_eq!(
        req.params.as_ref().unwrap()["settings"]["label"],
        "Codex #2"
    );
    d.ok(req, other());
    d.wait("provider-card-other");
}

#[gpui_kit::test]
fn edit_survives_tabs_and_resolves_both_conflict_paths(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    let mut latest = account();
    latest["driver_kind"] = json!("agy");
    latest["revision"] = json!(2);
    latest["settings"]["system_prompt"] = json!("Before");
    push_account(&d, &latest);
    let quota = d.request("provider.refresh_quota");
    d.ok(
        quota,
        json!({"instance_id":"account","state":{"state":"available"},"snapshot":{"buckets":[]}}),
    );
    d.primary(",");
    d.click("provider-edit-account");
    d.click("provider-edit-label");
    d.primary("a");
    d.input("  Mine  ");
    d.click("provider-edit-prompt");
    d.primary("a");
    d.input("  New rules  ");
    d.click("provider-edit-worker-toggle");
    d.click("settings-tab-general");
    d.click("settings-tab-providers");
    d.contains("provider-edit-label", "Mine");
    d.contains("provider-edit-prompt", "New rules");
    d.click("provider-edit-save-btn");
    let req = d.request("provider.update_instance");
    let params = req.params.as_ref().unwrap();
    assert_eq!(params["expected_revision"], 2);
    assert_eq!(
        params["settings"],
        json!({"label":"Mine","worker_access":"disabled","system_prompt":"New rules"})
    );
    latest["revision"] = json!(3);
    latest["settings"]["label"] = json!("Updated");
    conflict(&d, req, &latest);
    d.contains("provider-edit-conflict", "Updated");
    d.contains("provider-edit-label", "Mine");
    d.click("provider-edit-reload-btn");
    d.contains("provider-edit-label", "Updated");
    d.contains("provider-edit-prompt", "Before");
    d.click("provider-edit-clear");
    d.click("provider-edit-save-btn");
    let req = d.request("provider.update_instance");
    let draft = req.params.as_ref().unwrap()["settings"].clone();
    assert!(draft.get("system_prompt").is_none());
    assert_eq!(req.params.as_ref().unwrap()["expected_revision"], 3);
    latest["revision"] = json!(4);
    latest["settings"]["label"] = json!("Newer");
    conflict(&d, req, &latest);
    d.wait("provider-edit-overwrite-btn");
    d.click("provider-edit-overwrite-btn");
    let req = d.request("provider.update_instance");
    assert_eq!(req.params.as_ref().unwrap()["settings"], draft);
    assert_eq!(req.params.as_ref().unwrap()["expected_revision"], 4);
    latest["revision"] = json!(5);
    latest["settings"] = draft;
    d.ok(req, latest);
    d.contains("provider-card-account", "rev 5");
}

#[gpui_kit::test]
fn worker_conflict_retries_with_current_settings(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.primary(",");
    d.click("settings-tab-workers");
    d.contains("worker-group-codex", "Sandboxed read-only");
    d.click("worker-access-toggle-account");
    let req = d.request("provider.update_instance");
    assert_eq!(req.params.as_ref().unwrap()["expected_revision"], 1);
    assert_eq!(
        req.params.as_ref().unwrap()["settings"]["worker_access"],
        "disabled"
    );
    let mut current = account();
    current["settings"]["label"] = json!("Latest");
    current["revision"] = json!(2);
    conflict(&d, req, &current);
    d.contains("worker-error-account", "toggle again");
    d.click("worker-access-toggle-account");
    let req = d.request("provider.update_instance");
    assert_eq!(req.params.as_ref().unwrap()["expected_revision"], 2);
    assert_eq!(req.params.as_ref().unwrap()["settings"]["label"], "Latest");
    current["settings"]["worker_access"] = json!("disabled");
    current["revision"] = json!(3);
    d.ok(req, current);
    d.contains("worker-access-toggle-account", "disabled");
    assert!(!d.has("worker-error-account"));
}

#[gpui_kit::test]
fn removal_review_navigates_across_workspaces_and_rechecks_conflict(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    let mut thread = live_snapshot()["threads"][0].clone();
    thread["id"] = json!("elsewhere");
    thread["workspace_id"] = json!("child");
    thread["title"] = json!("Elsewhere");
    d.change(json!({"kind":"thread_upserted","thread":thread}));
    d.primary(",");
    d.click("provider-remove-account");
    let req = d.request("provider.removal_impact");
    assert_eq!(req.params.as_ref().unwrap()["instance_id"], "account");
    d.ok(req,json!({
        "instance_id":"account","revision":1,
        "referencing_threads":[{
            "thread_id":"elsewhere","title":"Elsewhere","project_id":"repo","project_name":"Project",
            "workspace_id":"child","workspace_name":"Child","role":{"kind":"user"},"status":{"state":"ready"}
        }]
    }));
    d.contains(
        "provider-remove-thread-elsewhere",
        "Project / Child / Elsewhere",
    );
    assert!(!d.has("provider-remove-confirm-btn"));
    d.click("provider-remove-thread-elsewhere");
    d.active_thread("Elsewhere");
    d.active_workspace("child");
    assert!(!d.has("settings-modal"));
    push_account(&d, &other());
    d.primary(",");
    d.wait("provider-remove-other");
    d.click("provider-remove-other");
    let req = d.request("provider.removal_impact");
    d.key("escape");
    assert!(d.has("settings-modal") && !d.has("provider-removal-review"));
    let impact = json!({"instance_id":"other","revision":3,"retained_home":"/private/work","referencing_threads":[]});
    d.ok(req, impact.clone());
    d.click("provider-remove-other");
    let req = d.request("provider.removal_impact");
    d.ok(req, impact.clone());
    d.contains("provider-removal-review", "/private/work");
    d.click("provider-remove-confirm-btn");
    let req = d.request("provider.remove_instance");
    assert_eq!(req.params.as_ref().unwrap()["expected_revision"], 3);
    conflict(&d, req, &other());
    d.contains("provider-remove-error", "Re-check");
    d.click("provider-remove-recheck-btn");
    let req = d.request("provider.removal_impact");
    d.ok(req, impact);
    d.wait("provider-remove-confirm-btn");
    d.click("provider-remove-confirm-btn");
    let req = d.request("provider.remove_instance");
    d.change(json!({"kind":"provider_instance_removed","instance_id":"other"}));
    d.ok(
        req,
        json!({"instance_id":"other","retained_home":"/private/work"}),
    );
    d.gone("provider-card-other");
}

fn removed_draft(cx: &mut TestAppContext, explicit: bool) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    push_account(&d, &other());
    d.primary("n");
    if explicit {
        d.click("composer-model");
        d.wait("choice-1");
        d.click("choice-0");
    }
    d.input("Stay here");
    d.paste(["note"; 51].join("\n"));
    d.wait("chip-0");
    d.change(json!({"kind":"provider_instance_removed","instance_id":"account"}));
    d.contains("provider-guidance", "Account removed");
    d.contains("provider-guidance", "Codex");
    d.contains("composer-model", "Account removed");
    d.contains("quota-hud-card", "Account removed");
    d.key("enter");
    assert!(d.requests.try_recv().is_err());
    assert_eq!(d.text(), "Stay here");
    assert!(d.has("chip-0"));
    d.click("provider-guidance-choose-btn");
    d.contains("choice-0", "Work");
    d.click("choice-0");
    d.ready_editor();
    d.key("enter");
    let req = d.request("thread.create");
    assert_eq!(req.params.unwrap()["provider_instance_id"], "other");
}

#[gpui_kit::test]
fn removal_never_redirects_an_explicit_account(cx: &mut TestAppContext) {
    removed_draft(cx, true)
}
#[gpui_kit::test]
fn removal_never_redirects_a_started_implicit_draft(cx: &mut TestAppContext) {
    removed_draft(cx, false)
}

#[gpui_kit::test]
fn hud_separates_attention_from_active_quota_and_dismisses_before_diff(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    push_account(&d, &other());
    d.push("quota.updated",json!({
        "instance_id":"other",
        "state":{"state":"rate_limited","earliest_reset_at_ms":4102444800000_i64},
        "snapshot":{
            "buckets":[{"limit_id":"weekly","primary":{"used_percent":95},"secondary":{"used_percent":42}}],
            "model_groups":[{"name":"Family","pools":[{"name":"Fast","id":"fast","remaining_basis_points":2500}]}]
        }
    }));
    d.wait("quota-hud-attention");
    assert_eq!(
        element_label(&mut d.cx, "quota-hud-card"),
        "Codex · Healthy"
    );
    d.primary("shift-d");
    d.click("quota-hud-card");
    d.wait("quota-hud-popover");
    d.cx.simulate_resize(size(px(820.), px(540.)));
    draw_frame(&mut d.cx);
    d.contains("quota-account-other", "Rate limited");
    d.contains("quota-account-account", "Healthy");
    d.contains("quota-other-0-Primary", "95% used");
    d.contains("quota-other-0-Secondary", "42% used");
    d.contains("quota-other-0-pool-fast", "25% left");
    d.cx.update(|w, _| {
        let b = w.find("quota-hud-popover").bounds();
        assert!(
            b.top() >= px(0.)
                && b.right() < px(820.)
                && b.bottom() < w.find("quota-hud-card").bounds().top(),
            "{b:?}"
        );
    });
    d.key("escape");
    assert!(!d.has("quota-hud-popover") && d.has("harn-diff-panel"));
    d.key("escape");
    d.click("quota-hud-card");
    d.click("quota-hud-manage-btn");
    d.wait("settings-provider-attention");
    d.cx.update(|w, _| {
        assert_eq!(
            w.find("settings-provider-attention").bounds().size,
            size(px(6.), px(6.))
        );
    });
    assert!(!d.has("quota-hud-popover"));
    d.click("providers-add-btn");
    d.key("escape");
    assert!(d.has("providers-add-btn"));
    d.key("escape");
    assert!(!d.has("settings-modal"));
}

#[gpui_kit::test]
fn unauthenticated_health_exposes_the_same_command_across_surfaces(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let req = d.request("provider.probe_health");
    let command = "CODEX_HOME='/private/my account' codex login";
    let mut response = composing::health(json!([]));
    response["health"]["auth"] = json!({
        "state":"unauthenticated",
        "guidance":{
            "instructions":"Log in to your isolated CLI.",
            "action":{"kind":"run_command","command":command}
        }
    });
    d.ok(req, response);
    d.contains("provider-guidance", "isolated CLI");
    d.cx.simulate_resize(size(px(820.), px(540.)));
    draw_frame(&mut d.cx);
    for (open, copy) in [
        (None, "provider-guidance-copy-btn"),
        (Some("quota-hud-card"), "quota-login-account"),
        (Some("quota-hud-manage-btn"), "provider-login-copy-account"),
    ] {
        if let Some(open) = open {
            d.click(open)
        }
        if copy == "quota-login-account" {
            d.cx.update(|w, _| {
                let button = w.find(copy).bounds();
                let card = w.find("quota-account-account").bounds();
                assert!(button.size.width < card.size.width - px(40.));
            });
        }
        d.cx.update(|_, cx| {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()))
        });
        d.click(copy);
        d.cx.update(|_, cx| assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), command));
    }
    d.click("provider-recheck-account");
    let req = d.request("provider.probe_health");
    assert_eq!(req.params.as_ref().unwrap()["freshness"], "force_refresh");
    d.ok(req, composing::health(json!([])));
    d.gone("provider-help-account");
    d.key("escape");
    d.ready_editor();
    assert!(!d.has("quota-hud-attention"));
}

#[gpui_kit::test]
fn stale_quota_reply_cannot_replace_a_newer_push_or_an_edited_account(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let first = d.request("provider.probe_health");
    let mut a = account();
    a["revision"] = json!(2);
    a["driver_kind"] = json!("agy");
    push_account(&d, &a);
    let new = d.request("provider.probe_health");
    d.ok(new, composing::health(json!([])));
    let stale = d.request("provider.refresh_quota");
    assert_eq!(stale.params.as_ref().unwrap()["instance_id"], "account");
    d.error(first, RpcErrorKind::NotFound);
    a["revision"] = json!(3);
    push_account(&d, &a);
    let next = d.request("provider.probe_health");
    d.ok(next, composing::health(json!([])));
    let pending = d.request("provider.refresh_quota");
    let quota = |percent: u32| {
        json!({
            "instance_id":"account","state":{"state":"available"},
            "snapshot":{"buckets":[{"limit_id":"main","primary":{"used_percent":percent}}]}
        })
    };
    d.ok(stale, quota(70));
    d.push("quota.updated", quota(31));
    d.contains("quota-hud-card", "31%");
    d.ok(pending, quota(12));
    d.primary(",");
    d.contains("provider-quota-refresh-account", "Refresh Quota");
    d.contains("quota-account-0-Primary", "31% used");
    d.click("provider-quota-refresh-account");
    let req = d.request("provider.refresh_quota");
    d.cx.update(|w, _| {
        assert_eq!(
            w.find("provider-quota-refresh-account").disabled(),
            Some(true)
        );
    });
    d.click("provider-quota-refresh-account");
    d.ok(req, quota(65));
    d.contains("quota-hud-card", "65%");
    d.cx.update(|w, _| {
        assert_ne!(
            w.find("provider-quota-refresh-account").disabled(),
            Some(true)
        );
    });
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn compact_add_scrolls_fields_above_fixed_actions_and_keeps_custom_label(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.cx.simulate_resize(size(px(820.), px(540.)));
    draw_frame(&mut d.cx);
    d.primary(",");
    d.click("providers-add-btn");
    d.click("provider-driver-agy");
    d.contains("provider-add-label", "Antigravity");
    d.click("provider-add-label");
    d.primary("a");
    d.input("Custom");
    d.click("provider-driver-codex");
    d.click("settings-tab-general");
    d.click("settings-tab-providers");
    d.contains("provider-add-label", "Custom");
    d.click("provider-driver-agy");
    d.cx.update(|w, cx| {
        let submit = w.find("provider-add-submit-btn").bounds();
        w.scroll(
            "settings-modal",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-3000.))),
            cx,
        );
        let worker = w.find("provider-add-worker-toggle").bounds();
        assert!(
            worker.bottom() < submit.top(),
            "{worker:?} above {submit:?}"
        );
        assert_eq!(submit, w.find("provider-add-submit-btn").bounds());
    });
    d.click("provider-add-prompt");
    d.input("Keep it brief");
    d.key("escape");
    assert!(d.has("providers-add-btn"));
}

#[gpui_kit::test]
fn long_account_lists_scroll_inside_the_hud_in_both_themes(cx: &mut TestAppContext) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    for index in 1..=12 {
        let mut instance = other();
        instance["id"] = json!(format!("work-{index}"));
        instance["settings"]["label"] = json!(format!("Work {index}"));
        push_account(&d, &instance);
    }
    wait_until(
        &mut d.cx,
        WAIT_TIMEOUT,
        "complete account discovery",
        |cx| {
            cx.update(|_, cx| {
                let v = d.view.read(cx);
                let c = v.daemon.status().catalog.as_ref().unwrap();
                c.provider_instances.len() == 13
                    && c.provider_instances.iter().all(|i| {
                        matches!(
                            v.daemon.account_probe(i),
                            crate::provider::ProbeState::Ready(_)
                        )
                    })
            })
        },
    );
    for appearance in [HarnAppearance::Dark, HarnAppearance::Light] {
        d.cx.update(|_, cx| {
            apply_harn_theme(appearance, cx);
            d.view.update(cx, |v, cx| {
                v.appearance = appearance;
                cx.notify()
            });
        });
        for (width, height) in [(1380., 880.), (820., 540.)] {
            d.cx.simulate_resize(size(px(width), px(height)));
            draw_frame(&mut d.cx);
            d.click("quota-hud-card");
            d.cx.update(|w, cx| {
                let popup = w.find("quota-hud-popover").bounds();
                let manage = w.find("quota-hud-manage-btn").bounds();
                assert!(
                    popup.top() >= px(0.)
                        && popup.right() < px(width)
                        && popup.bottom() < w.find("quota-hud-card").bounds().top()
                );
                w.scroll(
                    "quota-hud-popover",
                    gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-5000.))),
                    cx,
                );
                let last = w.find("quota-account-work-12").bounds();
                assert!(
                    last.top() > manage.bottom() && last.bottom() <= popup.bottom(),
                    "{last:?} in {popup:?}"
                );
                assert_eq!(manage, w.find("quota-hud-manage-btn").bounds());
            });
            d.click("quota-hud-card");
            assert!(!d.has("quota-hud-popover"));
        }
    }
}

fn rate_limit_account(d: &mut Desktop) {
    d.push(
        "quota.updated",
        json!({"instance_id":"account","state":{"state":"rate_limited"}}),
    );
    d.contains("provider-guidance", "Rate limited");
    d.contains("provider-guidance-settings-btn", "Open Providers");
}

#[gpui_kit::test]
fn rate_limit_allows_a_healthy_account_to_probe_effort_and_send(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let probe = d.request("provider.probe_health");
    rate_limit_account(&mut d);
    let mut model = json!({
        "id":"a", "display_name":"Alpha", "is_default":true,
        "reasoning_efforts":{"state":"requires_model_probe"}
    });
    d.ok(probe, composing::health(json!([model])));
    let effort = d.request("provider.probe_health");
    assert_eq!(effort.params.as_ref().unwrap()["model_id"], "a");
    model["reasoning_efforts"] = json!({
        "state":"supported", "options":[{"id":"low"},{"id":"high"}], "default":"low"
    });
    d.ok(effort, composing::health(json!([model])));
    d.contains("composer-effort", "Low");
    d.contains("provider-guidance", "Rate limited");
    d.contains("provider-guidance-settings-btn", "Open Providers");
    d.primary("l");
    d.input("Try this model");
    d.key("enter");
    let send = d.request("thread.send_message");
    assert_eq!(send.params.unwrap()["text"], "Try this model");
}

#[gpui_kit::test]
fn rate_limit_does_not_bypass_a_pending_or_failed_probe(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let probe = d.request("provider.probe_health");
    rate_limit_account(&mut d);
    d.primary("l");
    d.input("Keep draft");
    d.key("enter");
    assert_eq!(d.text(), "Keep draft");
    assert!(d.requests.try_recv().is_err());

    d.error(probe, RpcErrorKind::NotFound);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "failed account probe", |cx| {
        cx.update(|_, cx| {
            let v = d.view.read(cx);
            let c = v.daemon.status().catalog.as_ref().unwrap();
            matches!(
                v.daemon.account_probe(&c.provider_instances[0]),
                crate::provider::ProbeState::Failed(_)
            )
        })
    });
    d.contains("provider-guidance", "Rate limited");
    d.key("enter");
    assert_eq!(d.text(), "Keep draft");
    assert!(d.requests.try_recv().is_err());

    d.click("provider-guidance-settings-btn");
    d.click("provider-probe-account");
    let retry = d.request("provider.probe_health");
    d.ok(
        retry,
        composing::health(json!([{"id":"a","display_name":"Alpha","is_default":true,"reasoning_efforts":{"state":"unsupported"}}])),
    );
    d.key("escape");
    d.contains("composer-model", "Alpha");
    d.contains("provider-guidance", "Rate limited");
    d.primary("l");
    d.key("enter");
    let send = d.request("thread.send_message");
    assert_eq!(send.params.unwrap()["text"], "Keep draft");
}

#[gpui_kit::test]
fn rate_limit_keeps_a_missing_thread_model_blocked_but_allows_a_new_thread(
    cx: &mut TestAppContext,
) {
    let mut d = Desktop::open(cx);
    d.ready_editor();
    rate_limit_account(&mut d);
    let mut thread = live_snapshot()["threads"][0].clone();
    thread["model_id"] = json!("gone");
    d.change(json!({"kind":"thread_upserted","thread":thread}));
    d.contains("provider-guidance", "Configured model gone is unavailable");
    d.input("Stay here");
    d.key("enter");
    assert_eq!(d.text(), "Stay here");
    assert!(d.requests.try_recv().is_err());

    d.primary("n");
    d.contains("provider-guidance", "Rate limited");
    d.input("Use the default");
    d.key("enter");
    let create = d.request("thread.create");
    assert_eq!(create.params.unwrap()["provider_instance_id"], "account");
}

#[gpui_kit::test]
fn edit_uses_live_prompt_capabilities_and_preserves_the_draft_revision(cx: &mut TestAppContext) {
    let mut d = Desktop::open_with_queries(cx, false, true);
    let initial = d.request("provider.probe_health");
    d.ok(initial, composing::health(json!([])));
    let mut agy = account();
    agy["driver_kind"] = json!("agy");
    agy["revision"] = json!(2);
    push_account(&d, &agy);
    let probe = d.request("provider.probe_health");
    d.primary(",");
    d.click("provider-edit-account");
    d.click("provider-edit-prompt");
    d.input("My instructions");
    agy["revision"] = json!(3);
    push_account(&d, &agy);
    let current = d.request("provider.probe_health");
    d.ok(probe, composing::health(json!([])));
    let mut health = composing::health(json!([]));
    health["health"]["supports_system_prompt_append"] = json!(false);
    d.ok(current, health);
    let quota = d.request("provider.refresh_quota");
    d.ok(
        quota,
        json!({"instance_id":"account","state":{"state":"available"},"snapshot":{"buckets":[]}}),
    );
    d.wait("provider-edit-prompt-unsupported");
    d.contains("provider-edit-prompt", "My instructions");
    d.click("provider-edit-save-btn");
    let save = d.request("provider.update_instance");
    assert_eq!(save.params.unwrap()["expected_revision"], 2);
}
