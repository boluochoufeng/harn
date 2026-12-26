//! Exercises projection boundaries, ordering, selection and destructive operation rules.

use super::{RemovalTarget as Target, removal::Blocker, *};
use harn_protocol::{
    CatalogChangedNotification as Change, CatalogSnapshotNotification, DispatchOrigin, DriverKind,
    Project, QueuedMessage, Thread, ThreadId, ThreadQueue, ThreadQueueChangedNotification,
    ThreadRole, ThreadStatus as Status, VcsKind, WorkerBatchChangedNotification,
    WorkerBatchSummary, WorkerDeliveryState as Delivery, WorkerProviderSnapshot, WorkerRunOutcome,
    WorkerRunStatus as Run, WorkerRunSummary, WorkerRunWorkspace, WorkerWakeMode,
    WorkerWriteAccess, Workspace,
};

fn ws(name: &str, parent: Option<&str>) -> Workspace {
    Workspace {
        id: name.parse().unwrap(),
        project_id: "project".parse().unwrap(),
        parent_workspace_id: parent.map(|s| s.parse().unwrap()),
        name: name.into(),
        vcs_kind: VcsKind::GitWorktree,
        path: format!("/{name}"),
        branch_or_change: name.into(),
        base_ref: "main".into(),
        preview_port: None,
        memory_limit_mb: None,
        sort_order: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
    }
}

fn thread(id: &str, workspace: &str, parent: Option<&str>, status: Status) -> Thread {
    Thread {
        id: id.parse().unwrap(),
        workspace_id: workspace.parse().unwrap(),
        role: if parent.is_some() {
            ThreadRole::Worker {
                dispatch_depth: 1.try_into().unwrap(),
            }
        } else {
            ThreadRole::User
        },
        parent_thread_id: parent.map(|s| s.parse().unwrap()),
        hold_auto_wake: false,
        provider_instance_id: "provider".parse().unwrap(),
        model_id: None,
        permission_mode: None,
        provider_session_id: None,
        title: id.into(),
        status,
        total_input_tokens: 0,
        total_output_tokens: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
    }
}

fn decision() -> Status {
    Status::NeedsDecision {
        turn_id: "turn".parse().unwrap(),
        approval_id: "approval".parse().unwrap(),
    }
}

fn snapshot() -> CatalogSnapshotNotification {
    CatalogSnapshotNotification {
        projects: vec![Project {
            id: "project".parse().unwrap(),
            environment_id: "local".parse().unwrap(),
            name: "Project".into(),
            root_path: "/repo".into(),
            root_workspace_id: "root".parse().unwrap(),
            default_base_ref: "main".into(),
            created_at_ms: 1,
            updated_at_ms: 1,
        }],
        workspaces: vec![
            ws("root", None),
            ws("branch", None),
            ws("leaf", Some("branch")),
        ],
        threads: vec![
            thread("worker", "branch", Some("parent"), Status::Idle),
            thread("first", "branch", None, Status::Ready),
            thread("parent", "branch", None, decision()),
            thread("external", "root", Some("parent"), Status::Idle),
        ],
        provider_instances: vec![],
    }
}

fn catalog() -> Box<CatalogState> {
    let mut p = Projection::default();
    p.start(snapshot()).unwrap();
    assert!(p.acknowledge().is_none());
    p.end().unwrap().unwrap()
}

fn queue(revision: u64) -> Update {
    Update::Queue(ThreadQueueChangedNotification {
        thread_id: "parent".parse().unwrap(),
        workspace_id: "branch".parse().unwrap(),
        queue: ThreadQueue {
            revision,
            paused: false,
            items: vec![QueuedMessage {
                text: "queued".into(),
                context: None,
                reasoning_effort: None,
            }],
        },
    })
}

