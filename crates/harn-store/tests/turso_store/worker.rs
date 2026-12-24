//! Exercises dispatch, claim and recovery invariants against live Turso.

use harn_protocol::{
    AutoWakeHold, DispatchOrigin, DriverKind, EventPayload, EventSeq, ProviderInstanceId, ThreadId,
    ThreadStatus, TurnCompletedEvent, TurnId, WorkerAccess, WorkerBatchId, WorkerBatchSummary,
    WorkerCancelReason, WorkerDeliveryState, WorkerOutcomeKind, WorkerResultSummary, WorkerRunId,
    WorkerRunOutcome, WorkerRunStatus, WorkerRunSummary, WorkerWakeEvent, WorkerWakeItem,
    WorkerWakeMode, WorkspaceId,
};
use harn_store::{
    NewEvent, NewProviderInstance, NewWorkerBatch, NewWorkerRun, Store, StoreError,
    ThreadTransitionCommit, TursoStore, WakeClaimMode, WorkerCommitEffect, WorkerDispatch,
    WorkerThreadTarget,
};

use super::common::{SeedFixture, TempDbDir, open_raw_turso, seed_minimal_chain};

async fn fixture() -> (TursoStore, SeedFixture) {
    let store = TursoStore::open(":memory:")
        .await
        .expect("the isolated test store needs no filesystem access");
    store
        .migrate()
        .await
        .expect("the initial schema supports in-memory databases");
    let seed = seed_minimal_chain(&store).await;
    (store, seed)
}

fn request(seed: &SeedFixture, key: &str, names: &[&str]) -> NewWorkerBatch {
    NewWorkerBatch {
        new_workspaces: vec![],
        batch_id: WorkerBatchId::try_new(key).expect("fixture keys are valid batch IDs"),
        parent_thread_id: seed.thread.clone(),
        origin: DispatchOrigin::Explicit,
        wake_mode: WorkerWakeMode::Auto,
        request_key: key.into(),
        request_hash: format!("hash-{key}"),
        created_at_ms: 2000,
        runs: names
            .iter()
            .map(|name| NewWorkerRun {
                run_id: WorkerRunId::try_new(format!("run-{name}"))
                    .expect("fixture names yield valid run IDs"),
                child_turn_id: TurnId::try_new(format!("turn-{name}"))
                    .expect("fixture names yield valid turn IDs"),
                target: WorkerThreadTarget::NewThread {
                    workspace_id: seed.workspace.clone(),
                    thread_id: ThreadId::try_new(*name).expect("fixture names are valid child IDs"),
                    provider_instance_id: seed.provider.clone(),
                    model_id: None,
                    permission_mode: Some("read-only".into()),
                    title: name.to_string(),
                },
                brief: format!("review {name}"),
                brief_preview: "review".into(),
                paths: vec!["src".into()],
                workspace: harn_protocol::WorkerRunWorkspace::Inherit,
                write_access: harn_protocol::WorkerWriteAccess::ReadOnly,
            })
            .collect(),
    }
}

async fn dispatch(store: &TursoStore, request: NewWorkerBatch) -> WorkerBatchSummary {
    let fresh: Vec<_> = request
        .runs
        .iter()
        .map(|run| matches!(run.target, WorkerThreadTarget::NewThread { .. }))
        .collect();
    let WorkerDispatch::Created {
        batch,
        events,
        created_threads,
        reused_threads,
        ..
    } = store
        .dispatch_worker_batch(request)
        .await
        .expect("the prepared fixture has launchable targets")
    else {
        panic!("first dispatch must create a batch");
    };
    assert_eq!(events.len(), batch.runs.len() + 1);
    let mut created = created_threads.iter();
    let mut reused = reused_threads.iter();
    for ((event, run), is_new) in events.iter().zip(&batch.runs).zip(fresh) {
        assert_eq!(Some(&event.thread_id), run.worker_thread_id.as_ref());
        assert_eq!(event.turn_id.as_ref(), Some(&run.child_turn_id));
        assert!(
            matches!(&event.payload, EventPayload::WorkerBrief(brief) if brief.run_id == run.run_id)
        );
        let child = store
            .get_thread(&event.thread_id)
            .await
            .expect("dispatch returns readable child threads")
            .expect("the committed child must exist");
        let reserved = if is_new {
            created.next()
        } else {
            reused.next()
        };
        assert_eq!(reserved, Some(&child));
        assert_eq!(child.role.dispatch_depth(), 1);
        assert_eq!(
            child.status,
            ThreadStatus::Running {
                turn_id: run.child_turn_id.clone()
            }
        );
    }
    assert!(created.next().is_none() && reused.next().is_none());
    let parent = events
        .last()
        .expect("a dispatch always includes the parent event");
    assert_eq!(parent.thread_id, batch.parent_thread_id);
    assert!(
        matches!(&parent.payload, EventPayload::WorkerDispatched(event)
        if event.batch_id == batch.batch_id && event.runs.len() == batch.runs.len())
    );
    let persisted = store
        .list_events_after(EventSeq::new(events[0].seq.as_i64() - 1), events.len())
        .await
        .expect("committed events are visible on the read connection");
    assert_eq!(events, persisted);
    batch
}

