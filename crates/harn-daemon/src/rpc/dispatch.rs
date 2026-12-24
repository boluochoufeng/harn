//! JSON-RPC 2.0 `system.hello` handshake, method routing, and parameter/result codecs.

use std::sync::Arc;

use harn_protocol::{
    AnnotationCreateParams, AnnotationDeleteParams, AnnotationListParams,
    AnnotationReconcileBatchParams, AnnotationSendBatchParams, AnnotationSettleBatchParams,
    AnnotationUpdateParams, FsListDirParams, METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE,
    METHOD_ANNOTATION_LIST, METHOD_ANNOTATION_RECONCILE_BATCH, METHOD_ANNOTATION_SEND_BATCH,
    METHOD_ANNOTATION_SETTLE_BATCH, METHOD_ANNOTATION_UPDATE, METHOD_FS_LIST_DIR,
    METHOD_PROJECT_ADD, METHOD_PROJECT_LIST, METHOD_PROJECT_REMOVE, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA,
    METHOD_PROVIDER_REMOVE_INSTANCE, METHOD_PROVIDER_UPDATE_INSTANCE, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_SHUTDOWN, METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    METHOD_THREAD_ANSWER_QUESTION, METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE,
    METHOD_THREAD_DELETE, METHOD_THREAD_EVENTS, METHOD_THREAD_LIST, METHOD_THREAD_MARK_READ,
    METHOD_THREAD_QUEUE, METHOD_THREAD_RECONCILE_REQUEST, METHOD_THREAD_RESOLVE_APPROVAL,
    METHOD_THREAD_SEND_MESSAGE, METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_DIFF,
    METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_PREFLIGHT_CREATE, METHOD_WORKSPACE_REMOVE,
    PROTOCOL_VERSION, ProjectAddParams, ProjectListParams, ProjectRemoveParams,
    ProviderAddInstanceParams, ProviderProbeHealthParams, ProviderRefreshQuotaParams,
    ProviderRemoveInstanceParams, ProviderUpdateInstanceParams, RpcErrorData, RpcErrorObject,
    RpcFrame, RpcRequest, RpcResponse, SystemHelloParams, SystemHelloResult, SystemStatusResult,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult, ThreadAnswerQuestionParams,
    ThreadCancelTurnParams, ThreadCreateParams, ThreadDeleteParams, ThreadEventsParams,
    ThreadListParams, ThreadMarkReadParams, ThreadQueueParams, ThreadReconcileRequestParams,
    ThreadResolveApprovalParams, ThreadSendMessageParams, WorkspaceCreateParams,
    WorkspaceCreatePreflightParams, WorkspaceDiffParams, WorkspaceListParams,
    WorkspaceRemoveParams,
};
use harn_protocol::{
    METHOD_WORKER_CANCEL, METHOD_WORKER_DISPATCH, METHOD_WORKER_LIST_TARGETS, METHOD_WORKER_STATUS,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{
    BridgeIdentity, ConnectionPhase, FrameAction, METHOD_WORKER_BRIDGE_HELLO, TransportKind,
    WorkerBridgeHelloParams,
};
use crate::runtime::{DaemonRuntime, map_store_error};
use crate::system_probe;

/// Maximum UTF-8 bytes of a client-supplied method name echoed in error messages.
const MAX_ECHOED_METHOD_BYTES: usize = 128;

pub(super) async fn dispatch_frame(
    frame: RpcFrame,
    phase: &mut ConnectionPhase,
    runtime: &Arc<DaemonRuntime>,
) -> FrameAction {
    match *phase {
        ConnectionPhase::AwaitingHello(kind) => {
            handle_handshake_frame(frame, phase, kind, runtime).await
        }
        ConnectionPhase::WorkerBridge(ref identity) => {
            handle_ready_frame(frame, Some(identity), runtime).await
        }
        ConnectionPhase::Ready(kind) => match frame {
            RpcFrame::Request(req) if req.method == METHOD_SYSTEM_SHUTDOWN => {
                handle_shutdown(req, kind, runtime)
            }
            _ => handle_ready_frame(frame, None, runtime).await,
        },
    }
}

async fn handle_handshake_frame(
    frame: RpcFrame,
    phase: &mut ConnectionPhase,
    kind: TransportKind,
    runtime: &DaemonRuntime,
) -> FrameAction {
    let RpcFrame::Request(req) = frame else {
        return FrameAction::RespondAndClose(RpcResponse::err(
            None,
            RpcErrorObject::invalid_request("first frame must be a system.hello request"),
        ));
    };

    if kind == TransportKind::Unix && req.method == METHOD_WORKER_BRIDGE_HELLO {
        return handle_worker_bridge_handshake(req, phase, runtime);
    }

    if req.method != METHOD_SYSTEM_HELLO {
        return FrameAction::RespondAndClose(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_request(format!(
                "handshake required: first request must be {METHOD_SYSTEM_HELLO}"
            )),
        ));
    }

    let Some(params_val) = req.params else {
        return FrameAction::RespondAndClose(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("missing system.hello params"),
        ));
    };

    let params: SystemHelloParams = match serde_json::from_value(params_val) {
        Ok(params) => params,
        Err(_) => {
            return FrameAction::RespondAndClose(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::invalid_params("invalid system.hello params"),
            ));
        }
    };

    if let Some(error) = check_protocol_version(params.protocol_version) {
        return FrameAction::RespondAndClose(RpcResponse::err(Some(req.id), error));
    }

    let latest_event_seq = match runtime.store().latest_event_seq().await {
        Ok(seq) => seq,
        Err(err) => {
            return FrameAction::RespondAndClose(RpcResponse::err(
                Some(req.id),
                map_store_error(&err),
            ));
        }
    };

    let result = SystemHelloResult {
        daemon: runtime.identity.clone(),
        latest_event_seq,
    };

    let payload = match serde_json::to_value(result) {
        Ok(value) => value,
        Err(err) => {
            return FrameAction::RespondAndClose(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::internal_error(format!(
                    "failed to serialize system.hello result: {err}"
                )),
            ));
        }
    };

    *phase = ConnectionPhase::Ready(kind);
    tracing::debug!(client_kind = ?params.client_kind, "completed system.hello handshake");
    FrameAction::Respond(RpcResponse::ok(req.id, payload))
}

