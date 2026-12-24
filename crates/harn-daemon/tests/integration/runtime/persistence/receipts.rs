//! Exercises single-use write identities through independent socket connections.

use super::fault_store::{ReadGate, ReadGates};
use super::*;
use harn_protocol::{
    CancelTarget, ClientRequestId, METHOD_THREAD_CREATE, METHOD_THREAD_RECONCILE_REQUEST,
    NOTIF_THREAD_QUEUE_CHANGED, ThreadCreateParams, ThreadCreateResult,
    ThreadQueueChangedNotification, ThreadReconcileRequestParams as Query,
    ThreadReconcileRequestResult as Receipt, ThreadRequestTarget as Target,
    ThreadSendMessageResult,
};

fn id(name: &str) -> ClientRequestId {
    name.parse()
        .expect("test identifiers are nonempty ASCII tokens")
}

fn send(thread: &Thread, request: &str, text: &str) -> ThreadSendMessageParams {
    ThreadSendMessageParams {
        client_request_id: Some(id(request)),
        thread_id: thread.id.clone(),
        text: text.into(),
        context: None,
        reasoning_effort: None,
    }
}

fn query(thread: &Thread, request: &str) -> Query {
    Query {
        client_request_id: id(request),
        target: Target::SendMessage {
            thread_id: thread.id.clone(),
        },
    }
}

async fn reconcile(client: &mut RpcClient, params: Query) -> Receipt {
    client
        .call(METHOD_THREAD_RECONCILE_REQUEST, Some(params))
        .await
}

