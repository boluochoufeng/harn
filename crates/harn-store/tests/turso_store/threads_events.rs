//! Thread state machine CAS, concurrency, event pagination, boot reconciliation, and atomic tx tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use harn_protocol::{
    ApprovalId, AssistantMessageEvent, ErrorEvent, EventPayload, EventSeq, FocusCounts, ThreadId,
    ThreadStatus, ToolCallKind, ToolCallStatus, ToolResultEvent, TurnCompletedEvent, TurnId,
    UsageReport, UsageReportedEvent, UsageScope, UserMessageEvent, WorkspaceId,
};
use harn_store::{
    EventKind, NewEvent, NewThread, NewWorkspace, Store, StoreError, ThreadTransitionCommit,
    TursoStore, VcsKind,
};

use crate::common::*;

#[tokio::test]
async fn thread_status_state_machine_valid_paths_and_focus_counts() {
    let temp = TempDbDir::new("sm-valid");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let tid = &seed.thread;

    let turn_1 = TurnId::try_new("trn_1").unwrap();
    let turn_2 = TurnId::try_new("trn_2").unwrap();
    let turn_3 = TurnId::try_new("trn_3").unwrap();
    let turn_4 = TurnId::try_new("trn_4").unwrap();
    let approval_1 = ApprovalId::try_new("apr_1").unwrap();
    let approval_2 = ApprovalId::try_new("apr_2").unwrap();

    let running_1 = ThreadStatus::Running {
        turn_id: turn_1.clone(),
    };
    let needs_1 = ThreadStatus::NeedsDecision {
        turn_id: turn_1,
        approval_id: approval_1,
    };
    let running_2 = ThreadStatus::Running { turn_id: turn_2 };
    let errored = ThreadStatus::Error {
        code: "rate_limited".to_owned(),
        message: "retry after 30s".to_owned(),
    };
    let running_3 = ThreadStatus::Running {
        turn_id: turn_3.clone(),
    };
    let needs_3 = ThreadStatus::NeedsDecision {
        turn_id: turn_3,
        approval_id: approval_2,
    };
    let running_4 = ThreadStatus::Running { turn_id: turn_4 };

    let zero = FocusCounts::default();
    let nd = FocusCounts {
        needs_decision: 1,
        ready: 0,
        error: 0,
    };
    let rdy = FocusCounts {
        needs_decision: 0,
        ready: 1,
        error: 0,
    };
    let err = FocusCounts {
        needs_decision: 0,
        ready: 0,
        error: 1,
    };

    // Covers all valid §3.1/§3.2 edges:
    // idle -> running -> needs_decision -> running -> ready -> idle
    // idle -> running -> error -> running -> needs_decision -> idle
    // idle -> running -> ready -> running -> error -> idle
    let steps = [
        (ThreadStatus::Idle, running_1.clone(), zero),
        (running_1.clone(), needs_1.clone(), nd),
        (needs_1, running_1.clone(), zero),
        (running_1, ThreadStatus::Ready, rdy),
        (ThreadStatus::Ready, ThreadStatus::Idle, zero),
        (ThreadStatus::Idle, running_2.clone(), zero),
        (running_2, errored.clone(), err),
        (errored.clone(), running_3.clone(), zero),
        (running_3, needs_3.clone(), nd),
        (needs_3, ThreadStatus::Idle, zero),
        (ThreadStatus::Idle, running_4.clone(), zero),
        (running_4.clone(), ThreadStatus::Ready, rdy),
        (ThreadStatus::Ready, running_4.clone(), zero),
        (running_4, errored.clone(), err),
        (errored, ThreadStatus::Idle, zero),
    ];

    for (expected, next, expected_focus) in steps {
        store
            .transition_thread_status(None, tid, &expected, next.clone())
            .await
            .unwrap();
        assert_eq!(store.get_thread(tid).await.unwrap().unwrap().status, next);
        assert_eq!(store.focus_counts().await.unwrap(), expected_focus);
    }

    store.close().await.unwrap();
}

