//! Exercises recovery through independent socket sessions and a controlled UI clock.
use super::*;

enum Session {
    Live {
        high: i64,
        catalog: Value,
        streams: Vec<Value>,
    },
    Eof,
    Incompatible,
}
fn live(high: i64, state: &str) -> Session {
    let mut catalog = live_snapshot();
    catalog["threads"][0]["status"] = if state == "running" {
        json!({"state":state,"turn_id":"t"})
    } else {
        json!({"state":state})
    };
    Session::Live {
        high,
        catalog,
        streams: vec![],
    }
}

struct Peer {
    drop_socket: mpsc::UnboundedSender<()>,
    accepts: Arc<AtomicUsize>,
    window: AnyWindowHandle,
}

const DELAY: Duration = Duration::from_millis(100);

fn open(cx: &mut TestAppContext, sessions: Vec<Session>) -> (Desktop, Peer) {
    let socket = TempSocket::new("recovery");
    let (tx, requests) = std_mpsc::channel();
    let (frames, mut rx) = mpsc::unbounded_channel::<RpcFrame>();
    let replies = frames.clone();
    let (drop_socket, mut close) = mpsc::unbounded_channel();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = accepts.clone();
    let server = MockServerHandle::spawn(socket.path().to_owned(), move |listener| async move {
        for session in sessions {
            let (mut stream, _) = listener.accept().await.unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            let (rh, mut wh) = stream.split();
            let mut reader = BoundedLineReader::new(BufReader::new(rh), MAX_FRAME_BYTES);
            let req = read_request(&mut reader).await.unwrap();
            assert_eq!(req.method, METHOD_SYSTEM_HELLO);
            let Session::Live {
                high,
                catalog,
                streams,
            } = session
            else {
                if matches!(session, Session::Incompatible) {
                    let mut error = RpcErrorObject::new(
                        RPC_CODE_INVALID_PARAMS,
                        "unsupported protocol_version 1",
                    );
                    error.data = Some(RpcErrorData::Raw(
                        json!({"expected_protocol_version":99,"actual_protocol_version":1}),
                    ));
                    write_response(&mut wh, RpcResponse::err(Some(req.id), error)).await;
                }
                continue;
            };
            let mut hello = sample_hello();
            hello.latest_event_seq = EventSeq::new(high);
            write_response(&mut wh, RpcResponse::ok(req.id, json!(hello))).await;
            for _ in 0..2 {
                let req = read_request(&mut reader).await.unwrap();
                if req.method == METHOD_SYSTEM_STATUS {
                    write_response(
                        &mut wh,
                        RpcResponse::ok(req.id, json!(sample_status(0, FocusCounts::default()))),
                    )
                    .await;
                } else {
                    assert_eq!(req.method, harn_protocol::METHOD_SYSTEM_SUBSCRIBE_EVENTS);
                    assert_eq!(req.params.unwrap()["after_seq"], high);
                    write_response(
                        &mut wh,
                        RpcResponse::ok(req.id, json!({"latest_event_seq":high})),
                    )
                    .await;
                }
            }
            push(&mut wh, "catalog.snapshot", catalog).await;
            for snapshot in streams {
                push(&mut wh, "thread.stream_snapshot", snapshot).await;
            }
            push(&mut wh, "projection.snapshot_end", json!({})).await;
            tokio::select! {
                _ = close.recv() => {},
                () = async {
                    while let Some(req) = read_request(&mut reader).await {
                        if req.method!="annotation.list" && req.params.as_ref().is_none_or(|params| params["detail"] != "full") && let Some(response) = discovery_response(&req) {
                            replies.send(RpcFrame::Response(response)).unwrap();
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
        }
    });
    let cfg = ClientConfig::resolve(Some(socket.path()), ClientKind::Desktop).unwrap();
    let (view, mut cx, window) = open_daemon_workbench(DaemonBootstrap::ConnectOnly(cfg), cx);
    cx.update(|_, cx| view.update(cx, |v, _| v.daemon.set_retry_delay(DELAY)));
    let mut d = Desktop {
        view,
        cx,
        requests,
        frames,
        _server: server,
        _socket: socket,
    };
    d.wait("tab-Build");
    (
        d,
        Peer {
            drop_socket,
            accepts,
            window,
        },
    )
}

fn offline(d: &mut Desktop, peer: &Peer) {
    peer.drop_socket.send(()).unwrap();
    d.contains("live-connection", "Connection lost · Reconnecting (1/5)");
    assert!(!d.has("live-activity"));
    d.contains("sidebar-daemon-status", "Reconnecting (1/5)");
    d.cx.run_until_parked();
}
fn tick(cx: &mut TestAppContext, d: &mut Desktop) {
    cx.executor().advance_clock(DELAY);
    d.cx.run_until_parked();
}
fn synced(d: &mut Desktop) {
    wait_until(&mut d.cx, WAIT_TIMEOUT, "committed snapshot", |cx| {
        cx.update(|_, cx| d.view.read(cx).daemon_state().synced)
    });
}
fn delta(d: &Desktop, s: &str) {
    d.push("thread.stream_delta",json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","created_at_ms":42,"delta":{"kind":"assistant_message","item_id":"m","delta":s}}));
}
fn after(d: &mut Desktop, seq: i64) -> RpcRequest {
    let req = d.request("thread.events");
    assert_eq!(
        req.params.as_ref().unwrap()["cursor"],
        json!({"kind":"after","seq":seq})
    );
    req
}
fn usage(seq: i64) -> Value {
    milestone(
        seq,
        "usage_reported",
        json!({"usage":{"scope":"incremental"},"delta_input_tokens":3,"delta_output_tokens":4}),
    )
}
fn initial(d: &mut Desktop, events: Vec<Value>) {
    let req = d.request("thread.events");
    assert_eq!(
        req.params.as_ref().unwrap()["cursor"],
        json!({"kind":"latest"})
    );
    d.ok(req, json!({"events":events,"has_more":false}));
}

#[gpui_kit::test]
fn resumed_stream_replaces_live_prefix_and_reuses_the_materialized_view(cx: &mut TestAppContext) {
    let mut replacement = live(42, "running");
    let Session::Live { streams, .. } = &mut replacement else {
        unreachable!()
    };
    streams.push(json!({"thread_id":"Build","workspace_id":"main","turn_id":"t","updated_at_ms":41,"items":[{"kind":"assistant_message","item_id":"m","started_at_ms":40,"text":"ab"}]}));
    let (mut d, peer) = open(cx, vec![live(40, "running"), replacement]);
    let mut events = (1..40).map(reading::prompt).collect::<Vec<_>>();
    events.push(milestone(40, "user_message", json!({"text":"start"})));
    initial(&mut d, events);
    delta(&d, "a");
    let view = d.assistant("a");
    let list = reading::list(&mut d);
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(5, cx)));
    draw_frame(&mut d.cx);
    let anchor = d.cx.update(|_, cx| list.read(cx).logical_scroll_top());
    assert_eq!(anchor.item_ix, 5);
    offline(&mut d, &peer);
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top(), anchor));
    tick(cx, &mut d);
    let req = after(&mut d, 40);
    assert_eq!(view, d.assistant("ab"));
    d.ok(req, json!({"events":[usage(42)],"has_more":false}));
    delta(&d, "c");
    assert_eq!(view, d.assistant("abc"));
    d.cx.update(|_, cx| assert_eq!(list.read(cx).logical_scroll_top(), anchor));
    assert!(!d.has("live-recovery"));
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn completion_while_offline_waits_for_final_page_and_visible_outcome(cx: &mut TestAppContext) {
    let (mut d, peer) = open(cx, vec![live(2, "running"), live(6, "ready")]);
    initial(
        &mut d,
        vec![
            milestone(1, "user_message", json!({"text":"prompt"})),
            milestone(
                2,
                "tool_call",
                json!({"tool_call_id":"x","kind":"command_execution","input":{"kind":"command","command":"pwd"}}),
            ),
        ],
    );
    delta(&d, "partial");
    let view = d.assistant("partial");
    offline(&mut d, &peer);
    tick(cx, &mut d);
    let req = after(&mut d, 2);
    d.ok(req,json!({"events":[milestone(3,"tool_result",json!({"tool_call_id":"x","kind":"command_execution","status":"completed","output":"done"})),milestone(4,"assistant_message",json!({"item_id":"m","text":"final"})),milestone(5,"turn_completed",json!({"turn_id":"t"}))],"has_more":true}));
    let last = after(&mut d, 5);
    d.wait("copy-turn-1");
    assert_eq!(view, d.assistant("final"));
    assert!(!d.has("live-activity"));
    d.cx.update(|w, cx| w.simulate_next_frame(cx));
    assert!(d.requests.try_recv().is_err());
    d.cx.simulate_visibility_change(gpui_kit::WindowVisibility::Hidden);
    d.ok(last, json!({"events":[usage(6)],"has_more":false}));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "verified history", |cx| {
        cx.update(|_, cx| {
            !d.view
                .read(cx)
                .daemon_state()
                .is_recovering(&"Build".parse().unwrap())
        })
    });
    d.cx.update(|w, cx| w.simulate_next_frame(cx));
    assert!(d.requests.try_recv().is_err());
    d.cx.simulate_visibility_change(gpui_kit::WindowVisibility::Visible);
    draw_frame(&mut d.cx);
    d.cx.update(|w, cx| w.simulate_next_frame(cx));
    let receipt = d.request("thread.mark_read");
    assert_eq!(
        receipt.params.as_ref().unwrap()["mode"],
        json!({"kind":"visible_completion","completed_seq":5})
    );
    d.ok(receipt, json!({"outcome":"marked_read"}));
    d.click("view-work");
    d.contains("tool-x", "Completed");
}

#[gpui_kit::test]
fn external_mark_read_converges_without_a_page_or_receipt_and_keeps_disclosures(
    cx: &mut TestAppContext,
) {
    let (mut d, peer) = open(cx, vec![live(44, "ready"), live(44, "idle")]);
    let mut events = (1..41).map(reading::prompt).collect::<Vec<_>>();
    events.extend([milestone(41,"user_message",json!({"text":"prompt"})),milestone(42,"tool_result",json!({"tool_call_id":"x","kind":"command_execution","status":"completed","output":"example"})),milestone(44,"turn_completed",json!({"turn_id":"t"}))]);
    initial(&mut d, events);
    d.wait("view-work");
    d.click("view-work");
    d.click("tool-x");
    d.wait("output-x");
    let list = reading::list(&mut d);
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(7, cx)));
    draw_frame(&mut d.cx);
    let anchor = d.cx.update(|_, cx| list.read(cx).logical_scroll_top());
    assert_eq!(anchor.item_ix, 7);
    offline(&mut d, &peer);
    tick(cx, &mut d);
    synced(&mut d);
    d.cx.update(|w, cx| {
        let m = d.view.read(cx).daemon_state();
        let catalog = m.catalog.as_ref().unwrap();
        assert_eq!(catalog.focus_counts().ready, 1);
        assert_eq!(
            catalog.thread(&"Build".parse().unwrap()).unwrap().status,
            harn_protocol::ThreadStatus::Idle
        );
        assert_eq!(list.read(cx).logical_scroll_top(), anchor);
        list.update(cx, |s, cx| s.scroll_to_item(40, cx));
        w.simulate_next_frame(cx);
    });
    d.wait("output-x");
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn five_failed_handshakes_exhaust_the_budget_until_manual_reconnect(cx: &mut TestAppContext) {
    let mut sessions = vec![live(1, "idle")];
    sessions.extend((0..5).map(|_| Session::Eof));
    sessions.push(live(1, "idle"));
    let (mut d, peer) = open(cx, sessions);
    initial(&mut d, vec![]);
    d.wait("live-empty-thread");
    offline(&mut d, &peer);
    for attempt in 2..=5 {
        tick(cx, &mut d);
        d.contains("live-connection", &format!("Reconnecting ({attempt}/5)"));
    }
    tick(cx, &mut d);
    d.contains("live-connection", "Connection lost · Offline");
    assert!(!d.has("live-disconnect"));
    cx.executor().advance_clock(Duration::from_secs(60));
    d.cx.run_until_parked();
    assert_eq!(peer.accepts.load(Ordering::SeqCst), 6);
    d.click("live-reconnect");
    synced(&mut d);
    assert_eq!(peer.accepts.load(Ordering::SeqCst), 7);
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn stopped_listener_stops_retries_and_keeps_manual_reconnect(cx: &mut TestAppContext) {
    let (mut d, peer) = open(cx, vec![live(1, "idle")]);
    initial(&mut d, vec![]);
    d.wait("live-empty-thread");
    offline(&mut d, &peer);
    tick(cx, &mut d);
    d.contains("live-connection", "Daemon unavailable");
    assert!(d.has("live-reconnect") && !d.has("live-disconnect"));
    assert!(d.cx.update(|_, cx| d.view.read(cx).daemon_state().retry_label().is_none()));
}

#[gpui_kit::test]
fn incompatible_replacement_stops_retries_and_preserves_diagnostics(cx: &mut TestAppContext) {
    let (mut d, peer) = open(
        cx,
        vec![live(1, "idle"), Session::Incompatible, live(2, "idle")],
    );
    initial(&mut d, vec![]);
    d.wait("live-empty-thread");
    offline(&mut d, &peer);
    tick(cx, &mut d);
    d.contains("live-connection", "Protocol incompatible");
    d.contains("sidebar-daemon-status", "Protocol version mismatch");
    tick(cx, &mut d);
    assert_eq!(peer.accepts.load(Ordering::SeqCst), 2);
    assert!(d.has("live-reconnect") && !d.has("live-disconnect"));
}

#[gpui_kit::test]
fn manual_disconnect_and_immediate_reconnect_cancel_pending_timers(cx: &mut TestAppContext) {
    let (mut d, peer) = open(cx, vec![live(1, "idle"), live(1, "idle"), live(1, "idle")]);
    initial(&mut d, vec![]);
    d.wait("live-empty-thread");
    offline(&mut d, &peer);
    d.click("live-disconnect");
    d.contains("live-connection", "Disconnected");
    d.wait("live-reconnect");
    tick(cx, &mut d);
    assert_eq!(peer.accepts.load(Ordering::SeqCst), 1);
    d.click("live-reconnect");
    synced(&mut d);
    offline(&mut d, &peer);
    d.click("live-reconnect");
    synced(&mut d);
    tick(cx, &mut d);
    assert_eq!(peer.accepts.load(Ordering::SeqCst), 3);
    assert!(!d.has("live-connection"));
}

#[gpui_kit::test]
fn closing_while_waiting_for_backoff_stops_the_bridge_without_advancing_clock(
    cx: &mut TestAppContext,
) {
    let (mut d, peer) = open(cx, vec![live(1, "idle"), live(1, "idle")]);
    initial(&mut d, vec![]);
    d.wait("live-empty-thread");
    offline(&mut d, &peer);
    let stopped =
        d.cx.update(|_, cx| d.view.read(cx).daemon_stopped_watcher().unwrap());
    peer.window.update(cx, |_, w, _| w.remove_window()).unwrap();
    let start = Instant::now();
    while !*stopped.borrow() {
        cx.run_until_parked();
        assert!(start.elapsed() < Duration::from_secs(1));
        thread::yield_now();
    }
    cx.executor().advance_clock(DELAY);
    cx.run_until_parked();
    assert_eq!(peer.accepts.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn deleted_thread_is_pruned_and_remaining_loaded_threads_recover_in_bounded_waves(
    cx: &mut TestAppContext,
) {
    let mut initial_session = live(2, "idle");
    let mut replacement = live(5, "idle");
    for session in [&mut initial_session, &mut replacement] {
        let Session::Live { catalog, .. } = session else {
            unreachable!()
        };
        let threads = catalog["threads"].as_array_mut().unwrap();
        for name in ["Alpha", "Beta", "Gamma", "Delta", "Unvisited"] {
            let mut t = threads[0].clone();
            t["id"] = json!(name);
            t["title"] = json!(name);
            t["updated_at_ms"] = json!(0);
            threads.push(t);
        }
    }
    let Session::Live { catalog, .. } = &mut replacement else {
        unreachable!()
    };
    catalog["threads"].as_array_mut().unwrap().remove(1);
    let (mut d, peer) = open(cx, vec![initial_session, replacement]);
    for name in ["Build", "Review", "Alpha", "Beta", "Gamma", "Delta"] {
        if name != "Build" {
            d.cx.update(|_, cx| {
                d.view.update(cx, |v, cx| {
                    v.daemon.select_thread(&name.parse().unwrap(), cx);
                    cx.notify();
                })
            });
        }
        let req = d.request("thread.events");
        assert_eq!(req.params.as_ref().unwrap()["thread_id"], name);
        d.ok(req, json!({"events":[],"has_more":false}));
        d.wait("live-empty-thread");
    }
    let review = "Review".parse().unwrap();
    d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            assert!(v.daemon.receipts().begin(&review, EventSeq::new(2)));
            assert!(v.reader_mut().unwrap().has_reading(&review));
        })
    });
    offline(&mut d, &peer);
    tick(cx, &mut d);
    let mut served = std::collections::HashSet::new();
    let mut take = |d: &mut Desktop| {
        let req = after(d, 2);
        assert!(
            served.insert(
                req.params.as_ref().unwrap()["thread_id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            )
        );
        req
    };
    let active = take(&mut d);
    assert_eq!(active.params.as_ref().unwrap()["thread_id"], "Delta");
    let first = take(&mut d);
    let second = take(&mut d);
    d.cx.update(|_, cx| {
        d.view.update(cx, |v, _| {
            assert!(v.daemon_state().timeline.get(&review).is_none());
            assert!(v.daemon.receipts().begin(&review, EventSeq::new(2)));
            assert!(!v.reader_mut().unwrap().has_reading(&review));
            assert_eq!(
                v.daemon_state()
                    .navigation
                    .active_thread()
                    .unwrap()
                    .as_str(),
                "Delta"
            );
        })
    });
    assert!(d.requests.try_recv().is_err());
    let empty = json!({"events":[],"has_more":false});
    d.ok(first, empty.clone());
    let third = take(&mut d);
    d.ok(second, empty.clone());
    let fourth = take(&mut d);
    for req in [third, fourth, active] {
        d.ok(req, empty.clone());
    }
    assert_eq!(served.len(), 5);
    assert!(!served.contains("Review") && !served.contains("Unvisited"));
    wait_until(&mut d.cx, WAIT_TIMEOUT, "background recovery", |cx| {
        cx.update(|_, cx| {
            let state = d.view.read(cx).daemon_state();
            served
                .iter()
                .all(|id| !state.is_recovering(&id.parse().unwrap()))
        })
    });
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn replay_before_lag_snapshot_supplies_the_watermark_and_retired_pages_cannot_commit(
    cx: &mut TestAppContext,
) {
    let (mut d, peer) = open(cx, vec![live(1, "idle")]);
    initial(
        &mut d,
        vec![milestone(1, "user_message", json!({"text":"start"}))],
    );
    d.wait("live-turn-t");
    let resync = |d: &Desktop, seq| {
        d.push("event.appended", usage(seq));
        let Session::Live { catalog, .. } = live(1, "idle") else {
            unreachable!()
        };
        d.push("catalog.snapshot", catalog);
        d.push("projection.snapshot_end", json!({}));
    };
    resync(&d, 3);
    let stale = after(&mut d, 1);
    resync(&d, 5);
    let first = after(&mut d, 1);
    d.ok(stale,json!({"events":[milestone(2,"assistant_message",json!({"item_id":"m","text":"retired"}))],"has_more":false}));
    d.ok(first,json!({"events":[milestone(2,"assistant_message",json!({"item_id":"m","text":"verified"})),usage(3)],"has_more":true}));
    let next = after(&mut d, 3);
    d.ok(next, json!({"events":[usage(5)],"has_more":false}));
    d.assistant("verified");
    wait_until(&mut d.cx, WAIT_TIMEOUT, "lag catch-up", |cx| {
        cx.update(|_, cx| {
            let m = d.view.read(cx).daemon_state();
            !m.is_recovering(&"Build".parse().unwrap())
                && m.history_error(&"Build".parse().unwrap()).is_none()
        })
    });
    assert_eq!(peer.accepts.load(Ordering::SeqCst), 1);
    assert!(d.requests.try_recv().is_err());
}

fn interrupted_send(
    cx: &mut TestAppContext,
    active: &str,
    typing: &str,
) -> (Desktop, RpcRequest, Peer) {
    let (mut d, peer) = open(cx, vec![live(1, "idle"), live(2, active)]);
    initial(&mut d, vec![reading::prompt(1)]);
    d.wait("live-turn-turn1");
    d.ready_editor();
    d.input("submitted");
    d.key("enter");
    let send = d.request("thread.send_message");
    d.wait("pending-prompt");
    offline(&mut d, &peer);
    if !typing.is_empty() {
        d.input(typing);
        d.key("enter");
        assert_eq!(d.text(), typing);
    }
    tick(cx, &mut d);
    let page = after(&mut d, 1);
    assert!(d.requests.try_recv().is_err());
    let mut other = milestone(
        2,
        "user_message",
        json!({"text":"submitted","client_request_id":"another-client"}),
    );
    other["turn_id"] = json!("other");
    d.ok(page, json!({"events":[other],"has_more":false}));
    let reconcile = d.request("thread.reconcile_request");
    assert_eq!(
        reconcile.params.as_ref().unwrap(),
        &json!({"client_request_id":send.params.unwrap()["client_request_id"],"target":{"kind":"send_message","thread_id":"Build"}})
    );
    assert!(d.has("pending-prompt"));
    (d, reconcile, peer)
}

#[gpui_kit::test]
fn interrupted_send_restores_only_after_a_negative_receipt(cx: &mut TestAppContext) {
    let (mut d, check, _peer) = interrupted_send(cx, "idle", "");
    d.ok(check, json!({"state":"not_committed"}));
    d.gone("pending-prompt");
    assert_eq!(d.text(), "submitted");
    assert!(!d.has("restore-unsent"));
}

#[gpui_kit::test]
fn interrupted_send_keeps_offline_edits_separate(cx: &mut TestAppContext) {
    let (mut d, check, _peer) = interrupted_send(cx, "idle", "new input");
    d.ok(check, json!({"state":"not_committed"}));
    d.wait("restore-unsent");
    assert_eq!(d.text(), "new input");
    d.click("restore-unsent");
    assert_eq!(d.text(), "submitted");
    d.click("restore-unsent");
    assert_eq!(d.text(), "new input");
}

#[gpui_kit::test]
fn interrupted_send_waits_through_launch_and_rechecks_on_terminal_status(cx: &mut TestAppContext) {
    let (mut d, check, _peer) = interrupted_send(cx, "running", "");
    let expected = check.params.clone();
    d.ok(check, json!({"state":"launching","turn_id":"t"}));
    d.wait("composer-stop");
    d.idle("Build");
    let again = d.request("thread.reconcile_request");
    assert_eq!(again.params, expected);
    assert!(d.has("pending-prompt"));
    d.ok(
        again,
        json!({"state":"persisted","turn_id":"t","event_seq":3}),
    );
    let page = after(&mut d, 2);
    d.ok(page,json!({"events":[milestone(3,"user_message",json!({"text":"submitted","client_request_id":expected.unwrap()["client_request_id"]}))],"has_more":false}));
    d.wait("live-turn-t");
    d.gone("pending-prompt");
    assert_eq!(d.text(), "");
    assert!(!d.has("restore-unsent"));
}

#[gpui_kit::test]
fn interrupted_send_accepts_authoritative_event_during_launch(cx: &mut TestAppContext) {
    let (mut d, check, _peer) = interrupted_send(cx, "running", "");
    let id = check.params.as_ref().unwrap()["client_request_id"].clone();
    d.ok(check, json!({"state":"launching","turn_id":"t"}));
    d.push(
        "event.appended",
        milestone(
            3,
            "user_message",
            json!({"text":"submitted","client_request_id":id}),
        ),
    );
    d.gone("pending-prompt");
    d.wait("live-turn-t");
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn interrupted_create_selects_original_thread_without_sending(cx: &mut TestAppContext) {
    recover_creation(cx, CatalogOrder::Snapshot);
}

#[gpui_kit::test]
fn interrupted_create_follows_a_late_catalog_push_without_sending(cx: &mut TestAppContext) {
    recover_creation(cx, CatalogOrder::AfterReceipt);
}

enum CatalogOrder {
    Snapshot,
    AfterReceipt,
}

fn recover_creation(cx: &mut TestAppContext, order: CatalogOrder) {
    let mut next = live(1, "idle");
    let Session::Live { catalog, .. } = &mut next else {
        unreachable!()
    };
    let mut thread = live_snapshot()["threads"][0].clone();
    thread["id"] = json!("recovered");
    thread["title"] = json!("Recovered");
    if matches!(order, CatalogOrder::Snapshot) {
        catalog["threads"]
            .as_array_mut()
            .unwrap()
            .push(thread.clone());
    }
    let (mut d, peer) = open(cx, vec![live(1, "idle"), next]);
    initial(&mut d, vec![]);
    d.ready_editor();
    d.primary("n");
    d.input("first draft");
    d.key("enter");
    let create = d.request("thread.create");
    offline(&mut d, &peer);
    tick(cx, &mut d);
    let check = d.request("thread.reconcile_request");
    assert_eq!(
        check.params.as_ref().unwrap(),
        &json!({"client_request_id":create.params.unwrap()["client_request_id"],"target":{"kind":"create","workspace_id":"main"}})
    );
    d.ok(check, json!({"state":"created","thread_id":"recovered"}));
    if matches!(order, CatalogOrder::AfterReceipt) {
        d.contains("composer-notice", "Waiting for catalog");
        d.change(json!({"kind":"thread_upserted", "thread":thread}));
    }
    d.active_thread("Recovered");
    initial(&mut d, vec![]);
    d.wait("live-empty-thread");
    assert_eq!(d.text(), "first draft");
    assert!(d.requests.try_recv().is_err());
    d.click("composer-send-circle");
    let send = d.request("thread.send_message");
    assert_eq!(send.params.unwrap()["thread_id"], "recovered");
}

fn interrupted_enqueue(cx: &mut TestAppContext, receipt: Value) -> (Desktop, Peer) {
    let (mut d, peer) = open(cx, vec![live(1, "running"), live(2, "idle")]);
    initial(&mut d, vec![reading::prompt(1)]);
    d.wait("composer-queue");
    d.primary("l");
    d.input("next task");
    d.click("composer-queue");
    let req = d.request("thread.queue");
    let params = req.params.unwrap();
    let request_id = &params["action"]["client_request_id"];
    assert!(request_id.is_string());
    d.wait("enqueuing");
    offline(&mut d, &peer);
    tick(cx, &mut d);
    let page = after(&mut d, 1);
    assert!(d.requests.try_recv().is_err());
    d.ok(page, json!({"events":[usage(2)],"has_more":false}));
    let check = d.request("thread.reconcile_request");
    assert_eq!(
        check.params.as_ref().unwrap(),
        &json!({"client_request_id":request_id,"target":{"kind":"enqueue","thread_id":"Build","turn_id":"t"}})
    );
    d.ok(check, receipt);
    d.gone("enqueuing");
    (d, peer)
}

#[gpui_kit::test]
fn committed_enqueue_reconciles_after_automatic_dequeue_without_replay(cx: &mut TestAppContext) {
    let (mut d, _peer) = interrupted_enqueue(cx, json!({"state":"enqueued","revision":1}));
    let get = d.request("thread.queue");
    assert_eq!(get.params.as_ref().unwrap()["action"]["kind"], "get");
    d.ok(get, json!({"revision":2,"items":[],"paused":false}));
    d.wait("composer-send-circle");
    assert_eq!(d.text(), "");
    assert!(!d.has("queue-toggle") && d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn fenced_enqueue_restores_the_original_draft(cx: &mut TestAppContext) {
    let (mut d, _peer) = interrupted_enqueue(cx, json!({"state":"not_committed"}));
    assert_eq!(d.text(), "next task");
    assert!(d.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn connection_loss_drops_private_field_and_disables_queue_writes(cx: &mut TestAppContext) {
    let session = || {
        let mut next = live(1, "idle");
        let Session::Live { catalog, .. } = &mut next else {
            unreachable!()
        };
        catalog["threads"][0]["status"] =
            json!({"state":"needs_decision","turn_id":"t","approval_id":"q"});
        next
    };
    let (mut d, peer) = open(cx, vec![session(), session()]);
    initial(
        &mut d,
        vec![milestone(
            1,
            "question_asked",
            json!({"approval_id":"q","is_blocking":true,"questions":[{"id":"secret","question":"Private","allow_other":false,"allow_multiple":false,"is_secret":true}]}),
        )],
    );
    d.wait("answer-0");
    d.click("answer-0");
    d.input("temporary");
    let old =
        d.cx.update(|w, cx| w.focused_input(cx).unwrap().as_input().unwrap().downgrade());
    d.queue(4, json!([{"text":"first"}]));
    d.wait("queue-pause");
    offline(&mut d, &peer);
    d.gone("question-dock");
    draw_frame(&mut d.cx);
    assert!(old.upgrade().is_none());
    d.click("queue-pause");
    d.click("queue-edit-0");
    assert!(!d.has("queue-save") && d.requests.try_recv().is_err());
    tick(cx, &mut d);
    synced(&mut d);
    d.wait("answer-0");
    d.click("answer-0");
    d.cx.update(|w, cx| assert!(w.focused_input(cx).unwrap().value(cx).is_empty()));
}

#[gpui_kit::test]
fn worker_controls_are_read_only_offline_and_until_a_replacement_snapshot_commits(
    cx: &mut TestAppContext,
) {
    let (mut d, peer) = open(cx, vec![live(1, "idle"), live(1, "idle")]);
    let b = workers::batch("a", "auto", vec![json!({"state":"running"})]);
    d.workers(&b);
    initial(&mut d, vec![workers::dispatch(1, &b)]);
    d.wait("worker-cancel-a0");
    offline(&mut d, &peer);
    d.click("worker-cancel-a0");
    d.click("batch-a-stop");
    assert!(d.requests.try_recv().is_err());
    tick(cx, &mut d);
    synced(&mut d);
    let stale = d.request("worker.status");
    d.push("catalog.snapshot", live_snapshot());
    d.workers(&b);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "snapshot staging", |cx| {
        cx.update(|_, cx| !d.view.read(cx).daemon_state().synced)
    });
    assert!(!d.has("worker-cancel-a0"));
    d.ok(stale, json!({"batches":[b]}));
    d.push("projection.snapshot_end", json!({}));
    synced(&mut d);
    d.wait("worker-cancel-a0");
    d.click("worker-cancel-a0");
    let req = d.request("worker.cancel");
    assert_eq!(req.params.unwrap()["run_id"], "a0");
}

#[gpui_kit::test]
fn offline_inspector_without_a_snapshot_does_not_claim_a_clean_tree(cx: &mut TestAppContext) {
    let (mut d, peer) = open(cx, vec![live(42, "ready")]);
    initial(&mut d, review::edits());
    d.wait("edit-file-2");
    offline(&mut d, &peer);
    d.primary("shift-d");
    d.wait("diff-empty");
    d.cx.update(|w, _| {
        assert_eq!(
            w.find("diff-empty").label(),
            Some("Diff is unavailable offline.")
        );
    });
    d.contains(
        "diff-disconnected-banner",
        "Offline · reconnect to inspect workspace changes.",
    );
    d.check_empty_viewer();
}

#[gpui_kit::test]
fn offline_workspace_navigation_restores_only_the_selected_cached_diff(cx: &mut TestAppContext) {
    let (mut d, peer) = open(cx, vec![live(42, "ready")]);
    initial(&mut d, review::edits());
    d.wait("edit-file-2");
    d.primary("shift-d");
    d.full("working_tree", 7);
    d.empty_notes("live");
    offline(&mut d, &peer);
    d.click("ws-row-child");
    d.contains("diff-empty", "Diff is unavailable offline.");
    d.check_empty_viewer();
    d.click("ws-row-main");
    d.wait("diff-inspector-viewport");
    d.contains(
        "diff-disconnected-banner",
        "Offline · showing cached diff read-only until reconnected.",
    );
    d.cx.update(|_, cx| assert_eq!(d.view.read(cx).diff_document().total_stats(), (7, 1)));
    d.check_highlight(None);
}

#[gpui_kit::test]
fn reconnect_restores_the_inspector_from_a_fresh_full_snapshot(cx: &mut TestAppContext) {
    let (mut d, peer) = open(cx, vec![live(42, "ready"), live(42, "ready")]);
    initial(&mut d, review::edits());
    d.wait("edit-file-2");
    d.click("edit-file-2");
    d.click("edit-line-2-0-0-1");
    d.full("working_tree", 2);
    d.contains("diff-target-banner", "Target located");
    offline(&mut d, &peer);
    d.contains("diff-target-banner", "Offline");
    d.check_highlight(None);
    tick(cx, &mut d);
    synced(&mut d);
    d.wait("diff-loading");
    d.check_empty_viewer();
    d.full("working_tree", 8);
    d.contains("diff-target-banner", "Target located");
    d.check_highlight(Some(crate::review::DiffAnchorSide::New));
    d.wire_barrier();
}

fn return_during_replacement(cx: &mut TestAppContext) -> (Desktop, Peer, RpcRequest) {
    let (mut d, peer) = open(cx, vec![live(60, "idle"), live(40, "idle")]);
    initial(&mut d, (1..=40).map(reading::prompt).collect());
    let list = reading::list(&mut d);
    wait_until(&mut d.cx, WAIT_TIMEOUT, "initial rows", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 40)
    });
    d.cx.update(|_, cx| list.update(cx, |s, cx| s.scroll_to_item(5, cx)));
    draw_frame(&mut d.cx);
    d.primary("j");
    d.active_thread("Review");
    initial(&mut d, vec![]);
    d.wait("live-empty-thread");
    offline(&mut d, &peer);
    tick(cx, &mut d);
    let selected = d.request("thread.events");
    let origin = d.request("thread.events");
    assert_eq!(origin.params.as_ref().unwrap()["thread_id"], "Build");
    d.ok(selected, json!({"events":[],"has_more":false}));
    d.primary("[");
    d.active_thread("Build");
    d.ok(
        origin,
        json!({"events":(21..=40).map(reading::prompt).collect::<Vec<_>>(),"has_more":true}),
    );
    let earlier = d.request("thread.events");
    assert_eq!(
        earlier.params.as_ref().unwrap()["cursor"],
        json!({"kind":"before","seq":21})
    );
    (d, peer, earlier)
}

#[gpui_kit::test]
fn return_waits_for_the_original_turn_after_history_replacement(cx: &mut TestAppContext) {
    let (mut d, _peer, earlier) = return_during_replacement(cx);
    let list = reading::list(&mut d);
    d.ok(
        earlier,
        json!({"events":(1..=20).map(reading::prompt).collect::<Vec<_>>(),"has_more":false}),
    );
    wait_until(&mut d.cx, WAIT_TIMEOUT, "restored reading row", |cx| {
        cx.update(|_, cx| list.read(cx).logical_scroll_top().item_ix == 5)
    });
}

#[gpui_kit::test]
fn manual_scroll_supersedes_a_return_waiting_for_earlier_history(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, ScrollEvent, point};
    let (mut d, _peer, earlier) = return_during_replacement(cx);
    let list = reading::list(&mut d);
    draw_frame(&mut d.cx);
    d.cx.simulate_event(ScrollEvent {
        position: point(px(560.), px(420.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(320.))),
        ..Default::default()
    });
    draw_frame(&mut d.cx);
    let before = d.cx.update(|_, cx| {
        assert!(list.read(cx).is_scrolled_up());
        list.read(cx).logical_scroll_top()
    });
    d.ok(
        earlier,
        json!({"events":(1..=20).map(reading::prompt).collect::<Vec<_>>(),"has_more":false}),
    );
    wait_until(&mut d.cx, WAIT_TIMEOUT, "prepended history", |cx| {
        cx.update(|_, cx| list.read(cx).item_count() == 40)
    });
    d.cx.update(|_, cx| {
        assert_eq!(
            list.read(cx).logical_scroll_top().item_ix,
            before.item_ix + 20
        )
    });
}
