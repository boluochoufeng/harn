//! Live event subscription, replay, workspace filtering, and lagged projection resync tests.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_ledger::QuotaDisplayState;
use harn_protocol::{
    EventAppendedNotification, EventKind, EventSeq, FocusCounts, HomeIsolation, METHOD_PROJECT_ADD,
    METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH, METHOD_SYSTEM_STATUS,
    METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_EVENTS, METHOD_THREAD_MARK_READ,
    NOTIF_EVENT_APPENDED, NOTIF_FOCUS_COUNTS_CHANGED, NOTIF_QUOTA_UPDATED,
    NOTIF_THREAD_STATUS_CHANGED, ProbeFreshness, ProjectAddParams, ProjectAddResult,
    ProviderProbeHealthParams, SystemStatusResult, SystemSubscribeEventsParams,
    SystemSubscribeEventsResult, ThreadEventsParams, ThreadEventsResult, ThreadMarkReadParams,
    ThreadMarkReadResult, ThreadStatus, ThreadStatusChangedNotification, TurnId,
};
use tokio::time;

use super::scripted_driver::*;
use crate::common::{RpcClient, ShortTempDir};

#[tokio::test]
async fn runtime_rate_limit_without_snapshot_reaches_live_and_reconnecting_clients() {
    let temp = ShortTempDir::new("limit");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws_id, provider) = seed_project_ws_provider(
        &mut client,
        &temp.make_dir("repo"),
        HomeIsolation::HostDefault,
    )
    .await;
    let thread = create_thread(&mut client, &ws_id, &provider.id, None).await;
    let expected = QuotaDisplayState::RateLimited {
        earliest_reset_at_ms: Some(4_102_444_800_000),
    };
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    send_message(&mut client, &thread.id, "stream_rate_limit_err").await;
    let live = loop {
        let notif = sub.next_notification().await;
        if notif.method == NOTIF_QUOTA_UPDATED {
            let q: harn_protocol::ProviderQuota =
                serde_json::from_value(notif.params.unwrap()).unwrap();
            if q.state.is_rate_limited() {
                break q;
            }
        }
    };
    assert_eq!(live.instance_id, provider.id);
    assert_eq!(live.state, expected);
    assert_eq!(live.snapshot, None);
    assert_eq!(live.snapshot_at_ms, None);
    let listed: Vec<harn_protocol::ProviderInstance> = client
        .call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(listed[0], provider);

    let mut reconnect = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = reconnect
        .call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>)
        .await;
    let mut catalog_seen = false;
    loop {
        let notif = reconnect.next_notification().await;
        match notif.method.as_str() {
            harn_protocol::NOTIF_CATALOG_SNAPSHOT => {
                let catalog: harn_protocol::CatalogSnapshotNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                assert_eq!(catalog.provider_instances, listed);
                catalog_seen = true;
            }
            NOTIF_QUOTA_UPDATED => {
                assert_eq!(
                    serde_json::from_value::<harn_protocol::ProviderQuota>(notif.params.unwrap())
                        .unwrap(),
                    live
                );
                break;
            }
            _ => {}
        }
    }
    assert!(catalog_seen);
    drop((client, sub, reconnect));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn lagged_subscriber_resyncs_catalog_status_focus_and_quota_projections() {
    let temp = ShortTempDir::new("lag-resync");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut ctrl = RpcClient::connect(server.socket_path()).await;
    let mut sub = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut ctrl, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut ctrl, &ws_id, &prov.id, Some("Lag test")).await;
    let _: SystemSubscribeEventsResult = sub.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_CATALOG_SNAPSHOT
    );
    assert_eq!(
        sub.next_notification().await.method,
        NOTIF_THREAD_STATUS_CHANGED
    );
    assert_eq!(
        sub.next_notification().await.method,
        NOTIF_FOCUS_COUNTS_CHANGED
    );
    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_QUOTA_UPDATED
    );
    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END
    );

    // 1. Fill `sub`'s Unix socket send/recv buffer so its writer blocks while `sub` is idle.
    let _ = send_message(&mut ctrl, &thr.id, "lag_fill").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    // 2. Emit `quota.updated` (35%) while `sub` is blocked, then push >1024 events so that
    //    notification is evicted from the broadcast ring and can ONLY arrive via lag resync.
    fake_driver.set_probe_quota_percent(35);
    let _: harn_protocol::ProviderInstanceHealth = ctrl
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: prov.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    let _ = send_message(&mut ctrl, &thr.id, "lag_evict").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let _: ThreadMarkReadResult = ctrl
        .call(
            METHOD_THREAD_MARK_READ,
            Some(ThreadMarkReadParams {
                mode: harn_protocol::MarkReadMode::Explicit,
                thread_id: thr.id.clone(),
            }),
        )
        .await;

    // This delta is still in the ring but is superseded by the recovery snapshot.
    let added = create_thread(&mut ctrl, &ws_id, &prov.id, Some("During lag")).await;
    let mut saw_catalog = false;
    let mut saw_idle = false;
    let mut saw_zero_focus = false;
    let mut saw_quota_35 = false;
    let deadline = time::Instant::now() + Duration::from_secs(10);
    while !(saw_catalog && saw_idle && saw_zero_focus && saw_quota_35) {
        assert!(
            time::Instant::now() < deadline,
            "timed out waiting for lag projection resync (catalog={saw_catalog}, idle={saw_idle}, focus={saw_zero_focus}, quota={saw_quota_35})"
        );
        let notif = sub.next_notification().await;
        match notif.method.as_str() {
            harn_protocol::NOTIF_CATALOG_SNAPSHOT => {
                let catalog: harn_protocol::CatalogSnapshotNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                assert!(catalog.threads.contains(&added));
                saw_catalog = true;
            }
            harn_protocol::NOTIF_CATALOG_CHANGED => panic!("stale catalog delta during recovery"),
            NOTIF_THREAD_STATUS_CHANGED => {
                let st: ThreadStatusChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                if st.thread_id == thr.id && st.status == ThreadStatus::Idle {
                    saw_idle = true;
                }
            }
            NOTIF_FOCUS_COUNTS_CHANGED => {
                let fc: FocusCounts = serde_json::from_value(notif.params.unwrap()).unwrap();
                if fc == FocusCounts::default() {
                    saw_zero_focus = true;
                }
            }
            NOTIF_QUOTA_UPDATED => {
                let q: harn_protocol::ProviderQuota =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                let used = q
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.buckets.first())
                    .and_then(|b| b.primary.as_ref())
                    .map(|p| p.used_percent);
                if q.instance_id == prov.id && used == Some(35) {
                    saw_quota_35 = true;
                }
            }
            _ => {}
        }
    }

    assert_eq!(
        sub.next_notification().await.method,
        harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END
    );
    let fresh = create_thread(&mut ctrl, &ws_id, &prov.id, Some("After recovery")).await;
    let change = sub.next_notification().await;
    assert_eq!(change.method, harn_protocol::NOTIF_CATALOG_CHANGED);
    assert_eq!(change.params.unwrap()["thread"]["id"], fresh.id.as_str());

    drop(sub);
    drop(ctrl);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn initial_subscribe_reconnect_resyncs_offline_mark_read_without_new_events() {
    let temp = ShortTempDir::new("reconn-proj");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut ctrl = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut ctrl, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut ctrl, &ws_id, &prov.id, Some("Reconnect state")).await;

    let _ = send_message(&mut ctrl, &thr.id, "finish before disconnect").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let before_disconnect: ThreadEventsResult = ctrl
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thr.id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: Some(100),
            }),
        )
        .await;
    let last_seen_seq = before_disconnect.events.last().unwrap().seq;

    // While the subscriber is offline, another client marks the thread read (no canonical event!).
    let _: ThreadMarkReadResult = ctrl
        .call(
            METHOD_THREAD_MARK_READ,
            Some(ThreadMarkReadParams {
                mode: harn_protocol::MarkReadMode::Explicit,
                thread_id: thr.id.clone(),
            }),
        )
        .await;

    // Reconnecting with `after_seq = last_seen_seq` must still push Idle + zero FocusCounts.
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let sub_res: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: last_seen_seq,
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;
    assert_eq!(sub_res.latest_event_seq, last_seen_seq);

    let mut saw_idle = false;
    let mut saw_zero_focus = false;
    let deadline = time::Instant::now() + Duration::from_secs(5);
    while !(saw_idle && saw_zero_focus) {
        assert!(
            time::Instant::now() < deadline,
            "timed out waiting for reconnect projection snapshot"
        );
        let notif = sub.next_notification().await;
        match notif.method.as_str() {
            NOTIF_THREAD_STATUS_CHANGED => {
                let st: ThreadStatusChangedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                if st.thread_id == thr.id && st.status == ThreadStatus::Idle {
                    saw_idle = true;
                }
            }
            NOTIF_FOCUS_COUNTS_CHANGED => {
                let fc: FocusCounts = serde_json::from_value(notif.params.unwrap()).unwrap();
                if fc == FocusCounts::default() {
                    saw_zero_focus = true;
                }
            }
            NOTIF_EVENT_APPENDED => panic!("unexpected canonical event after latest seq"),
            _ => {}
        }
    }

    drop(sub);
    drop(ctrl);
    server.shutdown().await.unwrap();
}

