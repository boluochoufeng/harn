//! Diff, VCS snapshot, annotation transition matrix, and annotation RPC DTO tests.

use std::str::FromStr;

use harn_protocol::{
    AnnotationAnchorSnapshot, AnnotationCreateParams, AnnotationCreateResult,
    AnnotationDeleteParams, AnnotationDeleteResult, AnnotationId, AnnotationListParams,
    AnnotationListResult, AnnotationReconcileMode, AnnotationSendBatchParams,
    AnnotationSendBatchResult, AnnotationStatus, AnnotationUpdateParams, AnnotationUpdateResult,
    DiffAnnotation, DiffDetail, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind,
    DiffNoteAttachmentOrigin, DiffNoteAttachmentRef, DiffScope, DiffSide, EventSeq, FileDiff,
    METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE, METHOD_ANNOTATION_LIST,
    METHOD_ANNOTATION_SEND_BATCH, METHOD_ANNOTATION_UPDATE, METHOD_WORKSPACE_DIFF,
    PromptAttachment, PromptContext, ThreadId, TurnId, VcsHeadRef, VcsSnapshotFacts,
    WorkspaceDiffParams, WorkspaceDiffResult, WorkspaceId,
};
use serde_json::json;

use crate::common::assert_json_round_trip;

#[test]
fn diff_and_vcs_snapshot_domain_types_round_trip() {
    assert_eq!(DiffScope::default(), DiffScope::WorkingTree);
    for scope in [DiffScope::WorkingTree, DiffScope::AgainstBase] {
        assert_eq!(DiffScope::from_str(scope.as_str()).unwrap(), scope);
        assert_eq!(scope.to_string(), scope.as_str());
        assert_json_round_trip(&scope);
    }
    assert!(DiffScope::from_str("unknown").is_err());

    assert_eq!(DiffSide::default(), DiffSide::New);
    for side in [DiffSide::Old, DiffSide::New] {
        assert_eq!(DiffSide::from_str(side.as_str()).unwrap(), side);
        assert_eq!(side.to_string(), side.as_str());
        assert_json_round_trip(&side);
    }
    assert!(DiffSide::from_str("both").is_err());

    for status in [
        DiffFileStatus::Added,
        DiffFileStatus::Modified,
        DiffFileStatus::Deleted,
        DiffFileStatus::Renamed,
    ] {
        assert_eq!(DiffFileStatus::from_str(status.as_str()).unwrap(), status);
        assert_eq!(status.to_string(), status.as_str());
        assert_json_round_trip(&status);
    }
    assert!(DiffFileStatus::from_str("copied").is_err());

    for kind in [
        DiffLineKind::Context,
        DiffLineKind::Added,
        DiffLineKind::Deleted,
    ] {
        assert_eq!(DiffLineKind::from_str(kind.as_str()).unwrap(), kind);
        assert_eq!(kind.to_string(), kind.as_str());
        assert_json_round_trip(&kind);
    }
    assert!(DiffLineKind::from_str("changed").is_err());

    let diff = FileDiff {
        status: DiffFileStatus::Renamed,
        old_path: Some("src/old.rs".to_owned()),
        new_path: Some("src/new.rs".to_owned()),
        additions: 1,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: vec![DiffHunk {
            header: "@@ -1,2 +1,2 @@ fn demo()".to_owned(),
            old_start: 1,
            old_count: 2,
            new_start: 1,
            new_count: 2,
            hunk_fingerprint: "v1:0123456789abcdef0123456789abcdef".to_owned(),
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(1),
                    new_line: Some(1),
                    content: "fn demo() {".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Deleted,
                    old_line: Some(2),
                    new_line: None,
                    content: "    old();".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(2),
                    content: "    new();".to_owned(),
                },
            ],
        }],
    };
    assert_eq!(diff.display_path(), "src/new.rs");
    assert_json_round_trip(&diff);

    let deleted = FileDiff {
        status: DiffFileStatus::Deleted,
        old_path: Some("gone.txt".to_owned()),
        new_path: None,
        additions: 0,
        deletions: 1,
        is_binary: false,
        is_truncated: false,
        hunks: Vec::new(),
    };
    assert_eq!(deleted.display_path(), "gone.txt");
    let deleted_json = serde_json::to_value(&deleted).unwrap();
    assert!(deleted_json.get("new_path").is_none());

    let branch_head = VcsHeadRef::Branch {
        name: "feat/diff".to_owned(),
        commit: Some("a".repeat(40)),
    };
    assert_eq!(branch_head.branch(), Some("feat/diff"));
    assert_eq!(branch_head.commit(), Some("a".repeat(40).as_str()));
    assert!(!branch_head.is_detached());
    assert_eq!(
        serde_json::to_value(&branch_head).unwrap(),
        json!({"kind": "branch", "name": "feat/diff", "commit": "a".repeat(40)})
    );
    assert_json_round_trip(&branch_head);

    let unborn_head = VcsHeadRef::Branch {
        name: "main".to_owned(),
        commit: None,
    };
    assert_eq!(unborn_head.commit(), None);
    assert!(
        serde_json::to_value(&unborn_head)
            .unwrap()
            .get("commit")
            .is_none()
    );
    assert_json_round_trip(&unborn_head);

    let detached_head = VcsHeadRef::Detached {
        commit: "b".repeat(40),
    };
    assert_eq!(detached_head.branch(), None);
    assert_eq!(detached_head.commit(), Some("b".repeat(40).as_str()));
    assert!(detached_head.is_detached());
    assert_eq!(
        serde_json::to_value(&detached_head).unwrap(),
        json!({"kind": "detached", "commit": "b".repeat(40)})
    );
    assert_json_round_trip(&detached_head);

    let facts = VcsSnapshotFacts {
        head: branch_head,
        base_ref: "main".to_owned(),
        dirty_files: 2,
        diff_stat: "2 files changed, 10 insertions(+), 3 deletions(-)".to_owned(),
        modified_files: vec!["src/new.rs".to_owned(), "README.md".to_owned()],
    };
    assert_json_round_trip(&facts);
}

