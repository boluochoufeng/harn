//! Binds each public RPC to its protocol DTOs and end-to-end timeout tier.

use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;

use harn_protocol as protocol;
use serde::Serialize;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::{ClientHandle, Outbound, Pending, before_deadline, pending::Reply};
use crate::{ClientError, TimeoutStage};

enum TimeoutTier {
    Standard,
    Extended,
}

macro_rules! rpc {
    ($name:ident, $method:ident, $tier:ident, $result:ident $(<$item:ident>)? $(, $params:ident)?) => {
        #[doc = concat!("Calls [`protocol::", stringify!($method), "`] with the ", stringify!($tier), " timeout budget.")]
        ///
        /// # Errors
        ///
        /// Returns a transport, timeout, payload, or daemon error for this request.
        ///
        /// # Cancel safety
        ///
        /// Timeout or cancellation after dispatch does not prevent server-side execution.
        /// The client never retries automatically.
        pub async fn $name(&self $(, params: &protocol::$params)?) -> Result<rpc!(@result $result $(<$item>)?), ClientError> {
            let method = protocol::$method;
            let params = rpc!(@params $(params $params)?);
            let value = self.request(method, TimeoutTier::$tier, params, Reply::Call).await?;
            serde_json::from_value(value).map_err(|source| ClientError::InvalidPayload { method, source })
        }
    };
    (@result Vec<$item:ident>)=>{Vec<protocol::$item>};
    (@result $result:ident)=>{protocol::$result};
    (@params) => { None::<&()> };
    (@params $arg:ident $ty:ident) => { Some($arg) };
}

impl ClientHandle {
    /// Starts the sole event subscription after [`crate::DaemonClient::take_notifications`].
    ///
    /// Replay and projection pushes are queued before the acknowledgment. Consumers
    /// should drain the stream concurrently for large snapshots and wait for both
    /// the snapshot end and this acknowledgment before treating projections as ready.
    ///
    /// # Errors
    ///
    /// Rejects a missing receiver or overlapping subscription locally. A daemon rejection
    /// permits another attempt. An ambiguous acknowledgment requires reconnecting.
    ///
    /// # Cancel safety
    ///
    /// Cancellation before dispatch permits another attempt. After dispatch a timeout or
    /// cancellation may leave a live subscription on the daemon. No retry is attempted.
    pub async fn subscribe_events(
        &self,
        params: &protocol::SystemSubscribeEventsParams,
    ) -> Result<protocol::SystemSubscribeEventsResult, ClientError> {
        let attempt = self.shared.subscribe()?;
        self.request(
            protocol::METHOD_SYSTEM_SUBSCRIBE_EVENTS,
            TimeoutTier::Extended,
            Some(params),
            |tx| Reply::Subscribe(attempt.id.clone(), tx),
        )
        .await
    }

    rpc!(
        shutdown,
        METHOD_SYSTEM_SHUTDOWN,
        Standard,
        SystemShutdownResult
    );
    rpc!(status, METHOD_SYSTEM_STATUS, Standard, SystemStatusResult);
    rpc!(
        fs_list_dir,
        METHOD_FS_LIST_DIR,
        Standard,
        FsListDirResult,
        FsListDirParams
    );
    rpc!(
        project_list,
        METHOD_PROJECT_LIST,
        Standard,
        ProjectListResult,
        ProjectListParams
    );
    rpc!(
        workspace_list,
        METHOD_WORKSPACE_LIST,
        Standard,
        WorkspaceListResult,
        WorkspaceListParams
    );
    rpc!(
        provider_list_instances,
        METHOD_PROVIDER_LIST_INSTANCES,
        Standard,
        Vec<ProviderInstance>
    );
    rpc!(
        provider_add_instance,
        METHOD_PROVIDER_ADD_INSTANCE,
        Standard,
        ProviderInstance,
        ProviderAddInstanceParams
    );
    rpc!(
        provider_remove_instance,
        METHOD_PROVIDER_REMOVE_INSTANCE,
        Standard,
        ProviderRemoveInstanceResult,
        ProviderRemoveInstanceParams
    );
    rpc!(
        provider_discover_drivers,
        METHOD_PROVIDER_DISCOVER_DRIVERS,
        Standard,
        Vec<DriverDiscovery>
    );
    rpc!(
        provider_update_instance,
        METHOD_PROVIDER_UPDATE_INSTANCE,
        Standard,
        ProviderInstance,
        ProviderUpdateInstanceParams
    );
    rpc!(
        provider_removal_impact,
        METHOD_PROVIDER_REMOVAL_IMPACT,
        Standard,
        ProviderRemovalImpact,
        ProviderRemovalImpactParams
    );
    rpc!(
        worker_status,
        METHOD_WORKER_STATUS,
        Standard,
        WorkerStatusResult,
        WorkerStatusParams
    );
    rpc!(
        thread_list,
        METHOD_THREAD_LIST,
        Standard,
        ThreadListResult,
        ThreadListParams
    );
    rpc!(
        thread_events,
        METHOD_THREAD_EVENTS,
        Standard,
        ThreadEventsResult,
        ThreadEventsParams
    );
    rpc!(
        thread_mark_read,
        METHOD_THREAD_MARK_READ,
        Standard,
        ThreadMarkReadResult,
        ThreadMarkReadParams
    );