#[tokio::test]
async fn thread_status_rejects_invalid_transitions_cas_and_missing_thread() {
    let temp = TempDbDir::new("sm-invalid");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let tid = &seed.thread;

    let turn_1 = TurnId::try_new("trn_1").unwrap();
    let turn_2 = TurnId::try_new("trn_2").unwrap();
    let approval_1 = ApprovalId::try_new("apr_1").unwrap();
    let running_1 = ThreadStatus::Running {
        turn_id: turn_1.clone(),
    };

    // Missing thread must return StoreError::NotFound (distinct from InvalidStateTransition).
    let missing_tid = ThreadId::try_new("thr_missing").unwrap();
    assert!(matches!(
        store
            .transition_thread_status(None, &missing_tid, &ThreadStatus::Idle, running_1.clone())
            .await,
        Err(StoreError::NotFound {
            entity: "thread",
            ..
        })
    ));

    // Illegal from idle: idle -> ready.
    assert!(matches!(
        store
            .transition_thread_status(None, tid, &ThreadStatus::Idle, ThreadStatus::Ready)
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    store
        .transition_thread_status(None, tid, &ThreadStatus::Idle, running_1.clone())
        .await
        .unwrap();

    // Reject running -> running concurrent double-write.
    assert!(matches!(
        store
            .transition_thread_status(
                None,
                tid,
                &running_1,
                ThreadStatus::Running {
                    turn_id: turn_2.clone(),
                },
            )
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Reject stale CAS expected state where BOTH Ready -> Idle and Running -> Idle are legal
    // under the transition matrix, proving rejection comes from CAS comparison itself.
    assert!(matches!(
        store
            .transition_thread_status(None, tid, &ThreadStatus::Ready, ThreadStatus::Idle)
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Reject CAS mismatch on inner turn_id within the same variant.
    assert!(matches!(
        store
            .transition_thread_status(
                None,
                tid,
                &ThreadStatus::Running {
                    turn_id: turn_2.clone(),
                },
                ThreadStatus::Ready,
            )
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Reject running -> needs_decision with a different turn_id.
    assert!(matches!(
        store
            .transition_thread_status(
                None,
                tid,
                &running_1,
                ThreadStatus::NeedsDecision {
                    turn_id: turn_2,
                    approval_id: approval_1.clone(),
                },
            )
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));

    // Both active states can complete, but the CAS must still match the pending decision.
    let needs_1 = ThreadStatus::NeedsDecision {
        turn_id: turn_1,
        approval_id: approval_1,
    };
    store
        .transition_thread_status(None, tid, &running_1, needs_1.clone())
        .await
        .unwrap();
    assert!(matches!(
        store
            .transition_thread_status(None, tid, &running_1, ThreadStatus::Ready)
            .await,
        Err(StoreError::InvalidStateTransition { .. })
    ));
    store
        .transition_thread_status(None, tid, &needs_1, ThreadStatus::Ready)
        .await
        .unwrap();

    store.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_cas_race_allows_exactly_one_winner() {
    let temp = TempDbDir::new("cas-race");
    let db_path = temp.db_path();

    let store = Arc::new(TursoStore::open(&db_path).await.unwrap());
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(store.as_ref()).await;

    let turn_a = TurnId::try_new("trn_race_a").unwrap();
    let turn_b = TurnId::try_new("trn_race_b").unwrap();
    let next_a = ThreadStatus::Running { turn_id: turn_a };
    let next_b = ThreadStatus::Running { turn_id: turn_b };

    let (res_a, res_b) = tokio::join!(
        store.transition_thread_status(None, &seed.thread, &ThreadStatus::Idle, next_a.clone()),
        store.transition_thread_status(None, &seed.thread, &ThreadStatus::Idle, next_b.clone()),
    );

    let winner = match (res_a, res_b) {
        (Ok(()), Err(StoreError::InvalidStateTransition { .. })) => next_a,
        (Err(StoreError::InvalidStateTransition { .. }), Ok(())) => next_b,
        other => {
            panic!("expected exactly one CAS winner and one InvalidStateTransition, got {other:?}")
        }
    };
    assert_eq!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .status,
        winner
    );

    let owned_store = Arc::into_inner(store).expect("no other Arc clones exist");
    owned_store.close().await.unwrap();
}

fn message_event(thread_id: &ThreadId, created_at_ms: i64) -> NewEvent {
    NewEvent {
        thread_id: thread_id.clone(),
        turn_id: None,
        payload: EventPayload::UserMessage(UserMessageEvent {
            client_request_id: None,
            text: format!("message {created_at_ms}"),
            context: None,
        }),
        created_at_ms,
    }
}

#[tokio::test]
async fn file_writer_uses_normal_sync_and_memory_temp_store() {
    /// Turso reports NORMAL as 1 on the connection executing the trigger.
    const SYNCHRONOUS_NORMAL: i64 = 1;
    /// Turso reports MEMORY as 2 for temporary storage.
    const TEMP_STORE_MEMORY: i64 = 2;
    let temp = TempDbDir::new("writer-pragmas");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    // Both settings are connection-local, so sample them inside the writer's transaction.
    let (_db, conn) = open_raw_turso(&temp.db_path()).await;
    conn.execute_batch(
        "CREATE TABLE writes (sync_mode INTEGER, temp_mode INTEGER);
         CREATE TRIGGER observe_writes AFTER UPDATE ON event_seq_state BEGIN
             INSERT INTO writes SELECT synchronous, temp_store
             FROM pragma_synchronous CROSS JOIN pragma_temp_store;
         END;",
    )
    .await
    .unwrap();
    store
        .append_event(message_event(&seed.thread, 1))
        .await
        .unwrap();

    let mut rows = conn
        .query("SELECT sync_mode, temp_mode FROM writes", ())
        .await
        .unwrap();
    let row = rows.next().await.unwrap().unwrap();
    assert_eq!(row.get::<i64>(0).unwrap(), SYNCHRONOUS_NORMAL);
    assert_eq!(row.get::<i64>(1).unwrap(), TEMP_STORE_MEMORY);
    assert!(rows.next().await.unwrap().is_none());
    store.close().await.unwrap();
}

#[tokio::test]
async fn file_reader_uses_memory_temp_store() {
    let temp = TempDbDir::new("reader-pragmas");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    let (_db, conn) = open_raw_turso(&temp.db_path()).await;
    // The view exposes one ready thread only when the querying connection uses MEMORY (2).
    conn.execute_batch(
        "CREATE VIEW threads AS
         SELECT 'ready' AS status FROM pragma_temp_store WHERE temp_store = 2",
    )
    .await
    .unwrap();
    assert_eq!(store.focus_counts().await.unwrap().ready, 1);
    store.close().await.unwrap();
}

#[tokio::test]
async fn concurrent_appends_isolate_foreign_key_failure_in_memory() {
    let store = TursoStore::open(":memory:").await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let missing = ThreadId::try_new("thr_missing").unwrap();
    let (first, invalid, last) = tokio::join!(
        biased;
        store.append_event(message_event(&seed.thread, 1)),
        store.append_event(message_event(&missing, 2)),
        store.append_event(message_event(&seed.thread, 3)),
    );
    assert_eq!(first.unwrap(), EventSeq::new(1));
    assert!(matches!(
        invalid,
        Err(StoreError::ConstraintViolation { .. })
    ));
    assert_eq!(last.unwrap(), EventSeq::new(2));
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(2));
    let events = store.list_events_after(EventSeq::ZERO, 3).await.unwrap();
    assert_eq!(
        events.iter().map(|e| e.created_at_ms).collect::<Vec<_>>(),
        [1, 3]
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn concurrent_appends_preserve_transition_and_shutdown_order() {
    let temp = TempDbDir::new("append-fifo");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let event = |i| message_event(&seed.thread, i);
    let (first, second, transition, after) = tokio::join!(
        biased;
        store.append_event(event(1)),
        store.append_event(event(2)),
        store.transition_thread_status_with_event(ThreadTransitionCommit {
            worker_effect: None,
            thread_id: seed.thread.clone(),
            expected: ThreadStatus::Idle,
            next: ThreadStatus::Running { turn_id: TurnId::try_new("trn_fifo").unwrap() },
            event: event(3),
            queue: None,
        }),
        store.append_event(event(4)),
    );
    assert_eq!(first.unwrap(), EventSeq::new(1));
    assert_eq!(second.unwrap(), EventSeq::new(2));
    assert_eq!(transition.unwrap(), EventSeq::new(3));
    assert_eq!(after.unwrap(), EventSeq::new(4));

    // With spare channel capacity, the first poll queues the write. The reply may already be ready.
    for i in [5, 6] {
        tokio::select! {
            biased;
            result = store.append_event(event(i)) => assert_eq!(result.unwrap(), EventSeq::new(i)),
            () = std::future::ready(()) => {}
        }
    }
    store.close().await.unwrap();
    let reopened = TursoStore::open(temp.db_path()).await.unwrap();
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(6));
    let events = reopened.list_events_after(EventSeq::ZERO, 7).await.unwrap();
    assert_eq!(
        events.iter().map(|e| e.created_at_ms).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6]
    );
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn event_seq_never_reuses_after_cascade_delete_and_reopen() {
    let temp = TempDbDir::new("seq-monotonic");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let seq1 = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: "first".to_owned(),
                context: None,
            }),
            created_at_ms: 2_000,
        })
        .await
        .unwrap();
    assert_eq!(seq1, EventSeq::new(1));
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(1));

    store.close().await.unwrap();
    {
        let (_db, conn) = open_raw_turso(&db_path).await;
        conn.execute(
            "INSERT INTO checkpoints VALUES ('cp',?1,?2,1,'ref','label',2000)",
            (seed.workspace.as_str(), seed.thread.as_str()),
        )
        .await
        .unwrap();
    }
    let store = TursoStore::open(&db_path).await.unwrap();
    // Deleting the thread cascades its event row, leaving events empty,
    // yet latest_event_seq must not regress below 1.
    store.delete_idle_thread(&seed.thread).await.unwrap();
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(1));
    store.close().await.unwrap();

    {
        let (_db, conn) = open_raw_turso(&db_path).await;
        let mut rows = conn
            .query(
                "SELECT id FROM checkpoints WHERE thread_id IS NULL AND event_seq IS NULL",
                (),
            )
            .await
            .unwrap();
        assert!(rows.next().await.unwrap().is_some());
    }

    // Reopen and append on a new thread: cursor must advance to 2, not reuse 1.
    let reopened = TursoStore::open(&db_path).await.unwrap();
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(1));

    // A failing FK insert must roll back without advancing the sequence counter.
    let missing_thread = ThreadId::try_new("thr_nonexistent").unwrap();
    let fk_err = reopened
        .append_event(NewEvent {
            thread_id: missing_thread,
            turn_id: None,
            payload: EventPayload::Error(ErrorEvent {
                auth_guidance: None,
                code: "missing".to_owned(),
                message: "thread not found".to_owned(),
                transient: false,
                additional_details: None,
                reset_at_ms: None,
                limit_mb: None,
                install_hint: None,
            }),
            created_at_ms: 2_100,
        })
        .await
        .unwrap_err();
    assert!(matches!(fk_err, StoreError::ConstraintViolation { .. }));
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(1));

    let thread2 = ThreadId::try_new("thr_after_delete").unwrap();
    reopened
        .create_thread(
            None,
            NewThread {
                role: harn_protocol::ThreadRole::User,
                id: thread2.clone(),
                workspace_id: seed.workspace.clone(),
                parent_thread_id: None,
                provider_instance_id: seed.provider.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                provider_session_id: None,
                title: "After cascade delete".to_owned(),
                created_at_ms: 2_200,
            },
        )
        .await
        .unwrap();

    let seq2 = reopened
        .append_event(NewEvent {
            thread_id: thread2.clone(),
            turn_id: None,
            payload: EventPayload::UserMessage(UserMessageEvent {
                client_request_id: None,
                text: "second".to_owned(),
                context: None,
            }),
            created_at_ms: 2_300,
        })
        .await
        .unwrap();
    assert_eq!(seq2, EventSeq::new(2));
    assert_eq!(reopened.latest_event_seq().await.unwrap(), EventSeq::new(2));

    // A client reconnecting from cursor 1 must observe the newly appended event.
    let replayed = reopened
        .list_events_after(EventSeq::new(1), 10)
        .await
        .unwrap();
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].seq, EventSeq::new(2));
    assert_eq!(replayed[0].thread_id, thread2);

    reopened.close().await.unwrap();
}

