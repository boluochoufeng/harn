//! Core turn lifecycle, approval/question interaction, cancellation, and error recovery tests.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use harn_agent::acp::{AcpAgent, AcpDriver, AcpDriverConfig, AcpLaunch};
use harn_agent::{ModelInfo, ToolCallStatus};
use harn_daemon::{DaemonConfig, DaemonServer, DriverRegistry};
use harn_ledger::QuotaDisplayState;
use harn_protocol::{
    ApprovalDecision, ApprovalId, AssistantMessageEvent, DriverKind, EventAppendedNotification,
    EventKind, EventPayload, EventSeq, FocusCounts, HomeIsolation, METHOD_PROJECT_ADD,
    METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH,
    METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS, METHOD_THREAD_CANCEL_TURN,
    METHOD_THREAD_CREATE, METHOD_THREAD_EVENTS, METHOD_THREAD_MARK_READ,
    METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE, NOTIF_EVENT_APPENDED,
    NOTIF_THREAD_STREAM_DELTA, NOTIF_THREAD_STREAM_SNAPSHOT, PlanStepStatus, ProbeFreshness,
    ProjectAddParams, ProjectAddResult, ProviderAddInstanceParams, ProviderHealthStatus,
    ProviderProbeHealthParams, RPC_CODE_INVALID_STATE_TRANSITION, StreamDelta, StreamSnapshotItem,
    SystemStatusResult, SystemSubscribeEventsParams, SystemSubscribeEventsResult,
    ThreadCancelTurnParams, ThreadCancelTurnResult, ThreadCreateParams, ThreadCreateResult,
    ThreadEventsParams, ThreadEventsResult, ThreadMarkReadParams, ThreadMarkReadResult,
    ThreadResolveApprovalParams, ThreadResolveApprovalResult, ThreadSendMessageParams,
    ThreadSendMessageResult, ThreadStatus, ThreadStreamDeltaNotification,
    ThreadStreamSnapshotNotification, ToolResultEvent,
};
use tokio::time;

use super::scripted_driver::*;
use crate::common::{RpcClient, ShortTempDir};

#[tokio::test]
async fn full_lifecycle_approvals_questions_usage_dedup_and_invalid_transitions() {
    let temp = ShortTempDir::new("life");
    let project_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let (project_id, workspace_id, provider) =
        seed_project_ws_provider(&mut client, &project_dir, HomeIsolation::Managed).await;
    assert_provider_probe_and_quota(&mut client, &fake_driver, &project_id, &provider).await;

    let thread = create_thread(
        &mut client,
        &workspace_id,
        &provider.id,
        Some("Lifecycle test"),
    )
    .await;
    assert_eq!(thread.status, ThreadStatus::Idle);
    let mut subscriber = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = subscriber
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: Some(workspace_id.clone()),
            }),
        )
        .await;
    assert_approval_and_question_turn(&mut client, &workspace_id, &thread.id).await;

    let at_ready = wait_for_thread_status(&mut client, &workspace_id, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(at_ready.total_input_tokens, 150);
    assert_eq!(at_ready.total_output_tokens, 50);
    assert_eq!(
        at_ready.provider_session_id.as_deref(),
        Some("fake_codex_session_1")
    );

    let mark_res: ThreadMarkReadResult = client
        .call(
            METHOD_THREAD_MARK_READ,
            Some(ThreadMarkReadParams {
                mode: harn_protocol::MarkReadMode::Explicit,
                thread_id: thread.id.clone(),
            }),
        )
        .await;
    assert_eq!(mark_res.outcome, harn_protocol::MarkReadOutcome::MarkedRead);

    let final_status: SystemStatusResult = client
        .call::<serde_json::Value, _>(METHOD_SYSTEM_STATUS, None)
        .await;
    assert_eq!(final_status.active_turns, 0);
    assert_eq!(final_status.focus_counts, FocusCounts::default());

    let events: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread.id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: Some(100),
            }),
        )
        .await;
    assert_eq!(
        events
            .events
            .iter()
            .filter(|e| e.kind() == EventKind::ApprovalResolved)
            .count(),
        1,
        "echoed approval resolution must dedup"
    );
    assert_eq!(
        events
            .events
            .iter()
            .filter(|e| e.kind() == EventKind::QuestionAnswered)
            .count(),
        1,
        "question answer must record once"
    );

    let plan = events
        .events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::PlanUpdated(plan) => Some(plan),
            _ => None,
        })
        .unwrap();
    assert_eq!(plan.steps[0].status, PlanStepStatus::InProgress);
    let answered = events
        .events
        .iter()
        .find(|e| e.kind() == EventKind::QuestionAnswered)
        .unwrap();
    let EventPayload::QuestionAnswered(answered_payload) = &answered.payload else {
        panic!("expected QuestionAnswered payload");
    };
    assert_eq!(answered_payload.answers["env"][0], "staging");
    assert_eq!(answered_payload.answers["token"][0], "[REDACTED]");
    assert_eq!(
        telemetry.answered_questions.lock().unwrap()[0].1["token"][0],
        "private-test-answer"
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("private-test-answer")
    );
    loop {
        let notif = subscriber.next_notification().await;
        if notif.method == NOTIF_EVENT_APPENDED {
            let event: harn_protocol::EventAppendedNotification =
                serde_json::from_value(notif.params.unwrap()).unwrap();
            if event.seq == answered.seq {
                assert_eq!(event.payload, answered.payload);
                break;
            }
        }
    }
    drop(subscriber);
    assert_deny_approval_turn(&mut client, &workspace_id, &thread.id).await;

    assert_eq!(telemetry.resolved_approvals.lock().unwrap().len(), 2);
    assert_eq!(telemetry.answered_questions.lock().unwrap().len(), 1);

    drop(client);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
}