fn batch(parent: &str, status: Run) -> Update {
    let batch = WorkerBatchSummary {
        batch_id: "batch".parse().unwrap(),
        parent_thread_id: parent.parse().unwrap(),
        workspace_id: "branch".parse().unwrap(),
        origin: DispatchOrigin::Explicit,
        wake_mode: WorkerWakeMode::Auto,
        created_at_ms: 1,
        runs: vec![WorkerRunSummary {
            run_id: "run".parse().unwrap(),
            worker_thread_id: Some("worker".parse().unwrap()),
            child_turn_id: "turn".parse().unwrap(),
            workspace: WorkerRunWorkspace::Isolated {
                workspace_id: Some("branch".parse().unwrap()),
                branch_or_change: "branch".into(),
                base_ref: "main".into(),
            },
            write_access: WorkerWriteAccess::ReadOnly,
            provider: WorkerProviderSnapshot {
                instance_id: "account".parse().unwrap(),
                driver_kind: DriverKind::Codex,
                label: "provider".into(),
            },
            brief: String::new(),
            status,
            created_at_ms: 1,
        }],
    };
    Update::Batch(Box::new(WorkerBatchChangedNotification {
        parent_thread_id: batch.parent_thread_id.clone(),
        workspace_id: batch.workspace_id.clone(),
        batch,
    }))
}

fn settled(delivery: Delivery) -> Run {
    Run::Settled {
        outcome: WorkerRunOutcome::Failed {
            code: "error".into(),
            message: "failed".into(),
        },
        settled_at_ms: 2,
        delivery,
    }
}

#[test]
fn snapshot_requires_both_boundaries_and_resync_replaces_auxiliary_state() {
    let mut p = Projection::default();
    assert!(p.update(queue(1)).is_err());
    assert!(!p.start(snapshot()).unwrap());
    for rev in [2, 2, 1] {
        assert!(p.update(queue(rev)).unwrap().is_none());
    }
    assert!(p.update(batch("parent", Run::Running)).unwrap().is_none());
    assert!(p.end().unwrap().is_none());
    let old = p.acknowledge().unwrap();
    assert_eq!(old.queues["parent"].revision, 2);
    assert_eq!(old.worker_batches.len(), 1);
    assert!(p.start(snapshot()).unwrap());
    assert!(
        p.update(Update::Catalog(Box::new(Change::ThreadRemoved {
            thread_id: "parent".parse().unwrap(),
            workspace_id: "branch".parse().unwrap(),
            detached_child_ids: vec![]
        })))
        .unwrap()
        .is_none()
    );
    assert_eq!(old.threads.len(), 4);
    let next = p.end().unwrap().unwrap();
    assert!(next.worker_batches.is_empty() && next.queues.is_empty());
    assert!(old.removed_by(&next).threads.contains("parent"));
    assert!(p.end().is_err());
}

#[test]
fn subtree_cleanup_detaches_surviving_children_and_batch_references() {
    let mut c = catalog();
    c.apply(queue(3));
    c.apply(batch("external", Run::Running));
    c.apply(batch("parent", Run::Running));
    let removed = c.apply(Update::Catalog(Box::new(Change::WorkspacesRemoved {
        removed_workspace_ids: vec!["branch".parse().unwrap()],
        detached_child_ids: vec!["leaf".parse().unwrap()],
    })));
    assert_eq!(removed.threads.len(), 3);
    assert!(c.queues.is_empty());
    assert!(c.workspaces.last().unwrap().parent_workspace_id.is_none());
    assert!(c.threads[0].parent_thread_id.is_none());
    c.apply(batch("parent", Run::Running));
    c.apply(queue(4));
    assert!(c.queues.is_empty());
    assert_eq!(c.worker_batches.len(), 1);
    let run = &c.worker_batches["external"][0].runs[0];
    assert!(run.worker_thread_id.is_none());
    assert!(matches!(
        run.workspace,
        WorkerRunWorkspace::Isolated {
            workspace_id: None,
            ..
        }
    ));
    c.apply(Update::Catalog(Box::new(Change::ProjectRemoved {
        project_id: "project".parse().unwrap(),
        removed_workspace_ids: vec![],
    })));
    assert!(
        c.projects.is_empty()
            && c.workspaces.is_empty()
            && c.threads.is_empty()
            && c.worker_batches.is_empty()
    );
}