#[test]
fn annotation_transitions_cover_every_status_pair() {
    use harn_protocol::AnnotationAnchorChange::{Reanchored, Unchanged};
    use harn_protocol::AnnotationStatus::{Detached, Open, Resolved, Sent};
    use harn_protocol::AnnotationTransitionActor::{Reconcile, UserUpdate};
    use harn_protocol::AnnotationTransitionError::{DaemonManagedStatus, NotPermitted};

    let statuses = [Open, Sent, Detached, Resolved];
    for from in statuses {
        for to in statuses {
            for change in [Unchanged, Reanchored] {
                let user_result = if from == to
                    || to == Resolved
                    || (from, to) == (Resolved, Open)
                    || (from, to, change) == (Detached, Open, Reanchored)
                {
                    Ok(())
                } else if matches!(to, Sent | Detached) {
                    Err(DaemonManagedStatus { target: to })
                } else {
                    Err(NotPermitted { from, to })
                };
                assert_eq!(
                    from.validate_transition(to, UserUpdate, change),
                    user_result,
                    "user update {from} -> {to} ({change:?})"
                );
                let reconcile_result = if (from, to) == (Open, Detached) {
                    Ok(())
                } else {
                    Err(NotPermitted { from, to })
                };
                assert_eq!(
                    from.validate_transition(to, Reconcile, change),
                    reconcile_result,
                    "reconcile {from} -> {to} ({change:?})"
                );
            }
        }
    }
}