fn handle_worker_bridge_handshake(
    req: RpcRequest,
    phase: &mut ConnectionPhase,
    runtime: &DaemonRuntime,
) -> FrameAction {
    let Some(params_val) = req.params else {
        return FrameAction::RespondAndClose(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("missing worker bridge handshake params"),
        ));
    };

    let params: WorkerBridgeHelloParams = match serde_json::from_value(params_val) {
        Ok(params) => params,
        Err(_) => {
            return FrameAction::RespondAndClose(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::invalid_params("invalid worker bridge handshake params"),
            ));
        }
    };

    if let Some(error) = check_protocol_version(params.protocol_version) {
        return FrameAction::RespondAndClose(RpcResponse::err(Some(req.id), error));
    }

    if params.bootstrap_token.is_empty() {
        return FrameAction::RespondAndClose(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("invalid worker bridge credentials"),
        ));
    }

    let Some(identity) = runtime.redeem_worker_bridge_token(&params.bootstrap_token) else {
        return FrameAction::RespondAndClose(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("invalid worker bridge credentials"),
        ));
    };

    *phase = ConnectionPhase::WorkerBridge(identity);
    tracing::debug!("completed internal worker bridge handshake");
    FrameAction::Respond(RpcResponse::ok(req.id, json!({})))
}

fn check_protocol_version(actual_protocol_version: u32) -> Option<RpcErrorObject> {
    if actual_protocol_version == PROTOCOL_VERSION {
        return None;
    }
    let mut error = RpcErrorObject::invalid_params(format!(
        "unsupported protocol_version {actual_protocol_version}: server requires {PROTOCOL_VERSION}"
    ));
    error.data = Some(RpcErrorData::Raw(json!({
        "expected_protocol_version": PROTOCOL_VERSION,
        "actual_protocol_version": actual_protocol_version,
    })));
    Some(error)
}

