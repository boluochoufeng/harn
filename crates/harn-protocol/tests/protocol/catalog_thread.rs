//! Project, workspace, provider, thread, and notification DTO contract tests.

use std::collections::BTreeMap;

use harn_protocol::{
    ApprovalDecision, ApprovalId, AssistantMessageEvent, AssistantMessagePhase, AuthStatus,
    DriverKind, EnvironmentId, EventAppendedNotification, EventPayload, EventSeq, FocusCounts,
    FocusCountsChangedNotification, HomeIsolation, METHOD_PROJECT_REMOVE, METHOD_WORKSPACE_CREATE,
    METHOD_WORKSPACE_REMOVE, MarkReadMode, MarkReadOutcome, ModelInfo, PermissionModeOption,
    ProbeFreshness, Project, ProjectAddParams, ProjectAddResult, ProjectId, ProjectListParams,
    ProjectListResult, ProjectRemoveParams, ProjectRemoveResult, PromptAttachment,
    ProviderAddInstanceParams, ProviderAddInstanceResult, ProviderHealthStatus, ProviderInstance,
    ProviderInstanceHealth, ProviderInstanceId, ProviderListInstancesResult,
    ProviderProbeHealthParams, ProviderProbeHealthResult, ProviderQuotaEntry,
    ProviderRefreshQuotaParams, ProviderRefreshQuotaResult, QuestionAskedEvent, QuestionItem,
    QuestionOption, QuotaAvailability, QuotaUpdatedNotification, ReasoningEffortCatalog,
    ReasoningEffortOption, RemoveMode, RpcErrorKind, RpcErrorObject, SystemSubscribeEventsParams,
    SystemSubscribeEventsResult, Thread, ThreadAnswerQuestionParams, ThreadAnswerQuestionResult,
    ThreadCancelTurnParams, ThreadCancelTurnResult, ThreadCreateParams, ThreadCreateResult,
    ThreadDeleteParams, ThreadDeleteResult, ThreadEvent, ThreadEventCursor, ThreadEventsParams,
    ThreadEventsResult, ThreadId, ThreadListParams, ThreadListResult, ThreadMarkReadParams,
    ThreadMarkReadResult, ThreadResolveApprovalParams, ThreadResolveApprovalResult,
    ThreadSendMessageParams, ThreadSendMessageResult, ThreadStatus,
    ThreadStatusChangedNotification, TurnId, VcsKind, Workspace, WorkspaceChildPolicy,
    WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreatePreflightParams,
    WorkspaceCreatePreflightResult, WorkspaceCreateResult, WorkspaceId, WorkspaceListParams,
    WorkspaceListResult, WorkspaceRemoveParams, WorkspaceRemoveResult,
};
use serde_json::json;

use crate::common::{assert_json_round_trip, sample_quota_snapshot};