#[tokio::test]
async fn unseen_write_is_sealed_before_reservation_and_identical_prompts_remain_distinct() {
    let temp = ShortTempDir::new("fence");
    let gates = Arc::new(ReadGates::default());
    let (server, store, mut first, thread) = start(
        &temp,
        Arc::new(ScriptedFakeDriver::new()),
        Fault::ReadGate(gates.clone()),
    )
    .await;
    let mut other = RpcClient::connect(server.socket_path()).await;
    let gate = ReadGate::default();
    let (entered, release) = (gate.entered.clone(), gate.release.clone());
    *gates.thread_gate.lock().unwrap() = Some((thread.id.clone(), gate));
    let original = send(&thread, "late", "wait_complete");
    let pending = tokio::spawn(async move {
        first
            .call_err(METHOD_THREAD_SEND_MESSAGE, Some(original))
            .await
    });
    timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(
        reconcile(&mut other, query(&thread, "late")).await,
        Receipt::NotCommitted
    );
    let identical = send(&thread, "other", "wait_complete");
    let mut peer = RpcClient::connect(server.socket_path()).await;
    let concurrent = tokio::spawn(async move {
        peer.call::<_, ThreadSendMessageResult>(METHOD_THREAD_SEND_MESSAGE, Some(identical))
            .await
    });
    release.notify_one();
    assert_eq!(
        pending.await.unwrap().code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    let sent = concurrent.await.unwrap();
    assert_eq!(
        reconcile(&mut other, query(&thread, "late")).await,
        Receipt::NotCommitted
    );
    assert_eq!(
        reconcile(&mut other, query(&thread, "other")).await,
        Receipt::Persisted {
            turn_id: sent.turn_id,
            event_seq: sent.event_seq
        }
    );
    let events = store
        .list_thread_events(&thread.id, None, 20)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev.payload, EventPayload::TurnStarted(_)))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter_map(|ev| match &ev.payload {
                EventPayload::UserMessage(msg) => Some(msg.client_request_id.clone()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [Some(id("other"))]
    );
    drop(other);
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn disconnected_launch_is_visible_and_provider_failure_cannot_revoke_persisted_input() {
    let temp = ShortTempDir::new("launch");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut first, thread) =
        start(&temp, driver.clone(), Fault::ReadGate(Default::default())).await;
    let mut other = RpcClient::connect(server.socket_path()).await;
    let (entered, release) = driver.pause_next_start();
    first
        .send_request(
            harn_protocol::RequestId::Int(90),
            METHOD_THREAD_SEND_MESSAGE,
            Some(send(&thread, "cold", "cold")),
        )
        .await;
    timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    drop(first);
    let Receipt::Launching { turn_id } = reconcile(&mut other, query(&thread, "cold")).await else {
        panic!("launch must be reserved")
    };
    let _: ThreadCancelTurnResult = other
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                thread_id: thread.id.clone(),
                target: CancelTarget::Turn { turn_id },
            }),
        )
        .await;
    release.notify_one();
    timeout(Duration::from_secs(5), async {
        while matches!(
            reconcile(&mut other, query(&thread, "cold")).await,
            Receipt::Launching { .. }
        ) {}
    })
    .await
    .unwrap();
    assert_eq!(
        reconcile(&mut other, query(&thread, "cold")).await,
        Receipt::NotCommitted
    );
    let thread = create_thread(
        &mut other,
        &thread.workspace_id,
        &thread.provider_instance_id,
        None,
    )
    .await;
    driver
        .telemetry()
        .fail_next_send
        .store(true, Ordering::SeqCst);
    other
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(send(&thread, "posted", "post")),
        )
        .await;
    let Receipt::Persisted { turn_id, event_seq } =
        reconcile(&mut other, query(&thread, "posted")).await
    else {
        panic!("send failure cannot roll back input")
    };
    let events = store
        .list_thread_events(&thread.id, None, 20)
        .await
        .unwrap();
    assert!(events.iter().any(|ev|ev.seq==event_seq && ev.turn_id.as_ref()==Some(&turn_id) && matches!(&ev.payload,EventPayload::UserMessage(m) if m.client_request_id==Some(id("posted")))));
    assert_eq!(
        other
            .call_err(
                METHOD_THREAD_SEND_MESSAGE,
                Some(send(&thread, "posted", "post"))
            )
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    drop(other);
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn boot_seals_only_unfinished_launches_and_preserves_creation() {
    let temp = ShortTempDir::new("recover");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let boot = || {
        DaemonServer::start_with_drivers(
            &config,
            DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
        )
    };
    let server = boot().await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let (_, workspace_id, provider) =
        seed_project_ws_provider(&mut client, &temp.make_dir("repo"), HomeIsolation::Managed).await;
    let params = ThreadCreateParams {
        client_request_id: Some(id("create")),
        workspace_id: workspace_id.clone(),
        provider_instance_id: provider.id,
        model_id: None,
        permission_mode: Some("auto".into()),
        title: None,
    };
    let created: ThreadCreateResult = client.call(METHOD_THREAD_CREATE, Some(&params)).await;
    let thread = created.thread;
    assert_eq!(
        client
            .call_err(METHOD_THREAD_CREATE, Some(&params))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    assert_eq!(
        client
            .call_err(
                METHOD_THREAD_RECONCILE_REQUEST,
                Some(query(&thread, "create"))
            )
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    assert_eq!(
        client
            .call_err(
                METHOD_THREAD_SEND_MESSAGE,
                Some(send(&thread, "create", "other"))
            )
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    // Stop at the exact durable boundary before any provider owns this turn.
    server
        .store()
        .transition_thread_status(
            Some(harn_store::LaunchReceipt::Direct(id("interrupted"))),
            &thread.id,
            &ThreadStatus::Idle,
            ThreadStatus::Running {
                turn_id: "turn".parse().unwrap(),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        reconcile(&mut client, query(&thread, "interrupted")).await,
        Receipt::Launching { .. }
    ));
    drop(client);
    server.shutdown().await.unwrap();
    let server = boot().await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    assert_eq!(
        reconcile(&mut client, query(&thread, "interrupted")).await,
        Receipt::NotCommitted
    );
    assert_eq!(
        reconcile(
            &mut client,
            Query {
                client_request_id: id("create"),
                target: Target::Create { workspace_id }
            }
        )
        .await,
        Receipt::Created {
            thread_id: thread.id
        }
    );
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn late_stop_cannot_pause_the_successor_and_dequeue_preserves_receipt() {
    let temp = ShortTempDir::new("late-stop");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut client, thread) =
        start(&temp, driver.clone(), Fault::ReadGate(Default::default())).await;
    let _: SystemSubscribeEventsResult = client
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(harn_protocol::SystemSubscribeEventsParams {
                after_seq: harn_protocol::EventSeq::ZERO,
                workspace_id: Some(thread.workspace_id.clone()),
            }),
        )
        .await;
    let turn = send_message(&mut client, &thread.id, "wait_complete").await;
    let enqueue = |revision, name: &str| {
        Some(ThreadQueueParams {
            thread_id: thread.id.clone(),
            revision,
            action: QueueAction::Enqueue {
                client_request_id: Some(id(name)),
                turn_id: turn.turn_id.clone(),
                message: QueuedMessage {
                    text: "wait_cancel".into(),
                    context: None,
                    reasoning_effort: None,
                },
            },
        })
    };
    let _: ThreadQueue = client.call(METHOD_THREAD_QUEUE, enqueue(0, "first")).await;
    assert_eq!(
        client
            .call_err(METHOD_THREAD_QUEUE, enqueue(1, "first"))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    let _: ThreadQueue = client.call(METHOD_THREAD_QUEUE, enqueue(1, "second")).await;
    driver.telemetry().finish.notify_one();
    let after = timeout(Duration::from_secs(5), async {
        loop {
            let n = client.next_notification().await;
            if n.method == NOTIF_THREAD_QUEUE_CHANGED {
                let change: ThreadQueueChangedNotification =
                    serde_json::from_value(n.params.unwrap()).unwrap();
                if change.queue.revision > 2 {
                    break change.queue;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(!after.paused);
    assert_eq!(after.items.len(), 1);
    let receipt = |turn_id| Query {
        client_request_id: id("first"),
        target: Target::Enqueue {
            thread_id: thread.id.clone(),
            turn_id,
        },
    };
    assert_eq!(
        reconcile(&mut client, receipt(turn.turn_id.clone())).await,
        Receipt::Enqueued { revision: 1 }
    );
    assert_eq!(
        client
            .call_err(
                METHOD_THREAD_RECONCILE_REQUEST,
                Some(receipt("wrong".parse().unwrap()))
            )
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    let active = store.get_thread(&thread.id).await.unwrap().unwrap().status;
    assert!(matches!(&active,ThreadStatus::Running{turn_id} if *turn_id!=turn.turn_id));
    assert_eq!(
        client
            .call_err(
                METHOD_THREAD_CANCEL_TURN,
                Some(ThreadCancelTurnParams {
                    thread_id: thread.id.clone(),
                    target: CancelTarget::Turn {
                        turn_id: turn.turn_id
                    }
                })
            )
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    assert_eq!(
        store.get_thread(&thread.id).await.unwrap().unwrap().status,
        active
    );
    assert_eq!(
        store.thread_queues(Some(&thread.id)).await.unwrap()[&thread.id],
        after
    );
    drop(client);
    server.shutdown().await.unwrap();
    close_store(store).await;
}