fn settlement(run: &WorkerRunSummary) -> ThreadTransitionCommit {
    let child = run
        .worker_thread_id
        .clone()
        .expect("the fixture child has not been removed");
    let turn = run.child_turn_id.clone();
    ThreadTransitionCommit {
        thread_id: child.clone(),
        expected: ThreadStatus::Running {
            turn_id: turn.clone(),
        },
        next: ThreadStatus::Idle,
        event: NewEvent {
            thread_id: child,
            turn_id: Some(turn.clone()),
            created_at_ms: 3000,
            payload: EventPayload::TurnCompleted(TurnCompletedEvent {
                turn_id: turn.clone(),
                duration_ms: None,
            }),
        },
        queue: None,
        worker_effect: Some(WorkerCommitEffect::SettleRun {
            run_id: run.run_id.clone(),
            expected_child_turn_id: turn,
            settled_at_ms: 3000,
            outcome: WorkerRunOutcome::Completed {
                changes: harn_protocol::WorkerChangeReport::NotTracked,
                summary: WorkerResultSummary::Empty,
                usage: None,
            },
        }),
    }
}

fn claim(
    batch: &WorkerBatchSummary,
    turn: &TurnId,
    runs: &[WorkerRunSummary],
    mode: WakeClaimMode,
) -> ThreadTransitionCommit {
    ThreadTransitionCommit {
        thread_id: batch.parent_thread_id.clone(),
        expected: ThreadStatus::Idle,
        next: ThreadStatus::Running {
            turn_id: turn.clone(),
        },
        event: NewEvent {
            thread_id: batch.parent_thread_id.clone(),
            turn_id: Some(turn.clone()),
            created_at_ms: 4000,
            payload: EventPayload::WorkerWake(WorkerWakeEvent {
                runs: runs
                    .iter()
                    .map(|run| WorkerWakeItem {
                        workspace: run.workspace.clone(),
                        changes: harn_protocol::WorkerChangeReport::NotTracked,
                        batch_id: batch.batch_id.clone(),
                        run_id: run.run_id.clone(),
                        worker_thread_id: run.worker_thread_id.clone(),
                        child_turn_id: run.child_turn_id.clone(),
                        outcome_kind: WorkerOutcomeKind::Completed,
                        summary: "done".into(),
                    })
                    .collect(),
            }),
        },
        queue: None,
        worker_effect: Some(WorkerCommitEffect::ClaimWake {
            mode,
            run_ids: runs.iter().map(|run| run.run_id.clone()).collect(),
        }),
    }
}