#[tokio::test]
async fn thread_status_five_column_hygiene_and_corrupted_data_detection() {
    let temp = TempDbDir::new("sm-hygiene");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let tid = &seed.thread;

    let turn_1 = TurnId::try_new("trn_1").unwrap();
    let running_1 = ThreadStatus::Running {
        turn_id: turn_1.clone(),
    };
    let needs_1 = ThreadStatus::NeedsDecision {
        turn_id: turn_1,
        approval_id: ApprovalId::try_new("apr_1").unwrap(),
    };
    let errored = ThreadStatus::Error {
        code: "rate_limited".to_owned(),
        message: "retry".to_owned(),
    };

    // Exercise needs_decision -> running -> error -> idle so every companion column is written
    // and then cleared back to NULL.
    store
        .transition_thread_status(None, tid, &ThreadStatus::Idle, running_1.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(None, tid, &running_1, needs_1.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(None, tid, &needs_1, running_1.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(None, tid, &running_1, errored.clone())
        .await
        .unwrap();
    store
        .transition_thread_status(None, tid, &errored, ThreadStatus::Idle)
        .await
        .unwrap();
    store.close().await.unwrap();

    // Verify all 4 companion status columns are literally SQL NULL when status='idle'.
    let (raw_db, conn) = open_raw_turso(&db_path).await;
    let mut rows = conn
        .query(
            "SELECT status, active_turn_id, pending_approval_id, error_code, error_message \
             FROM threads WHERE id = ?1",
            [tid.as_str()],
        )
        .await
        .unwrap();
    let row = rows.next().await.unwrap().unwrap();
    assert_eq!(
        row.get_value(0).unwrap(),
        turso::Value::Text("idle".to_owned())
    );
    assert_eq!(row.get_value(1).unwrap(), turso::Value::Null);
    assert_eq!(row.get_value(2).unwrap(), turso::Value::Null);
    assert_eq!(row.get_value(3).unwrap(), turso::Value::Null);
    assert_eq!(row.get_value(4).unwrap(), turso::Value::Null);
    drop(rows);

    // Corrupt a persisted row (status='running' with NULL active_turn_id) and confirm
    // TursoStore surfaces StoreError::CorruptedData instead of panicking.
    conn.execute(
        "UPDATE threads SET status = 'running', active_turn_id = NULL WHERE id = ?1",
        [tid.as_str()],
    )
    .await
    .unwrap();
    drop(conn);
    drop(raw_db);

    let reopened = TursoStore::open(&db_path).await.unwrap();
    let corrupted = reopened.get_thread(tid).await.unwrap_err();
    assert!(
        matches!(corrupted, StoreError::CorruptedData { .. }),
        "expected CorruptedData on inconsistent status columns, got: {corrupted:?}"
    );
    reopened.close().await.unwrap();
}

async fn assert_all_events_paginated(store: &dyn Store, expected_total: usize) {
    let mut cursor = EventSeq::ZERO;
    let mut fetched = 0usize;
    loop {
        let page = store
            .list_events_after(cursor, 100)
            .await
            .expect("paginated event query should succeed");
        if page.is_empty() {
            break;
        }
        for event in &page {
            assert_eq!(event.seq, EventSeq::new(cursor.as_i64() + 1));
            cursor = event.seq;
            fetched += 1;
        }
    }
    assert_eq!(fetched, expected_total);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_single_writer_and_eight_readers_zero_busy() {
    const WRITER_TASKS: usize = 4;
    const EVENTS_PER_WRITER: usize = 150;
    const TOTAL_EVENTS: usize = WRITER_TASKS * EVENTS_PER_WRITER;
    const READER_TASKS: usize = 8;

    let temp = TempDbDir::new("concurrency");
    let db_path = temp.db_path();

    let store = Arc::new(TursoStore::open(&db_path).await.unwrap());
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(store.as_ref()).await;
    let expected_focus = seed_focus_buckets(store.as_ref(), &seed).await;
    let done = Arc::new(AtomicBool::new(false));
    let start_barrier = Arc::new(tokio::sync::Barrier::new(READER_TASKS + WRITER_TASKS));

    // Spawn 8 concurrent readers synchronized with writers to ensure genuine read/write overlap.
    let mut reader_handles = Vec::with_capacity(READER_TASKS);
    for _ in 0..READER_TASKS {
        let reader_store = Arc::clone(&store);
        let reader_done = Arc::clone(&done);
        let barrier = Arc::clone(&start_barrier);
        reader_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut cursor = EventSeq::ZERO;
            let mut reads_during_writes = 0usize;
            while !reader_done.load(Ordering::Acquire) {
                let batch = reader_store.list_events_after(cursor, 64).await.unwrap();
                for event in &batch {
                    assert!(
                        event.seq > cursor,
                        "expected strictly increasing seq > {cursor}, got {}",
                        event.seq
                    );
                    cursor = event.seq;
                }
                let counts = reader_store.focus_counts().await.unwrap();
                assert_eq!(counts, expected_focus);
                if !reader_done.load(Ordering::Acquire) {
                    reads_during_writes += 1;
                }
            }
            reads_during_writes
        }));
    }

    // Spawn concurrent writers funneling 600 event appends through the single-writer actor.
    let mut writer_handles = Vec::with_capacity(WRITER_TASKS);
    for worker in 0..WRITER_TASKS {
        let writer_store = Arc::clone(&store);
        let thread_id = seed.thread.clone();
        let barrier = Arc::clone(&start_barrier);
        writer_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut seqs = Vec::with_capacity(EVENTS_PER_WRITER);
            for i in 0..EVENTS_PER_WRITER {
                let seq = writer_store
                    .append_event(NewEvent {
                        thread_id: thread_id.clone(),
                        turn_id: None,
                        payload: EventPayload::AssistantMessage(AssistantMessageEvent {
                            incomplete: false,
                            item_id: format!("w{worker}_i{i}"),
                            text: format!("worker {worker} idx {i}"),
                            phase: None,
                        }),
                        created_at_ms: 2_000 + i64::try_from(i).unwrap(),
                    })
                    .await
                    .unwrap();
                seqs.push(seq);
            }
            seqs
        }));
    }

    let mut all_seqs = Vec::with_capacity(TOTAL_EVENTS);
    for handle in writer_handles {
        let batch = handle.await.unwrap();
        for pair in batch.windows(2) {
            assert!(pair[0] < pair[1], "per-writer seq must strictly increase");
        }
        all_seqs.extend(batch);
    }
    done.store(true, Ordering::Release);

    let mut total_reads_during_writes = 0usize;
    for handle in reader_handles {
        total_reads_during_writes += handle.await.unwrap();
    }
    assert!(
        total_reads_during_writes > 0,
        "expected concurrent reads to overlap with active writes"
    );

    all_seqs.sort_unstable();
    let expected_seqs: Vec<EventSeq> = (1..=i64::try_from(TOTAL_EVENTS).unwrap())
        .map(EventSeq::new)
        .collect();
    assert_eq!(all_seqs, expected_seqs);
    assert_eq!(
        store.latest_event_seq().await.unwrap(),
        EventSeq::new(i64::try_from(TOTAL_EVENTS).unwrap())
    );

    assert_all_events_paginated(store.as_ref(), TOTAL_EVENTS).await;

    let owned_store = Arc::into_inner(store).expect("all worker Arc clones joined");
    owned_store.close().await.unwrap();
}