fn handle_shutdown(req: RpcRequest, kind: TransportKind, runtime: &DaemonRuntime) -> FrameAction {
    if kind != TransportKind::Unix {
        return FrameAction::Respond(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_request(
                "system.shutdown is only permitted over the local Unix socket",
            ),
        ));
    }
    if !is_empty_params(req.params.as_ref()) {
        return FrameAction::Respond(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("system.shutdown does not accept parameters"),
        ));
    }
    match runtime.request_idle_shutdown() {
        Ok((result, commit)) => FrameAction::RespondThenShutdown {
            response: encode_result(req.id, &req.method, result),
            commit,
        },
        Err(error) => FrameAction::Respond(RpcResponse::err(Some(req.id), error)),
    }
}

async fn handle_ready_frame(
    frame: RpcFrame,
    bridge: Option<&BridgeIdentity>,
    runtime: &Arc<DaemonRuntime>,
) -> FrameAction {
    match frame {
        RpcFrame::Request(req) => handle_request(req, bridge, runtime).await,
        RpcFrame::Notification(notif) => {
            tracing::debug!(method = %notif.method, "ignoring unsupported client notification");
            FrameAction::Continue
        }
        RpcFrame::Response(_) => FrameAction::Respond(RpcResponse::err(
            None,
            RpcErrorObject::invalid_request("unexpected response frame from client"),
        )),
    }
}

async fn handle_request(
    req: RpcRequest,
    bridge: Option<&BridgeIdentity>,
    runtime: &Arc<DaemonRuntime>,
) -> FrameAction {
    // Gate inline methods as well as requests that run in their own task.
    if let Some(identity) = bridge {
        return match req.method.as_str() {
            METHOD_WORKER_LIST_TARGETS
            | METHOD_WORKER_DISPATCH
            | METHOD_WORKER_STATUS
            | METHOD_WORKER_CANCEL => FrameAction::Spawn(req, Some(identity.clone())),
            _ => FrameAction::Respond(RpcResponse::err(
                Some(req.id),
                RpcErrorObject::invalid_request("method unavailable on worker bridge"),
            )),
        };
    }

    if req.method == METHOD_SYSTEM_SUBSCRIBE_EVENTS {
        return handle_system_subscribe_events(req, runtime).await;
    }

    if req.method == METHOD_SYSTEM_HELLO {
        return FrameAction::Respond(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_request("system.hello handshake already completed"),
        ));
    }

    if req.method == METHOD_WORKER_BRIDGE_HELLO {
        return FrameAction::Respond(RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_request(
                "worker bridge handshake is only allowed as the first frame",
            ),
        ));
    }

    FrameAction::Spawn(req, None)
}

async fn handle_worker_list_targets(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> RpcResponse {
    if !is_empty_params(req.params.as_ref()) {
        return RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("worker.list_targets does not accept parameters"),
        );
    }
    match runtime.worker_list_targets().await {
        Ok(result) => encode_result(req.id, &req.method, result),
        Err(err) => RpcResponse::err(Some(req.id), err),
    }
}

/// Routes allowlisted requests with the identity redeemed by this connection.
pub(super) async fn execute_worker_bridge_request(
    req: RpcRequest,
    identity: BridgeIdentity,
    runtime: &Arc<DaemonRuntime>,
) -> RpcResponse {
    match req.method.as_str() {
        METHOD_WORKER_LIST_TARGETS => {
            if let Err(err) = runtime.check_bridge_parent(&identity).await {
                return RpcResponse::err(Some(req.id), err);
            }
            handle_worker_list_targets(req, runtime).await
        }
        METHOD_WORKER_DISPATCH => {
            dispatch_required_params(req, |params| {
                runtime.worker_dispatch_with_origin(params, Some(identity))
            })
            .await
        }
        METHOD_WORKER_STATUS => {
            dispatch_required_params(req, |params| runtime.bridge_status(params, &identity)).await
        }
        METHOD_WORKER_CANCEL => {
            dispatch_required_params(req, |params| {
                runtime.worker_cancel_filtered(params, Some(identity))
            })
            .await
        }
        _ => unreachable!("bridge requests pass the static allowlist before spawning"),
    }
}