#[tokio::test]
async fn dispatch_replays_before_busy_checks_and_rolls_back_every_reservation() {
    let (store, seed) = fixture().await;
    let original = request(&seed, "one", &["a", "b"]);
    let batch = dispatch(&store, original.clone()).await;
    let mut retry = original.clone();
    retry.batch_id = WorkerBatchId::try_new("retry").unwrap();
    assert_eq!(
        store.dispatch_worker_batch(retry.clone()).await.unwrap(),
        WorkerDispatch::Replayed(batch.clone())
    );
    retry.request_hash = "changed".into();
    assert!(matches!(
        store.dispatch_worker_batch(retry).await,
        Err(StoreError::InvalidStateTransition { .. })
    ));
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(3));
    let a = &batch.runs[0];
    let b = &batch.runs[1];
    store
        .transition_thread_status_with_event(settlement(a))
        .await
        .unwrap();
    let mut followup = request(&seed, "two", &["c", "again", "busy"]);
    followup.runs[1].target =
        WorkerThreadTarget::ExistingWorker(a.worker_thread_id.clone().unwrap());
    followup.runs[2].target =
        WorkerThreadTarget::ExistingWorker(b.worker_thread_id.clone().unwrap());
    assert!(matches!(
        store.dispatch_worker_batch(followup.clone()).await,
        Err(StoreError::InvalidStateTransition { .. })
    ));
    assert!(
        store
            .get_worker_batch(&followup.batch_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(store.list_threads(None).await.unwrap().len(), 3);
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(4));
    assert_eq!(
        store
            .get_thread(a.worker_thread_id.as_ref().unwrap())
            .await
            .unwrap()
            .unwrap()
            .status,
        ThreadStatus::Idle
    );
    followup.runs.pop();
    let reused = dispatch(&store, followup).await;
    assert_eq!(reused.runs[1].worker_thread_id, a.worker_thread_id);
    assert_eq!(
        store
            .get_worker_batch(&batch.batch_id)
            .await
            .unwrap()
            .unwrap()
            .runs[0]
            .child_turn_id,
        a.child_turn_id
    );
    assert_eq!(
        store
            .list_worker_batches(Some(&seed.thread), Some(&seed.workspace))
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        store
            .list_worker_batches(None, Some(&WorkspaceId::try_new("other").unwrap()))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list_worker_batches(a.worker_thread_id.as_ref(), None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn agent_turn_keys_are_independent_of_explicit_and_other_turns() {
    let (store, seed) = fixture().await;
    dispatch(&store, request(&seed, "shared", &["a"])).await;
    for id in ["first", "second"] {
        let mut req = request(&seed, id, &[id]);
        req.request_key = "shared".into();
        req.origin = DispatchOrigin::AgentTurn {
            source_turn_id: TurnId::try_new(id).unwrap(),
        };
        let batch = dispatch(&store, req.clone()).await;
        assert_eq!(
            store.dispatch_worker_batch(req.clone()).await.unwrap(),
            WorkerDispatch::Replayed(batch)
        );
        req.request_hash = "different".into();
        assert!(matches!(
            store.dispatch_worker_batch(req).await,
            Err(StoreError::InvalidStateTransition { .. })
        ));
    }
    assert_eq!(
        store.list_worker_batches(None, None).await.unwrap().len(),
        3
    );
}

#[tokio::test]
async fn effects_reject_stale_turns_and_partially_claim_only_settled_runs() {
    let (store, seed) = fixture().await;
    let batch = dispatch(&store, request(&seed, "batch", &["a", "b"])).await;
    let mut stale = settlement(&batch.runs[0]);
    if let Some(WorkerCommitEffect::SettleRun {
        expected_child_turn_id,
        ..
    }) = &mut stale.worker_effect
    {
        *expected_child_turn_id = batch.runs[1].child_turn_id.clone();
    }
    assert!(
        store
            .transition_thread_status_with_event(stale)
            .await
            .is_err()
    );
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(3));
    store
        .transition_thread_status_with_event(settlement(&batch.runs[0]))
        .await
        .unwrap();
    let parent = &seed.thread;
    let turn = TurnId::try_new("wake").unwrap();
    assert!(store.has_active_auto_workers(parent).await.unwrap());
    assert!(
        store
            .list_ready_auto_worker_batches(parent)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .transition_thread_status_with_event(claim(
                &batch,
                &turn,
                &batch.runs,
                WakeClaimMode::PendingOnly
            ))
            .await
            .is_err()
    );
    assert_eq!(store.latest_event_seq().await.unwrap(), EventSeq::new(4));
    store
        .transition_thread_status_with_event(claim(
            &batch,
            &turn,
            &batch.runs[..1],
            WakeClaimMode::PendingOnly,
        ))
        .await
        .unwrap();
    assert!(
        store
            .confirm_worker_wake_submitted(parent, &TurnId::try_new("stale").unwrap())
            .await
            .is_err()
    );
    store
        .confirm_worker_wake_submitted(parent, &turn)
        .await
        .unwrap();
    let state = store
        .get_worker_batch(&batch.batch_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        &state.runs[0].status,
        WorkerRunStatus::Settled {
            delivery: WorkerDeliveryState::Submitted { parent_turn_id },
            ..
        } if *parent_turn_id == turn
    ));
    assert_eq!(state.runs[1].status, WorkerRunStatus::Running);
    store
        .transition_thread_status_with_event(settlement(&batch.runs[1]))
        .await
        .unwrap();
    assert!(!store.has_active_auto_workers(parent).await.unwrap());
    assert_eq!(
        store
            .list_ready_auto_worker_batches(parent)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store.get_thread(parent).await.unwrap().unwrap().status,
        ThreadStatus::Running { turn_id: turn }
    );
}

#[tokio::test]
async fn unsent_and_uncertain_attempts_hold_the_parent_without_changing_status() {
    let (store, seed) = fixture().await;
    let parent = &seed.thread;
    let batch = dispatch(&store, request(&seed, "deliver", &["a", "b"])).await;
    for run in &batch.runs {
        store
            .transition_thread_status_with_event(settlement(run))
            .await
            .unwrap();
    }
    let first = TurnId::try_new("first").unwrap();
    store
        .transition_thread_status_with_event(claim(
            &batch,
            &first,
            &batch.runs[..1],
            WakeClaimMode::PendingOnly,
        ))
        .await
        .unwrap();
    store
        .release_worker_wake_claim(parent, &first, AutoWakeHold::Hold)
        .await
        .unwrap();
    let held = store.get_thread(parent).await.unwrap().unwrap();
    assert!(held.hold_auto_wake);
    assert_eq!(held.status.active_turn_id(), Some(&first));
    assert_eq!(
        store
            .list_ready_auto_worker_batches(parent)
            .await
            .unwrap()
            .len(),
        1
    );
    store
        .transition_thread_status(None, parent, &held.status, ThreadStatus::Idle)
        .await
        .unwrap();
    store
        .set_thread_hold_auto_wake(parent, AutoWakeHold::Clear, 5000)
        .await
        .unwrap();
    let second = TurnId::try_new("second").unwrap();
    store
        .transition_thread_status_with_event(claim(
            &batch,
            &second,
            &batch.runs[..1],
            WakeClaimMode::PendingOnly,
        ))
        .await
        .unwrap();
    store
        .mark_worker_wake_uncertain(parent, &second)
        .await
        .unwrap();
    assert!(
        store
            .get_thread(parent)
            .await
            .unwrap()
            .unwrap()
            .hold_auto_wake
    );
    assert!(
        store
            .list_ready_auto_worker_batches(parent)
            .await
            .unwrap()
            .is_empty()
    );
    let state = store
        .get_worker_batch(&batch.batch_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        &state.runs[0].status,
        WorkerRunStatus::Settled {
            delivery: WorkerDeliveryState::UncertainDelivery { parent_turn_id },
            ..
        } if *parent_turn_id == second
    ));
    assert!(matches!(
        state.runs[1].status,
        WorkerRunStatus::Settled {
            delivery: WorkerDeliveryState::Pending,
            ..
        }
    ));
}

