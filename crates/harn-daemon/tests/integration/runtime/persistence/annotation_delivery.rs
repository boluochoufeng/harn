//! Exercises receipt ownership and delivery failures through real daemon connections.

use super::fault_store::{ReadGate, ReadGates};
use super::*;
use harn_protocol::{
    AnnotationBatchItem, AnnotationBatchReceipt as Receipt, AnnotationCreateParams,
    AnnotationCreateResult, AnnotationDeleteParams, AnnotationListParams, AnnotationListResult,
    AnnotationReanchor, AnnotationReconcileBatchParams, AnnotationReconcileMode,
    AnnotationSendBatchParams, AnnotationSettleBatchParams, AnnotationSettleBatchResult,
    AnnotationStatus, AnnotationUpdateParams, AnnotationUpdateResult, BatchSettlement,
    DiffAnnotation, DiffScope, DiffSide, ExpectedAnchor, METHOD_ANNOTATION_CREATE,
    METHOD_ANNOTATION_DELETE, METHOD_ANNOTATION_LIST, METHOD_ANNOTATION_RECONCILE_BATCH,
    METHOD_ANNOTATION_SEND_BATCH, METHOD_ANNOTATION_SETTLE_BATCH, METHOD_ANNOTATION_UPDATE,
    PendingBatchState, RPC_CODE_ANCHOR_MISMATCH, RPC_CODE_ANNOTATION_CONFLICT, RequestId,
    ThreadDeleteResult,
};

const CODE: &str = "    review_this_line();";

fn selection() -> ExpectedAnchor {
    ExpectedAnchor {
        target_lines: vec![CODE.into()],
        before_context: vec!["before".into()],
        after_context: vec!["after".into()],
    }
}

fn create(thread: &Thread) -> AnnotationCreateParams {
    AnnotationCreateParams {
        workspace_id: thread.workspace_id.clone(),
        file_path: "review.rs".into(),
        side: DiffSide::New,
        scope: DiffScope::WorkingTree,
        start_line: 37,
        end_line: 37,
        hunk_fingerprint: None,
        body_md: "original".into(),
        expected_anchor: selection(),
    }
}

async fn note(temp: &ShortTempDir, client: &mut RpcClient, thread: &Thread) -> DiffAnnotation {
    fs::write(
        temp.repo_dir().join("review.rs"),
        format!("{}before\n{CODE}\nafter\nend\n", "padding\n".repeat(35)),
    )
    .expect("the seeded workspace is writable");
    let result: AnnotationCreateResult = client
        .call(METHOD_ANNOTATION_CREATE, Some(create(thread)))
        .await;
    assert_eq!(result.annotation.revision, 1);
    result.annotation
}

fn send(thread: &Thread, note: &DiffAnnotation, key: &str) -> AnnotationSendBatchParams {
    AnnotationSendBatchParams {
        workspace_id: thread.workspace_id.clone(),
        target_thread_id: thread.id.clone(),
        extra_note: None,
        client_request_id: key
            .parse()
            .expect("fixture keys are valid request identifiers"),
        items: vec![AnnotationBatchItem {
            id: note.id.clone(),
            expected_revision: note.revision,
        }],
    }
}

fn query(thread: &Thread, key: &str) -> AnnotationReconcileBatchParams {
    AnnotationReconcileBatchParams {
        workspace_id: thread.workspace_id.clone(),
        target_thread_id: thread.id.clone(),
        client_request_id: key
            .parse()
            .expect("fixture keys are valid request identifiers"),
    }
}

async fn reconcile(client: &mut RpcClient, thread: &Thread, key: &str) -> Receipt {
    client
        .call(METHOD_ANNOTATION_RECONCILE_BATCH, Some(query(thread, key)))
        .await
}

async fn list(
    client: &mut RpcClient,
    thread: &Thread,
    reconcile: AnnotationReconcileMode,
) -> AnnotationListResult {
    client
        .call(
            METHOD_ANNOTATION_LIST,
            Some(AnnotationListParams {
                workspace_id: thread.workspace_id.clone(),
                file_path: None,
                status: None,
                reconcile,
            }),
        )
        .await
}