#[test]
fn workspace_order_handles_cycles_foreign_parents_and_unbounded_depth() {
    let mut c = catalog();
    let mut foreign = ws("foreign", None);
    foreign.project_id = "other".parse().unwrap();
    c.workspaces = vec![
        ws("x", Some("y")),
        ws("y", Some("x")),
        ws("f", Some("e")),
        ws("b", Some("a")),
        ws("a", None),
        ws("c", Some("b")),
        ws("d", Some("c")),
        ws("e", Some("d")),
        ws("g", Some("foreign")),
        ws("h", Some("h")),
        ws("i", Some("missing")),
        foreign,
    ];
    c.workspaces[8].sort_order = -1;
    let order: Vec<_> = c
        .tree(&c.projects[0].id)
        .into_iter()
        .map(|(w, d)| (w.id.as_str(), d))
        .collect();
    assert_eq!(
        order,
        [
            ("g", 0),
            ("a", 0),
            ("b", 1),
            ("c", 2),
            ("d", 3),
            ("e", 4),
            ("f", 5),
            ("h", 0),
            ("i", 0),
            ("x", 0),
            ("y", 1)
        ]
    );
    assert_eq!(c.collect_descendant_workspaces(&c.workspaces[0]).len(), 1);
}

#[test]
fn worker_tabs_titles_and_status_updates_preserve_catalog_order() {
    let mut c = catalog();
    assert_eq!(c.title(&c.workspaces[1]), "branch");
    c.workspaces[1].name = " Custom ".into();
    assert_eq!(c.title(&c.workspaces[1]), "Custom");
    c.workspaces[1].name = "   ".into();
    assert_eq!(c.title(&c.workspaces[1]), "branch");
    let mut updated = c.threads[1].clone();
    updated.title = "Changed".into();
    c.apply(Update::Catalog(Box::new(Change::ThreadUpserted {
        thread: updated,
    })));
    let tabs: Vec<_> = c
        .tabs(&c.workspaces[1].id)
        .into_iter()
        .map(|(t, n)| (t.id.as_str(), n))
        .collect();
    assert_eq!(
        tabs,
        [("first", false), ("parent", false), ("worker", true)]
    );
    assert!(!c.tabs(&c.workspaces[0].id)[0].1);
    assert_eq!(c.threads[1].title, "Changed");
    assert_eq!(c.threads.len(), 4);
}

#[test]
fn workspace_palette_and_jump_apply_distinct_attention_priorities() {
    let mut c = catalog();
    let id = &c.workspaces[1].id;
    c.threads[0].status = Status::Running {
        turn_id: "turn".parse().unwrap(),
    };
    c.threads[2].status = Status::Idle;
    assert_eq!(c.attention(id), Attention::Running);
    assert_eq!(c.palette_threads()[0].id.as_str(), "first");
    c.threads[2].status = Status::Error {
        code: "err".into(),
        message: "failure".into(),
    };
    assert_eq!(c.attention(id), Attention::Error);
    c.threads.push(thread("ask", "branch", None, decision()));
    assert_eq!(c.attention(id), Attention::NeedsDecision);
    let mut current = None;
    for expected in ["ask", "parent", "first", "ask"] {
        let t = c.next_attention(current).unwrap();
        assert_eq!(t.id.as_str(), expected);
        current = Some(&t.id);
    }
    c.threads.truncate(1);
    assert!(c.next_attention(None).is_none());
}

