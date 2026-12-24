//! Code-as-SSOT protocol types, NDJSON JSON-RPC 2.0 wire framing, and TypeScript export for Harn.

mod agent;
mod annotation;
mod diff;
mod domain;
mod driver;
pub use driver::{
    DriverDescriptor, DriverInstallGuidance, DriverIsolationKind, ModelProbeSupport,
    ReasoningEffortScope, SystemPromptSupport, driver_descriptor, driver_descriptors,
};
mod error;
mod event;
#[cfg(feature = "framing")]
mod framing;
mod fs;
mod ids;
mod notifications;
mod project;
mod provider;
mod rpc;
mod system;
mod thread;
mod ts_export;
mod worker;
mod workspace;

pub use agent::{
    AgentActivity, ApprovalAction, ApprovalOption, ApprovalOptionKind, AssistantMessagePhase,
    AuthAction, AuthGuidance, AuthStatus, CommandAction, ContextCompactionPhase, EnvVar,
    FileChangeEntry, FileChangeKind, FiniteF64, HttpHeader, McpServerSpec, ModelInfo,
    ModelQuotaGroup, ModelQuotaPool, NonFiniteF64Error, PermissionModeOption, PlanStep,
    PlanStepStatus, QuestionConstraint, QuestionItem, QuestionOption, QuotaBucket, QuotaCredits,
    QuotaSnapshot, QuotaWindow, ReasoningEffortCatalog, ReasoningEffortOption,
    SubAgentActivityKind, ToolAutoReview, ToolCallInput, ToolCallKind, ToolCallStatus, UsageReport,
    UsageScope,
};
pub use annotation::{
    AnnotationAnchorChange, AnnotationAnchorSnapshot, AnnotationBatchItem, AnnotationBatchReceipt,
    AnnotationCreateParams, AnnotationCreateResult, AnnotationDeleteParams, AnnotationDeleteResult,
    AnnotationListParams, AnnotationListResult, AnnotationReanchor, AnnotationReconcileBatchParams,
    AnnotationReconcileMode, AnnotationSendBatchParams, AnnotationSendBatchResult,
    AnnotationSettleBatchParams, AnnotationSettleBatchResult, AnnotationStatus,
    AnnotationTransitionActor, AnnotationTransitionError, AnnotationUpdateParams,
    AnnotationUpdateResult, BatchSettlement, DiffAnnotation, ExpectedAnchor,
    METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE, METHOD_ANNOTATION_LIST,
    METHOD_ANNOTATION_RECONCILE_BATCH, METHOD_ANNOTATION_SEND_BATCH,
    METHOD_ANNOTATION_SETTLE_BATCH, METHOD_ANNOTATION_UPDATE, PendingAnnotationBatch,
    PendingBatchState,
};
pub use diff::{
    DiffDetail, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffSide, FileDiff,
    VcsHeadRef, VcsSnapshotFacts,
};
pub use domain::{
    ApprovalDecision, DriverKind, EventKind, FocusCounts, RemoveMode, ThreadStatus,
    ThreadTransitionError, VcsKind,
};
pub use error::{
    InvalidIdReason, ParseKindError, ProtocolError, RPC_CODE_ANCHOR_MISMATCH,
    RPC_CODE_ANNOTATION_CONFLICT, RPC_CODE_ANNOTATION_DETACHED, RPC_CODE_AUTHENTICATION_REQUIRED,
    RPC_CODE_BRANCH_IN_USE, RPC_CODE_CGROUP_OOM, RPC_CODE_DAEMON_BUSY, RPC_CODE_DIRTY_WORKSPACE,
    RPC_CODE_DRIVER_UNAVAILABLE, RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_INVALID_REQUEST, RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_METHOD_NOT_FOUND,
    RPC_CODE_NOT_FOUND, RPC_CODE_PARSE_ERROR, RPC_CODE_PROVIDER_CONFLICT, RPC_CODE_RATE_LIMITED,
    RPC_CODE_SSH_BOOTSTRAP_FAILED, RPC_CODE_WORKSPACES_CHANGED, RpcErrorKind,
};
pub use event::{
    AgentActivityEvent, ApprovalRequestedEvent, ApprovalResolution, ApprovalResolvedEvent,
    AssistantMessageEvent, ErrorEvent, EventPayload, HandoffInEvent, PlanUpdatedEvent,
    QuestionAnsweredEvent, QuestionAskedEvent, ReasoningEvent, ToolCallEvent, ToolResultEvent,
    TurnCancelledEvent, TurnCompletedEvent, TurnStartedEvent, UsageReportedEvent, UserMessageEvent,
};
#[cfg(feature = "framing")]
pub use framing::{BoundedLineReader, LineReadError};
pub use fs::{FsDirEntry, FsListDirParams, FsListDirResult, METHOD_FS_LIST_DIR};
pub use ids::{
    AnnotationId, ApprovalId, ArtifactId, CheckpointId, ClientRequestId, DaemonInstanceId,
    EnvironmentId, EventSeq, ProjectId, ProviderInstanceId, ThreadId, TurnId, WorkerBatchId,
    WorkerRunId, WorkspaceId,
};
pub use notifications::{
    CatalogChangedNotification, CatalogSnapshotNotification, EventAppendedNotification,
    NOTIF_CATALOG_CHANGED, NOTIF_CATALOG_SNAPSHOT, NOTIF_EVENT_APPENDED,
    NOTIF_FOCUS_COUNTS_CHANGED, NOTIF_PROJECTION_SNAPSHOT_END, NOTIF_QUOTA_UPDATED,
    NOTIF_THREAD_MODEL_CHANGED, NOTIF_THREAD_QUEUE_CHANGED, NOTIF_THREAD_STATUS_CHANGED,
    NOTIF_THREAD_STREAM_DELTA, NOTIF_THREAD_STREAM_SNAPSHOT, NOTIF_WORKER_BATCH_CHANGED,
    ProjectionSnapshotEndNotification, StreamDelta, StreamSnapshotItem,
    ThreadModelChangedNotification, ThreadQueueChangedNotification,
    ThreadStatusChangedNotification, ThreadStreamDeltaNotification,
    ThreadStreamSnapshotNotification, WorkerBatchChangedNotification,
};
pub use project::{
    METHOD_PROJECT_ADD, METHOD_PROJECT_LIST, METHOD_PROJECT_REMOVE, Project, ProjectAddParams,
    ProjectAddResult, ProjectListParams, ProjectListResult, ProjectRemoveParams,
    ProjectRemoveResult,
};
pub use provider::{
    DriverAvailability, DriverDiscovery, HomeIsolation, METHOD_PROVIDER_ADD_INSTANCE,
    METHOD_PROVIDER_DISCOVER_DRIVERS, METHOD_PROVIDER_LIST_INSTANCES, METHOD_PROVIDER_PROBE_HEALTH,
    METHOD_PROVIDER_REFRESH_QUOTA, METHOD_PROVIDER_REMOVAL_IMPACT, METHOD_PROVIDER_REMOVE_INSTANCE,
    METHOD_PROVIDER_UPDATE_INSTANCE, ProbeFreshness, ProviderAddInstanceParams,
    ProviderDiscoverDriversParams, ProviderHealthStatus, ProviderInstance, ProviderInstanceHealth,
    ProviderIsolation, ProviderProbeHealthParams, ProviderQuota, ProviderQuotaSupport,
    ProviderReferencingThread, ProviderRefreshQuotaParams, ProviderRemovalImpact,
    ProviderRemovalImpactParams, ProviderRemoveInstanceParams, ProviderRemoveInstanceResult,
    ProviderSettings, ProviderUpdateInstanceParams, QuotaDisplayState, SubscriptionTier,
};
pub use rpc::{
    JSONRPC_VERSION, MAX_FRAME_BYTES, PROTOCOL_VERSION, RequestId, RpcErrorData, RpcErrorObject,
    RpcFrame, RpcNotification, RpcRequest, RpcResponse, decode_frame, encode_frame,
    encode_ndjson_line,
};
pub use system::{
    ClientKind, DaemonIdentity, DaemonLogging, LaunchOrigin, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_SHUTDOWN, METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    SystemHelloParams, SystemHelloResult, SystemShutdownResult, SystemStatusResult,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult,
};
pub use thread::{
    CancelTarget, DiffNoteAttachmentOrigin, DiffNoteAttachmentRef, METHOD_THREAD_ANSWER_QUESTION,
    METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE, METHOD_THREAD_DELETE, METHOD_THREAD_EVENTS,
    METHOD_THREAD_LIST, METHOD_THREAD_MARK_READ, METHOD_THREAD_QUEUE,
    METHOD_THREAD_RECONCILE_REQUEST, METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE,
    MarkReadMode, MarkReadOutcome, PromptAttachment, PromptContext, QueueAction, QueuedMessage,
    Thread, ThreadAnswerQuestionParams, ThreadAnswerQuestionResult, ThreadCancelTurnParams,
    ThreadCancelTurnResult, ThreadCreateParams, ThreadCreateResult, ThreadDeleteParams,
    ThreadDeleteResult, ThreadEvent, ThreadEventCursor, ThreadEventsParams, ThreadEventsResult,
    ThreadListParams, ThreadListResult, ThreadMarkReadParams, ThreadMarkReadResult, ThreadQueue,
    ThreadQueueParams, ThreadReconcileRequestParams, ThreadReconcileRequestResult,
    ThreadRequestTarget, ThreadResolveApprovalParams, ThreadResolveApprovalResult,
    ThreadSendMessageParams, ThreadSendMessageResult,
};
pub use ts_export::render_typescript;
pub use worker::{
    AutoWakeHold, DispatchOrigin, METHOD_WORKER_CANCEL, METHOD_WORKER_DISPATCH,
    METHOD_WORKER_LIST_TARGETS, METHOD_WORKER_STATUS, METHOD_WORKER_STOP_ALL,
    METHOD_WORKER_WAKE_NOW, ThreadRole, WorkerAccess, WorkerBatchSummary, WorkerBriefEvent,
    WorkerCancelParams, WorkerCancelReason, WorkerCancelResult, WorkerChangeReport,
    WorkerChangedFile, WorkerDeliveryState, WorkerDiffSummary, WorkerDispatchParams,
    WorkerDispatchResult, WorkerDispatchedEvent, WorkerDispatchedRun, WorkerListTargetsParams,
    WorkerListTargetsResult, WorkerOutcomeKind, WorkerProtectionNotes, WorkerProviderSnapshot,
    WorkerResultSummary, WorkerRunOutcome, WorkerRunStatus, WorkerRunSummary, WorkerRunWorkspace,
    WorkerStatusParams, WorkerStatusResult, WorkerStopAllParams, WorkerStopAllResult, WorkerTarget,
    WorkerTaskSpec, WorkerTaskTarget, WorkerTurnUsage, WorkerWakeEvent, WorkerWakeItem,
    WorkerWakeMode, WorkerWakeNowParams, WorkerWakeNowResult, WorkerWorkspaceMode,
    WorkerWriteAccess,
};
pub use workspace::{
    METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_DIFF, METHOD_WORKSPACE_LIST,
    METHOD_WORKSPACE_PREFLIGHT_CREATE, METHOD_WORKSPACE_REMOVE, Workspace, WorkspaceChildPolicy,
    WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreatePreflightParams,
    WorkspaceCreatePreflightResult, WorkspaceCreateResult, WorkspaceDiffParams,
    WorkspaceDiffResult, WorkspaceListParams, WorkspaceListResult, WorkspaceRemoveParams,
    WorkspaceRemoveResult,
};