fn edit(note: &DiffAnnotation, body: &str) -> AnnotationUpdateParams {
    AnnotationUpdateParams {
        annotation_id: note.id.clone(),
        expected_revision: note.revision,
        body_md: Some(body.into()),
        status: None,
        reanchor: None,
    }
}

fn reanchor(note: &DiffAnnotation) -> AnnotationUpdateParams {
    AnnotationUpdateParams {
        body_md: None,
        reanchor: Some(AnnotationReanchor {
            start_line: 37,
            end_line: 37,
            expected_anchor: selection(),
            hunk_fingerprint: None,
        }),
        ..edit(note, "")
    }
}

fn delete(note: &DiffAnnotation) -> AnnotationDeleteParams {
    AnnotationDeleteParams {
        annotation_id: note.id.clone(),
        expected_revision: note.revision,
    }
}

#[tokio::test]
async fn reconciliation_seals_an_inflight_preflight_before_the_claim() {
    let temp = ShortTempDir::new("seal");
    let gates = Arc::new(ReadGates::default());
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut first, thread) =
        start(&temp, driver.clone(), Fault::ReadGate(gates.clone())).await;
    let ann = note(&temp, &mut first, &thread).await;
    let mut other = RpcClient::connect(server.socket_path()).await;
    let gate = ReadGate::default();
    let (entered, release) = (gate.entered.clone(), gate.release.clone());
    *gates.thread_gate.lock().unwrap() = Some((thread.id.clone(), gate));
    first
        .send_request(
            RequestId::Int(91),
            METHOD_ANNOTATION_SEND_BATCH,
            Some(send(&thread, &ann, "late")),
        )
        .await;
    timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(
        timeout(
            Duration::from_secs(5),
            reconcile(&mut other, &thread, "late")
        )
        .await
        .unwrap(),
        Receipt::NotCommitted
    );
    release.notify_one();
    assert!(matches!(
        first.recv_frame().await,
        harn_protocol::RpcFrame::Response(RpcResponse::Err { error, .. })
            if error.code == RPC_CODE_INVALID_STATE_TRANSITION
    ));
    assert_eq!(
        store.get_thread(&thread.id).await.unwrap().unwrap().status,
        ThreadStatus::Idle
    );
    assert!(driver.telemetry().start_specs.lock().unwrap().is_empty());
    assert!(driver.telemetry().sent_prompts.lock().unwrap().is_empty());
    assert!(
        store
            .list_thread_events(&thread.id, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn cancellation_before_user_message_seals_and_releases_the_claim() {
    let temp = ShortTempDir::new("cancel");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut first, thread) =
        start(&temp, driver.clone(), Fault::ReadGate(Default::default())).await;
    let ann = note(&temp, &mut first, &thread).await;
    let mut other = RpcClient::connect(server.socket_path()).await;
    let (entered, release) = driver.pause_next_start();
    first
        .send_request(
            RequestId::Int(91),
            METHOD_ANNOTATION_SEND_BATCH,
            Some(send(&thread, &ann, "cold")),
        )
        .await;
    timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    let Receipt::Launching { turn_id } = reconcile(&mut other, &thread, "cold").await else {
        panic!("claim must precede provider startup")
    };
    let snapshot = list(&mut other, &thread, AnnotationReconcileMode::Skip).await;
    assert_eq!(
        snapshot.pending_batches[0].state,
        PendingBatchState::Launching
    );
    assert!(snapshot.pending_batches[0].event_seq.is_none());
    let _: ThreadCancelTurnResult = other
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                thread_id: thread.id.clone(),
                target: harn_protocol::CancelTarget::Turn { turn_id },
            }),
        )
        .await;
    release.notify_one();
    assert!(matches!(
        first.recv_frame().await,
        harn_protocol::RpcFrame::Response(RpcResponse::Err { .. })
    ));
    assert_eq!(
        reconcile(&mut other, &thread, "cold").await,
        Receipt::NotCommitted
    );
    let _: AnnotationUpdateResult = other
        .call(METHOD_ANNOTATION_UPDATE, Some(edit(&ann, "released")))
        .await;
    assert!(driver.telemetry().sent_prompts.lock().unwrap().is_empty());
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn failed_turn_started_protects_persisted_notes_until_one_settlement_wins() {
    let temp = ShortTempDir::new("protect");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut first, thread) =
        start(&temp, driver.clone(), Fault::Append(EventKind::TurnStarted)).await;
    let ann = note(&temp, &mut first, &thread).await;
    first
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(send(&thread, &ann, "failed")),
        )
        .await;
    assert!(driver.telemetry().sent_prompts.lock().unwrap().is_empty());
    let mut other = RpcClient::connect(server.socket_path()).await;
    let receipt = reconcile(&mut other, &thread, "failed").await;
    let Receipt::Uncertain {
        turn_id,
        event_seq,
        annotation_ids,
    } = receipt
    else {
        panic!("message must remain discoverable")
    };
    let events = store
        .list_thread_events(&thread.id, None, 10)
        .await
        .unwrap();
    assert_eq!(events[0].seq, event_seq);
    assert_eq!(events[0].turn_id.as_ref(), Some(&turn_id));
    assert!(matches!(
        &events[0].payload,
        EventPayload::UserMessage(m)
            if m.client_request_id.as_ref().unwrap().as_str() == "failed"
    ));
    assert_eq!(annotation_ids, std::slice::from_ref(&ann.id));
    fs::remove_file(temp.repo_dir().join("review.rs")).unwrap();
    for patch in [
        edit(&ann, "attempt"),
        reanchor(&ann),
        AnnotationUpdateParams {
            body_md: None,
            status: Some(AnnotationStatus::Resolved),
            ..edit(&ann, "")
        },
    ] {
        assert_eq!(
            other
                .call_err(METHOD_ANNOTATION_UPDATE, Some(patch))
                .await
                .code,
            RPC_CODE_INVALID_STATE_TRANSITION
        );
    }
    assert_eq!(
        other
            .call_err(METHOD_ANNOTATION_DELETE, Some(delete(&ann)))
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    assert_eq!(
        other
            .call_err(
                METHOD_ANNOTATION_SEND_BATCH,
                Some(send(&thread, &ann, "repeat"))
            )
            .await
            .code,
        RPC_CODE_INVALID_STATE_TRANSITION
    );
    let protected = list(&mut other, &thread, AnnotationReconcileMode::Live).await;
    assert_eq!(protected.annotations, std::slice::from_ref(&ann));
    assert_eq!(
        protected.pending_batches[0].state,
        PendingBatchState::Uncertain
    );
    assert_eq!(protected.pending_batches[0].event_seq, Some(event_seq));
    let settle = |resolution| {
        Some(AnnotationSettleBatchParams {
            client_request_id: "failed".parse().unwrap(),
            workspace_id: thread.workspace_id.clone(),
            resolution,
        })
    };
    let pair = tokio::join!(
        first.call_raw(
            METHOD_ANNOTATION_SETTLE_BATCH,
            settle(BatchSettlement::MarkSent)
        ),
        other.call_raw(
            METHOD_ANNOTATION_SETTLE_BATCH,
            settle(BatchSettlement::ReleaseToOpen)
        )
    );
    let (result, error) = match pair {
        (RpcResponse::Ok { result, .. }, RpcResponse::Err { error, .. })
        | (RpcResponse::Err { error, .. }, RpcResponse::Ok { result, .. }) => (result, error),
        _ => panic!("exactly one settlement can win"),
    };
    assert_eq!(error.code, RPC_CODE_INVALID_STATE_TRANSITION);
    let result: AnnotationSettleBatchResult = serde_json::from_value(result).unwrap();
    assert_eq!(
        reconcile(&mut other, &thread, "failed").await,
        result.receipt
    );
    let snapshot = list(&mut other, &thread, AnnotationReconcileMode::Skip).await;
    assert!(snapshot.pending_batches.is_empty());
    assert_eq!(snapshot.annotations, result.annotations);
    match result.receipt {
        Receipt::Sent { .. } => {
            assert_eq!(snapshot.annotations[0].revision, 2);
            assert_eq!(snapshot.annotations[0].sent_turn_id, Some(turn_id));
        }
        Receipt::Released { .. } => assert_eq!(snapshot.annotations, [ann]),
        _ => panic!("settlement must be terminal"),
    }
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn disconnect_on_either_side_of_delivery_commit_preserves_one_turn() {
    for before in [true, false] {
        let temp = ShortTempDir::new("drop");
        let gates = Arc::new(ReadGates::default());
        let driver = Arc::new(ScriptedFakeDriver::new());
        let (server, store, mut first, thread) =
            start(&temp, driver.clone(), Fault::ReadGate(gates.clone())).await;
        let ann = note(&temp, &mut first, &thread).await;
        let gate = ReadGate::default();
        let (entered, release) = (gate.entered.clone(), gate.release.clone());
        let slot = if before {
            &gates.before_sent
        } else {
            &gates.after_sent
        };
        *slot.lock().unwrap() = Some(gate);
        let mut other = RpcClient::connect(server.socket_path()).await;
        first
            .send_request(
                RequestId::Int(91),
                METHOD_ANNOTATION_SEND_BATCH,
                Some(send(&thread, &ann, "lost")),
            )
            .await;
        timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        drop(first);
        let observed = reconcile(&mut other, &thread, "lost").await;
        let snapshot = list(&mut other, &thread, AnnotationReconcileMode::Skip).await;
        if before {
            assert!(matches!(observed, Receipt::Persisted { .. }));
            assert_eq!(
                snapshot.pending_batches[0].state,
                PendingBatchState::Persisted
            );
            assert_eq!(snapshot.annotations, std::slice::from_ref(&ann));
        } else {
            assert!(matches!(observed, Receipt::Sent { .. }));
            assert!(snapshot.pending_batches.is_empty());
            assert_eq!(snapshot.annotations[0].status, AnnotationStatus::Sent);
        }
        release.notify_one();
        let settled = list(&mut other, &thread, AnnotationReconcileMode::Live).await;
        assert!(settled.pending_batches.is_empty());
        let events = store
            .list_thread_events(&thread.id, None, 10)
            .await
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind() == EventKind::UserMessage)
                .count(),
            1
        );
        let turn_id = events[0].turn_id.clone().unwrap();
        assert_eq!(settled.annotations[0].sent_turn_id.as_ref(), Some(&turn_id));
        assert_eq!(settled.annotations[0].revision, 2);
        assert_eq!(
            reconcile(&mut other, &thread, "lost").await,
            Receipt::Sent {
                turn_id,
                event_seq: events[0].seq,
                annotation_ids: vec![ann.id.clone()]
            }
        );
        assert_eq!(driver.telemetry().sent_prompts.lock().unwrap().len(), 1);
        server.shutdown().await.unwrap();
        close_store(store).await;
    }
}