#[test]
fn selection_remembers_tabs_and_prunes_projected_history_priority() {
    let mut c = catalog();
    let mut n = NavigationState::default();
    n.reconcile(&c, &Default::default(), None);
    assert_eq!(n.active_thread(), Some(&c.threads[2].id));
    n.select_thread(&c.threads[1]);
    n.select_workspace(&c, &c.workspaces[2].id);
    assert!(n.active_thread().is_none());
    n.select_workspace(&c, &c.workspaces[1].id);
    assert_eq!(n.active_thread(), Some(&c.threads[1].id));
    n.set_return_priority(Some(c.threads[2].id.clone()));
    n.select_thread(&c.threads[3]);
    assert_eq!(n.jump_thread(), Some(&c.threads[2].id));
    n.select_thread(&c.threads[1]);
    let removed = c.apply(Update::Catalog(Box::new(Change::ThreadRemoved {
        thread_id: "parent".parse().unwrap(),
        workspace_id: "branch".parse().unwrap(),
        detached_child_ids: vec![],
    })));
    n.reconcile(&c, &removed, None);
    assert_eq!(n.jump_thread(), None);
    assert_eq!(n.active_thread(), Some(&c.threads[1].id));
    n.select_thread(&c.threads[0]);
    let removed = c.apply(Update::Catalog(Box::new(Change::ThreadRemoved {
        thread_id: "worker".parse().unwrap(),
        workspace_id: "branch".parse().unwrap(),
        detached_child_ids: vec![],
    })));
    n.reconcile(&c, &removed, None);
    assert_eq!(n.active_thread().unwrap().as_str(), "first");
    c.workspaces[0].project_id = "other".parse().unwrap();
    let removed = c.apply(Update::Catalog(Box::new(Change::WorkspacesRemoved {
        removed_workspace_ids: vec!["branch".parse().unwrap()],
        detached_child_ids: vec![],
    })));
    n.reconcile(&c, &removed, Some(&c.projects[0].id));
    assert_eq!(n.active_workspace.unwrap().as_str(), "leaf");
}

#[test]
fn reviewed_removal_scope_freezes_names_and_rejects_overlapping_locks() {
    let mut c = catalog();
    assert!(
        c.scope(Target::Workspace(c.workspaces[0].id.clone()))
            .is_none()
    );
    let id = c.workspaces[1].id.clone();
    let subtree = c.scope(Target::Subtree(id.clone())).unwrap();
    assert!(!subtree.same_members(&c.scope(Target::Workspace(id.clone())).unwrap()));
    let mut ops = DaemonOpId::default();
    let mut locks = RemovalLocks::default();
    let op = ops.next();
    assert!(locks.acquire(op, subtree.clone()));
    assert!(!locks.acquire(
        ops.next(),
        c.scope(Target::Project(c.projects[0].id.clone())).unwrap()
    ));
    assert!(!locks.acquire(
        ops.next(),
        c.scope(Target::Thread(c.threads[0].id.clone())).unwrap()
    ));
    assert!(locks.acquire(
        ops.next(),
        c.scope(Target::Thread(c.threads[3].id.clone())).unwrap()
    ));
    let leaf = c.workspaces.pop().unwrap().id;
    let new = ws("new", Some("branch"));
    let (added, removed) =
        subtree.difference(std::slice::from_ref(&leaf), std::slice::from_ref(&new.id));
    assert_eq!(removed, [(leaf, Some("leaf"))]);
    assert_eq!(added, std::slice::from_ref(&new.id));
    c.workspaces.push(new);
    assert!(!subtree.same_members(&c.scope(Target::Subtree(id)).unwrap()));
    locks.release(op);
    assert!(locks.acquire(
        ops.next(),
        c.scope(Target::Thread(c.threads[0].id.clone())).unwrap()
    ));
}

#[test]
fn thread_removal_checks_worker_delivery_and_queue_in_priority_order() {
    let mut c = catalog();
    let mut locks = RemovalLocks::default();
    let id: ThreadId = "parent".parse().unwrap();
    let worker = c.threads[0].id.clone();
    assert_eq!(
        c.thread_deletion(&"gone".parse().unwrap(), None).blocker,
        Some(Blocker::MissingThread)
    );
    let report = c.thread_deletion(&id, None);
    assert_eq!(
        (report.detached, report.promoted, report.blocker),
        (2, 1, Some(Blocker::Offline))
    );
    c.apply(batch("parent", Run::Running));
    c.apply(queue(1));
    let op = DaemonOpId::default();
    assert!(locks.acquire(op, c.scope(Target::Thread(id.clone())).unwrap()));
    assert_eq!(
        c.thread_deletion(&id, Some(&locks)).blocker,
        Some(Blocker::Locked)
    );
    locks.release(op);
    let blocker = |c: &CatalogState| c.thread_deletion(&id, Some(&locks)).blocker;
    assert_eq!(blocker(&c), Some(Blocker::ActiveTurn));
    c.threads[2].status = Status::Ready;
    assert_eq!(blocker(&c), Some(Blocker::Queued));
    c.queues.clear();
    assert_eq!(blocker(&c), Some(Blocker::RunningChild));
    assert_eq!(
        c.thread_deletion(&worker, Some(&locks)).blocker,
        Some(Blocker::Assigned)
    );
    for (delivery, expected) in [
        (
            Delivery::Claimed {
                parent_turn_id: "t".parse().unwrap(),
            },
            Blocker::Claimed,
        ),
        (Delivery::Pending, Blocker::Pending),
        (
            Delivery::UncertainDelivery {
                parent_turn_id: "t".parse().unwrap(),
            },
            Blocker::Uncertain,
        ),
    ] {
        c.apply(batch("parent", settled(delivery)));
        assert_eq!(blocker(&c), Some(expected));
    }
    c.threads[2].hold_auto_wake = true;
    assert_eq!(blocker(&c), None);
    assert_eq!(c.thread_deletion(&id, Some(&locks)).undelivered, 1);
    c.threads[2].hold_auto_wake = false;
    c.worker_batches.get_mut(&id).unwrap()[0].wake_mode = WorkerWakeMode::Manual;
    assert_eq!(blocker(&c), None);
    c.workspaces.clear();
    assert_eq!(blocker(&c), Some(Blocker::MissingWorkspace));
}