#[test]
fn workspace_diff_and_annotation_rpc_dtos_round_trip() {
    assert_eq!(METHOD_WORKSPACE_DIFF, "workspace.diff");
    assert_eq!(METHOD_ANNOTATION_LIST, "annotation.list");
    assert_eq!(METHOD_ANNOTATION_CREATE, "annotation.create");
    assert_eq!(METHOD_ANNOTATION_UPDATE, "annotation.update");
    assert_eq!(METHOD_ANNOTATION_DELETE, "annotation.delete");
    assert_eq!(METHOD_ANNOTATION_SEND_BATCH, "annotation.send_batch");

    assert_eq!(AnnotationStatus::default(), AnnotationStatus::Open);
    for status in [
        AnnotationStatus::Open,
        AnnotationStatus::Sent,
        AnnotationStatus::Detached,
        AnnotationStatus::Resolved,
    ] {
        assert_eq!(AnnotationStatus::from_str(status.as_str()).unwrap(), status);
        assert_eq!(status.to_string(), status.as_str());
        assert_json_round_trip(&status);
    }
    assert!(AnnotationStatus::from_str("archived").is_err());

    let ws_id = WorkspaceId::try_new("ws_diff").unwrap();
    let ann_id = AnnotationId::try_new("ann_01").unwrap();
    let thread_id = ThreadId::try_new("thr_01").unwrap();
    let turn_id = TurnId::try_new("trn_01").unwrap();

    // `workspace.diff` defaults `scope` to `working_tree` and `detail` to `full`.
    let diff_params: WorkspaceDiffParams =
        serde_json::from_value(json!({"workspace_id": "ws_diff"})).unwrap();
    assert_eq!(diff_params.scope, DiffScope::WorkingTree);
    assert_eq!(diff_params.detail, DiffDetail::Full);
    for detail in [DiffDetail::Full, DiffDetail::Summary] {
        assert_eq!(DiffDetail::from_str(detail.as_str()).unwrap(), detail);
        assert_eq!(detail.to_string(), detail.as_str());
        assert_json_round_trip(&detail);
    }
    assert!(DiffDetail::from_str("compact").is_err());
    assert_json_round_trip(&WorkspaceDiffParams {
        workspace_id: ws_id.clone(),
        scope: DiffScope::AgainstBase,
        detail: DiffDetail::Summary,
    });
    assert_json_round_trip(&WorkspaceDiffResult {
        workspace_id: ws_id.clone(),
        scope: DiffScope::AgainstBase,
        detail: DiffDetail::Summary,
        base_ref: "main".to_owned(),
        files: Vec::new(),
        total_additions: 0,
        total_deletions: 0,
        is_truncated: false,
    });

    // `annotation.create` defaults `side = new` and `scope = working_tree`.
    let create_params: AnnotationCreateParams = serde_json::from_value(json!({
        "workspace_id": "ws_diff",
        "file_path": "src/lib.rs",
        "start_line": 10,
        "end_line": 12,
        "expected_anchor":{"target_lines":["a","b","c"],"before_context":[],"after_context":[]}, "body_md": "Handle empty input"
    }))
    .unwrap();
    assert_eq!(create_params.side, DiffSide::New);
    assert_eq!(create_params.scope, DiffScope::WorkingTree);
    assert_eq!(create_params.hunk_fingerprint, None);

    let annotation = DiffAnnotation {
        revision: 1,
        id: ann_id.clone(),
        workspace_id: ws_id.clone(),
        file_path: "src/lib.rs".to_owned(),
        side: DiffSide::Old,
        scope: DiffScope::AgainstBase,
        start_line: 40,
        end_line: 42,
        hunk_fingerprint: "v1:0123456789abcdef0123456789abcdef".to_owned(),
        body_md: "Restore null check".to_owned(),
        status: AnnotationStatus::Open,
        sent_thread_id: None,
        sent_turn_id: None,
        anchor: Some(AnnotationAnchorSnapshot {
            target_lines: vec!["if ptr.is_null() { return; }".to_owned()],
            before_context: vec!["fn check(ptr: *const u8) {".to_owned()],
            after_context: vec!["}".to_owned()],
        }),
        created_at_ms: 1_700,
        updated_at_ms: 1_700,
    };
    assert_json_round_trip(&PromptContext {
        body_text: "Address this note".to_owned(),
        attachments: vec![PromptAttachment::DiffNote {
            id: "ann:ann_diff_1".to_owned(),
            label: "lib.rs:L40-L42 (old)".to_owned(),
            payload: "Restore null check".to_owned(),
            file_path: "src/lib.rs".to_owned(),
            diff_note: DiffNoteAttachmentRef {
                annotation_id: ann_id.clone(),
                scope: DiffScope::AgainstBase,
                side: DiffSide::Old,
                start_line: 40,
                end_line: 42,
                hunk_fingerprint: "v1:0123456789abcdef0123456789abcdef".to_owned(),
                origin: DiffNoteAttachmentOrigin::Batch,
                anchor: annotation.anchor.clone(),
            },
        }],
    });
    assert_json_round_trip(&AnnotationCreateResult {
        annotation: annotation.clone(),
    });
    let default_ann_list: AnnotationListParams =
        serde_json::from_value(json!({"workspace_id": "ws_diff"})).unwrap();
    assert_eq!(default_ann_list.reconcile, AnnotationReconcileMode::Live);
    assert_json_round_trip(&AnnotationListParams {
        workspace_id: ws_id.clone(),
        status: Some(AnnotationStatus::Open),
        file_path: Some("src/lib.rs".to_owned()),
        reconcile: AnnotationReconcileMode::Skip,
    });
    let list = AnnotationListResult {
        pending_batches: vec![],
        annotations: vec![annotation.clone()],
    };
    assert_json_round_trip(&list);
    assert_eq!(
        serde_json::to_value(&list).unwrap()["pending_batches"],
        json!([])
    );
    assert!(serde_json::from_value::<AnnotationListResult>(json!({"annotations": []})).is_err());
    assert_json_round_trip(&AnnotationUpdateParams {
        annotation_id: ann_id.clone(),
        body_md: Some("Updated note".to_owned()),
        status: Some(AnnotationStatus::Resolved),
        expected_revision: 1,
        reanchor: Some(harn_protocol::AnnotationReanchor {
            expected_anchor: create_params.expected_anchor,
            start_line: 41,
            end_line: 43,
            hunk_fingerprint: Some("v1:fedcba9876543210fedcba9876543210".to_owned()),
        }),
    });
    assert_json_round_trip(&AnnotationUpdateResult {
        annotation: annotation.clone(),
    });
    assert_json_round_trip(&AnnotationDeleteParams {
        expected_revision: 1,
        annotation_id: ann_id.clone(),
    });
    assert_json_round_trip(&AnnotationDeleteResult { ok: true });
    assert_json_round_trip(&AnnotationSendBatchParams {
        workspace_id: ws_id,
        client_request_id: "request".parse().unwrap(),
        items: vec![harn_protocol::AnnotationBatchItem {
            id: ann_id,
            expected_revision: 1,
        }],
        target_thread_id: thread_id,
        extra_note: Some("Please run tests after fixing.".to_owned()),
    });
    assert_json_round_trip(&AnnotationSendBatchResult {
        turn_id,
        event_seq: EventSeq::new(42),
        sent_count: 1,
        annotations: vec![annotation],
    });
}
