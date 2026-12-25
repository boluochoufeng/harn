//! Checks each public method's wire envelope, result DTO, and timeout budget.

use harn_protocol as p;

use super::*;

async fn check<T: std::fmt::Debug + PartialEq + serde::de::DeserializeOwned>(
    peer: &mut Peer,
    method: &'static str,
    params: Option<Value>,
    result: Value,
    budget: u64,
    call: impl Future<Output = Result<T, ClientError>>,
    stalled: impl Future<Output = Result<T, ClientError>>,
) {
    let expected: T = serde_json::from_value(result.clone()).unwrap();
    let (actual, ()) = tokio::join!(call, async {
        let req = peer.request().await;
        assert_eq!(req.method, method);
        assert_eq!(req.params, params, "{method}");
        peer.ok(req.id, result).await;
    });
    assert_eq!(actual.unwrap(), expected, "{method}");
    time::pause();
    let error = stalled.await.unwrap_err();
    time::resume();
    assert!(
        matches!(error, ClientError::Timeout {
        stage: TimeoutStage::Rpc {method: name}, timeout
    } if name == method && timeout == Duration::from_secs(budget)),
        "{method}: {error:?}"
    );
}

#[tokio::test]
async fn shutdown_preserves_typed_busy_counts() {
    let (client, mut peer) = Peer::connect().await;
    let handle = client.handle();
    let busy = RpcErrorKind::DaemonBusy {
        active_turns: 1,
        active_operations: 2,
    };
    let (result, ()) = tokio::join!(handle.shutdown(), async {
        let req = peer.request().await;
        assert_eq!(req.method, p::METHOD_SYSTEM_SHUTDOWN);
        write_frame(
            &mut peer.writer,
            &RpcFrame::Response(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::from_kind(busy.clone(), "busy"),
            )),
        )
        .await;
    });
    assert!(
        matches!(result, Err(ClientError::Rpc {method:p::METHOD_SYSTEM_SHUTDOWN, error})
        if error.code == p::RPC_CODE_DAEMON_BUSY && error.kind() == Some(&busy))
    );
    client.close().await.unwrap();
}