#[tokio::test]
async fn retry_claim_requires_the_confirmed_uncertain_attempt_and_accepts_pending_siblings() {
    let (store, seed) = fixture().await;
    let batch = dispatch(&store, request(&seed, "retry", &["pending", "uncertain"])).await;
    for run in &batch.runs {
        store
            .transition_thread_status_with_event(settlement(run))
            .await
            .unwrap();
    }
    let parent = &seed.thread;
    let attempt = TurnId::try_new("lost").unwrap();
    store
        .transition_thread_status_with_event(claim(
            &batch,
            &attempt,
            &batch.runs[1..],
            WakeClaimMode::PendingOnly,
        ))
        .await
        .unwrap();
    store
        .mark_worker_wake_uncertain(parent, &attempt)
        .await
        .unwrap();
    store
        .transition_thread_status(
            None,
            parent,
            &ThreadStatus::Running {
                turn_id: attempt.clone(),
            },
            ThreadStatus::Idle,
        )
        .await
        .unwrap();

    let retry = TurnId::try_new("retry").unwrap();
    let before = store.latest_event_seq().await.unwrap();
    for mode in [
        WakeClaimMode::PendingOnly,
        WakeClaimMode::RetryUncertain {
            attempt_turn_id: TurnId::try_new("wrong").unwrap(),
        },
    ] {
        assert!(matches!(
            store
                .transition_thread_status_with_event(claim(&batch, &retry, &batch.runs, mode))
                .await,
            Err(StoreError::InvalidStateTransition { .. })
        ));
        assert_eq!(store.latest_event_seq().await.unwrap(), before);
    }
    let mode = WakeClaimMode::RetryUncertain {
        attempt_turn_id: attempt,
    };
    store
        .transition_thread_status_with_event(claim(&batch, &retry, &batch.runs, mode))
        .await
        .unwrap();
    let claimed = store
        .get_worker_batch(&batch.batch_id)
        .await
        .unwrap()
        .unwrap();
    assert!(claimed.runs.iter().all(|run| matches!(
        &run.status,
        WorkerRunStatus::Settled {
            delivery: WorkerDeliveryState::Claimed { parent_turn_id }, ..
        } if *parent_turn_id == retry
    )));
    store
        .confirm_worker_wake_submitted(parent, &retry)
        .await
        .unwrap();
    let submitted = store
        .get_worker_batch(&batch.batch_id)
        .await
        .unwrap()
        .unwrap();
    assert!(submitted.runs.iter().all(|run| matches!(
        &run.status,
        WorkerRunStatus::Settled {
            delivery: WorkerDeliveryState::Submitted { parent_turn_id }, ..
        } if *parent_turn_id == retry
    )));
}

#[tokio::test]
async fn teardown_reports_each_changed_batch_once_even_when_parent_and_children_overlap() {
    let (store, seed) = fixture().await;
    let second = dispatch(&store, request(&seed, "z", &["a", "b"])).await;
    let first = dispatch(&store, request(&seed, "a", &["c", "d"])).await;
    let done = dispatch(&store, request(&seed, "done", &["settled"])).await;
    store
        .transition_thread_status_with_event(settlement(&done.runs[0]))
        .await
        .unwrap();
    let ids = [
        second.runs[0].worker_thread_id.clone().unwrap(),
        seed.thread.clone(),
    ];
    let affected = store
        .settle_worker_runs_for_threads(&ids, WorkerCancelReason::WorkspaceRemoved, 3000)
        .await
        .unwrap();
    assert_eq!(affected.len(), 2);
    assert_eq!(affected[0].batch_id, first.batch_id);
    assert_eq!(affected[1].batch_id, second.batch_id);
    for run in affected.iter().flat_map(|batch| &batch.runs) {
        assert!(matches!(
            run.status,
            WorkerRunStatus::Settled {
                outcome: WorkerRunOutcome::Cancelled {
                    reason: WorkerCancelReason::WorkspaceRemoved
                },
                ..
            }
        ));
    }
    let parent = store.get_thread(&seed.thread).await.unwrap().unwrap();
    assert!(parent.hold_auto_wake);
    assert_eq!(parent.updated_at_ms, 3000);
    assert!(
        store
            .settle_worker_runs_for_threads(&ids, WorkerCancelReason::WorkspaceRemoved, 4000)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.get_thread(&seed.thread).await.unwrap().unwrap(),
        parent
    );
}