#[test]
fn project_workspace_and_subscribe_dtos_round_trip() {
    let project_id = ProjectId::try_new("prj_1").unwrap();
    let workspace_id = WorkspaceId::try_new("ws_1").unwrap();

    assert_json_round_trip(&SystemSubscribeEventsParams {
        after_seq: EventSeq::new(42),
        workspace_id: Some(workspace_id.clone()),
    });
    assert_json_round_trip(&SystemSubscribeEventsResult {
        subscribed: true,
        latest_event_seq: EventSeq::new(45),
    });

    let project = Project {
        root_workspace_id: workspace_id.clone(),
        id: project_id.clone(),
        environment_id: EnvironmentId::local(),
        name: "harn".to_owned(),
        root_path: "/repos/harn".to_owned(),
        default_base_ref: "master".to_owned(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };
    assert_json_round_trip(&ProjectListParams {
        environment_id: Some(EnvironmentId::local()),
    });
    assert_json_round_trip(&ProjectListResult {
        projects: vec![project.clone()],
    });
    assert_json_round_trip(&ProjectAddParams {
        root_path: "/repos/harn".to_owned(),
        name: Some("harn".to_owned()),
        default_base_ref: Some("master".to_owned()),
    });

    let workspace = Workspace {
        id: workspace_id,
        project_id: project_id.clone(),
        parent_workspace_id: None,
        name: "main".to_owned(),
        vcs_kind: VcsKind::ProjectFolder,
        path: "/repos/harn".to_owned(),
        branch_or_change: "local".to_owned(),
        base_ref: "master".to_owned(),
        preview_port: Some(5173),
        memory_limit_mb: Some(2048),
        sort_order: 0,
        created_at_ms: 1_100,
        updated_at_ms: 1_100,
    };
    assert_json_round_trip(&WorkspaceListParams {
        project_id: Some(project_id.clone()),
    });
    assert_json_round_trip(&WorkspaceListResult {
        workspaces: vec![workspace.clone()],
    });
    assert_json_round_trip(&ProjectAddResult { project, workspace });
    assert_json_round_trip(&WorkspaceCreatePreflightParams {
        project_id,
        base_ref: None,
        parent_workspace_id: None,
    });
    use WorkspaceCreatePreflightResult::*;
    for result in [
        Ready {
            resolved_base_ref: "main".into(),
        },
        NotGitRepository,
        UnbornRepository,
        BaseRefNotFound {
            base_ref: "oops".into(),
        },
        InvalidBaseRef {
            base_ref: "-bad".into(),
            reason: "invalid".into(),
        },
        ParentHeadUnresolvable {
            reference: "HEAD".into(),
        },
        ParentNotInRepository,
    ] {
        assert_json_round_trip(&result);
    }
}

#[test]
fn provider_dtos_round_trip() {
    let instance_id = ProviderInstanceId::try_new("prv_1").unwrap();
    let quota = sample_quota_snapshot();
    let instance = ProviderInstance {
        allow_as_worker: true,
        system_prompt_append: None,
        id: instance_id.clone(),
        driver_kind: DriverKind::Codex,
        label: "Work Account".to_owned(),
        isolated_home_dir: Some("/home/u/.harn/accounts/prv_1".to_owned()),
        quota_availability: QuotaAvailability::Available,
        quota_snapshot: Some(quota.clone()),
        quota_updated_at_ms: Some(1_200),
        created_at_ms: 1_200,
        updated_at_ms: 1_200,
    };
    assert_json_round_trip(&HomeIsolation::Managed);
    assert_json_round_trip(&HomeIsolation::HostDefault);
    assert_json_round_trip(&ProviderListInstancesResult {
        instances: vec![instance.clone()],
    });
    for driver_kind in [
        DriverKind::Codex,
        DriverKind::Agy,
        DriverKind::Qwen,
        DriverKind::Cursor,
    ] {
        assert_json_round_trip(&ProviderAddInstanceParams {
            driver_kind,
            label: "Work Account".to_owned(),
            isolation: HomeIsolation::Managed,
        });
        assert_json_round_trip(&ProviderAddInstanceResult {
            instance: ProviderInstance {
                driver_kind,
                ..instance.clone()
            },
        });
    }
    assert_json_round_trip(&ProviderProbeHealthParams {
        instance_id: Some(instance_id.clone()),
        model_id: Some("model-a".into()),
        freshness: ProbeFreshness::ForceRefresh,
    });
    let default_probe: ProviderProbeHealthParams = serde_json::from_value(json!({})).unwrap();
    assert_eq!(default_probe.freshness, ProbeFreshness::CachedOrProbe);
    assert_json_round_trip(&ProviderProbeHealthResult {
        instances: vec![
            ProviderInstanceHealth {
                instance_id: instance_id.clone(),
                driver_kind: DriverKind::Codex,
                label: "Work Account".to_owned(),
                health: ProviderHealthStatus::Healthy {
                    supports_system_prompt_append: None,
                    quota_support: harn_protocol::ProviderQuotaSupport::IncludedInHealthProbe,
                    tier: None,
                    cli_version: Some("0.174.0".to_owned()),
                    auth: AuthStatus::Authenticated {
                        auth_mode: "chatgpt".to_owned(),
                        plan_type: Some("pro".to_owned()),
                    },
                    models: vec![ModelInfo {
                        id: "gpt-5-codex".to_owned(),
                        display_name: "GPT-5 Codex".to_owned(),
                        is_default: true,
                        reasoning_efforts: ReasoningEffortCatalog::Supported {
                            options: vec![ReasoningEffortOption {
                                id: "high".to_owned(),
                                label: None,
                            }],
                            default: Some("high".to_owned()),
                        },
                    }],
                    allowed_permission_modes: vec![PermissionModeOption {
                        id: "auto".to_owned(),
                        label: "Approve for me".to_owned(),
                        description: None,
                        is_read_only_hint: Some(false),
                    }],
                    default_permission_mode: Some("auto".to_owned()),
                },
            },
            ProviderInstanceHealth {
                instance_id: ProviderInstanceId::try_new("prv_2").unwrap(),
                driver_kind: DriverKind::Agy,
                label: "Missing".to_owned(),
                health: ProviderHealthStatus::Unavailable {
                    error: RpcErrorObject::from_kind(
                        RpcErrorKind::DriverUnavailable {
                            install_hint: Some("install cli".to_owned()),
                        },
                        "missing cli",
                    ),
                },
            },
        ],
    });
    assert_json_round_trip(&ProviderRefreshQuotaParams {
        instance_id: Some(instance_id.clone()),
    });
    assert_json_round_trip(&ProviderRefreshQuotaResult {
        quotas: vec![ProviderQuotaEntry {
            refresh_error: None,
            instance_id,
            driver_kind: DriverKind::Codex,
            quota_availability: QuotaAvailability::Available,
            quota_snapshot: Some(quota),
            updated_at_ms: Some(1_250),
        }],
    });
}

#[test]
fn prompt_attachments_require_variant_specific_fields() {
    for invalid in [
        json!({"kind":"file","id":"a","label":"file","payload":"text"}),
        json!({"kind":"diff_note","id":"a","label":"diff","payload":"text"}),
        json!({"kind":"diff_note","id":"a","label":"diff","payload":"text","file_path":"lib.rs"}),
    ] {
        assert!(serde_json::from_value::<PromptAttachment>(invalid).is_err());
    }
}

#[test]
fn thread_dtos_round_trip() {
    let workspace_id = WorkspaceId::try_new("ws_1").unwrap();
    let instance_id = ProviderInstanceId::try_new("prv_1").unwrap();
    let thread_id = ThreadId::try_new("thr_1").unwrap();
    let turn_id = TurnId::try_new("trn_1").unwrap();
    let approval_id = ApprovalId::try_new("apr_1").unwrap();

    let thread = Thread {
        role: harn_protocol::ThreadRole::User,
        hold_auto_wake: false,
        id: thread_id.clone(),
        workspace_id: workspace_id.clone(),
        parent_thread_id: None,
        provider_instance_id: instance_id.clone(),
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("auto".to_owned()),
        provider_session_id: Some("codex_thr_1".to_owned()),
        title: "Build A1.3".to_owned(),
        status: ThreadStatus::NeedsDecision {
            turn_id: turn_id.clone(),
            approval_id: approval_id.clone(),
        },
        total_input_tokens: 1_200,
        total_output_tokens: 450,
        created_at_ms: 1_300,
        updated_at_ms: 1_350,
    };
    assert_json_round_trip(&ThreadListParams {
        workspace_id: Some(workspace_id.clone()),
    });
    assert_json_round_trip(&ThreadListResult {
        threads: vec![thread.clone()],
    });
    assert_json_round_trip(&ThreadCreateParams {
        client_request_id: None,
        workspace_id,
        provider_instance_id: instance_id,
        model_id: Some("gpt-5-codex".to_owned()),
        permission_mode: Some("auto".to_owned()),
        title: Some("Build A1.3".to_owned()),
    });
    assert_json_round_trip(&ThreadCreateResult { thread });
    assert_json_round_trip(&ThreadSendMessageParams {
        client_request_id: None,
        thread_id: thread_id.clone(),
        text: "Run cargo test".to_owned(),
        context: None,
        reasoning_effort: Some("high".to_owned()),
    });
    assert_json_round_trip(&ThreadSendMessageResult {
        turn_id: turn_id.clone(),
        event_seq: EventSeq::new(10),
    });
    assert_json_round_trip(&ThreadCancelTurnParams {
        target: harn_protocol::CancelTarget::ActiveTurn,
        thread_id: thread_id.clone(),
    });
    assert_json_round_trip(&ThreadCancelTurnResult { ok: true });
    for (mode, wire) in [
        (
            MarkReadMode::Explicit,
            serde_json::json!({"kind":"explicit"}),
        ),
        (
            MarkReadMode::VisibleCompletion {
                completed_seq: EventSeq::new(5),
            },
            serde_json::json!({"kind":"visible_completion","completed_seq":5}),
        ),
    ] {
        let params = ThreadMarkReadParams {
            thread_id: thread_id.clone(),
            mode,
        };
        assert_eq!(serde_json::to_value(&params).unwrap()["mode"], wire);
        assert_json_round_trip(&params);
    }
    for (outcome, wire) in [
        (MarkReadOutcome::MarkedRead, "marked_read"),
        (MarkReadOutcome::AlreadyIdle, "already_idle"),
        (MarkReadOutcome::Superseded, "superseded"),
    ] {
        let result = ThreadMarkReadResult { outcome };
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::json!({"outcome":wire})
        );
        assert_json_round_trip(&result);
    }
    assert_json_round_trip(&ThreadResolveApprovalParams {
        thread_id: thread_id.clone(),
        approval_id: approval_id.clone(),
        decision: ApprovalDecision::AllowOnce,
    });
    assert_json_round_trip(&ThreadResolveApprovalResult { ok: true });
    assert_json_round_trip(&ThreadAnswerQuestionParams {
        thread_id: thread_id.clone(),
        approval_id: approval_id.clone(),
        answers: BTreeMap::from([("q1".to_owned(), vec!["yes".to_owned()])]),
    });
    assert_json_round_trip(&ThreadAnswerQuestionResult { ok: true });
    let seq = EventSeq::new(5);
    for (cursor, wire) in [
        (
            ThreadEventCursor::Latest,
            serde_json::json!({"kind":"latest"}),
        ),
        (
            ThreadEventCursor::Before { seq },
            serde_json::json!({"kind":"before","seq":5}),
        ),
        (
            ThreadEventCursor::After { seq },
            serde_json::json!({"kind":"after","seq":5}),
        ),
    ] {
        let params = ThreadEventsParams {
            thread_id: thread_id.clone(),
            cursor,
            limit: Some(50),
        };
        assert_eq!(serde_json::to_value(&params).unwrap()["cursor"], wire);
        assert_json_round_trip(&params);
    }
    assert_json_round_trip(&ThreadEventsResult {
        has_more: true,
        events: vec![ThreadEvent {
            seq: EventSeq::new(6),
            thread_id,
            turn_id: Some(turn_id),
            payload: EventPayload::QuestionAsked(QuestionAskedEvent {
                approval_id,
                tool_call_id: None,
                message: None,
                is_blocking: true,
                questions: vec![QuestionItem {
                    id: "q1".to_owned(),
                    header: Some("Confirm".to_owned()),
                    question: "Proceed?".to_owned(),
                    options: vec![QuestionOption {
                        label: "Yes".to_owned(),
                        description: Some("Continue".to_owned()),
                    }],
                    allow_other: false,
                    allow_multiple: false,
                    is_secret: false,
                    required: None,
                    constraint: None,
                }],
            }),
            created_at_ms: 1_400,
        }],
    });
}