#[tokio::test]
async fn lossy_utf8_and_typed_payload_round_trip() {
    let temp = TempDbDir::new("utf8");
    let db_path = temp.db_path();

    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    // 1. Raw command bytes sanitized with from_utf8_lossy inside typed ToolResult round-trip cleanly.
    let raw_cmd_output = b"stderr: \xff\x00\n\"quoted\"";
    let sanitized_cmd = String::from_utf8_lossy(raw_cmd_output).into_owned();
    let expected_payload = EventPayload::ToolResult(ToolResultEvent {
        tool_call_id: "tc_utf8".to_owned(),
        kind: ToolCallKind::CommandExecution,
        status: ToolCallStatus::Completed,
        output: Some(sanitized_cmd),
        exit_code: Some(0),
        duration_ms: Some(12),
        file_changes: Vec::new(),
        input: None,
        auto_review: None,
    });
    let seq1 = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(TurnId::try_new("trn_typed").unwrap()),
            payload: expected_payload.clone(),
            created_at_ms: 3_003,
        })
        .await
        .unwrap();

    assert_eq!(seq1, EventSeq::new(1));

    let events = store.list_events_after(EventSeq::ZERO, 10).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].turn_id,
        Some(TurnId::try_new("trn_typed").unwrap())
    );
    assert_eq!(events[0].kind(), EventKind::ToolResult);
    assert_eq!(events[0].payload, expected_payload);

    // 2. Persisted payload_json violating the EventKind schema fails decoding as CorruptedData.
    let (_db, raw_conn) = open_raw_turso(&db_path).await;
    raw_conn
        .execute(
            "INSERT INTO events (seq, thread_id, turn_id, kind, payload_json, created_at_ms) \
             VALUES (2, ?1, NULL, 'question_asked', '{\"approval_id\":\"apr_1\",\"questions\":[]}', 3004)",
            [seed.thread.as_str()],
        )
        .await
        .unwrap();
    let corrupt_err = store
        .list_events_after(EventSeq::new(1), 10)
        .await
        .unwrap_err();
    assert!(
        matches!(
            corrupt_err,
            StoreError::CorruptedData {
                location: "events.payload_json",
                ..
            }
        ),
        "expected CorruptedData on events.payload_json, got: {corrupt_err:?}"
    );

    store.close().await.unwrap();
}