#[tokio::test]
async fn teardown_preserves_history_after_child_and_account_deletion() {
    let (store, mut seed) = fixture().await;
    seed.provider = ProviderInstanceId::try_new("worker").unwrap();
    let provider = store
        .create_provider_instance(NewProviderInstance {
            id: seed.provider.clone(),
            driver_kind: DriverKind::Qwen,
            label: "reviewer".into(),
            system_prompt: None,
            worker_access: Default::default(),
            isolation: harn_protocol::HomeIsolation::HostDefault,
            created_at_ms: 1000,
        })
        .await
        .unwrap();
    assert!(provider.worker_access == WorkerAccess::Enabled);
    store
        .update_provider_instance(harn_store::UpdateProviderInstance {
            instance_id: seed.provider.clone(),
            expected_revision: 1,
            label: provider.label.clone(),
            system_prompt: None,
            worker_access: WorkerAccess::Disabled,
            updated_at_ms: 1500,
        })
        .await
        .unwrap();
    assert!(
        store
            .get_provider_instance(&seed.provider)
            .await
            .unwrap()
            .unwrap()
            .worker_access
            == WorkerAccess::Disabled
    );
    let mut req = request(&seed, "remove", &["a", "b"]);
    req.wake_mode = WorkerWakeMode::Manual;
    assert!(store.dispatch_worker_batch(req.clone()).await.is_err());
    store
        .update_provider_instance(harn_store::UpdateProviderInstance {
            instance_id: seed.provider.clone(),
            expected_revision: 2,
            label: provider.label.clone(),
            system_prompt: None,
            worker_access: WorkerAccess::Enabled,
            updated_at_ms: 1800,
        })
        .await
        .unwrap();
    let batch = dispatch(&store, req).await;
    assert!(!store.has_active_auto_workers(&seed.thread).await.unwrap());
    let child = batch.runs[0].worker_thread_id.as_ref().unwrap();
    let affected = store
        .settle_worker_runs_for_threads(
            std::slice::from_ref(child),
            WorkerCancelReason::WorkspaceRemoved,
            3000,
        )
        .await
        .unwrap();
    assert_eq!(
        affected,
        [store
            .get_worker_batch(&batch.batch_id)
            .await
            .unwrap()
            .unwrap()]
    );
    assert_eq!(affected[0].runs[1].status, WorkerRunStatus::Running);
    assert!(
        !store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .hold_auto_wake
    );
    let affected = store
        .settle_worker_runs_for_threads(
            std::slice::from_ref(&seed.thread),
            WorkerCancelReason::ParentRemoved,
            3100,
        )
        .await
        .unwrap();
    assert_eq!(
        affected,
        [store
            .get_worker_batch(&batch.batch_id)
            .await
            .unwrap()
            .unwrap()]
    );
    assert!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .hold_auto_wake
    );
    for run in &batch.runs {
        store
            .transition_thread_status(
                None,
                run.worker_thread_id.as_ref().unwrap(),
                &ThreadStatus::Running {
                    turn_id: run.child_turn_id.clone(),
                },
                ThreadStatus::Idle,
            )
            .await
            .unwrap();
        store
            .delete_idle_thread(run.worker_thread_id.as_ref().unwrap())
            .await
            .unwrap();
    }
    store
        .delete_provider_instance(&seed.provider, 3)
        .await
        .unwrap();
    let history = store
        .get_worker_batch(&batch.batch_id)
        .await
        .unwrap()
        .unwrap();
    for (run, expected) in history.runs.iter().zip([
        WorkerCancelReason::WorkspaceRemoved,
        WorkerCancelReason::ParentRemoved,
    ]) {
        assert!(run.worker_thread_id.is_none());
        assert!(run.provider.instance_id == seed.provider);
        assert_eq!(run.provider.driver_kind, DriverKind::Qwen);
        assert_eq!(run.provider.label, "reviewer");
        assert!(matches!(
            run.status,
            WorkerRunStatus::Settled {
                outcome: WorkerRunOutcome::Cancelled { reason },
                ..
            } if reason == expected
        ));
    }
}