    rpc!(
        project_add,
        METHOD_PROJECT_ADD,
        Extended,
        ProjectAddResult,
        ProjectAddParams
    );
    rpc!(
        project_remove,
        METHOD_PROJECT_REMOVE,
        Extended,
        ProjectRemoveResult,
        ProjectRemoveParams
    );
    rpc!(
        workspace_create,
        METHOD_WORKSPACE_CREATE,
        Extended,
        WorkspaceCreateResult,
        WorkspaceCreateParams
    );
    rpc!(
        workspace_remove,
        METHOD_WORKSPACE_REMOVE,
        Extended,
        WorkspaceRemoveResult,
        WorkspaceRemoveParams
    );
    rpc!(
        workspace_preflight_create,
        METHOD_WORKSPACE_PREFLIGHT_CREATE,
        Extended,
        WorkspaceCreatePreflightResult,
        WorkspaceCreatePreflightParams
    );
    rpc!(
        workspace_diff,
        METHOD_WORKSPACE_DIFF,
        Extended,
        WorkspaceDiffResult,
        WorkspaceDiffParams
    );
    rpc!(
        annotation_list,
        METHOD_ANNOTATION_LIST,
        Extended,
        AnnotationListResult,
        AnnotationListParams
    );
    rpc!(
        annotation_create,
        METHOD_ANNOTATION_CREATE,
        Extended,
        AnnotationCreateResult,
        AnnotationCreateParams
    );
    rpc!(
        annotation_update,
        METHOD_ANNOTATION_UPDATE,
        Extended,
        AnnotationUpdateResult,
        AnnotationUpdateParams
    );
    rpc!(
        annotation_delete,
        METHOD_ANNOTATION_DELETE,
        Extended,
        AnnotationDeleteResult,
        AnnotationDeleteParams
    );
    rpc!(
        annotation_send_batch,
        METHOD_ANNOTATION_SEND_BATCH,
        Extended,
        AnnotationSendBatchResult,
        AnnotationSendBatchParams
    );
    rpc!(
        annotation_reconcile_batch,
        METHOD_ANNOTATION_RECONCILE_BATCH,
        Extended,
        AnnotationBatchReceipt,
        AnnotationReconcileBatchParams
    );
    rpc!(
        annotation_settle_batch,
        METHOD_ANNOTATION_SETTLE_BATCH,
        Extended,
        AnnotationSettleBatchResult,
        AnnotationSettleBatchParams
    );
    rpc!(
        provider_probe_health,
        METHOD_PROVIDER_PROBE_HEALTH,
        Extended,
        ProviderInstanceHealth,
        ProviderProbeHealthParams
    );
    rpc!(
        provider_refresh_quota,
        METHOD_PROVIDER_REFRESH_QUOTA,
        Extended,
        ProviderQuota,
        ProviderRefreshQuotaParams
    );
    rpc!(
        worker_list_targets,
        METHOD_WORKER_LIST_TARGETS,
        Extended,
        WorkerListTargetsResult
    );
    rpc!(
        worker_dispatch,
        METHOD_WORKER_DISPATCH,
        Extended,
        WorkerDispatchResult,
        WorkerDispatchParams
    );
    rpc!(
        worker_cancel,
        METHOD_WORKER_CANCEL,
        Extended,
        WorkerCancelResult,
        WorkerCancelParams
    );
    rpc!(
        worker_wake_now,
        METHOD_WORKER_WAKE_NOW,
        Extended,
        WorkerWakeNowResult,
        WorkerWakeNowParams
    );
    rpc!(
        worker_stop_all,
        METHOD_WORKER_STOP_ALL,
        Extended,
        WorkerStopAllResult,
        WorkerStopAllParams
    );
    rpc!(
        thread_create,
        METHOD_THREAD_CREATE,
        Extended,
        ThreadCreateResult,
        ThreadCreateParams
    );
    rpc!(
        thread_queue,
        METHOD_THREAD_QUEUE,
        Extended,
        ThreadQueue,
        ThreadQueueParams
    );
    rpc!(
        thread_send_message,
        METHOD_THREAD_SEND_MESSAGE,
        Extended,
        ThreadSendMessageResult,
        ThreadSendMessageParams
    );
    rpc!(
        thread_reconcile_request,
        METHOD_THREAD_RECONCILE_REQUEST,
        Extended,
        ThreadReconcileRequestResult,
        ThreadReconcileRequestParams
    );
    rpc!(
        thread_cancel_turn,
        METHOD_THREAD_CANCEL_TURN,
        Extended,
        ThreadCancelTurnResult,
        ThreadCancelTurnParams
    );
    rpc!(
        thread_delete,
        METHOD_THREAD_DELETE,
        Extended,
        ThreadDeleteResult,
        ThreadDeleteParams
    );
    rpc!(
        thread_resolve_approval,
        METHOD_THREAD_RESOLVE_APPROVAL,
        Extended,
        ThreadResolveApprovalResult,
        ThreadResolveApprovalParams
    );
    rpc!(
        thread_answer_question,
        METHOD_THREAD_ANSWER_QUESTION,
        Extended,
        ThreadAnswerQuestionResult,
        ThreadAnswerQuestionParams
    );