async fn assert_deny_approval_turn(
    client: &mut RpcClient,
    workspace_id: &harn_protocol::WorkspaceId,
    thread_id: &harn_protocol::ThreadId,
) {
    let _ = send_message(client, thread_id, "deny_approval").await;
    let _ = wait_for_thread_status(client, workspace_id, thread_id, |s| {
        matches!(s, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    let deny_res: ThreadResolveApprovalResult = client
        .call(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: thread_id.clone(),
                approval_id: ApprovalId::try_new("apr_deny_1").expect("static id valid"),
                decision: ApprovalDecision::Deny {
                    reason: Some("unsafe command".to_owned()),
                },
            }),
        )
        .await;
    assert!(deny_res.ok);
    let _ = wait_for_thread_status(client, workspace_id, thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
}

#[tokio::test]
async fn provider_instructions_are_persisted_per_agy_instance_and_clearable() {
    use harn_protocol::{
        METHOD_PROVIDER_UPDATE_INSTANCE, ProviderInstance, ProviderUpdateInstanceParams,
        RPC_CODE_INVALID_PARAMS,
    };
    let temp = ShortTempDir::new("instructions");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    for driver_kind in [DriverKind::Agy, DriverKind::Qwen, DriverKind::Cursor] {
        let created: harn_protocol::ProviderInstance = client
            .call(
                METHOD_PROVIDER_ADD_INSTANCE,
                Some(ProviderAddInstanceParams {
                    driver_kind,
                    isolation: HomeIsolation::Managed,
                    settings: harn_protocol::ProviderSettings {
                        label: driver_kind.to_string(),
                        system_prompt: None,
                        worker_access: Default::default(),
                    },
                }),
            )
            .await;
        let params = ProviderUpdateInstanceParams {
            instance_id: created.id,
            expected_revision: 1,
            settings: harn_protocol::ProviderSettings {
                system_prompt: Some("Keep answers brief.".into()),
                ..created.settings
            },
        };
        if driver_kind == DriverKind::Agy {
            let updated: ProviderInstance = client
                .call(METHOD_PROVIDER_UPDATE_INSTANCE, Some(params))
                .await;
            assert_eq!(
                updated.settings.system_prompt.as_deref(),
                Some("Keep answers brief.")
            );
        } else {
            let error = client
                .call_err(METHOD_PROVIDER_UPDATE_INSTANCE, Some(params))
                .await;
            assert_eq!(error.code, RPC_CODE_INVALID_PARAMS);
        }
    }
    let list: Vec<harn_protocol::ProviderInstance> = client
        .call(METHOD_PROVIDER_LIST_INSTANCES, None::<()>)
        .await;
    assert_eq!(
        list[0].settings.system_prompt.as_deref(),
        Some("Keep answers brief.")
    );
    assert!(list[1].settings.system_prompt.is_none());
    let cleared: ProviderInstance = client
        .call(
            METHOD_PROVIDER_UPDATE_INSTANCE,
            Some(ProviderUpdateInstanceParams {
                instance_id: list[0].id.clone(),
                expected_revision: 2,
                settings: harn_protocol::ProviderSettings {
                    system_prompt: Some("  \n".into()),
                    ..list[0].settings.clone()
                },
            }),
        )
        .await;
    assert!(cleared.settings.system_prompt.is_none());
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn acp_live_rpc_approvals_cancel_and_persist_events() {
    let temp = ShortTempDir::new("acp");
    let repo = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let mock = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../harn-agent/tests/mock_acp_agent.py")
        .canonicalize()
        .unwrap();
    let record = temp.root.join("acp-record.json");
    let driver = AcpDriver::with_config(
        AcpAgent::Agy,
        AcpDriverConfig {
            launch_override: Some(AcpLaunch {
                executable: "python3".into(),
                args: vec![
                    mock.display().to_string(),
                    "--record".into(),
                    record.display().to_string(),
                ],
            }),
            ..AcpDriverConfig::default()
        },
    );
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(driver)),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: repo.display().to_string(),
                name: Some("ACP".into()),
                default_base_ref: None,
            }),
        )
        .await;
    let provider: harn_protocol::ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                isolation: HomeIsolation::Managed,
                settings: harn_protocol::ProviderSettings {
                    label: "Mock ACP".into(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
            }),
        )
        .await;
    assert_eq!(provider.driver_kind, DriverKind::Agy);
    let health: harn_protocol::ProviderInstanceHealth = client
        .call(
            METHOD_PROVIDER_PROBE_HEALTH,
            Some(ProviderProbeHealthParams {
                instance_id: provider.id.clone(),
                model_id: None,
                freshness: ProbeFreshness::CachedOrProbe,
            }),
        )
        .await;
    let ProviderHealthStatus::Healthy {
        models,
        allowed_permission_modes,
        ..
    } = &health.health
    else {
        panic!("mock ACP health probe failed: {:?}", health.health);
    };
    assert_eq!(models.len(), 2);
    assert!(
        allowed_permission_modes
            .iter()
            .any(|mode| mode.id == "interactive")
    );
    let probe_record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(
        probe_record["env"]["HOME"],
        match &provider.isolation {
            harn_protocol::ProviderIsolation::Managed { home_dir } => home_dir.as_str(),
            _ => panic!(),
        }
    );
    let workspace_id = project.workspace.id;
    let thread: ThreadCreateResult = client
        .call(
            METHOD_THREAD_CREATE,
            Some(ThreadCreateParams {
                client_request_id: None,
                workspace_id: workspace_id.clone(),
                provider_instance_id: provider.id,
                model_id: Some("model-b".into()),
                permission_mode: Some("interactive".into()),
                title: None,
            }),
        )
        .await;
    let thread_id = thread.thread.id;
    for decision in [
        Some(ApprovalDecision::SelectOption {
            option_id: "persist".into(),
        }),
        Some(ApprovalDecision::Deny {
            reason: Some("declined".into()),
        }),
        None,
    ] {
        let _ = send_message(&mut client, &thread_id, "mock turn").await;
        let pending = wait_for_thread_status(&mut client, &workspace_id, &thread_id, |status| {
            matches!(status, ThreadStatus::NeedsDecision { .. })
        })
        .await;
        let ThreadStatus::NeedsDecision { approval_id, .. } = pending.status else {
            panic!("ACP turn must be waiting for a human decision");
        };
        if let Some(decision) = decision {
            let result: ThreadResolveApprovalResult = client
                .call(
                    METHOD_THREAD_RESOLVE_APPROVAL,
                    Some(ThreadResolveApprovalParams {
                        thread_id: thread_id.clone(),
                        approval_id,
                        decision,
                    }),
                )
                .await;
            assert!(result.ok);
            wait_for_thread_status(&mut client, &workspace_id, &thread_id, |status| {
                matches!(status, ThreadStatus::Ready)
            })
            .await;
        } else {
            let result: ThreadCancelTurnResult = client
                .call(
                    METHOD_THREAD_CANCEL_TURN,
                    Some(ThreadCancelTurnParams {
                        target: harn_protocol::CancelTarget::ActiveTurn,
                        thread_id: thread_id.clone(),
                    }),
                )
                .await;
            assert!(result.ok);
            wait_for_thread_status(&mut client, &workspace_id, &thread_id, |status| {
                matches!(status, ThreadStatus::Idle)
            })
            .await;
        }
    }
    let events: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread_id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: Some(100),
            }),
        )
        .await;
    let count = |kind| {
        events
            .events
            .iter()
            .filter(|event| event.kind() == kind)
            .count()
    };
    assert_eq!(count(EventKind::ApprovalRequested), 3);
    assert_eq!(count(EventKind::TurnCompleted), 2);
    assert_eq!(count(EventKind::TurnCancelled), 1);
    assert!(events.events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCall(tc) if tc.tool_call_id == "call-1\nopaque-id"
    )));
    assert!(events.events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::AssistantMessage(AssistantMessageEvent { text, .. })
            if text == "done"
    )));
    assert!(events.events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult(ToolResultEvent {
            status: ToolCallStatus::Declined,
            ..
        })
    )));
    drop(client);
    server.shutdown().await.unwrap();

    let server = DaemonServer::start(&config).await.unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let persisted: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id,
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: Some(100),
            }),
        )
        .await;
    assert_eq!(persisted, events);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_turn_and_rate_limit_error_retry_flow() {
    let temp = ShortTempDir::new("cancel-rl");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let (_project_id, ws_id, prov) =
        seed_project_ws_provider(&mut client, &repo_dir, HomeIsolation::HostDefault).await;
    let thread = create_thread(&mut client, &ws_id, &prov.id, None).await;
    let thread_id = thread.id;

    // 1. Cancel while Running -> Idle.
    let _ = send_message(&mut client, &thread_id, "wait_cancel").await;
    let cancel_res: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: thread_id.clone(),
            }),
        )
        .await;
    assert!(cancel_res.ok);
    let _ = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;

    // 2. Cancel while NeedsDecision -> Idle.
    let _ = send_message(&mut client, &thread_id, "wait_cancel_in_approval").await;
    let _ = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::NeedsDecision { .. })
    })
    .await;
    let cancel_res2: ThreadCancelTurnResult = client
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: thread_id.clone(),
            }),
        )
        .await;
    assert!(cancel_res2.ok);
    let _ = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;

    // 3. Rate limit failure -> Error + QuotaTracker marks account rate limited -> retry succeeds.
    let _ = send_message(&mut client, &thread_id, "rate_limit").await;
    let errored = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    assert_eq!(
        errored.status,
        ThreadStatus::Error {
            code: "rate_limited".to_owned(),
            message: "usage limit exceeded".to_owned(),
        }
    );
    assert_eq!(
        server.quota_state(&prov.id),
        QuotaDisplayState::RateLimited {
            earliest_reset_at_ms: Some(4_102_444_800_000),
        }
    );

    let _ = send_message(&mut client, &thread_id, "hello after retry").await;
    let recovered = wait_for_thread_status(&mut client, &ws_id, &thread_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(recovered.status, ThreadStatus::Ready);

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_during_session_launch_converges_cleanly_without_orphaning_session() {
    let temp = ShortTempDir::new("launch-cancel");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut c1, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut c1, &ws_id, &prov.id, Some("Launch cancel")).await;

    let (start_entered, release_start) = fake_driver.pause_next_start();
    let send_thread_id = thr.id.clone();
    let send_task = tokio::spawn(async move {
        let err = c1
            .call_err(
                METHOD_THREAD_SEND_MESSAGE,
                Some(ThreadSendMessageParams {
                    client_request_id: None,
                    thread_id: send_thread_id,
                    text: "should never reach driver".to_owned(),
                    context: None,
                    reasoning_effort: None,
                }),
            )
            .await;
        (c1, err)
    });

    time::timeout(Duration::from_secs(5), start_entered.notified())
        .await
        .expect("timed out waiting for driver start_session");
    let cancel_res: ThreadCancelTurnResult = c2
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: thr.id.clone(),
            }),
        )
        .await;
    assert!(cancel_res.ok);

    // Still Running while launch finishes cleanly; now release `start_session`.
    release_start.notify_one();
    let (mut c1, send_err) = send_task.await.unwrap();
    assert_eq!(send_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    let after = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;
    assert_eq!(after.status, ThreadStatus::Idle);
    assert!(telemetry.sent_prompts.lock().unwrap().is_empty());

    // Subsequent send reuses the cleanly parked session and finishes Ready.
    let _ = send_message(&mut c1, &thr.id, "after launch cancel").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(telemetry.start_specs.lock().unwrap().len(), 1);

    drop(c1);
    drop(c2);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);
}