pub(super) async fn execute_request(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> RpcResponse {
    match req.method.as_str() {
        METHOD_SYSTEM_STATUS => handle_system_status(req, runtime).await,
        METHOD_FS_LIST_DIR => {
            dispatch_optional_params(req, |params: FsListDirParams| runtime.fs_list_dir(params))
                .await
        }
        METHOD_PROJECT_LIST => {
            dispatch_optional_params(req, |params: ProjectListParams| {
                runtime.project_list(params)
            })
            .await
        }
        METHOD_PROJECT_ADD => {
            dispatch_required_params(req, |params: ProjectAddParams| runtime.project_add(params))
                .await
        }
        METHOD_PROJECT_REMOVE => {
            dispatch_required_params(req, |params: ProjectRemoveParams| {
                runtime.project_remove(params)
            })
            .await
        }
        METHOD_WORKSPACE_LIST => {
            dispatch_optional_params(req, |params: WorkspaceListParams| {
                runtime.workspace_list(params)
            })
            .await
        }
        METHOD_WORKSPACE_CREATE => {
            dispatch_required_params(req, |params: WorkspaceCreateParams| {
                runtime.workspace_create(params)
            })
            .await
        }
        METHOD_WORKSPACE_REMOVE => {
            dispatch_required_params(req, |params: WorkspaceRemoveParams| {
                runtime.workspace_remove(params)
            })
            .await
        }
        METHOD_WORKSPACE_PREFLIGHT_CREATE => {
            dispatch_required_params(req, |params: WorkspaceCreatePreflightParams| {
                runtime.workspace_preflight_create(params)
            })
            .await
        }
        METHOD_WORKSPACE_DIFF => {
            dispatch_required_params(req, |params: WorkspaceDiffParams| {
                runtime.workspace_diff(params)
            })
            .await
        }
        METHOD_ANNOTATION_LIST
        | METHOD_ANNOTATION_CREATE
        | METHOD_ANNOTATION_UPDATE
        | METHOD_ANNOTATION_DELETE
        | METHOD_ANNOTATION_RECONCILE_BATCH
        | METHOD_ANNOTATION_SETTLE_BATCH
        | METHOD_ANNOTATION_SEND_BATCH => handle_annotation_request(req, runtime).await,
        METHOD_WORKER_DISPATCH => {
            dispatch_required_params(req, |params: harn_protocol::WorkerDispatchParams| {
                runtime.worker_dispatch(params)
            })
            .await
        }
        METHOD_WORKER_STATUS => {
            dispatch_required_params(req, |params: harn_protocol::WorkerStatusParams| {
                runtime.worker_status(params)
            })
            .await
        }
        METHOD_WORKER_CANCEL => {
            dispatch_required_params(req, |params: harn_protocol::WorkerCancelParams| {
                runtime.worker_cancel(params)
            })
            .await
        }
        harn_protocol::METHOD_WORKER_WAKE_NOW => {
            dispatch_required_params(req, |params: harn_protocol::WorkerWakeNowParams| {
                runtime.worker_wake_now(params)
            })
            .await
        }
        harn_protocol::METHOD_WORKER_STOP_ALL => {
            dispatch_required_params(req, |params: harn_protocol::WorkerStopAllParams| {
                runtime.worker_stop_all(params)
            })
            .await
        }
        METHOD_WORKER_LIST_TARGETS => handle_worker_list_targets(req, runtime).await,
        METHOD_PROVIDER_LIST_INSTANCES => handle_provider_list_instances(req, runtime).await,
        METHOD_PROVIDER_ADD_INSTANCE => {
            dispatch_required_params(req, |params: ProviderAddInstanceParams| {
                runtime.provider_add_instance(params)
            })
            .await
        }
        METHOD_PROVIDER_REMOVE_INSTANCE => {
            dispatch_required_params(req, |params: ProviderRemoveInstanceParams| {
                runtime.provider_remove_instance(params)
            })
            .await
        }
        METHOD_PROVIDER_UPDATE_INSTANCE => {
            dispatch_required_params(req, |params: ProviderUpdateInstanceParams| {
                runtime.provider_update_instance(params)
            })
            .await
        }
        harn_protocol::METHOD_PROVIDER_REMOVAL_IMPACT => {
            dispatch_required_params(req, |params: harn_protocol::ProviderRemovalImpactParams| {
                runtime.provider_removal_impact(params)
            })
            .await
        }
        harn_protocol::METHOD_PROVIDER_DISCOVER_DRIVERS => {
            dispatch_optional_params(req, |_: harn_protocol::ProviderDiscoverDriversParams| {
                runtime.provider_discover_drivers()
            })
            .await
        }
        METHOD_PROVIDER_PROBE_HEALTH => {
            dispatch_required_params(req, |params: ProviderProbeHealthParams| {
                runtime.provider_probe_health(params)
            })
            .await
        }
        METHOD_PROVIDER_REFRESH_QUOTA => {
            dispatch_required_params(req, |params: ProviderRefreshQuotaParams| {
                runtime.provider_refresh_quota(params)
            })
            .await
        }
        METHOD_THREAD_LIST
        | METHOD_THREAD_CREATE
        | METHOD_THREAD_QUEUE
        | METHOD_THREAD_SEND_MESSAGE
        | METHOD_THREAD_RECONCILE_REQUEST
        | METHOD_THREAD_CANCEL_TURN
        | METHOD_THREAD_DELETE
        | METHOD_THREAD_MARK_READ
        | METHOD_THREAD_RESOLVE_APPROVAL
        | METHOD_THREAD_ANSWER_QUESTION
        | METHOD_THREAD_EVENTS => handle_thread_request(req, runtime).await,
        _ => {
            let method = truncate_for_error(&req.method, MAX_ECHOED_METHOD_BYTES);
            RpcResponse::err(Some(req.id), RpcErrorObject::method_not_found(&method))
        }
    }
}

async fn handle_annotation_request(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> RpcResponse {
    match req.method.as_str() {
        METHOD_ANNOTATION_LIST => {
            dispatch_required_params(req, |params: AnnotationListParams| {
                runtime.annotation_list(params)
            })
            .await
        }
        METHOD_ANNOTATION_CREATE => {
            dispatch_required_params(req, |params: AnnotationCreateParams| {
                runtime.annotation_create(params)
            })
            .await
        }
        METHOD_ANNOTATION_UPDATE => {
            dispatch_required_params(req, |params: AnnotationUpdateParams| {
                runtime.annotation_update(params)
            })
            .await
        }
        METHOD_ANNOTATION_DELETE => {
            dispatch_required_params(req, |params: AnnotationDeleteParams| {
                runtime.annotation_delete(params)
            })
            .await
        }
        METHOD_ANNOTATION_RECONCILE_BATCH => {
            dispatch_required_params(req, |params: AnnotationReconcileBatchParams| {
                runtime.annotation_reconcile_batch(params)
            })
            .await
        }
        METHOD_ANNOTATION_SETTLE_BATCH => {
            dispatch_required_params(req, |params: AnnotationSettleBatchParams| {
                runtime.annotation_settle_batch(params)
            })
            .await
        }
        METHOD_ANNOTATION_SEND_BATCH => {
            dispatch_required_params(req, |params: AnnotationSendBatchParams| {
                runtime.annotation_send_batch(params)
            })
            .await
        }
        _ => unreachable!("handle_annotation_request called with non-annotation method"),
    }
}

async fn handle_thread_request(req: RpcRequest, runtime: &Arc<DaemonRuntime>) -> RpcResponse {
    match req.method.as_str() {
        METHOD_THREAD_LIST => {
            dispatch_optional_params(req, |params: ThreadListParams| runtime.thread_list(params))
                .await
        }
        METHOD_THREAD_CREATE => {
            dispatch_required_params(req, |params: ThreadCreateParams| {
                runtime.thread_create(params)
            })
            .await
        }
        METHOD_THREAD_QUEUE => {
            dispatch_required_params(req, |params: ThreadQueueParams| {
                runtime.thread_queue(params)
            })
            .await
        }
        METHOD_THREAD_SEND_MESSAGE => {
            dispatch_required_params(req, |params: ThreadSendMessageParams| {
                runtime.thread_send_message(params)
            })
            .await
        }
        METHOD_THREAD_RECONCILE_REQUEST => {
            dispatch_required_params(req, |params: ThreadReconcileRequestParams| {
                runtime.thread_reconcile_request(params)
            })
            .await
        }
        METHOD_THREAD_CANCEL_TURN => {
            dispatch_required_params(req, |params: ThreadCancelTurnParams| {
                runtime.thread_cancel_turn(params)
            })
            .await
        }
        METHOD_THREAD_DELETE => {
            dispatch_required_params(req, |params: ThreadDeleteParams| {
                runtime.thread_delete(params)
            })
            .await
        }
        METHOD_THREAD_MARK_READ => {
            dispatch_required_params(req, |params: ThreadMarkReadParams| {
                runtime.thread_mark_read(params)
            })
            .await
        }
        METHOD_THREAD_RESOLVE_APPROVAL => {
            dispatch_required_params(req, |params: ThreadResolveApprovalParams| {
                runtime.thread_resolve_approval(params)
            })
            .await
        }
        METHOD_THREAD_ANSWER_QUESTION => {
            dispatch_required_params(req, |params: ThreadAnswerQuestionParams| {
                runtime.thread_answer_question(params)
            })
            .await
        }
        METHOD_THREAD_EVENTS => {
            dispatch_required_params(req, |params: ThreadEventsParams| {
                runtime.thread_events(params)
            })
            .await
        }
        _ => {
            let method = truncate_for_error(&req.method, MAX_ECHOED_METHOD_BYTES);
            RpcResponse::err(Some(req.id), RpcErrorObject::method_not_found(&method))
        }
    }
}

async fn handle_system_status(req: RpcRequest, runtime: &DaemonRuntime) -> RpcResponse {
    if !is_empty_params(req.params.as_ref()) {
        return RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("system.status does not accept parameters"),
        );
    }

    let focus_counts = match runtime.store().focus_counts().await {
        Ok(counts) => counts,
        Err(err) => return RpcResponse::err(Some(req.id), map_store_error(&err)),
    };

    let status = SystemStatusResult {
        focus_counts,
        active_turns: runtime.active_turn_count(),
        memory_rss_bytes: system_probe::read_memory_rss_bytes(),
        cgroup_available: runtime.cgroup_available(),
    };

    encode_result(req.id, METHOD_SYSTEM_STATUS, status)
}

async fn handle_provider_list_instances(req: RpcRequest, runtime: &DaemonRuntime) -> RpcResponse {
    if !is_empty_params(req.params.as_ref()) {
        return RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params("provider.list_instances does not accept parameters"),
        );
    }

    match runtime.provider_list_instances().await {
        Ok(result) => encode_result(req.id, METHOD_PROVIDER_LIST_INSTANCES, result),
        Err(err) => RpcResponse::err(Some(req.id), err),
    }
}