#[test]
fn catalog_notifications_preserve_empty_collections_and_explicit_prompt_reset() {
    use harn_protocol::{CatalogChangedNotification, CatalogSnapshotNotification};

    let snapshot = CatalogSnapshotNotification {
        projects: vec![],
        workspaces: vec![],
        threads: vec![],
        provider_instances: vec![],
    };
    assert_json_round_trip(&snapshot);
    assert_eq!(
        serde_json::to_value(snapshot).unwrap(),
        json!({
            "projects": [], "workspaces": [], "threads": [], "provider_instances": []
        })
    );

    let change = CatalogChangedNotification::ProviderSystemPromptUpdated {
        instance_id: ProviderInstanceId::try_new("prv_1").unwrap(),
        system_prompt_append: None,
        updated_at_ms: 42,
    };
    assert_json_round_trip(&change);
    assert_eq!(
        serde_json::to_value(change).unwrap(),
        json!({
            "kind": "provider_system_prompt_updated", "instance_id": "prv_1",
            "system_prompt_append": null, "updated_at_ms": 42
        })
    );

    let removed = CatalogChangedNotification::ProviderInstanceRemoved {
        instance_id: ProviderInstanceId::try_new("prv_1").unwrap(),
    };
    assert_json_round_trip(&removed);
    assert_eq!(
        serde_json::to_value(removed).unwrap(),
        json!({ "kind": "provider_instance_removed", "instance_id": "prv_1" })
    );
    assert_eq!(
        harn_protocol::METHOD_PROVIDER_REMOVE_INSTANCE,
        "provider.remove_instance"
    );
    assert_json_round_trip(&harn_protocol::ProviderRemoveInstanceParams {
        instance_id: ProviderInstanceId::try_new("prv_1").unwrap(),
    });
    assert_json_round_trip(&harn_protocol::ProviderRemoveInstanceResult {
        instance_id: ProviderInstanceId::try_new("prv_1").unwrap(),
    });
}