#[tokio::test]
async fn all_post_handshake_methods() {
    let (mut client, mut peer) = Peer::connect().await;
    let (mut stalled, _silent_peer) = Peer::connect().await;
    let _rx = client.take_notifications().unwrap();
    let _silent_rx = stalled.take_notifications().unwrap();
    let handle = client.handle();
    let slow = stalled.handle();

    macro_rules! rpc {
        ($secs:literal, $name:ident, $method:literal, $result:ty, $value:expr) => {{
            check::<$result>(
                &mut peer,
                $method,
                None,
                $value,
                $secs,
                handle.$name(),
                slow.$name(),
            )
            .await;
        }};
        ($secs:literal, $name:ident, $method:literal, $result:ident, $value:expr, $params:expr) => {{
            let params = serde_json::from_value($params).unwrap();
            check::<p::$result>(
                &mut peer,
                $method,
                Some(json!(params)),
                $value,
                $secs,
                handle.$name(&params),
                slow.$name(&params),
            )
            .await;
        }};
    }

    let account = json!({"id":"a","settings":{"label":"local","worker_access":"enabled"},"driver_kind":"codex","revision":1,"isolation":{"mode":"managed","home_dir":"/a"},"created_at_ms":1,"updated_at_ms":2});
    let workspace = json!({"id":"w","project_id":"p","name":"main","vcs_kind":"project_folder",
        "path":"/repo","branch_or_change":"main","base_ref":"main","sort_order":0,"created_at_ms":1,"updated_at_ms":2});
    let project = json!({"id":"p","environment_id":"e","name":"test","root_path":"/repo",
        "root_workspace_id":"w","default_base_ref":"main","created_at_ms":1,"updated_at_ms":2});
    let annotation = json!({"id":"n","revision":1,"workspace_id":"w","file_path":"file","side":"new","scope":"working_tree",
        "start_line":1,"end_line":2,"hunk_fingerprint":"h","body_md":"check","status":"open","created_at_ms":1,"updated_at_ms":2});
    let run = json!({"run_id":"r","child_turn_id":"c","workspace":{"mode":"inherit"},"write_access":"read_only",
        "provider":{"instance_id":"a","driver_kind":"codex","label":"test"},"brief":"task","status":{"state":"running"},"created_at_ms":1});
    let batch = json!({"batch_id":"b","parent_thread_id":"t","workspace_id":"w","origin":{"kind":"explicit"},"wake_mode":"auto","runs":[run],"created_at_ms":1});
    let thread = json!({"role":{"kind":"user"},"hold_auto_wake":false,"id":"t","workspace_id":"w","provider_instance_id":"a",
        "title":"test","status":{"state":"idle"},"total_input_tokens":0,"total_output_tokens":0,"created_at_ms":1,"updated_at_ms":2});

    rpc!(
        10,
        shutdown,
        "system.shutdown",
        p::SystemShutdownResult,
        json!({"instance_id": "dmon_test", "pid":123})
    );
    rpc!(
        10,
        status,
        "system.status",
        SystemStatusResult,
        json!(sample_status(1))
    );
    rpc!(
        10,
        fs_list_dir,
        "fs.list_dir",
        FsListDirResult,
        json!({"current_path":"/","entries":[],"is_git_repo":false,"truncated":false}),
        json!({"path":"/","show_hidden":true})
    );
    rpc!(
        10,
        project_list,
        "project.list",
        ProjectListResult,
        json!({"projects":[project]}),
        json!({"environment_id":"e"})
    );
    rpc!(
        10,
        workspace_list,
        "workspace.list",
        WorkspaceListResult,
        json!({"workspaces":[workspace]}),
        json!({"project_id":"p"})
    );
    rpc!(
        10,
        provider_list_instances,
        "provider.list_instances",
        Vec<p::ProviderInstance>,
        json!([account])
    );
    rpc!(
        10,
        provider_add_instance,
        "provider.add_instance",
        ProviderInstance,
        account.clone(),
        json!({"settings":{"label":"test","worker_access":"enabled"},"driver_kind":"codex"})
    );
    rpc!(
        10,
        provider_remove_instance,
        "provider.remove_instance",
        ProviderRemoveInstanceResult,
        json!({"instance_id":"a"}),
        json!({"instance_id":"a","expected_revision":1})
    );
    rpc!(
        10,
        provider_update_instance,
        "provider.update_instance",
        ProviderInstance,
        account.clone(),
        json!({"instance_id":"a","expected_revision":1,"settings":{"label":"local","worker_access":"enabled"}})
    );
    rpc!(
        10,
        provider_removal_impact,
        "provider.removal_impact",
        ProviderRemovalImpact,
        json!({"instance_id":"a","revision":1,"referencing_threads":[]}),
        json!({"instance_id":"a"})
    );
    rpc!(
        10,
        provider_discover_drivers,
        "provider.discover_drivers",
        Vec<p::DriverDiscovery>,
        json!([])
    );
    rpc!(
        10,
        worker_status,
        "worker.status",
        WorkerStatusResult,
        json!({"batches":[batch]}),
        json!({"parent_thread_id":"t"})
    );
    rpc!(
        10,
        thread_list,
        "thread.list",
        ThreadListResult,
        json!({"threads":[thread]}),
        json!({"workspace_id":"w"})
    );
    rpc!(
        10,
        thread_events,
        "thread.events",
        ThreadEventsResult,
        json!({"events":[],"has_more":false}),
        json!({"thread_id":"t","cursor":{"kind":"after","seq":2}})
    );
    rpc!(
        10,
        thread_mark_read,
        "thread.mark_read",
        ThreadMarkReadResult,
        json!({"outcome":"superseded"}),
        json!({"thread_id":"t","mode":{"kind":"visible_completion","completed_seq":2}})
    );

    rpc!(
        60,
        subscribe_events,
        "system.subscribe_events",
        SystemSubscribeEventsResult,
        json!({"latest_event_seq":42}),
        json!({"after_seq":5})
    );
    rpc!(
        60,
        project_add,
        "project.add",
        ProjectAddResult,
        json!({"project":project,"workspace":workspace}),
        json!({"root_path":"/repo"})
    );
    rpc!(
        60,
        project_remove,
        "project.remove",
        ProjectRemoveResult,
        json!({"project_id":"p","removed_workspace_ids":["w"]}),
        json!({"project_id":"p","expected_workspace_ids":["w"]})
    );
    rpc!(
        60,
        workspace_create,
        "workspace.create",
        WorkspaceCreateResult,
        json!({"workspace":workspace}),
        json!({"project_id":"p","mode":{"kind":"new_worktree"}})
    );
    rpc!(
        60,
        workspace_remove,
        "workspace.remove",
        WorkspaceRemoveResult,
        json!({"removed_workspace_ids":["w"],"detached_child_ids":[]}),
        json!({"workspace_id":"w"})
    );
    rpc!(
        60,
        workspace_preflight_create,
        "workspace.preflight_create",
        WorkspaceCreatePreflightResult,
        json!({"kind":"ready","resolved_base_ref":"main"}),
        json!({"project_id":"p"})
    );
    rpc!(
        60,
        workspace_diff,
        "workspace.diff",
        WorkspaceDiffResult,
        json!({"workspace_id":"w","scope":"working_tree","detail":"full","base_ref":"main","files":[],"total_additions":0,"total_deletions":0,"is_truncated":false}),
        json!({"workspace_id":"w"})
    );
    rpc!(
        60,
        annotation_list,
        "annotation.list",
        AnnotationListResult,
        json!({"annotations":[annotation],"pending_batches":[]}),
        json!({"workspace_id":"w"})
    );
    rpc!(
        60,
        annotation_create,
        "annotation.create",
        AnnotationCreateResult,
        json!({"annotation":annotation}),
        json!({"workspace_id":"w","file_path":"file","side":"new","scope":"working_tree","start_line":1,"end_line":2,"body_md":"check","expected_anchor":{"target_lines":["a","b"],"before_context":[],"after_context":[]}})
    );
    rpc!(
        60,
        annotation_update,
        "annotation.update",
        AnnotationUpdateResult,
        json!({"annotation":annotation}),
        json!({"annotation_id":"n","expected_revision":1,"body_md":"edited"})
    );
    rpc!(
        60,
        annotation_delete,
        "annotation.delete",
        AnnotationDeleteResult,
        json!({"ok":true}),
        json!({"annotation_id":"n","expected_revision":1})
    );
    rpc!(
        60,
        annotation_send_batch,
        "annotation.send_batch",
        AnnotationSendBatchResult,
        json!({"turn_id":"u","event_seq":4,"sent_count":1,"annotations":[annotation]}),
        json!({"workspace_id":"w","items":[{"id":"n","expected_revision":1}],"client_request_id":"request","target_thread_id":"t"})
    );
    rpc!(
        60,
        annotation_reconcile_batch,
        "annotation.reconcile_batch",
        AnnotationBatchReceipt,
        json!({"state":"not_committed"}),
        json!({"workspace_id":"w","target_thread_id":"t","client_request_id":"request"})
    );
    rpc!(
        60,
        annotation_settle_batch,
        "annotation.settle_batch",
        AnnotationSettleBatchResult,
        json!({"receipt":{"state":"sent","turn_id":"u","event_seq":4,"annotation_ids":["n"]},"annotations":[annotation]}),
        json!({"workspace_id":"w","client_request_id":"request","resolution":"mark_sent"})
    );
    rpc!(
        60,
        provider_probe_health,
        "provider.probe_health",
        ProviderInstanceHealth,
        json!({"instance_id":"a","health":{"state":"healthy","auth":{"state":"unknown"},"models":[],"allowed_permission_modes":[]}}),
        json!({"instance_id":"a"})
    );
    rpc!(
        60,
        provider_refresh_quota,
        "provider.refresh_quota",
        ProviderQuota,
        json!({"instance_id":"a","state":{"state":"unknown"}}),
        json!({"instance_id":"a"})
    );
    rpc!(
        60,
        worker_list_targets,
        "worker.list_targets",
        p::WorkerListTargetsResult,
        json!({"targets":[]})
    );
    rpc!(
        60,
        worker_dispatch,
        "worker.dispatch",
        WorkerDispatchResult,
        json!({"batch":batch}),
        json!({"parent_thread_id":"t","tasks":[],"wake_mode":"manual"})
    );
    rpc!(
        60,
        worker_cancel,
        "worker.cancel",
        WorkerCancelResult,
        json!({"run":run}),
        json!({"parent_thread_id":"t","run_id":"r"})
    );
    rpc!(
        60,
        worker_wake_now,
        "worker.wake_now",
        WorkerWakeNowResult,
        json!({"parent_turn_id":"u"}),
        json!({"parent_thread_id":"t"})
    );
    rpc!(
        60,
        worker_stop_all,
        "worker.stop_all",
        WorkerStopAllResult,
        json!({"run_ids":["r"]}),
        json!({"parent_thread_id":"t"})
    );
    rpc!(
        60,
        thread_create,
        "thread.create",
        ThreadCreateResult,
        json!({"thread":thread}),
        json!({"workspace_id":"w","provider_instance_id":"a"})
    );
    rpc!(
        60,
        thread_queue,
        "thread.queue",
        ThreadQueue,
        json!({"revision":1,"paused":false,"items":[]}),
        json!({"thread_id":"t","revision":0,"action":{"kind":"get"}})
    );
    rpc!(
        60,
        thread_send_message,
        "thread.send_message",
        ThreadSendMessageResult,
        json!({"turn_id":"u","event_seq":5}),
        json!({"thread_id":"t","text":"hello"})
    );
    rpc!(
        60,
        thread_reconcile_request,
        "thread.reconcile_request",
        ThreadReconcileRequestResult,
        json!({"state":"persisted","turn_id":"u","event_seq":5}),
        json!({"client_request_id":"request","target":{"kind":"send_message","thread_id":"t"}})
    );
    rpc!(
        60,
        thread_cancel_turn,
        "thread.cancel_turn",
        ThreadCancelTurnResult,
        json!({"ok":true}),
        json!({"thread_id":"t","target":{"kind":"turn","turn_id":"u"}})
    );
    rpc!(
        60,
        thread_delete,
        "thread.delete",
        ThreadDeleteResult,
        json!({"thread_id":"t","workspace_id":"w","detached_child_ids":[]}),
        json!({"thread_id":"t"})
    );
    rpc!(
        60,
        thread_resolve_approval,
        "thread.resolve_approval",
        ThreadResolveApprovalResult,
        json!({"ok":true}),
        json!({"thread_id":"t","approval_id":"i","decision":{"decision":"allow_once"}})
    );
    rpc!(
        60,
        thread_answer_question,
        "thread.answer_question",
        ThreadAnswerQuestionResult,
        json!({"ok":true}),
        json!({"thread_id":"t","approval_id":"i","answers":{"q":["a"]}})
    );
    client.close().await.unwrap();
    stalled.close().await.unwrap();
}