async fn resolve_approval_once(
    client: &mut RpcClient,
    thread_id: &harn_protocol::ThreadId,
    apr_id: &str,
) {
    let res: ThreadResolveApprovalResult = client
        .call(
            METHOD_THREAD_RESOLVE_APPROVAL,
            Some(ThreadResolveApprovalParams {
                thread_id: thread_id.clone(),
                approval_id: ApprovalId::try_new(apr_id).expect("static approval id is valid"),
                decision: ApprovalDecision::AllowOnce,
            }),
        )
        .await;
    assert!(res.ok);
}

#[tokio::test]
async fn simultaneous_approvals_queue_in_order_with_strict_chronology() {
    let temp = ShortTempDir::new("par-apr");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let mut sub = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut client, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut client, &ws_id, &prov.id, Some("Parallel approvals")).await;
    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;

    let _ = send_message(&mut client, &thr.id, "two_approvals").await;
    // Wait for `ApprovalRequested(apr_par_1)` AND the marker emitted AFTER `apr_par_2`, proving
    // `apr_par_2` is already queued in `pending_decisions` before we resolve `apr_par_1`.
    let mut saw_apr_1 = false;
    let mut saw_queued_marker = false;
    while !(saw_apr_1 && saw_queued_marker) {
        let notif = sub.next_notification().await;
        if notif.method == NOTIF_EVENT_APPENDED {
            let ev: EventAppendedNotification =
                serde_json::from_value(notif.params.unwrap()).unwrap();
            if let EventPayload::ApprovalRequested(req) = ev.payload {
                assert_eq!(req.approval_id.as_str(), "apr_par_1");
                saw_apr_1 = true;
            }
        } else if notif.method == NOTIF_THREAD_STREAM_DELTA {
            let update: ThreadStreamDeltaNotification =
                serde_json::from_value(notif.params.unwrap()).unwrap();
            assert!(
                matches!(update.delta, StreamDelta::AssistantMessage { delta, .. } if delta == "queued_both")
            );
            saw_queued_marker = true;
        }
    }
    resolve_approval_once(&mut client, &thr.id, "apr_par_1").await;

    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(
            s,
            ThreadStatus::NeedsDecision { approval_id, .. } if approval_id.as_str() == "apr_par_2"
        )
    })
    .await;
    resolve_approval_once(&mut client, &thr.id, "apr_par_2").await;
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    // Verify canonical chronology: resolved(1) < requested(2) < resolved(2) < completed.
    let history: ThreadEventsResult = client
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
    let seq_of = |kind: EventKind, apr: Option<&str>| {
        history
            .events
            .iter()
            .find(|e| {
                e.kind() == kind
                    && apr.is_none_or(|id| match &e.payload {
                        EventPayload::ApprovalRequested(ev) => ev.approval_id.as_str() == id,
                        EventPayload::ApprovalResolved(ev) => ev.approval_id.as_str() == id,
                        EventPayload::QuestionAsked(ev) => ev.approval_id.as_str() == id,
                        EventPayload::QuestionAnswered(ev) => ev.approval_id.as_str() == id,
                        _ => false,
                    })
            })
            .map(|e| e.seq)
            .expect("expected event in history")
    };
    assert!(
        seq_of(EventKind::ApprovalResolved, Some("apr_par_1"))
            < seq_of(EventKind::ApprovalRequested, Some("apr_par_2"))
    );
    assert!(
        seq_of(EventKind::ApprovalResolved, Some("apr_par_2"))
            < seq_of(EventKind::TurnCompleted, None)
    );

    drop(sub);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn post_start_stream_error_evicts_cached_session_and_rejects_relative_path() {
    async fn next_model(client: &mut RpcClient) -> Option<ModelInfo> {
        loop {
            let notif = client.next_notification().await;
            if notif.method == harn_protocol::NOTIF_THREAD_MODEL_CHANGED {
                return serde_json::from_value::<harn_protocol::ThreadModelChangedNotification>(
                    notif.params.unwrap(),
                )
                .unwrap()
                .model;
            }
        }
    }

    let temp = ShortTempDir::new("stream-err");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let mut driver = ScriptedFakeDriver::new();
    driver.model = Some(ModelInfo {
        id: "live".into(),
        display_name: "Live".into(),
        is_default: true,
        reasoning_efforts: harn_protocol::ReasoningEffortCatalog::Supported {
            options: ["low".into()]
                .into_iter()
                .map(|id| harn_protocol::ReasoningEffortOption { id, label: None })
                .collect(),
            default: Some("low".into()),
        },
    });
    let fake_driver = Arc::new(driver);
    let telemetry = fake_driver.telemetry();
    let server =
        DaemonServer::start_with_drivers(&config, DriverRegistry::empty().with_driver(fake_driver))
            .await
            .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let rel_err = client
        .call_err(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: "./relative".to_owned(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    assert_eq!(rel_err.code, harn_protocol::RPC_CODE_INVALID_PARAMS);

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut client, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut client, &ws_id, &prov.id, Some("Stream err")).await;

    let mut sub = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: Some(ws_id.clone()),
            }),
        )
        .await;
    let _ = send_message(&mut client, &thr.id, "prime session").await;
    assert_eq!(next_model(&mut sub).await.unwrap().id, "live");
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    let _ = send_message(&mut client, &thr.id, "stream_rate_limit_err").await;
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Error { .. })
    })
    .await;
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);

    let history: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thr.id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: None,
            }),
        )
        .await;
    assert!(matches!(history.events.as_slice(), [.., partial, error]
        if matches!(&partial.payload, EventPayload::AssistantMessage(msg) if msg.incomplete && msg.text == "before error")
            && matches!(error.payload, EventPayload::Error(_))));

    assert_eq!(next_model(&mut sub).await, None);
    let _ = send_message(&mut client, &thr.id, "retry cleanly").await;
    assert_eq!(next_model(&mut sub).await.unwrap().id, "live");
    drop(sub);
    let _ = wait_for_thread_status(&mut client, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(telemetry.start_specs.lock().unwrap().len(), 2);

    drop(client);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 2);
}