#[tokio::test]
async fn failed_completion_preserves_the_message_for_settlement() {
    let temp = ShortTempDir::new("complete");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut client, thread) =
        start(&temp, driver.clone(), Fault::BatchCompletion).await;
    let ann = note(&temp, &mut client, &thread).await;
    client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(send(&thread, &ann, "complete")),
        )
        .await;
    assert!(matches!(
        reconcile(&mut client, &thread, "complete").await,
        Receipt::Uncertain { .. }
    ));
    let snapshot = list(&mut client, &thread, AnnotationReconcileMode::Skip).await;
    assert_eq!(snapshot.annotations, [ann]);
    assert_eq!(
        snapshot.pending_batches[0].state,
        PendingBatchState::Uncertain
    );
    assert_eq!(driver.telemetry().sent_prompts.lock().unwrap().len(), 1);
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn lost_database_acknowledgement_never_overwrites_sent() {
    let temp = ShortTempDir::new("ack");
    let (server, store, mut client, thread) = start(
        &temp,
        Arc::new(ScriptedFakeDriver::new()),
        Fault::BatchAcknowledgement,
    )
    .await;
    let ann = note(&temp, &mut client, &thread).await;
    client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(send(&thread, &ann, "ack")),
        )
        .await;
    assert!(matches!(
        reconcile(&mut client, &thread, "ack").await,
        Receipt::Sent { .. }
    ));
    assert_eq!(
        store.get_annotation(&ann.id).await.unwrap().unwrap().status,
        AnnotationStatus::Sent
    );
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn delivery_outage_recovers_for_a_fresh_client_even_after_thread_deletion() {
    let temp = ShortTempDir::new("outage");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut client, thread) =
        start(&temp, driver.clone(), Fault::BatchOutage).await;
    let ann = note(&temp, &mut client, &thread).await;
    client
        .send_request(
            RequestId::Int(91),
            METHOD_ANNOTATION_SEND_BATCH,
            Some(send(&thread, &ann, "outage")),
        )
        .await;
    let result = timeout(
        Duration::from_secs(5),
        server.run_until(std::future::pending()),
    )
    .await
    .unwrap();
    assert!(matches!(
        result,
        Err(DaemonError::Store(StoreError::Database(_)))
    ));
    assert!(matches!(
        store
            .reconcile_annotation_batch(query(&thread, "outage"))
            .await
            .unwrap(),
        Receipt::Persisted { .. }
    ));
    assert_eq!(driver.telemetry().sent_prompts.lock().unwrap().len(), 1);
    close_store(store).await;
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let recovered = DaemonServer::start(&config).await.unwrap();
    let mut fresh = RpcClient::connect(recovered.socket_path()).await;
    let snapshot = list(&mut fresh, &thread, AnnotationReconcileMode::Skip).await;
    assert_eq!(snapshot.pending_batches.len(), 1);
    assert_eq!(
        snapshot.pending_batches[0].state,
        PendingBatchState::Uncertain
    );
    assert_eq!(snapshot.annotations, std::slice::from_ref(&ann));
    let _: ThreadDeleteResult = fresh
        .call(
            METHOD_THREAD_DELETE,
            Some(ThreadDeleteParams {
                thread_id: thread.id.clone(),
            }),
        )
        .await;
    recovered.shutdown().await.unwrap();
    let recovered = DaemonServer::start(&config).await.unwrap();
    let mut fresh = RpcClient::connect(recovered.socket_path()).await;
    let pending = list(&mut fresh, &thread, AnnotationReconcileMode::Skip)
        .await
        .pending_batches;
    assert_eq!(pending, snapshot.pending_batches);
    let outcome: AnnotationSettleBatchResult = fresh
        .call(
            METHOD_ANNOTATION_SETTLE_BATCH,
            Some(AnnotationSettleBatchParams {
                client_request_id: pending[0].client_request_id.clone(),
                workspace_id: thread.workspace_id.clone(),
                resolution: BatchSettlement::MarkSent,
            }),
        )
        .await;
    assert!(matches!(outcome.receipt, Receipt::Sent { .. }));
    let sent = &outcome.annotations[0];
    assert_eq!(sent.status, AnnotationStatus::Sent);
    assert_eq!(sent.revision, 2);
    assert_eq!((&sent.sent_thread_id, &sent.sent_turn_id), (&None, &None));
    recovered.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_direct_submissions_retry_a_closed_reused_session() {
    let temp = ShortTempDir::new("reuse");
    let driver = Arc::new(ScriptedFakeDriver::new());
    let (server, store, mut client, thread) =
        start(&temp, driver.clone(), Fault::ReadGate(Default::default())).await;
    let ann = note(&temp, &mut client, &thread).await;
    let telemetry = driver.telemetry();
    send_message(&mut client, &thread.id, "warm").await;
    wait_for_thread_status(&mut client, &thread.workspace_id, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    telemetry.fail_next_send.store(true, Ordering::SeqCst);
    send_message(&mut client, &thread.id, "direct").await;
    wait_for_thread_status(&mut client, &thread.workspace_id, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(
        telemetry.sent_prompts.lock().unwrap().as_slice(),
        ["warm", "direct", "direct"]
    );
    telemetry.fail_next_send.store(true, Ordering::SeqCst);
    client
        .call_err(
            METHOD_ANNOTATION_SEND_BATCH,
            Some(send(&thread, &ann, "closed")),
        )
        .await;
    assert_eq!(telemetry.sent_prompts.lock().unwrap().len(), 4);
    assert_eq!(telemetry.start_specs.lock().unwrap().len(), 2);
    assert!(matches!(
        reconcile(&mut client, &thread, "closed").await,
        Receipt::Uncertain { .. }
    ));
    let outcome: AnnotationSettleBatchResult = client
        .call(
            METHOD_ANNOTATION_SETTLE_BATCH,
            Some(AnnotationSettleBatchParams {
                client_request_id: "closed".parse().unwrap(),
                workspace_id: thread.workspace_id.clone(),
                resolution: BatchSettlement::ReleaseToOpen,
            }),
        )
        .await;
    assert!(matches!(outcome.receipt, Receipt::Released { .. }));
    assert_eq!(outcome.annotations, [ann]);
    server.shutdown().await.unwrap();
    close_store(store).await;
}

#[tokio::test]
async fn coordinate_shifts_merge_body_edits_but_stale_revisions_and_selections_fail() {
    let temp = ShortTempDir::new("shift");
    let (server, store, mut client, thread) = start(
        &temp,
        Arc::new(ScriptedFakeDriver::new()),
        Fault::ReadGate(Default::default()),
    )
    .await;
    let ann = note(&temp, &mut client, &thread).await;
    let mut stale_before = create(&thread);
    stale_before.expected_anchor.before_context = vec!["padding".into()];
    let mut stale_after = create(&thread);
    stale_after.expected_anchor.after_context = vec!["end".into()];
    for stale in [stale_before, stale_after] {
        assert_eq!(
            client
                .call_err(METHOD_ANNOTATION_CREATE, Some(stale))
                .await
                .code,
            RPC_CODE_ANCHOR_MISMATCH
        );
    }
    let path = temp.repo_dir().join("review.rs");
    let code = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{}{code}", "header\n".repeat(10))).unwrap();
    assert_eq!(
        client
            .call_err(METHOD_ANNOTATION_CREATE, Some(create(&thread)))
            .await
            .code,
        RPC_CODE_ANCHOR_MISMATCH
    );
    assert_eq!(
        client
            .call_err(METHOD_ANNOTATION_UPDATE, Some(reanchor(&ann)))
            .await
            .code,
        RPC_CODE_ANCHOR_MISMATCH
    );
    let shifted = list(&mut client, &thread, AnnotationReconcileMode::Live).await;
    assert_eq!(
        (
            shifted.annotations[0].start_line,
            shifted.annotations[0].revision
        ),
        (47, 1)
    );
    let edited: AnnotationUpdateResult = client
        .call(METHOD_ANNOTATION_UPDATE, Some(edit(&ann, "changed")))
        .await;
    assert_eq!(
        (edited.annotation.start_line, edited.annotation.revision),
        (47, 2)
    );
    let restored: AnnotationUpdateResult = client
        .call(
            METHOD_ANNOTATION_UPDATE,
            Some(edit(&edited.annotation, "original")),
        )
        .await;
    assert_eq!(
        (restored.annotation.start_line, restored.annotation.revision),
        (47, 3)
    );
    for error in [
        client
            .call_err(METHOD_ANNOTATION_UPDATE, Some(edit(&ann, "stale")))
            .await,
        client
            .call_err(METHOD_ANNOTATION_DELETE, Some(delete(&ann)))
            .await,
        client
            .call_err(
                METHOD_ANNOTATION_SEND_BATCH,
                Some(send(&thread, &ann, "stale")),
            )
            .await,
    ] {
        assert_eq!(error.code, RPC_CODE_ANNOTATION_CONFLICT);
        assert_eq!(
            serde_json::to_value(error).unwrap()["data"]["annotation_ids"][0],
            ann.id.as_str()
        );
    }
    assert_eq!(
        list(&mut client, &thread, AnnotationReconcileMode::Skip)
            .await
            .annotations,
        [restored.annotation]
    );
    server.shutdown().await.unwrap();
    close_store(store).await;
}
