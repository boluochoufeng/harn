//! Diff annotation CRUD, transactional status enforcement, batch-send, and turn backlink tests.

use harn_protocol::{
    AgentActivity, AgentActivityEvent, AnnotationId, AnnotationStatus, AnnotationTransitionActor,
    ContextCompactionPhase, DiffScope, DiffSide, EventPayload, EventSeq, PlanUpdatedEvent, TurnId,
};
use harn_store::{
    AnnotationPatch, EventKind, NewAnnotation, NewEvent, Store, StoreError, TursoStore,
};

use crate::common::*;

#[tokio::test]
async fn update_annotation_enforces_lifecycle_inside_the_transaction() {
    use AnnotationStatus::{Detached, Open, Resolved, Sent};
    use AnnotationTransitionActor::{Reconcile, UserUpdate};

    let temp = TempDbDir::new("annotation-transitions");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let id = AnnotationId::try_new("ann_lifecycle").unwrap();
    store
        .create_annotation(NewAnnotation {
            id: id.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 1,
            end_line: 2,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: "{}".to_owned(),
            body_md: "Review this".to_owned(),
            created_at_ms: 100,
        })
        .await
        .unwrap();

    let patch = |actor, status| AnnotationPatch {
        actor,
        start_line: None,
        end_line: None,
        hunk_fingerprint: None,
        anchor_json: None,
        body_md: None,
        status,
        updated_at_ms: 200,
    };
    let reject = async |patch| {
        let err = store.update_annotation(&id, patch).await.unwrap_err();
        let StoreError::InvalidStateTransition {
            entity,
            id: rejected,
            ..
        } = err
        else {
            panic!("expected a rejected annotation transition, got {err}");
        };
        assert_eq!(entity, "annotation");
        assert_eq!(rejected, id.as_str());
    };
    reject(patch(UserUpdate, Some(Sent))).await;
    reject(patch(UserUpdate, Some(Detached))).await;

    let shift = AnnotationPatch {
        end_line: Some(3),
        ..patch(Reconcile, None)
    };
    let shifted = store.update_annotation(&id, shift.clone()).await.unwrap();
    assert_eq!((shifted.status, shifted.end_line), (Open, 3));
    let detach = patch(Reconcile, Some(Detached));
    let detached = store.update_annotation(&id, detach.clone()).await.unwrap();
    assert_eq!(detached.status, Detached);
    reject(patch(UserUpdate, Some(Open))).await;
    let reanchored = store
        .update_annotation(
            &id,
            AnnotationPatch {
                start_line: Some(2),
                ..patch(UserUpdate, Some(Open))
            },
        )
        .await
        .unwrap();
    assert_eq!((reanchored.status, reanchored.start_line), (Open, 2));

    let turn = TurnId::try_new("turn_lifecycle").unwrap();
    store
        .mark_annotations_sent(
            &seed.workspace,
            std::slice::from_ref(&id),
            &seed.thread,
            &turn,
            200,
        )
        .await
        .unwrap();
    reject(AnnotationPatch {
        body_md: Some("Edited".to_owned()),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(AnnotationPatch {
        end_line: Some(4),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(AnnotationPatch {
        hunk_fingerprint: Some("new".to_owned()),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(AnnotationPatch {
        anchor_json: Some("{}".to_owned()),
        ..patch(UserUpdate, None)
    })
    .await;
    reject(detach.clone()).await;
    let resolved = store
        .update_annotation(&id, patch(UserUpdate, Some(Resolved)))
        .await
        .unwrap();
    assert_eq!(resolved.status, Resolved);
    assert_eq!(resolved.sent_thread_id, Some(seed.thread));
    assert_eq!(resolved.sent_turn_id, Some(turn));
    reject(detach).await;
    reject(shift).await;
    let reopened = store
        .update_annotation(&id, patch(UserUpdate, Some(Open)))
        .await
        .unwrap();
    assert_eq!(reopened.status, Open);
    assert_eq!(reopened.sent_thread_id, None);
    assert_eq!(reopened.sent_turn_id, None);
    store.close().await.unwrap();
}

#[tokio::test]
async fn diff_annotations_crud_filtering_atomic_batch_send_and_cascades() {
    let temp = TempDbDir::new("annotations-dao");
    let store = TursoStore::open(temp.db_path()).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;

    let ann_a = AnnotationId::try_new("ann_a").unwrap();
    let ann_b = AnnotationId::try_new("ann_b").unwrap();
    let ann_c = AnnotationId::try_new("ann_c").unwrap();

    // Invalid line range and invalid anchor_json are rejected before persisting.
    let bad_range = store
        .create_annotation(NewAnnotation {
            id: ann_a.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 10,
            end_line: 5,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: "{}".to_owned(),
            body_md: "bad range".to_owned(),
            created_at_ms: 1_000,
        })
        .await;
    assert!(matches!(
        bad_range,
        Err(StoreError::ConstraintViolation { .. })
    ));

    let bad_json = store
        .create_annotation(NewAnnotation {
            id: ann_a.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/lib.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 1,
            end_line: 2,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: "{invalid".to_owned(),
            body_md: "bad json".to_owned(),
            created_at_ms: 1_000,
        })
        .await;
    assert!(matches!(bad_json, Err(StoreError::Json(_))));

    // Create annotations across both `New` and `Old` sides and multiple files.
    let created_a = store
        .create_annotation(NewAnnotation {
            id: ann_a.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/z.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 20,
            end_line: 22,
            hunk_fingerprint: "v1:aaaa".to_owned(),
            anchor_json: r#"{"v":1}"#.to_owned(),
            body_md: "Refactor loop".to_owned(),
            created_at_ms: 1_000,
        })
        .await
        .unwrap();
    assert_eq!(created_a.status, AnnotationStatus::Open);
    assert_eq!(created_a.side, DiffSide::New);
    assert_eq!(created_a.scope, DiffScope::WorkingTree);
    assert_eq!(created_a.sent_thread_id, None);

    let created_b = store
        .create_annotation(NewAnnotation {
            id: ann_b.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/a.rs".to_owned(),
            side: DiffSide::Old,
            scope: DiffScope::AgainstBase,
            start_line: 5,
            end_line: 7,
            hunk_fingerprint: "v1:bbbb".to_owned(),
            anchor_json: r#"{"v":1,"scope":"against_base"}"#.to_owned(),
            body_md: "Restore null check".to_owned(),
            created_at_ms: 1_010,
        })
        .await
        .unwrap();
    assert_eq!(created_b.side, DiffSide::Old);
    assert_eq!(created_b.scope, DiffScope::AgainstBase);

    let _created_c = store
        .create_annotation(NewAnnotation {
            id: ann_c.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/a.rs".to_owned(),
            side: DiffSide::New,
            scope: DiffScope::WorkingTree,
            start_line: 12,
            end_line: 12,
            hunk_fingerprint: "v1:cccc".to_owned(),
            anchor_json: r#"{"v":1}"#.to_owned(),
            body_md: "Check overflow".to_owned(),
            created_at_ms: 1_020,
        })
        .await
        .unwrap();

    // Deterministic ordering: file_path ASC, start_line ASC, created_at_ms ASC, id ASC.
    let all = store
        .list_annotations(&seed.workspace, None, None)
        .await
        .unwrap();
    let ordered_ids: Vec<&AnnotationId> = all.iter().map(|a| &a.id).collect();
    assert_eq!(ordered_ids, vec![&ann_b, &ann_c, &ann_a]);

    // Partial update (re-anchoring + body edit) & status/path filters.
    let updated_c = store
        .update_annotation(
            &ann_c,
            AnnotationPatch {
                actor: AnnotationTransitionActor::Reconcile,
                start_line: Some(15),
                end_line: Some(16),
                hunk_fingerprint: Some("v1:cccc2".to_owned()),
                anchor_json: Some(r#"{"v":1,"shifted":true}"#.to_owned()),
                body_md: Some("Check saturating add".to_owned()),
                status: Some(AnnotationStatus::Detached),
                updated_at_ms: 2_000,
            },
        )
        .await
        .unwrap();
    assert_eq!(updated_c.start_line, 15);
    assert_eq!(updated_c.end_line, 16);
    assert_eq!(updated_c.status, AnnotationStatus::Detached);
    assert_eq!(updated_c.updated_at_ms, 2_000);

    let open_in_a = store
        .list_annotations(
            &seed.workspace,
            Some(AnnotationStatus::Open),
            Some("src/a.rs"),
        )
        .await
        .unwrap();
    assert_eq!(open_in_a.len(), 1);
    assert_eq!(open_in_a[0].id, ann_b);

    // Atomic batch mark rolls back completely if ANY target annotation is not `open`.
    let sent_turn = TurnId::try_new("trn_ann_batch_1").unwrap();
    let rollback_err = store
        .mark_annotations_sent(
            &seed.workspace,
            &[ann_a.clone(), ann_c.clone()],
            &seed.thread,
            &sent_turn,
            3_000,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        rollback_err,
        StoreError::ConstraintViolation { .. }
    ));
    assert_eq!(
        store.get_annotation(&ann_a).await.unwrap().unwrap().status,
        AnnotationStatus::Open
    );

    // Atomic batch mark succeeds for open annotations and preserves caller order.
    let sent = store
        .mark_annotations_sent(
            &seed.workspace,
            &[ann_a.clone(), ann_b.clone()],
            &seed.thread,
            &sent_turn,
            3_100,
        )
        .await
        .unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].id, ann_a);
    assert_eq!(sent[1].id, ann_b);
    assert_eq!(sent[0].status, AnnotationStatus::Sent);
    assert_eq!(sent[0].sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(sent[0].sent_turn_id.as_ref(), Some(&sent_turn));
    assert_eq!(sent[1].sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(sent[1].sent_turn_id.as_ref(), Some(&sent_turn));

    // Deleting the target thread clears both `sent_thread_id` and `sent_turn_id`.
    store.delete_idle_thread(&seed.thread).await.unwrap();
    let after_thread_del = store.get_annotation(&ann_a).await.unwrap().unwrap();
    assert_eq!(after_thread_del.status, AnnotationStatus::Sent);
    assert_eq!(after_thread_del.sent_thread_id, None);
    assert_eq!(after_thread_del.sent_turn_id, None);

    // Explicit delete and workspace cascade delete.
    store.delete_annotation(&ann_c).await.unwrap();
    assert!(store.get_annotation(&ann_c).await.unwrap().is_none());
    assert!(matches!(
        store.delete_annotation(&ann_c).await,
        Err(StoreError::NotFound {
            entity: "annotation",
            ..
        })
    ));

    store.delete_workspace(&seed.workspace).await.unwrap();
    assert!(store.get_annotation(&ann_a).await.unwrap().is_none());
    assert!(store.get_annotation(&ann_b).await.unwrap().is_none());

    store.close().await.unwrap();
}

#[tokio::test]
async fn sent_turn_backlink_and_event_kinds_persist_across_reopen() {
    let temp = TempDbDir::new("sent-turn-reopen");
    let path = temp.root().join("state.db");

    let store = TursoStore::open(&path).await.unwrap();
    store.migrate().await.unwrap();
    let seed = seed_minimal_chain(&store).await;
    let ann_id = AnnotationId::try_new("ann_reopen_1").unwrap();
    let turn_id = TurnId::try_new("trn_recv_42").unwrap();
    store
        .create_annotation(NewAnnotation {
            id: ann_id.clone(),
            workspace_id: seed.workspace.clone(),
            file_path: "src/auth.rs".to_owned(),
            side: DiffSide::Old,
            scope: DiffScope::WorkingTree,
            start_line: 10,
            end_line: 12,
            hunk_fingerprint: "v1:reopen".to_owned(),
            anchor_json: r#"{"v":1,"scope":"working_tree","target_lines":["let x = 1;"],"before_context":[],"after_context":[]}"#.to_owned(),
            body_md: "Check removed line".to_owned(),
            created_at_ms: 100,
        })
        .await
        .unwrap();

    let marked = store
        .mark_annotations_sent(
            &seed.workspace,
            std::slice::from_ref(&ann_id),
            &seed.thread,
            &turn_id,
            200,
        )
        .await
        .unwrap();
    assert_eq!(marked[0].sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(marked[0].sent_turn_id.as_ref(), Some(&turn_id));

    let plan_seq = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(turn_id.clone()),
            payload: EventPayload::PlanUpdated(PlanUpdatedEvent {
                steps: Vec::new(),
                explanation: None,
            }),
            created_at_ms: 210,
        })
        .await
        .unwrap();
    let activity_seq = store
        .append_event(NewEvent {
            thread_id: seed.thread.clone(),
            turn_id: Some(turn_id.clone()),
            payload: EventPayload::AgentActivity(AgentActivityEvent {
                activity_id: "cmp_1".to_owned(),
                activity: AgentActivity::ContextCompaction {
                    phase: ContextCompactionPhase::Completed,
                },
            }),
            created_at_ms: 220,
        })
        .await
        .unwrap();
    assert_eq!(plan_seq, EventSeq::new(1));
    assert_eq!(activity_seq, EventSeq::new(2));
    store.close().await.unwrap();

    // Reopen database and verify migration idempotency, persisted `sent_turn_id`, and event kinds.
    let reopened = TursoStore::open(&path).await.unwrap();
    reopened.migrate().await.unwrap();
    let loaded = reopened.get_annotation(&ann_id).await.unwrap().unwrap();
    assert_eq!(loaded.status, AnnotationStatus::Sent);
    assert_eq!(loaded.sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(loaded.sent_turn_id.as_ref(), Some(&turn_id));

    let events = reopened
        .list_thread_events(&seed.thread, None, 10)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind(), EventKind::PlanUpdated);
    assert_eq!(events[1].kind(), EventKind::AgentActivity);

    // Reopening a resolved annotation clears stale delivery lineage.
    reopened
        .update_annotation(
            &ann_id,
            AnnotationPatch {
                actor: AnnotationTransitionActor::UserUpdate,
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
                anchor_json: None,
                body_md: None,
                status: Some(AnnotationStatus::Resolved),
                updated_at_ms: 250,
            },
        )
        .await
        .unwrap();
    let still_linked = reopened.get_annotation(&ann_id).await.unwrap().unwrap();
    assert_eq!(still_linked.sent_thread_id.as_ref(), Some(&seed.thread));
    assert_eq!(still_linked.sent_turn_id.as_ref(), Some(&turn_id));

    let reopened_note = reopened
        .update_annotation(
            &ann_id,
            AnnotationPatch {
                actor: AnnotationTransitionActor::UserUpdate,
                start_line: None,
                end_line: None,
                hunk_fingerprint: None,
                anchor_json: None,
                body_md: None,
                status: Some(AnnotationStatus::Open),
                updated_at_ms: 300,
            },
        )
        .await
        .unwrap();
    assert_eq!(reopened_note.sent_thread_id, None);
    assert_eq!(reopened_note.sent_turn_id, None);

    reopened.close().await.unwrap();
}