async fn handle_system_subscribe_events(req: RpcRequest, runtime: &DaemonRuntime) -> FrameAction {
    let params: SystemSubscribeEventsParams = match parse_optional_params(req.params, &req.method) {
        Ok(params) => params,
        Err(err) => return FrameAction::Respond(RpcResponse::err(Some(req.id), err)),
    };

    // Subscribe to the live broadcast channel BEFORE querying or replaying persisted history so
    // no live events committed during replay can slip through a gap.
    let rx = runtime.subscribe_broadcast();
    let stream_rx = runtime.subscribe_streams();
    let latest_event_seq = match runtime.store().latest_event_seq().await {
        Ok(seq) => seq,
        Err(err) => {
            return FrameAction::Respond(RpcResponse::err(Some(req.id), map_store_error(&err)));
        }
    };

    let response = encode_result(
        req.id,
        METHOD_SYSTEM_SUBSCRIBE_EVENTS,
        SystemSubscribeEventsResult { latest_event_seq },
    );

    FrameAction::Subscribe {
        response,
        rx,
        stream_rx,
        after_seq: params.after_seq,
        workspace_filter: params.workspace_id,
    }
}

async fn dispatch_required_params<P, R, F, Fut>(req: RpcRequest, handler: F) -> RpcResponse
where
    P: DeserializeOwned,
    R: Serialize,
    F: FnOnce(P) -> Fut,
    Fut: std::future::Future<Output = Result<R, RpcErrorObject>>,
{
    let Some(raw) = req.params else {
        return RpcResponse::err(
            Some(req.id),
            RpcErrorObject::invalid_params(format!("missing {} params", req.method)),
        );
    };
    let params: P = match serde_json::from_value(raw) {
        Ok(params) => params,
        Err(err) => {
            return RpcResponse::err(
                Some(req.id),
                RpcErrorObject::invalid_params(format!("invalid {} params: {err}", req.method)),
            );
        }
    };
    match handler(params).await {
        Ok(result) => encode_result(req.id, &req.method, result),
        Err(err) => RpcResponse::err(Some(req.id), err),
    }
}