#[test]
fn explicit_detachments_override_stale_parent_pointers() {
    let mut c = catalog();
    c.threads[0].parent_thread_id = Some("first".parse().unwrap());
    c.apply(Update::Catalog(Box::new(Change::ThreadRemoved {
        thread_id: "parent".parse().unwrap(),
        workspace_id: "branch".parse().unwrap(),
        detached_child_ids: vec!["worker".parse().unwrap()],
    })));
    assert!(c.threads.iter().all(|t| t.parent_thread_id.is_none()));
    c.workspaces.push(ws("other", Some("root")));
    c.workspaces.push(ws("survivor", Some("root")));
    c.apply(Update::Catalog(Box::new(Change::WorkspacesRemoved {
        removed_workspace_ids: vec!["branch".parse().unwrap()],
        detached_child_ids: vec!["other".parse().unwrap()],
    })));
    for id in ["leaf", "other"] {
        assert!(
            c.workspace(&id.parse().unwrap())
                .unwrap()
                .parent_workspace_id
                .is_none()
        );
    }
    assert_eq!(
        c.workspaces
            .last()
            .unwrap()
            .parent_workspace_id
            .as_ref()
            .unwrap()
            .as_str(),
        "root"
    );
}

#[test]
fn newest_recovery_snapshot_replaces_partial_state_and_seeds_focus_counts() {
    let mut p = Projection::default();
    p.start(snapshot()).unwrap();
    p.acknowledge();
    let mut original = p.end().unwrap().unwrap();
    assert_eq!(
        original.focus_counts(),
        harn_protocol::FocusCounts {
            needs_decision: 1,
            ready: 1,
            error: 0
        }
    );
    let counts = harn_protocol::FocusCounts {
        needs_decision: 2,
        ready: 4,
        error: 1,
    };
    original.apply(Update::Focus(counts));
    assert!(p.start(snapshot()).unwrap());
    p.update(queue(8)).unwrap();
    p.update(batch("parent", Run::Running)).unwrap();
    let mut newer = snapshot();
    newer.threads[1].status = Status::Error {
        code: "error".into(),
        message: "failed".into(),
    };
    assert!(p.start(newer).unwrap());
    assert_eq!(original.focus_counts(), counts);
    let next = p.end().unwrap().unwrap();
    assert_eq!(
        next.focus_counts(),
        harn_protocol::FocusCounts {
            needs_decision: 1,
            ready: 0,
            error: 1
        }
    );
    assert!(next.queues.is_empty() && next.worker_batches.is_empty());
}