async fn collect_ws_notifications(
    sub: &mut RpcClient,
    ws1_id: &harn_protocol::WorkspaceId,
    prov_id: &harn_protocol::ProviderInstanceId,
    after_seq: EventSeq,
    second_turn_id: &TurnId,
) -> Vec<EventSeq> {
    let mut seen_seqs = Vec::new();
    let mut seen_set = HashSet::new();
    let mut saw_snapshot_end = false;
    let mut saw_second_complete = false;
    let mut saw_status_ready = false;
    let mut saw_focus = false;
    let mut saw_quota = false;

    let deadline = time::Instant::now() + Duration::from_secs(5);
    while !(saw_snapshot_end && saw_second_complete && saw_status_ready && saw_focus && saw_quota) {
        assert!(
            time::Instant::now() < deadline,
            "timed out collecting push notifications"
        );
        let notif = sub.next_notification().await;
        let params = notif.params.expect("notification must have params");
        match notif.method.as_str() {
            NOTIF_EVENT_APPENDED => {
                let ev: EventAppendedNotification =
                    serde_json::from_value(params).expect("event.appended must deserialize");
                assert_eq!(&ev.workspace_id, ws1_id, "workspace filter violated");
                assert!(ev.seq > after_seq, "replayed event <= after_seq");
                assert!(seen_set.insert(ev.seq), "duplicate event seq {}", ev.seq);
                if let Some(&prev) = seen_seqs.last() {
                    assert!(ev.seq > prev, "non-monotonic seq: {} <= {}", ev.seq, prev);
                }
                seen_seqs.push(ev.seq);
                if ev.kind() == EventKind::TurnCompleted
                    && ev.turn_id.as_ref() == Some(second_turn_id)
                {
                    saw_second_complete = true;
                }
            }
            harn_protocol::NOTIF_THREAD_STREAM_DELTA => {
                let update: harn_protocol::ThreadStreamDeltaNotification =
                    serde_json::from_value(params).expect("thread.stream_delta must deserialize");
                assert_eq!(&update.workspace_id, ws1_id);
                assert_eq!(&update.turn_id, second_turn_id);
            }
            NOTIF_THREAD_STATUS_CHANGED => {
                let st: ThreadStatusChangedNotification =
                    serde_json::from_value(params).expect("thread.status_changed must deserialize");
                assert_eq!(&st.workspace_id, ws1_id);
                if st.status == ThreadStatus::Ready {
                    saw_status_ready = true;
                }
            }
            NOTIF_FOCUS_COUNTS_CHANGED => {
                let _fc: FocusCounts =
                    serde_json::from_value(params).expect("focus.counts_changed must deserialize");
                saw_focus = true;
            }
            NOTIF_QUOTA_UPDATED => {
                let q: harn_protocol::ProviderQuota =
                    serde_json::from_value(params).expect("quota.updated must deserialize");
                assert_eq!(&q.instance_id, prov_id);
                saw_quota = true;
            }
            harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END => {
                assert!(!saw_snapshot_end && saw_focus && saw_status_ready);
                saw_snapshot_end = true;
            }
            other => panic!("unexpected notification method {other}"),
        }
    }
    seen_seqs
}