#[test]
fn notification_dtos_round_trip() {
    let workspace_id = WorkspaceId::try_new("ws_1").unwrap();
    let instance_id = ProviderInstanceId::try_new("prv_1").unwrap();
    let thread_id = ThreadId::try_new("thr_1").unwrap();
    let turn_id = TurnId::try_new("trn_1").unwrap();
    let quota = sample_quota_snapshot();

    use harn_protocol::{
        StreamDelta, StreamSnapshotItem, ThreadStreamDeltaNotification,
        ThreadStreamSnapshotNotification,
    };
    for delta in [
        StreamDelta::AssistantMessage {
            item_id: "msg".into(),
            delta: "hi".into(),
            phase: None,
        },
        StreamDelta::Reasoning {
            item_id: "reason".into(),
            summary_index: 1,
            delta: "why".into(),
        },
        StreamDelta::ToolOutput {
            tool_call_id: "tool".into(),
            delta: "ok".into(),
        },
    ] {
        let notification = ThreadStreamDeltaNotification {
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            turn_id: turn_id.clone(),
            delta,
            created_at_ms: 1_400,
        };
        assert_json_round_trip(&notification);
        let wire = serde_json::to_value(&notification).unwrap();
        assert!(wire.get("seq").is_none());
        assert!(wire["delta"].get("phase").is_none());
    }
    assert_json_round_trip(&ThreadStreamSnapshotNotification {
        thread_id: thread_id.clone(),
        workspace_id: workspace_id.clone(),
        turn_id: turn_id.clone(),
        items: vec![
            StreamSnapshotItem::AssistantMessage {
                item_id: "msg".into(),
                text: "hi".into(),
                phase: Some(AssistantMessagePhase::Commentary),
                started_at_ms: 1_400,
            },
            StreamSnapshotItem::Reasoning {
                item_id: "reason".into(),
                summary_parts: vec!["why".into()],
                started_at_ms: 1_400,
            },
            StreamSnapshotItem::ToolOutput {
                tool_call_id: "tool".into(),
                output: "ok".into(),
                updated_at_ms: 1_401,
            },
        ],
        updated_at_ms: 1_401,
    });

    assert_json_round_trip(&EventAppendedNotification {
        seq: EventSeq::new(11),
        thread_id: thread_id.clone(),
        workspace_id: workspace_id.clone(),
        turn_id: Some(turn_id),
        payload: EventPayload::AssistantMessage(AssistantMessageEvent {
            incomplete: true,
            item_id: "msg_1".to_owned(),
            text: "done".to_owned(),
            phase: Some(AssistantMessagePhase::FinalAnswer),
        }),
        created_at_ms: 1_450,
    });
    assert_json_round_trip(&ThreadStatusChangedNotification {
        thread_id,
        workspace_id,
        status: ThreadStatus::Ready,
    });
    let focus = FocusCounts {
        needs_decision: 1,
        ready: 2,
        error: 3,
    };
    let focus_notif = FocusCountsChangedNotification::from(focus);
    assert_eq!(FocusCounts::from(focus_notif), focus);
    assert_json_round_trip(&focus_notif);
    assert_json_round_trip(&QuotaUpdatedNotification {
        provider_instance_id: instance_id,
        quota_availability: QuotaAvailability::Available,
        quota_snapshot: Some(quota),
        updated_at_ms: Some(1_500),
    });
}