#[tokio::test]
async fn cancel_during_broken_session_close_blocks_overlap_and_emits_single_terminal_event() {
    let temp = ShortTempDir::new("close-cancel");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(fake_driver.clone()),
    )
    .await
    .unwrap();
    let mut c1 = RpcClient::connect(server.socket_path()).await;
    let mut c2 = RpcClient::connect(server.socket_path()).await;

    let (_prj, ws_id, prov) =
        seed_project_ws_provider(&mut c1, &repo_dir, HomeIsolation::HostDefault).await;
    let thr = create_thread(&mut c1, &ws_id, &prov.id, Some("Close cancel race")).await;

    let (close_entered, release_close) = fake_driver.pause_next_close();
    let _ = send_message(&mut c1, &thr.id, "stream_rate_limit_err").await;
    time::timeout(Duration::from_secs(5), close_entered.notified())
        .await
        .expect("timed out waiting for broken session close to begin");

    // Cancel while the broken session is mid-close: must record intent without exposing Idle.
    let cancel_res: ThreadCancelTurnResult = c2
        .call(
            METHOD_THREAD_CANCEL_TURN,
            Some(ThreadCancelTurnParams {
                target: harn_protocol::CancelTarget::ActiveTurn,
                thread_id: thr.id.clone(),
            }),
        )
        .await;
    assert!(cancel_res.ok);

    let overlap_err = c2
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thr.id.clone(),
                text: "must not overlap closing session".to_owned(),
                context: None,
                reasoning_effort: None,
            }),
        )
        .await;
    assert_eq!(overlap_err.code, RPC_CODE_INVALID_STATE_TRANSITION);

    // Release close -> consumer converges cleanly to Idle with exactly one terminal event.
    release_close.notify_one();
    let _ = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Idle)
    })
    .await;
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 1);

    let history: ThreadEventsResult = c2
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
    let cancelled_count = history
        .events
        .iter()
        .filter(|e| e.kind() == EventKind::TurnCancelled)
        .count();
    let error_count = history
        .events
        .iter()
        .filter(|e| e.kind() == EventKind::Error)
        .count();
    assert_eq!((cancelled_count, error_count), (1, 0));

    // Subsequent send starts a clean resumed session and completes Ready.
    let _ = send_message(&mut c1, &thr.id, "resumed after close").await;
    let _ = wait_for_thread_status(&mut c2, &ws_id, &thr.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(telemetry.start_specs.lock().unwrap().len(), 2);

    drop(c1);
    drop(c2);
    server.shutdown().await.unwrap();
    assert_eq!(telemetry.closed_sessions.load(Ordering::Acquire), 2);
}