#[test]
fn workspace_review_survives_thread_churn_but_locks_include_new_threads() {
    let mut c = catalog();
    let id = c.workspaces[1].id.clone();
    let mut ops = DaemonOpId::default();
    let mut locks = RemovalLocks::default();
    let new = thread("extra", "branch", None, Status::Idle);
    let targets = [
        Target::Project(c.projects[0].id.clone()),
        Target::Workspace(id.clone()),
        Target::Subtree(id),
    ];
    let reviewed = targets.clone().map(|target| c.scope(target).unwrap());
    c.apply(Update::Catalog(Box::new(Change::ThreadUpserted {
        thread: new.clone(),
    })));
    let thread_scope = c.scope(Target::Thread(new.id.clone())).unwrap();
    assert!(locks.acquire(ops.next(), thread_scope));
    for (scope, target) in reviewed.iter().zip(targets) {
        assert!(scope.same_members(&c.scope(target).unwrap()));
        let current = scope.revalidated(&c, &locks).unwrap();
        assert!(!locks.acquire(ops.next(), current));
    }
    c.apply(Update::Catalog(Box::new(Change::ThreadRemoved {
        thread_id: c.threads[1].id.clone(),
        workspace_id: new.workspace_id,
        detached_child_ids: vec![],
    })));
    assert!(
        reviewed
            .iter()
            .all(|scope| scope.revalidated(&c, &locks).is_some())
    );
}

#[test]
fn session_model_is_ephemeral_and_preserves_configured_model() {
    use crate::composer::config::{Settings, resolve_composer_config};
    use harn_protocol::{ModelInfo, ReasoningEffortCatalog, ThreadModelChangedNotification};
    let mut c = catalog();
    let id: ThreadId = "parent".parse().unwrap();
    let ws: harn_protocol::WorkspaceId = "branch".parse().unwrap();
    let model = ModelInfo {
        id: "available".into(),
        display_name: "Display".into(),
        is_default: true,
        reasoning_efforts: ReasoningEffortCatalog::RequiresModelProbe,
    };
    let update = |model| {
        Update::Model(ThreadModelChangedNotification {
            thread_id: id.clone(),
            workspace_id: ws.clone(),
            model,
        })
    };
    c.threads.iter_mut().find(|t| t.id == id).unwrap().model_id = Some("original".into());
    c.apply(update(Some(model.clone())));
    assert_eq!(c.session_model(&id), Some(&model));
    let models = [model.clone()];
    let config = resolve_composer_config(
        DriverKind::Agy,
        Settings::Existing(c.thread(&id).unwrap(), c.session_model(&id)),
        Some(&models),
        &[],
        None,
        None,
    );
    assert_eq!(config.model, Some("available"));
    assert!(config.probe.is_none());
    c.apply(update(None));
    assert!(c.session_model(&id).is_none());
    let config = resolve_composer_config(
        DriverKind::Agy,
        Settings::Existing(c.thread(&id).unwrap(), None),
        Some(&models),
        &[],
        None,
        None,
    );
    let unavailable = |catalog| {
        resolve_composer_config(
            DriverKind::Agy,
            Settings::Existing(c.thread(&id).unwrap(), None),
            catalog,
            &[],
            None,
            None,
        )
        .unavailable
    };
    assert!(!unavailable(None));
    assert!(unavailable(Some(&[])));
    assert_eq!(config.model, Some("original"));
    assert!(config.unavailable);
    c.apply(update(Some(model.clone())));
    assert!(catalog().session_model(&id).is_none());
    c.apply(Update::Catalog(Box::new(Change::ThreadRemoved {
        thread_id: id.clone(),
        workspace_id: ws.clone(),
        detached_child_ids: vec![],
    })));
    c.apply(update(Some(model)));
    assert!(c.session_model(&id).is_none());
    assert!(c.worker_batches(&id).is_empty());
}