async fn dispatch_optional_params<P, R, F, Fut>(req: RpcRequest, handler: F) -> RpcResponse
where
    P: DeserializeOwned + Default,
    R: Serialize,
    F: FnOnce(P) -> Fut,
    Fut: std::future::Future<Output = Result<R, RpcErrorObject>>,
{
    let params: P = match parse_optional_params(req.params, &req.method) {
        Ok(params) => params,
        Err(err) => return RpcResponse::err(Some(req.id), err),
    };
    match handler(params).await {
        Ok(result) => encode_result(req.id, &req.method, result),
        Err(err) => RpcResponse::err(Some(req.id), err),
    }
}

fn parse_optional_params<P>(raw: Option<Value>, method: &str) -> Result<P, RpcErrorObject>
where
    P: DeserializeOwned + Default,
{
    match raw {
        None => Ok(P::default()),
        Some(Value::Object(map)) if map.is_empty() => Ok(P::default()),
        Some(value) => serde_json::from_value(value).map_err(|err| {
            RpcErrorObject::invalid_params(format!("invalid {method} params: {err}"))
        }),
    }
}

fn encode_result<R: Serialize>(
    id: harn_protocol::RequestId,
    method: &str,
    result: R,
) -> RpcResponse {
    match serde_json::to_value(result) {
        Ok(payload) => RpcResponse::ok(id, payload),
        Err(err) => RpcResponse::err(
            Some(id),
            RpcErrorObject::internal_error(format!("failed to serialize {method} result: {err}")),
        ),
    }
}

fn truncate_for_error(value: &str, max_bytes: usize) -> std::borrow::Cow<'_, str> {
    if value.len() <= max_bytes {
        return std::borrow::Cow::Borrowed(value);
    }
    let end = value.floor_char_boundary(max_bytes);
    std::borrow::Cow::Owned(format!("{}...", &value[..end]))
}

fn is_empty_params(params: Option<&Value>) -> bool {
    match params {
        None => true,
        Some(Value::Object(map)) => map.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_overlong_method_names_on_utf8_boundaries() {
        assert_eq!(truncate_for_error("system.status", 128), "system.status");
        assert_eq!(truncate_for_error("中文测试", 5), "中...");
    }
}