#[tokio::test]
async fn thread_settings_accept_null_and_reject_blank_values() {
    let temp = TempDbDir::new("store-thread-settings");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let thread = NewThread {
        role: harn_protocol::ThreadRole::User,
        id: ThreadId::try_new("thr_default").unwrap(),
        workspace_id: seed.workspace,
        parent_thread_id: None,
        provider_instance_id: seed.provider,
        model_id: None,
        permission_mode: None,
        provider_session_id: None,
        title: "Defaults".to_owned(),
        created_at_ms: 1_400,
    };
    for (model, mode) in [(Some(""), None), (None, Some("  "))] {
        let invalid = NewThread {
            model_id: model.map(str::to_owned),
            permission_mode: mode.map(str::to_owned),
            ..thread.clone()
        };
        assert!(matches!(
            store.create_thread(None, invalid).await,
            Err(StoreError::ConstraintViolation { .. })
        ));
    }
    let created = store.create_thread(None, thread).await.unwrap();
    let stored = store.get_thread(&created.id).await.unwrap().unwrap();
    assert_eq!((stored.model_id, stored.permission_mode), (None, None));
    store.close().await.unwrap();
}

#[tokio::test]
async fn thread_session_and_token_usage_persist_across_reopen() {
    let temp = TempDbDir::new("store-thr-upd");
    let db_path = temp.db_path();
    let store = TursoStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    store
        .update_thread_provider_session(&seed.thread, "codex_session_abc")
        .await
        .unwrap();
    store
        .add_thread_token_usage(&seed.thread, 1_000, 250)
        .await
        .unwrap();
    store
        .add_thread_token_usage(&seed.thread, 500, 125)
        .await
        .unwrap();

    let missing_thr = ThreadId::try_new("thr_missing").unwrap();
    assert!(matches!(
        store
            .update_thread_provider_session(&missing_thr, "sid")
            .await,
        Err(StoreError::NotFound { .. })
    ));
    assert!(matches!(
        store.add_thread_token_usage(&missing_thr, 1, 1).await,
        Err(StoreError::NotFound { .. })
    ));
    store.close().await.unwrap();

    let reopened = TursoStore::open(&db_path).await.unwrap();
    let thr = reopened.get_thread(&seed.thread).await.unwrap().unwrap();
    assert_eq!(
        thr.provider_session_id.as_deref(),
        Some("codex_session_abc")
    );
    assert_eq!(thr.total_input_tokens, 1_500);
    assert_eq!(thr.total_output_tokens, 375);
    reopened.close().await.unwrap();
}