#[test]
fn batch_generation_fences_late_lookups_and_wrong_parents() {
    let mut c = catalog();
    let Update::Batch(old) = batch("parent", Run::Running) else {
        unreachable!()
    };
    let id = &old.parent_thread_id;
    let key = &old.batch.batch_id;
    let expected = c.batch_gen(id, key);
    c.apply(batch("parent", settled(Delivery::Pending)));
    assert!(!c.merge_worker_batch(id, old.batch.clone(), expected));
    assert!(matches!(
        c.worker_batch(id, key).unwrap().runs[0].status,
        Run::Settled { .. }
    ));
    let next = c.batch_gen(id, key);
    assert!(next > expected);
    assert!(!c.merge_worker_batch(&"first".parse().unwrap(), old.batch.clone(), 0));
    assert!(c.merge_worker_batch(id, old.batch.clone(), next));
    assert!(!c.merge_worker_batch(id, old.batch.clone(), next));
    let before_detach = c.batch_gen(id, key);
    c.apply(Update::Catalog(Box::new(Change::ThreadRemoved {
        thread_id: "worker".parse().unwrap(),
        workspace_id: "branch".parse().unwrap(),
        detached_child_ids: Vec::new(),
    })));
    assert!(!c.merge_worker_batch(id, old.batch.clone(), before_detach));
    assert!(
        c.worker_batch(id, key).unwrap().runs[0]
            .worker_thread_id
            .is_none()
    );
    c.threads.retain(|t| t.id != *id);
    assert!(!c.merge_worker_batch(id, old.batch.clone(), c.batch_gen(id, key)));
}

#[test]
fn quota_projection_commits_with_its_catalog_and_survives_settings_edits() {
    use harn_protocol::{
        ProviderInstance, ProviderIsolation, ProviderQuota, ProviderSettings, QuotaDisplayState,
    };
    let mut projection = Projection::default();
    let mut snapshot = snapshot();
    let mut account = ProviderInstance {
        id: "account".parse().unwrap(),
        driver_kind: DriverKind::Codex,
        settings: ProviderSettings {
            label: "Work".into(),
            system_prompt: None,
            worker_access: Default::default(),
        },
        isolation: ProviderIsolation::HostDefault,
        revision: 1,
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    snapshot.provider_instances.push(account.clone());
    let quota = ProviderQuota {
        instance_id: account.id.clone(),
        state: QuotaDisplayState::RateLimited {
            earliest_reset_at_ms: Some(50),
        },
        snapshot: None,
        snapshot_at_ms: None,
        limited_at_ms: Some(10),
        limit_reset_at_ms: Some(50),
    };
    projection.start(snapshot).unwrap();
    assert!(projection.acknowledge().is_none());
    assert!(
        projection
            .update(Update::Quota(quota.clone()))
            .unwrap()
            .is_none()
    );
    let mut live = projection.end().unwrap().unwrap();
    account.revision += 1;
    account.settings.label = "Renamed".into();
    live.apply(Update::Catalog(Box::new(
        Change::ProviderInstanceUpserted {
            instance: account.clone(),
        },
    )));
    assert_eq!(live.provider(&account.id), Some(&account));
    assert_eq!(live.quotas.get(&account.id), Some(&quota));
    live.apply(Update::Catalog(Box::new(Change::ProviderInstanceRemoved {
        instance_id: account.id,
    })));
    live.apply(Update::Quota(quota));
    assert!(live.quotas.is_empty());
}

#[test]
fn tree_pins_root_workspace_first_and_resolves_root_workspace() {
    let mut c = catalog();
    let project: harn_protocol::ProjectId = "project".parse().unwrap();

    // Give a linked worktree lower sort_order and earlier creation time than the root.
    let mut early = ws("early", None);
    early.sort_order = -10;
    early.created_at_ms = 0;
    c.workspaces.push(early);
    if let Some(root) = c.workspaces.iter_mut().find(|w| w.id.as_str() == "root") {
        root.vcs_kind = VcsKind::ProjectFolder;
        root.sort_order = 5;
        root.created_at_ms = 100;
        // Even a malformed parent pointer must not demote the root workspace.
        root.parent_workspace_id = Some("branch".parse().unwrap());
    }

    let order: Vec<&str> = c
        .tree(&project)
        .into_iter()
        .map(|(w, _)| w.id.as_str())
        .collect();
    assert_eq!(order[0], "root");
    assert_eq!(
        c.root_workspace(&project).map(|w| w.id.as_str()),
        Some("root")
    );

    // Fallback resolves by root vcs_kind if root_workspace_id ever points elsewhere.
    c.projects[0].root_workspace_id = "missing".parse().unwrap();
    assert_eq!(
        c.root_workspace(&project).map(|w| w.id.as_str()),
        Some("root")
    );
}