#[tokio::test]
async fn resumed_session_after_restart_does_not_double_count_cumulative_usage() {
    let temp = ShortTempDir::new("resume-usage");
    let repo_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();

    let (ws_id, thr_id) = {
        let server1 = DaemonServer::start_with_drivers(
            &config,
            DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
        )
        .await
        .unwrap();
        let mut c1 = RpcClient::connect(server1.socket_path()).await;
        let (_prj, ws_id, prov) =
            seed_project_ws_provider(&mut c1, &repo_dir, HomeIsolation::HostDefault).await;
        let thr = create_thread(&mut c1, &ws_id, &prov.id, Some("Usage resume")).await;
        let _ = send_message(&mut c1, &thr.id, "usage_boot1").await;
        let done = wait_for_thread_status(&mut c1, &ws_id, &thr.id, |s| {
            matches!(s, ThreadStatus::Ready)
        })
        .await;
        assert_eq!(
            (done.total_input_tokens, done.total_output_tokens),
            (18_381, 45)
        );
        drop(c1);
        server1.shutdown().await.unwrap();
        (ws_id, thr.id)
    };

    let server2 = DaemonServer::start_with_drivers(
        &config,
        DriverRegistry::empty().with_driver(Arc::new(ScriptedFakeDriver::new())),
    )
    .await
    .unwrap();
    let mut c2 = RpcClient::connect(server2.socket_path()).await;
    let _ = send_message(&mut c2, &thr_id, "usage_boot2").await;
    let done2 = wait_for_thread_status(&mut c2, &ws_id, &thr_id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert_eq!(
        (done2.total_input_tokens, done2.total_output_tokens),
        (36_830, 56)
    );

    drop(c2);
    server2.shutdown().await.unwrap();
}

#[tokio::test]
async fn forwards_per_turn_reasoning_effort_and_rejects_blank() {
    let temp = ShortTempDir::new("effort");
    let project_dir = temp.make_dir("repo");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let fake_driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = fake_driver.telemetry();
    let server =
        DaemonServer::start_with_drivers(&config, DriverRegistry::empty().with_driver(fake_driver))
            .await
            .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;

    let (_project_id, workspace_id, provider) =
        seed_project_ws_provider(&mut client, &project_dir, HomeIsolation::Managed).await;
    let thread = create_thread(&mut client, &workspace_id, &provider.id, Some("Effort")).await;

    let blank_err = client
        .call_err(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thread.id.clone(),
                text: "Hello".to_owned(),
                context: None,
                reasoning_effort: Some("   ".to_owned()),
            }),
        )
        .await;
    assert_eq!(blank_err.code, harn_protocol::RPC_CODE_INVALID_PARAMS);

    let _res: ThreadSendMessageResult = client
        .call(
            METHOD_THREAD_SEND_MESSAGE,
            Some(ThreadSendMessageParams {
                client_request_id: None,
                thread_id: thread.id.clone(),
                text: "[Context: File · src/main.rs]\n\nThink deeply".to_owned(),
                context: Some(harn_protocol::PromptContext {
                    body_text: "Think deeply".to_owned(),
                    attachments: vec![harn_protocol::PromptAttachment::File {
                        id: "a".into(),
                        label: "src/main.rs".into(),
                        payload: "src/main.rs".into(),
                        file_path: "src/main.rs".into(),
                    }],
                }),
                reasoning_effort: Some("xhigh".to_owned()),
            }),
        )
        .await;
    let _ = wait_for_thread_status(&mut client, &workspace_id, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;

    let history: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread.id.clone(),
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: None,
            }),
        )
        .await;
    let EventPayload::UserMessage(user) = &history.events[0].payload else {
        panic!("expected UserMessage payload");
    };
    let user_ctx = user.context.as_ref().expect("user context should exist");
    assert!(
        matches!(&user_ctx.attachments[0], harn_protocol::PromptAttachment::File { file_path, .. } if file_path == "src/main.rs")
    );
    assert_eq!(user_ctx.body_text, "Think deeply");
    assert_eq!(
        telemetry.sent_prompts.lock().unwrap()[0],
        "[Context: File · src/main.rs]\n\nThink deeply"
    );

    assert_eq!(
        telemetry
            .sent_efforts
            .lock()
            .expect("sent_efforts mutex poisoned")
            .as_slice(),
        &[Some("xhigh".to_owned())]
    );

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn live_chunks_resume_from_snapshot_and_only_milestones_consume_event_sequences() {
    let temp = ShortTempDir::new("chunks");
    let config = DaemonConfig::from_data_dir(temp.data_dir()).unwrap();
    let driver = Arc::new(ScriptedFakeDriver::new());
    let telemetry = driver.telemetry();
    let server =
        DaemonServer::start_with_drivers(&config, DriverRegistry::empty().with_driver(driver))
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
    let mut live = RpcClient::connect(server.socket_path()).await;
    let _: SystemSubscribeEventsResult =
        live.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, None::<()>).await;
    let sent = send_message(&mut client, &thread.id, "stream_chunks").await;
    let mut text = String::new();
    for i in 0..3 * STREAM_CHUNKS {
        let update = loop {
            let notification = live.next_notification().await;
            if notification.method == NOTIF_THREAD_STREAM_DELTA {
                break serde_json::from_value::<ThreadStreamDeltaNotification>(
                    notification.params.unwrap(),
                )
                .unwrap();
            }
        };
        assert_eq!(update.turn_id, sent.turn_id);
        match (i % 3, update.delta) {
            (0, StreamDelta::AssistantMessage { delta, .. }) => {
                assert_eq!(delta, format!("{} ", i / 3));
                text.push_str(&delta);
            }
            (1, StreamDelta::Reasoning { delta, .. }) => assert_eq!(delta, "r"),
            (2, StreamDelta::ToolOutput { delta, .. }) => assert_eq!(delta, "t"),
            other => panic!("unexpected stream update {other:?}"),
        }
    }
    drop(live);

    let mut sub = RpcClient::connect(server.socket_path()).await;
    let subscribed: SystemSubscribeEventsResult = sub
        .call(
            METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            Some(SystemSubscribeEventsParams {
                after_seq: EventSeq::ZERO,
                workspace_id: Some(ws.clone()),
            }),
        )
        .await;
    assert_eq!(
        subscribed.latest_event_seq.as_i64(),
        sent.event_seq.as_i64() + 1
    );
    let mut replayed = Vec::new();
    let snapshot = loop {
        let notif = sub.next_notification().await;
        match notif.method.as_str() {
            NOTIF_EVENT_APPENDED => {
                let event: EventAppendedNotification =
                    serde_json::from_value(notif.params.unwrap()).unwrap();
                replayed.push(event.kind());
            }
            NOTIF_THREAD_STREAM_SNAPSHOT => {
                break serde_json::from_value::<ThreadStreamSnapshotNotification>(
                    notif.params.unwrap(),
                )
                .unwrap();
            }
            NOTIF_THREAD_STREAM_DELTA => panic!("replayed live chunk before snapshot"),
            _ => {}
        }
    };
    assert_eq!(replayed, [EventKind::UserMessage, EventKind::TurnStarted]);
    assert_eq!(snapshot.turn_id, sent.turn_id);
    let [
        StreamSnapshotItem::AssistantMessage { text: prefix, .. },
        StreamSnapshotItem::Reasoning { summary_parts, .. },
        StreamSnapshotItem::ToolOutput { output, .. },
    ] = snapshot.items.as_slice()
    else {
        panic!("missing or reordered live items")
    };
    assert_eq!(prefix, &text);
    assert_eq!(summary_parts, &["r".repeat(STREAM_CHUNKS)]);
    assert_eq!(output, &"t".repeat(STREAM_CHUNKS));

    telemetry.finish.notify_one();
    loop {
        let notif = sub.next_notification().await;
        if notif.method == NOTIF_THREAD_STREAM_DELTA {
            let update: ThreadStreamDeltaNotification =
                serde_json::from_value(notif.params.unwrap()).unwrap();
            assert_eq!(update.turn_id, sent.turn_id);
            assert!(
                matches!(update.delta, StreamDelta::AssistantMessage {item_id, delta, ..} if item_id == "msg" && delta == "done")
            );
            break;
        }
    }
    wait_for_thread_status(&mut client, &ws, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    let history: ThreadEventsResult = client
        .call(
            METHOD_THREAD_EVENTS,
            Some(ThreadEventsParams {
                thread_id: thread.id,
                cursor: harn_protocol::ThreadEventCursor::After {
                    seq: harn_protocol::EventSeq::ZERO,
                },
                limit: Some(200),
            }),
        )
        .await;
    assert_eq!(
        history.events.iter().map(|e| e.kind()).collect::<Vec<_>>(),
        [
            EventKind::UserMessage,
            EventKind::TurnStarted,
            EventKind::AssistantMessage,
            EventKind::Reasoning,
            EventKind::ToolResult,
            EventKind::TurnCompleted,
        ]
    );
    for (offset, event) in history.events.iter().enumerate() {
        assert_eq!(event.seq.as_i64(), sent.event_seq.as_i64() + offset as i64);
    }
    assert!(
        matches!(&history.events[2].payload, EventPayload::AssistantMessage(message) if !message.incomplete && message.text == format!("{prefix}done"))
    );
    assert!(
        matches!(&history.events[3].payload, EventPayload::Reasoning(reasoning) if reasoning.duration_ms.is_some())
    );
    drop((client, sub));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn prompt_edit_retires_only_the_next_idle_session_and_preserves_conversation() {
    use harn_protocol::{
        METHOD_PROVIDER_UPDATE_INSTANCE, ProviderInstance, ProviderSettings,
        ProviderUpdateInstanceParams,
    };
    let temp = ShortTempDir::new("prompt");
    let mut driver = ScriptedFakeDriver::new();
    driver.kind = DriverKind::Agy;
    let telemetry = driver.telemetry();
    let server = DaemonServer::start_with_drivers(
        &DaemonConfig::from_data_dir(temp.data_dir()).unwrap(),
        DriverRegistry::empty().with_driver(Arc::new(driver)),
    )
    .await
    .unwrap();
    let mut client = RpcClient::connect(server.socket_path()).await;
    let project: ProjectAddResult = client
        .call(
            METHOD_PROJECT_ADD,
            Some(ProjectAddParams {
                root_path: temp.make_dir("repo").display().to_string(),
                name: None,
                default_base_ref: None,
            }),
        )
        .await;
    let ws = project.workspace.id;
    let account: ProviderInstance = client
        .call(
            METHOD_PROVIDER_ADD_INSTANCE,
            Some(ProviderAddInstanceParams {
                driver_kind: DriverKind::Agy,
                isolation: HomeIsolation::HostDefault,
                settings: ProviderSettings {
                    label: "Test".into(),
                    system_prompt: None,
                    worker_access: Default::default(),
                },
            }),
        )
        .await;
    let thread = create_thread(&mut client, &ws, &account.id, None).await;
    send_message(&mut client, &thread.id, "stream_chunks").await;
    wait_for_thread_status(&mut client, &ws, &thread.id, |s| {
        matches!(s, ThreadStatus::Running { .. })
    })
    .await;
    time::timeout(Duration::from_secs(5), async {
        while telemetry.sent_prompts.lock().unwrap().is_empty() {
            time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let _: ProviderInstance = client
        .call(
            METHOD_PROVIDER_UPDATE_INSTANCE,
            Some(ProviderUpdateInstanceParams {
                instance_id: account.id,
                expected_revision: account.revision,
                settings: ProviderSettings {
                    system_prompt: Some("  Reply briefly.  ".into()),
                    ..account.settings
                },
            }),
        )
        .await;
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 0);
    telemetry.finish.notify_one();
    let done = wait_for_thread_status(&mut client, &ws, &thread.id, |s| {
        matches!(s, ThreadStatus::Ready)
    })
    .await;
    assert!(done.provider_session_id.is_some());
    for message in ["next", "reuse"] {
        send_message(&mut client, &thread.id, message).await;
        wait_for_thread_status(&mut client, &ws, &thread.id, |s| {
            matches!(s, ThreadStatus::Ready)
        })
        .await;
    }
    assert_eq!(telemetry.closed_sessions.load(Ordering::SeqCst), 1);
    {
        let launches = telemetry.start_specs.lock().unwrap();
        assert_eq!(launches.len(), 2);
        assert!(launches[0].system_prompt_append.is_none());
        assert_eq!(
            launches[1].system_prompt_append.as_deref(),
            Some("Reply briefly.")
        );
        assert_eq!(launches[1].existing_session_id, done.provider_session_id);
    }
    drop(client);
    server.shutdown().await.unwrap();
}