async fn append_text_event(
    store: &TursoStore,
    thread_id: &ThreadId,
    kind: EventKind,
    text: &str,
    created_at_ms: i64,
) -> EventSeq {
    let payload = match kind {
        EventKind::UserMessage => EventPayload::UserMessage(UserMessageEvent {
            client_request_id: None,
            text: text.to_owned(),
            context: None,
        }),
        EventKind::AssistantMessage => EventPayload::AssistantMessage(AssistantMessageEvent {
            incomplete: false,
            item_id: format!("msg_{created_at_ms}"),
            text: text.to_owned(),
            phase: None,
        }),
        other => panic!("unsupported test text event kind: {other:?}"),
    };
    store
        .append_event(NewEvent {
            thread_id: thread_id.clone(),
            turn_id: None,
            payload,
            created_at_ms,
        })
        .await
        .expect("event append should succeed")
}

#[tokio::test]
async fn zero_length_thread_pages_skip_sql_even_before_migration() {
    let temp = TempDbDir::new("empty-pages");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    let id = ThreadId::try_new("empty").unwrap();
    assert!(
        store
            .list_thread_events(&id, None, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list_thread_events_before(&id, None, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list_thread_events_before(&id, Some(EventSeq::new(5)), 0)
            .await
            .unwrap()
            .is_empty()
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn thread_and_workspace_event_queries_filter_correctly() {
    let temp = TempDbDir::new("store-events");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let ws2 = WorkspaceId::try_new("ws_2").unwrap();
    store
        .create_workspace(NewWorkspace {
            id: ws2.clone(),
            project_id: seed.project.clone(),
            parent_workspace_id: None,
            name: "second".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/repos/harn/second".to_owned(),
            branch_or_change: "local".to_owned(),
            base_ref: "master".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 1,
            created_at_ms: 1_500,
        })
        .await
        .unwrap();
    let thr2 = ThreadId::try_new("thr_2").unwrap();
    store
        .create_thread(
            None,
            NewThread {
                role: harn_protocol::ThreadRole::User,
                id: thr2.clone(),
                workspace_id: ws2.clone(),
                parent_thread_id: None,
                provider_instance_id: seed.provider.clone(),
                model_id: Some("gpt-5-codex".to_owned()),
                permission_mode: Some("auto".to_owned()),
                provider_session_id: None,
                title: "Second thread".to_owned(),
                created_at_ms: 1_600,
            },
        )
        .await
        .unwrap();

    let s1 = append_text_event(&store, &seed.thread, EventKind::UserMessage, "t1-a", 2_001).await;
    let s2 = append_text_event(&store, &thr2, EventKind::UserMessage, "t2-a", 2_002).await;
    let s3 = append_text_event(
        &store,
        &seed.thread,
        EventKind::AssistantMessage,
        "t1-b",
        2_003,
    )
    .await;

    let t1_all = store
        .list_thread_events(&seed.thread, None, 10)
        .await
        .unwrap();
    assert_eq!(t1_all.len(), 2);
    assert_eq!((t1_all[0].seq, t1_all[1].seq), (s1, s3));

    let latest = store
        .list_thread_events_before(&seed.thread, None, 1)
        .await
        .unwrap();
    assert_eq!(latest, t1_all[1..]);
    let descending = store
        .list_thread_events_before(&seed.thread, None, 10)
        .await
        .unwrap();
    assert_eq!(descending, [t1_all[1].clone(), t1_all[0].clone()]);
    let earlier = store
        .list_thread_events_before(&seed.thread, Some(s3), 10)
        .await
        .unwrap();
    assert_eq!(earlier, t1_all[..1]);

    let t1_after = store
        .list_thread_events(&seed.thread, Some(s1), 10)
        .await
        .unwrap();
    assert_eq!(t1_after.len(), 1);
    assert_eq!(t1_after[0].seq, s3);
    assert_eq!(
        store
            .list_thread_events(&seed.thread, None, 0)
            .await
            .unwrap(),
        Vec::new()
    );

    let all_ws = store
        .list_workspace_events_after(EventSeq::ZERO, None, 10)
        .await
        .unwrap();
    assert_eq!(all_ws.len(), 3);
    assert_eq!(
        (
            &all_ws[0].workspace_id,
            &all_ws[1].workspace_id,
            &all_ws[2].workspace_id
        ),
        (&seed.workspace, &ws2, &seed.workspace)
    );

    let ws2_only = store
        .list_workspace_events_after(EventSeq::ZERO, Some(&ws2), 10)
        .await
        .unwrap();
    assert_eq!(ws2_only.len(), 1);
    assert_eq!(
        (ws2_only[0].event.seq, &ws2_only[0].workspace_id),
        (s2, &ws2)
    );
    store.close().await.unwrap();
}

async fn seed_boot_reconcile_threads(
    store: &TursoStore,
    seed: &SeedFixture,
) -> (ThreadId, ThreadId, ThreadId) {
    let make = |id: &str| NewThread {
        role: harn_protocol::ThreadRole::User,
        id: ThreadId::try_new(id).expect("static id valid"),
        workspace_id: seed.workspace.clone(),
        parent_thread_id: None,
        provider_instance_id: seed.provider.clone(),
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("auto".to_owned()),
        provider_session_id: None,
        title: format!("Thread {id}"),
        created_at_ms: 1_500,
    };

    let t_run = store
        .create_thread(None, make("thr_run"))
        .await
        .expect("create thr_run")
        .id;
    let t_dec = store
        .create_thread(None, make("thr_dec"))
        .await
        .expect("create thr_dec")
        .id;
    let t_ready = store
        .create_thread(None, make("thr_ready"))
        .await
        .expect("create thr_ready")
        .id;

    let run_status = ThreadStatus::Running {
        turn_id: TurnId::try_new("trn_run").expect("static id valid"),
    };
    store
        .transition_thread_status(None, &t_run, &ThreadStatus::Idle, run_status)
        .await
        .expect("transition thr_run");

    let trn_dec = TurnId::try_new("trn_dec").expect("static id valid");
    let dec_running = ThreadStatus::Running {
        turn_id: trn_dec.clone(),
    };
    store
        .transition_thread_status(None, &t_dec, &ThreadStatus::Idle, dec_running.clone())
        .await
        .expect("transition thr_dec running");
    store
        .transition_thread_status(
            None,
            &t_dec,
            &dec_running,
            ThreadStatus::NeedsDecision {
                turn_id: trn_dec,
                approval_id: ApprovalId::try_new("apr_dec").expect("static id valid"),
            },
        )
        .await
        .expect("transition thr_dec needs_decision");

    let ready_running = ThreadStatus::Running {
        turn_id: TurnId::try_new("trn_ready").expect("static id valid"),
    };
    store
        .transition_thread_status(None, &t_ready, &ThreadStatus::Idle, ready_running.clone())
        .await
        .expect("transition thr_ready running");
    store
        .transition_thread_status(None, &t_ready, &ready_running, ThreadStatus::Ready)
        .await
        .expect("transition thr_ready ready");

    (t_run, t_dec, t_ready)
}

#[tokio::test]
async fn reconcile_interrupted_threads_on_boot_recovers_running_and_needs_decision_only() {
    let temp = TempDbDir::new("boot-reconcile");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let (t_run, t_dec, t_ready) = seed_boot_reconcile_threads(&store, &seed).await;

    let queue = harn_protocol::ThreadQueue {
        revision: 1,
        paused: false,
        items: vec![harn_protocol::QueuedMessage {
            text: "next".into(),
            context: None,
            reasoning_effort: Some("high".into()),
        }],
    };
    store
        .save_thread_queue(None, &t_run, queue.clone())
        .await
        .unwrap();
    store.close().await.unwrap();
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    assert_eq!(
        store.thread_queues(Some(&t_run)).await.unwrap()[&t_run],
        queue
    );
    let reconciled = store
        .reconcile_interrupted_threads_on_boot("daemon_restarted", "daemon restarted mid-turn")
        .await
        .unwrap()
        .threads;
    assert_eq!(
        store.thread_queues(None).await.unwrap()[&t_run],
        harn_protocol::ThreadQueue {
            paused: true,
            revision: 2,
            ..queue
        }
    );
    let reconciled_ids: Vec<&ThreadId> = reconciled.iter().map(|r| &r.thread_id).collect();
    assert_eq!(reconciled_ids.len(), 2);
    assert!(reconciled_ids.contains(&&t_run) && reconciled_ids.contains(&&t_dec));

    for tid in [&t_run, &t_dec] {
        let thr = store.get_thread(tid).await.unwrap().unwrap();
        assert_eq!(
            thr.status,
            ThreadStatus::Error {
                code: "daemon_restarted".to_owned(),
                message: "daemon restarted mid-turn".to_owned(),
            }
        );
        let events = store.list_thread_events(tid, None, 10).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind(), EventKind::Error);
        assert_eq!(
            events[0].payload,
            EventPayload::Error(ErrorEvent {
                auth_guidance: None,
                code: "daemon_restarted".to_owned(),
                message: "daemon restarted mid-turn".to_owned(),
                transient: false,
                additional_details: None,
                reset_at_ms: None,
                limit_mb: None,
                install_hint: None,
            })
        );
    }

    assert_eq!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .status,
        ThreadStatus::Idle
    );
    assert_eq!(
        store.get_thread(&t_ready).await.unwrap().unwrap().status,
        ThreadStatus::Ready
    );
    assert_eq!(
        store.focus_counts().await.unwrap(),
        FocusCounts {
            needs_decision: 0,
            ready: 1,
            error: 2,
        }
    );
    assert_eq!(
        store
            .reconcile_interrupted_threads_on_boot("daemon_restarted", "daemon restarted mid-turn")
            .await
            .unwrap()
            .threads,
        Vec::new()
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn atomic_status_and_usage_event_transactions_commit_and_roll_back_cleanly() {
    let temp = TempDbDir::new("atomic-tx");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let turn = TurnId::try_new("trn_atomic_1").unwrap();
    let running = ThreadStatus::Running {
        turn_id: turn.clone(),
    };
    let mk_event = |payload: EventPayload, ts| NewEvent {
        thread_id: seed.thread.clone(),
        turn_id: Some(turn.clone()),
        payload,
        created_at_ms: ts,
    };

    store
        .transition_thread_status(None, &seed.thread, &ThreadStatus::Idle, running.clone())
        .await
        .unwrap();

    // 1. Mismatched event thread_id must not increment thread totals or advance seq.
    let bad_usage_err = store
        .record_thread_usage_with_event(
            &seed.thread,
            100,
            25,
            NewEvent {
                thread_id: ThreadId::try_new("thr_other").unwrap(),
                turn_id: Some(turn.clone()),
                payload: EventPayload::UsageReported(UsageReportedEvent {
                    provider_session_id: None,
                    usage: UsageReport {
                        scope: UsageScope::Cumulative,
                        input_tokens: Some(100),
                        ..UsageReport::default()
                    },
                    delta_input_tokens: 100,
                    delta_output_tokens: 25,
                }),
                created_at_ms: 1_000,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_usage_err,
        StoreError::ConstraintViolation { .. }
    ));
    let before = store.get_thread(&seed.thread).await.unwrap().unwrap();
    assert_eq!(
        (before.total_input_tokens, before.total_output_tokens),
        (0, 0)
    );
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::ZERO);

    // 2. Successful atomic usage update commits both totals and event in one transaction.
    let usage_seq = store
        .record_thread_usage_with_event(
            &seed.thread,
            150,
            40,
            mk_event(
                EventPayload::UsageReported(UsageReportedEvent {
                    provider_session_id: None,
                    usage: UsageReport {
                        scope: UsageScope::Cumulative,
                        input_tokens: Some(150),
                        ..UsageReport::default()
                    },
                    delta_input_tokens: 150,
                    delta_output_tokens: 40,
                }),
                1_100,
            ),
        )
        .await
        .unwrap();
    assert_eq!(usage_seq, EventSeq::new(1));
    let mid = store.get_thread(&seed.thread).await.unwrap().unwrap();
    assert_eq!((mid.total_input_tokens, mid.total_output_tokens), (150, 40));

    // 3. Mismatched CAS status must not append the terminal event or advance seq.
    let cas_err = store
        .transition_thread_status_with_event(ThreadTransitionCommit {
            worker_effect: None,
            thread_id: seed.thread.clone(),
            expected: ThreadStatus::Idle,
            next: ThreadStatus::Ready,
            event: mk_event(
                EventPayload::TurnCompleted(TurnCompletedEvent {
                    turn_id: turn.clone(),
                    duration_ms: None,
                }),
                1_200,
            ),
            queue: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(cas_err, StoreError::InvalidStateTransition { .. }));
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(1));

    // 4. Successful atomic terminal transition commits both Ready status and TurnCompleted event.
    let done_seq = store
        .transition_thread_status_with_event(ThreadTransitionCommit {
            worker_effect: None,
            thread_id: seed.thread.clone(),
            expected: running,
            next: ThreadStatus::Ready,
            event: mk_event(
                EventPayload::TurnCompleted(TurnCompletedEvent {
                    turn_id: turn.clone(),
                    duration_ms: None,
                }),
                1_300,
            ),
            queue: None,
        })
        .await
        .unwrap();
    assert_eq!(done_seq, EventSeq::new(2));
    assert_eq!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .status,
        ThreadStatus::Ready
    );
    let events = store
        .list_thread_events(&seed.thread, None, 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind(), EventKind::UsageReported);
    assert_eq!(events[1].kind(), EventKind::TurnCompleted);
    store.close().await.unwrap();
}