#[tokio::test]
async fn boot_without_active_threads_settles_orphans_and_holds_pending_and_uncertain_results() {
    let (store, seed) = fixture().await;
    let batch = dispatch(
        &store,
        request(&seed, "boot", &["claimed", "pending", "orphan"]),
    )
    .await;
    for run in &batch.runs[..2] {
        store
            .transition_thread_status_with_event(settlement(run))
            .await
            .unwrap();
    }
    let turn = TurnId::try_new("abandoned").unwrap();
    store
        .transition_thread_status_with_event(claim(
            &batch,
            &turn,
            &batch.runs[..1],
            WakeClaimMode::PendingOnly,
        ))
        .await
        .unwrap();
    // Reproduce a crash between independent thread and worker writes.
    for thread in store.list_threads(None).await.unwrap() {
        if thread.status.active_turn_id().is_some() {
            store
                .transition_thread_status(None, &thread.id, &thread.status, ThreadStatus::Idle)
                .await
                .unwrap();
        }
    }
    let before = store.latest_event_seq().await.unwrap();
    let boot = store
        .reconcile_interrupted_threads_on_boot("custom_restart", "restart")
        .await
        .unwrap();
    assert!(boot.threads.is_empty());
    assert_eq!(
        (
            boot.failed_runs,
            boot.uncertain_deliveries,
            boot.held_parents
        ),
        (1, 1, 1)
    );
    assert_eq!(store.latest_event_seq().await.unwrap(), before);
    let recovered = store
        .get_worker_batch(&batch.batch_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        &recovered.runs[0].status,
        WorkerRunStatus::Settled {
            delivery: WorkerDeliveryState::UncertainDelivery { parent_turn_id },
            ..
        } if *parent_turn_id == turn
    ));
    assert!(matches!(
        recovered.runs[1].status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Completed { .. },
            delivery: WorkerDeliveryState::Pending,
            ..
        }
    ));
    assert!(matches!(
        &recovered.runs[2].status,
        WorkerRunStatus::Settled {
            outcome: WorkerRunOutcome::Failed { code, .. },
            ..
        } if code == "custom_restart"
    ));
    assert!(
        store
            .get_thread(&seed.thread)
            .await
            .unwrap()
            .unwrap()
            .hold_auto_wake
    );
    assert_eq!(
        store
            .reconcile_interrupted_threads_on_boot("daemon_restarted", "restart")
            .await
            .unwrap(),
        Default::default()
    );
}

#[tokio::test]
async fn boot_with_active_threads_holds_only_automatic_results() {
    for mode in [WorkerWakeMode::Manual, WorkerWakeMode::Auto] {
        let (store, seed) = fixture().await;
        let mut req = request(&seed, "boot", &["active"]);
        req.wake_mode = mode;
        dispatch(&store, req).await;
        let boot = store
            .reconcile_interrupted_threads_on_boot("daemon_restarted", "restart")
            .await
            .unwrap();
        assert_eq!(boot.threads.len(), 1);
        assert_eq!(boot.failed_runs, 1);
        assert_eq!(
            store
                .get_thread(&seed.thread)
                .await
                .unwrap()
                .unwrap()
                .hold_auto_wake,
            mode == WorkerWakeMode::Auto
        );
    }
}