    async fn request<P: Serialize, T>(
        &self,
        method: &'static str,
        tier: TimeoutTier,
        params: Option<&P>,
        reply: impl FnOnce(oneshot::Sender<Result<T, ClientError>>) -> Reply,
    ) -> Result<T, ClientError> {
        if let Some(error) = self.shared.error() {
            return Err(error);
        }
        let timeout = match tier {
            TimeoutTier::Standard => self.standard,
            TimeoutTier::Extended => self.extended,
        };
        let deadline = Instant::now().checked_add(timeout);
        let operation = async {
            let params = params
                .map(serde_json::to_value)
                .transpose()
                .map_err(|source| ClientError::InvalidPayload { method, source })?;
            let slot = self.shared.admit().await?;
            let permit = self
                .outbound
                .reserve()
                .await
                .map_err(|_| self.shared.disconnected())?;
            let (tx, rx) = oneshot::channel();
            permit.send(Outbound {
                params,
                deadline,
                timeout,
                pending: Pending {
                    method,
                    reply: reply(tx),
                    _slot: slot,
                },
            });
            rx.await.map_err(|_| self.shared.disconnected())?
        };
        // A blocked writer may still own queued replies when the owner is dropped.
        let mut operation = pin!(operation);
        let mut stopped = pin!(self.shared.stopped());
        before_deadline(
            deadline,
            timeout,
            TimeoutStage::Rpc { method },
            poll_fn(|cx| {
                if let Poll::Ready(result) = operation.as_mut().poll(cx) {
                    return Poll::Ready(result);
                }
                stopped
                    .as_mut()
                    .poll(cx)
                    .map(|()| Err(self.shared.disconnected()))
            }),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    //! Verifies local validation precedes both sources of backpressure.

    use std::collections::BTreeMap;
    use std::time::Duration;

    use tokio::sync::mpsc;

    use super::*;
    use crate::transport::notifications;

    #[tokio::test(start_paused = true)]
    async fn invalid_params_fail_before_admission_or_queue_wait() {
        let (shared, _rx) = notifications::channel();
        let (outbound, _queue) = mpsc::channel(1);
        let handle = ClientHandle {
            shared,
            outbound,
            standard: Duration::from_secs(10),
            extended: Duration::from_secs(60),
        };
        let invalid = BTreeMap::from([((1, 2), "non-string key")]);
        let request = || {
            handle.request(
                protocol::METHOD_PROJECT_LIST,
                TimeoutTier::Standard,
                Some(&invalid),
                Reply::Call,
            )
        };
        let reservation = handle.outbound.reserve().await.unwrap();
        assert!(matches!(
            request().await,
            Err(ClientError::InvalidPayload { .. })
        ));
        drop(reservation);

        let mut slots = Vec::new();
        for _ in 0..64 {
            slots.push(handle.shared.admit().await.unwrap());
        }
        assert!(matches!(
            request().await,
            Err(ClientError::InvalidPayload { .. })
        ));
    }
}