#[tokio::test]
async fn subscribe_events_replays_after_seq_filters_workspace_and_streams_zero_dup() {
    let temp = ShortTempDir::new("sub");
    let repo_dir = temp.make_dir("repo");
    let ws2_dir = temp.make_dir("ws2");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut ctrl = RpcClient::connect(server.socket_path()).await;

    let (_, ws1_id, prov) =
        seed_project_ws_provider(&mut ctrl, &repo_dir, HomeIsolation::HostDefault).await;
    let ws2: ProjectAddResult = ctrl
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: ws2_dir.display().to_string(),
                name: Some("ws2".to_owned()),
                default_base_ref: None,
            }),
        )
        .await;
    let t1 = create_thread(&mut ctrl, &ws1_id, &prov.id, Some("t1")).await;
    let t2 = create_thread(&mut ctrl, &ws2.workspace.id, &prov.id, Some("t2")).await;

    // Run turn 1 on t1 and turn 1 on t2 before subscribing.
    let first_send = send_message(&mut ctrl, &t1.id, "first on ws1").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws1_id, &t1.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let _ = send_message(&mut ctrl, &t2.id, "noise on ws2").await;
    let _ = wait_for_thread_status(&mut ctrl, &ws2.workspace.id, &t2.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    let mut sub = RpcClient::connect(server.socket_path()).await;
    let sub_res: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: first_send.event_seq,
                workspace_id: Some(ws1_id.clone()),
            }),
        )
        .await;

    assert!(sub_res.latest_event_seq > first_send.event_seq);

    let second_send = send_message(&mut ctrl, &t1.id, "second live on ws1").await;
    let _: harn_protocol::ProviderInstanceHealth = ctrl
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: prov.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;

    let seen_seqs = collect_ws_notifications(
        &mut sub,
        &ws1_id,
        &prov.id,
        first_send.event_seq,
        &second_send.turn_id,
    )
    .await;

    // Confirm the subscribed connection still handles normal RPC requests cleanly (cancel-safe reader).
    let status_on_sub: SystemStatusResult = sub
        .call::<serde_json::Value, _>(METHOD_SYSTEM_STATUS, None)
        .await;
    assert_eq!(status_on_sub.active_turns, 0);

    let persisted: ThreadEventsResult = ctrl
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: t1.id,
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: first_send.event_seq,
                },
                limit: Some(100),
            }),
        )
        .await;
    let persisted_seqs: Vec<EventSeq> = persisted.events.iter().map(|e| e.seq).collect();
    assert_eq!(
        seen_seqs, persisted_seqs,
        "replayed+live seqs must match store exactly"
    );

    drop(sub);
    drop(ctrl);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn persisted_runtime_limit_expires_after_restart_without_a_driver() {
    use harn_protocol::{METHOD_PROVIDER_REFRESH_QUOTA, ProviderQuota, ProviderRefreshQuotaParams};
    let temp = ShortTempDir::new("expiry");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, ws, provider) = seed_project_ws_provider(
        &mut client,
        &temp.make_dir("repo"),
        HomeIsolation::HostDefault,
    )
    .await;
    let thread = create_thread(&mut client, &ws, &provider.id, None).await;
    let initial: ProviderQuota = client
        .call(
            METHOD_PROVIDER_REFRESH_QUOTA,
            Some(ProviderRefreshQuotaParams {
                instance_id: provider.id,
            }),
        )
        .await;
    assert_eq!(initial.state, QuotaDisplayState::Available);
    send_message(&mut client, &thread.id, "expiring_limit").await;
    wait_for_thread_status(&mut client, &ws, &thread.id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    drop(client);
    server.shutdown().await.unwrap();

    let server = DaemonServer::start_with_drivers(&config, DriverRegistry::empty())
        .await
        .unwrap();
    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    time::timeout(Duration::from_secs(8), async {
        let mut limited = false;
        let mut snapshot_end = false;
        loop {
            let notif = sub.next_notification().await;
            if notif.method == harn_protocol::NOTIF_PROJECTION_SNAPSHOT_END {
                assert!(limited);
                snapshot_end = true;
            }
            if notif.method != NOTIF_QUOTA_UPDATED {
                continue;
            }
            let quota: ProviderQuota = serde_json::from_value(notif.params.unwrap()).unwrap();
            if snapshot_end {
                assert_eq!(quota, initial);
                break;
            }
            assert!(quota.state.is_rate_limited());
            assert!(quota.limited_at_ms.is_some() && quota.limit_reset_at_ms.is_some());
            limited = true;
        }
    })
    .await
    .unwrap();
    drop(sub);
    server.shutdown().await.unwrap();
}