#[test]
fn project_and_workspace_lifecycle_dtos_round_trip() {
    assert_eq!(METHOD_PROJECT_REMOVE, "project.remove");
    assert_eq!(METHOD_WORKSPACE_CREATE, "workspace.create");
    assert_eq!(METHOD_WORKSPACE_REMOVE, "workspace.remove");

    let project_id = ProjectId::try_new("prj_1").unwrap();
    let parent_id = WorkspaceId::try_new("ws_parent").unwrap();
    let child_id = WorkspaceId::try_new("ws_child").unwrap();

    // `project.remove` defaults to RemoveMode::Safe when omitted on the wire.
    let decoded_proj_rm: ProjectRemoveParams = serde_json::from_value(
        json!({"project_id": "prj_1", "expected_workspace_ids": ["ws_parent"]}),
    )
    .unwrap();
    assert_eq!(
        decoded_proj_rm,
        ProjectRemoveParams {
            expected_workspace_ids: vec![parent_id.clone()],
            project_id: project_id.clone(),
            remove_mode: RemoveMode::Safe,
        }
    );
    assert_json_round_trip(&ProjectRemoveParams {
        expected_workspace_ids: vec![parent_id.clone()],
        project_id: project_id.clone(),
        remove_mode: RemoveMode::Force,
    });
    assert_json_round_trip(&ProjectRemoveResult {
        project_id: project_id.clone(),
        removed_workspace_ids: vec![parent_id.clone(), child_id.clone()],
    });

    // `workspace.create` tagged enum variants and wire shapes.
    let new_wt_params = WorkspaceCreateParams {
        project_id: project_id.clone(),
        name: Some("Auth worktree".to_owned()),
        mode: WorkspaceCreateMode::NewWorktree {
            branch_name: Some("feat/auth".to_owned()),
            base_ref: Some("main".to_owned()),
            parent_workspace_id: Some(parent_id.clone()),
        },
    };
    let new_wt_json = serde_json::to_value(&new_wt_params).unwrap();
    assert_eq!(
        new_wt_json,
        json!({
            "project_id": "prj_1",
            "name": "Auth worktree",
            "mode": {
                "kind": "new_worktree",
                "branch_name": "feat/auth",
                "base_ref": "main",
                "parent_workspace_id": "ws_parent"
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<WorkspaceCreateParams>(new_wt_json).unwrap(),
        new_wt_params
    );

    let existing_branch_params = WorkspaceCreateParams {
        project_id: project_id.clone(),
        name: None,
        mode: WorkspaceCreateMode::ExistingBranchWorktree {
            branch_name: "main".to_owned(),
            base_ref: None,
        },
    };
    let existing_json = serde_json::to_value(&existing_branch_params).unwrap();
    assert_eq!(
        existing_json,
        json!({
            "project_id": "prj_1",
            "mode": {
                "kind": "existing_branch_worktree",
                "branch_name": "main"
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<WorkspaceCreateParams>(existing_json).unwrap(),
        existing_branch_params
    );

    assert_json_round_trip(&WorkspaceCreateResult {
        workspace: Workspace {
            id: child_id.clone(),
            project_id,
            parent_workspace_id: Some(parent_id.clone()),
            name: "feat/auth".to_owned(),
            vcs_kind: VcsKind::GitWorktree,
            path: "/tmp/harn/worktrees/prj_1/feat-auth-ws_child".to_owned(),
            branch_or_change: "feat/auth".to_owned(),
            base_ref: "main".to_owned(),
            preview_port: None,
            memory_limit_mb: None,
            sort_order: 1,
            created_at_ms: 1_600,
            updated_at_ms: 1_600,
        },
    });

    // `workspace.remove` defaults to Safe + KeepChildren.
    assert_eq!(
        WorkspaceChildPolicy::default(),
        WorkspaceChildPolicy::KeepChildren
    );
    assert_eq!(
        serde_json::to_value(WorkspaceChildPolicy::KeepChildren).unwrap(),
        json!({"kind": "keep_children"})
    );
    assert_eq!(
        serde_json::to_value(WorkspaceChildPolicy::RemoveChildren {
            expected_descendant_ids: vec![child_id.clone()]
        })
        .unwrap(),
        json!({"kind": "remove_children", "expected_descendant_ids": ["ws_child"]})
    );
    let decoded_ws_rm: WorkspaceRemoveParams =
        serde_json::from_value(json!({"workspace_id": "ws_parent"})).unwrap();
    assert_eq!(
        decoded_ws_rm,
        WorkspaceRemoveParams {
            workspace_id: parent_id.clone(),
            remove_mode: RemoveMode::Safe,
            child_policy: WorkspaceChildPolicy::KeepChildren,
        }
    );
    assert_json_round_trip(&WorkspaceRemoveParams {
        workspace_id: parent_id.clone(),
        remove_mode: RemoveMode::Force,
        child_policy: WorkspaceChildPolicy::RemoveChildren {
            expected_descendant_ids: vec![child_id.clone()],
        },
    });
    assert_json_round_trip(&WorkspaceRemoveResult {
        removed_workspace_ids: vec![parent_id],
        detached_child_ids: vec![child_id],
    });
}

#[test]
fn strict_creation_and_removal_wire_contracts() {
    use serde_json::json;
    for wire in [
        json!({"kind": "new_worktree"}),
        json!({"kind": "new_worktree", "branch_name": null}),
    ] {
        assert_eq!(
            serde_json::from_value::<WorkspaceCreateMode>(wire).unwrap(),
            WorkspaceCreateMode::NewWorktree {
                branch_name: None,
                base_ref: None,
                parent_workspace_id: None
            }
        );
    }
    let with_parent = json!({
        "kind": "existing_branch_worktree",
        "branch_name": "topic",
        "parent_workspace_id": "ws_a"
    });
    assert!(serde_json::from_value::<WorkspaceCreateMode>(with_parent).is_err());
    assert!(
        serde_json::from_value::<WorkspaceChildPolicy>(json!({"kind": "remove_children"})).is_err()
    );
    assert!(serde_json::from_value::<ProjectRemoveParams>(json!({"project_id": "prj_a"})).is_err());
    assert!(serde_json::from_value::<VcsKind>(json!("git_branch")).is_err());
    assert!(VcsKind::ProjectFolder.is_project_folder());
    assert_json_round_trip(&harn_protocol::RpcErrorKind::WorkspacesChanged {
        actual_workspace_ids: vec![WorkspaceId::try_new("ws_a").unwrap()],
    });
}

#[test]
fn thread_deletion_round_trips_with_and_without_children() {
    use harn_protocol::CatalogChangedNotification;
    let thread_id = ThreadId::try_new("thr_1").unwrap();
    let workspace_id = WorkspaceId::try_new("ws_1").unwrap();
    assert_json_round_trip(&ThreadDeleteParams {
        thread_id: thread_id.clone(),
    });
    for detached_child_ids in [vec![], vec![ThreadId::try_new("thr_2").unwrap()]] {
        let result = ThreadDeleteResult {
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            detached_child_ids,
        };
        assert_json_round_trip(&result);
        let mut expected = json!({
            "thread_id": "thr_1",
            "workspace_id": "ws_1",
            "detached_child_ids": result.detached_child_ids,
        });
        assert_eq!(serde_json::to_value(&result).unwrap(), expected);
        expected["kind"] = json!("thread_removed");
        let change = CatalogChangedNotification::ThreadRemoved {
            thread_id: thread_id.clone(),
            workspace_id: workspace_id.clone(),
            detached_child_ids: result.detached_child_ids,
        };
        assert_json_round_trip(&change);
        assert_eq!(serde_json::to_value(change).unwrap(), expected);
    }
}

#[test]
fn single_use_requests_and_cancel_targets_have_explicit_wire_shapes() {
    use harn_protocol::{
        CancelTarget, ThreadReconcileRequestParams as Query,
        ThreadReconcileRequestResult as Receipt, ThreadRequestTarget as Target,
    };
    let thread_id: ThreadId = "thread".parse().unwrap();
    let turn_id: TurnId = "turn".parse().unwrap();
    assert!(
        serde_json::from_value::<ThreadCancelTurnParams>(json!({"thread_id":"thread"})).is_err()
    );
    assert_eq!(
        serde_json::to_value(CancelTarget::ActiveTurn).unwrap(),
        json!({"kind":"active_turn"})
    );
    assert_eq!(
        serde_json::to_value(CancelTarget::Turn {
            turn_id: turn_id.clone()
        })
        .unwrap(),
        json!({"kind":"turn","turn_id":"turn"})
    );
    for target in [
        Target::Create {
            workspace_id: "workspace".parse().unwrap(),
        },
        Target::SendMessage {
            thread_id: thread_id.clone(),
        },
        Target::Enqueue {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
        },
    ] {
        assert_json_round_trip(&Query {
            client_request_id: "request".parse().unwrap(),
            target,
        });
    }
    for (result, state) in [
        (Receipt::NotCommitted, "not_committed"),
        (Receipt::Created { thread_id }, "created"),
        (
            Receipt::Launching {
                turn_id: turn_id.clone(),
            },
            "launching",
        ),
        (
            Receipt::Persisted {
                turn_id,
                event_seq: EventSeq(42),
            },
            "persisted",
        ),
        (Receipt::Enqueued { revision: 3 }, "enqueued"),
    ] {
        assert_json_round_trip(&result);
        assert_eq!(serde_json::to_value(result).unwrap()["state"], state);
    }
}