#[tokio::test]
async fn schema_enforces_strict_rows_both_partial_keys_and_one_active_child() {
    let temp = TempDbDir::new("worker-schema");
    let path = temp.db_path();
    let store = TursoStore::open(&path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    dispatch(&store, request(&seed, "shared", &["child"])).await;
    store.close().await.unwrap();
    let (_db, conn) = open_raw_turso(&path).await;
    let insert = "INSERT INTO worker_batches
        (id,parent_thread_id,source_turn_id,request_key,request_hash,created_at_ms)
        VALUES (?1,'thr_1',?2,'shared','hash',0)";
    for (id, source) in [("first", "turn"), ("second", "another")] {
        conn.execute(insert, (id, source)).await.unwrap();
    }
    for source in [None, Some("turn")] {
        let err = conn
            .execute(insert, ("duplicate", source))
            .await
            .unwrap_err();
        assert!(matches!(err, turso::Error::Constraint(_)), "{err}");
    }
    let insert_run = "INSERT INTO worker_runs
        (id,batch_id,ordinal,worker_thread_id,child_turn_id,provider_instance_id,provider_driver_kind,
         provider_label,brief,state,created_at_ms,write_access,workspace_mode)
        VALUES ('other','first',0,'child','new-turn','account','codex','label','task','running',0,'read_only','inherit')";
    assert!(matches!(
        conn.execute(insert_run, ()).await,
        Err(turso::Error::Constraint(_))
    ));
    for sql in [
        "UPDATE worker_batches SET wake_mode='invalid'",
        "UPDATE worker_batches SET created_at_ms='bad'",
        "UPDATE worker_runs SET workspace_mode='isolated'",
        "UPDATE worker_runs SET workspace_mode='other'",
        "UPDATE worker_runs SET workspace_json='{}'",
        "UPDATE worker_runs SET workspace_id='ws_1'",
        "UPDATE worker_runs SET write_access='bad'",
        "UPDATE worker_runs SET ordinal=-1",
        "UPDATE worker_runs SET ordinal='bad'",
        "UPDATE worker_runs SET provider_driver_kind='invalid'",
        "UPDATE worker_runs SET child_turn_id=NULL",
        "UPDATE worker_runs SET state='completed'",
        "UPDATE worker_runs SET outcome_json='{}'",
        "UPDATE worker_runs SET settled_at_ms=1",
        "UPDATE worker_runs SET delivery_state='claimed', delivered_to_turn_id='attempt'",
        "UPDATE threads SET dispatch_depth=-1",
        "UPDATE threads SET hold_auto_wake=2",
        "UPDATE provider_instances SET worker_access='bad'",
    ] {
        assert!(conn.execute(sql, ()).await.is_err(), "accepted {sql}");
    }
    conn.execute(
        "UPDATE worker_runs SET state='completed',outcome_json='{}',settled_at_ms=1",
        (),
    )
    .await
    .unwrap();
    for sql in [
        "UPDATE worker_runs SET delivery_state='claimed'",
        "UPDATE worker_runs SET delivered_to_turn_id='attempt'",
        "UPDATE worker_runs SET delivery_state='invalid', delivered_to_turn_id='attempt'",
    ] {
        assert!(conn.execute(sql, ()).await.is_err(), "accepted {sql}");
    }
    conn.execute(insert_run, ()).await.unwrap();
}

async fn assert_blocked(store: &TursoStore, id: &ThreadId, part: &str) {
    let err = store
        .delete_idle_thread(id)
        .await
        .expect_err("a blocking worker or active turn must preserve the thread");
    assert!(
        matches!(&err,StoreError::InvalidStateTransition{reason,..} if reason.contains(part)),
        "{err}"
    );
}

#[tokio::test]
async fn delete_checks_status_and_paused_queue_contents() {
    use harn_protocol::{ApprovalId, QueuedMessage, ThreadQueue};
    for status in [
        ThreadStatus::Ready,
        ThreadStatus::Error {
            code: "failure".into(),
            message: "failed".into(),
        },
    ] {
        let (store, seed) = fixture().await;
        let id = &seed.thread;
        let turn_id = TurnId::try_new("trn_1").unwrap();
        let running = ThreadStatus::Running {
            turn_id: turn_id.clone(),
        };
        let decision = ThreadStatus::NeedsDecision {
            turn_id,
            approval_id: ApprovalId::try_new("apr_1").unwrap(),
        };
        store
            .transition_thread_status(None, id, &ThreadStatus::Idle, running.clone())
            .await
            .unwrap();
        assert_blocked(&store, id, "active turn").await;
        store
            .transition_thread_status(None, id, &running, decision.clone())
            .await
            .unwrap();
        assert_blocked(&store, id, "approval").await;
        store
            .transition_thread_status(None, id, &decision, running.clone())
            .await
            .unwrap();
        store
            .transition_thread_status(None, id, &running, status)
            .await
            .unwrap();
        for paused in [false, true] {
            store
                .save_thread_queue(
                    None,
                    id,
                    ThreadQueue {
                        revision: 1,
                        paused,
                        items: vec![QueuedMessage {
                            text: "later".into(),
                            context: None,
                            reasoning_effort: None,
                        }],
                    },
                )
                .await
                .unwrap();
            assert_blocked(&store, id, "remove queued messages first").await;
        }
        store
            .save_thread_queue(
                None,
                id,
                ThreadQueue {
                    revision: 2,
                    paused: true,
                    items: vec![],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store.delete_idle_thread(id).await.unwrap().workspace_id,
            seed.workspace
        );
        assert!(store.thread_queues(None).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn delete_checks_both_worker_roles_and_reloads_reused_child_batches() {
    let (store, seed) = fixture().await;
    let batch = dispatch(&store, request(&seed, "z", &["child", "other"])).await;
    let child = batch.runs[0].worker_thread_id.as_ref().unwrap();
    store
        .transition_thread_status_with_event(settlement(&batch.runs[0]))
        .await
        .unwrap();
    assert_blocked(&store, &seed.thread, "1 running worker").await;
    let second = settlement(&batch.runs[1]);
    store
        .transition_thread_status(
            None,
            &second.thread_id,
            &second.expected,
            ThreadStatus::Idle,
        )
        .await
        .unwrap();
    assert_blocked(&store, &second.thread_id, "assignment").await;
    store
        .settle_worker_runs_for_threads(
            &[second.thread_id],
            WorkerCancelReason::WorkspaceRemoved,
            3500,
        )
        .await
        .unwrap();
    assert_blocked(&store, &seed.thread, "Wake now").await;
    let mut req = request(&seed, "a", &["reuse"]);
    req.runs[0].target = WorkerThreadTarget::ExistingWorker(child.clone());
    let reused = dispatch(&store, req).await;
    store
        .transition_thread_status_with_event(settlement(&reused.runs[0]))
        .await
        .unwrap();
    let deleted = store.delete_idle_thread(child).await.unwrap();
    assert_eq!(
        deleted
            .affected_worker_batches
            .iter()
            .map(|b| b.batch_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "z"]
    );
    for b in deleted.affected_worker_batches {
        assert!(b.runs[0].worker_thread_id.is_none());
        assert_eq!(store.get_worker_batch(&b.batch_id).await.unwrap(), Some(b));
    }
}

#[tokio::test]
async fn delete_worker_delivery_matrix_and_sorted_detach() {
    for (mode, hold, states, blocked) in [
        (
            WorkerWakeMode::Manual,
            true,
            ["claimed", "submitted", "submitted"],
            Some("in flight"),
        ),
        (
            WorkerWakeMode::Auto,
            false,
            ["uncertain_delivery", "submitted", "submitted"],
            Some("retry wake"),
        ),
        (WorkerWakeMode::Auto, false, ["submitted"; 3], None),
        (
            WorkerWakeMode::Manual,
            false,
            ["pending", "uncertain_delivery", "submitted"],
            None,
        ),
        (
            WorkerWakeMode::Auto,
            true,
            ["pending", "uncertain_delivery", "submitted"],
            None,
        ),
    ] {
        let dir = TempDbDir::new("delete-delivery");
        let path = dir.db_path();
        let store = TursoStore::open(&path).await.unwrap();
        store.migrate().await.unwrap();
        let seed = seed_minimal_chain(&store).await;
        let mut req = request(&seed, "batch", &["z", "a", "b"]);
        req.wake_mode = mode;
        let batch = dispatch(&store, req).await;
        for run in &batch.runs {
            let commit = settlement(run);
            store
                .transition_thread_status(
                    None,
                    &commit.thread_id,
                    &commit.expected,
                    ThreadStatus::Idle,
                )
                .await
                .unwrap();
            store
                .settle_worker_runs_for_threads(
                    &[commit.thread_id],
                    WorkerCancelReason::WorkspaceRemoved,
                    3000,
                )
                .await
                .unwrap();
        }
        if hold {
            store
                .set_thread_hold_auto_wake(&seed.thread, AutoWakeHold::Hold, 4000)
                .await
                .unwrap();
        }
        store.close().await.unwrap();
        {
            let (_db, conn) = open_raw_turso(&path).await;
            for (ordinal, state) in states.into_iter().enumerate() {
                if state != "pending" {
                    conn.execute(
                        "UPDATE worker_runs SET delivery_state=?1, delivered_to_turn_id='wake'
                         WHERE ordinal=?2",
                        (state, ordinal as i64),
                    )
                    .await
                    .unwrap();
                }
            }
        }
        let store = TursoStore::open(&path).await.unwrap();
        if let Some(reason) = blocked {
            assert_blocked(&store, &seed.thread, reason).await;
            continue;
        }
        let deleted = store.delete_idle_thread(&seed.thread).await.unwrap();
        assert_eq!(
            deleted
                .detached_child_ids
                .iter()
                .map(ThreadId::as_str)
                .collect::<Vec<_>>(),
            ["a", "b", "z"]
        );
        for id in deleted.detached_child_ids {
            let child = store.get_thread(&id).await.unwrap().unwrap();
            assert_eq!(child.parent_thread_id, None);
            assert_eq!(child.role.dispatch_depth(), 1);
        }
        assert!(
            store
                .get_worker_batch(&batch.batch_id)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn isolated_runs_retain_snapshots_across_workspace_deletion_and_reuse() {
    use harn_protocol::{VcsKind, WorkerRunWorkspace, WorkerWriteAccess};
    let (store, seed) = fixture().await;
    let id = WorkspaceId::try_new("ws_child").unwrap();
    let mut first = request(&seed, "manual", &["isolated"]);
    first.wake_mode = WorkerWakeMode::Manual;
    first.new_workspaces.push(harn_store::NewWorkspace {
        id: id.clone(),
        project_id: seed.project.clone(),
        parent_workspace_id: Some(seed.workspace.clone()),
        name: "topic".into(),
        vcs_kind: VcsKind::GitWorktree,
        path: "/topic".into(),
        branch_or_change: "topic".into(),
        base_ref: "abc".into(),
        preview_port: None,
        memory_limit_mb: None,
        sort_order: 1,
        created_at_ms: 1,
    });
    let WorkerThreadTarget::NewThread { workspace_id, .. } = &mut first.runs[0].target else {
        panic!()
    };
    *workspace_id = id.clone();
    let snapshot = |workspace_id| WorkerRunWorkspace::Isolated {
        workspace_id,
        branch_or_change: "topic".into(),
        base_ref: "abc".into(),
    };
    first.runs[0].workspace = snapshot(Some(id.clone()));
    first.runs[0].write_access = WorkerWriteAccess::ReadWrite;
    let batch = dispatch(&store, first).await;
    let child = batch.runs[0].worker_thread_id.as_ref().unwrap();
    assert_eq!(
        store
            .count_running_workers_outside(std::slice::from_ref(&seed.workspace))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .count_running_workers_outside(&[seed.workspace.clone(), id.clone()])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .latest_worker_run_for_child(&seed.thread, child)
            .await
            .unwrap(),
        Some((snapshot(Some(id.clone())), WorkerWriteAccess::ReadWrite))
    );
    store
        .transition_thread_status_with_event(settlement(&batch.runs[0]))
        .await
        .unwrap();
    let mut reuse = request(&seed, "auto", &["again"]);
    reuse.created_at_ms = 4000;
    reuse.runs[0].target = WorkerThreadTarget::ExistingWorker(child.clone());
    reuse.runs[0].workspace = snapshot(Some(id.clone()));
    let next = dispatch(&store, reuse).await;
    assert_eq!(
        store
            .latest_worker_run_for_child(&seed.thread, child)
            .await
            .unwrap(),
        Some((snapshot(Some(id.clone())), WorkerWriteAccess::ReadOnly))
    );
    store
        .transition_thread_status_with_event(settlement(&next.runs[0]))
        .await
        .unwrap();
    let refreshed = store.delete_workspaces(&[id]).await.unwrap();
    assert_eq!(refreshed.len(), 2);
    for batch in refreshed {
        assert_eq!(batch.runs[0].worker_thread_id, None);
        assert_eq!(batch.runs[0].workspace, snapshot(None));
    }
    store.close().await.unwrap();
}
