//! Deterministic single-file TypeScript binding renderer for `apps/web/src/generated/protocol.ts`.

use std::any::TypeId;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use ts_rs::{Config, TS, TypeVisitor};

use crate::agent::{
    AgentActivity, ApprovalAction, ApprovalOption, ApprovalOptionKind, AssistantMessagePhase,
    AuthStatus, CommandAction, ContextCompactionPhase, EnvVar, FileChangeEntry, FileChangeKind,
    HttpHeader, McpServerSpec, ModelInfo, ModelQuotaGroup, ModelQuotaPool, PermissionModeOption,
    PlanStep, PlanStepStatus, QuestionConstraint, QuestionItem, QuestionOption, QuotaBucket,
    QuotaCredits, QuotaSnapshot, QuotaWindow, ReasoningEffortCatalog, ReasoningEffortOption,
    SubAgentActivityKind, ToolAutoReview, ToolCallInput, ToolCallKind, ToolCallStatus, UsageReport,
    UsageScope,
};
use crate::annotation::{
    AnnotationAnchorSnapshot, AnnotationBatchItem, AnnotationBatchReceipt, AnnotationCreateParams,
    AnnotationCreateResult, AnnotationDeleteParams, AnnotationDeleteResult, AnnotationListParams,
    AnnotationListResult, AnnotationReanchor, AnnotationReconcileBatchParams,
    AnnotationReconcileMode, AnnotationSendBatchParams, AnnotationSendBatchResult,
    AnnotationSettleBatchParams, AnnotationSettleBatchResult, AnnotationStatus,
    AnnotationUpdateParams, AnnotationUpdateResult, BatchSettlement, DiffAnnotation,
    ExpectedAnchor, METHOD_ANNOTATION_CREATE, METHOD_ANNOTATION_DELETE, METHOD_ANNOTATION_LIST,
    METHOD_ANNOTATION_RECONCILE_BATCH, METHOD_ANNOTATION_SEND_BATCH,
    METHOD_ANNOTATION_SETTLE_BATCH, METHOD_ANNOTATION_UPDATE, PendingAnnotationBatch,
    PendingBatchState,
};
use crate::diff::{
    DiffDetail, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffSide, FileDiff,
    VcsHeadRef, VcsSnapshotFacts,
};
use crate::domain::{
    ApprovalDecision, DriverKind, EventKind, FocusCounts, RemoveMode, ThreadStatus, VcsKind,
};
use crate::error::{
    RPC_CODE_ANCHOR_MISMATCH, RPC_CODE_ANNOTATION_CONFLICT, RPC_CODE_ANNOTATION_DETACHED,
    RPC_CODE_BRANCH_IN_USE, RPC_CODE_CGROUP_OOM, RPC_CODE_DAEMON_BUSY, RPC_CODE_DIRTY_WORKSPACE,
    RPC_CODE_DRIVER_UNAVAILABLE, RPC_CODE_INTERNAL_ERROR, RPC_CODE_INVALID_PARAMS,
    RPC_CODE_INVALID_REQUEST, RPC_CODE_INVALID_STATE_TRANSITION, RPC_CODE_METHOD_NOT_FOUND,
    RPC_CODE_NOT_FOUND, RPC_CODE_PARSE_ERROR, RPC_CODE_RATE_LIMITED, RPC_CODE_SSH_BOOTSTRAP_FAILED,
    RPC_CODE_WORKSPACES_CHANGED, RpcErrorKind,
};
use crate::event::{
    AgentActivityEvent, ApprovalRequestedEvent, ApprovalResolution, ApprovalResolvedEvent,
    AssistantMessageEvent, ErrorEvent, EventPayload, HandoffInEvent, PlanUpdatedEvent,
    QuestionAnsweredEvent, QuestionAskedEvent, ReasoningEvent, ToolCallEvent, ToolResultEvent,
    TurnCancelledEvent, TurnCompletedEvent, TurnStartedEvent, UsageReportedEvent, UserMessageEvent,
};
use crate::fs::{FsDirEntry, FsListDirParams, FsListDirResult, METHOD_FS_LIST_DIR};
use crate::ids::{
    AnnotationId, ApprovalId, ArtifactId, CheckpointId, DaemonInstanceId, EnvironmentId, EventSeq,
    ProjectId, ProviderInstanceId, ThreadId, TurnId, WorkerBatchId, WorkerRunId, WorkspaceId,
};
use crate::notifications::{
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
use crate::project::{
    METHOD_PROJECT_ADD, METHOD_PROJECT_LIST, METHOD_PROJECT_REMOVE, Project, ProjectAddParams,
    ProjectAddResult, ProjectListParams, ProjectListResult, ProjectRemoveParams,
    ProjectRemoveResult,
};
use crate::provider::{
    HomeIsolation, METHOD_PROVIDER_ADD_INSTANCE, METHOD_PROVIDER_LIST_INSTANCES,
    METHOD_PROVIDER_PROBE_HEALTH, METHOD_PROVIDER_REFRESH_QUOTA, METHOD_PROVIDER_REMOVE_INSTANCE,
    ProbeFreshness, ProviderAddInstanceParams, ProviderHealthStatus, ProviderInstance,
    ProviderInstanceHealth, ProviderProbeHealthParams, ProviderQuotaSupport,
    ProviderRefreshQuotaParams, ProviderRemoveInstanceParams, ProviderRemoveInstanceResult,
    QuotaDisplayState, SubscriptionTier,
};
use crate::rpc::{
    JSONRPC_VERSION, MAX_FRAME_BYTES, PROTOCOL_VERSION, RequestId, RpcErrorData, RpcErrorObject,
    RpcFrame, RpcNotification, RpcRequest, RpcResponse,
};
use crate::system::{
    ClientKind, DaemonIdentity, DaemonLogging, LaunchOrigin, METHOD_SYSTEM_HELLO,
    METHOD_SYSTEM_SHUTDOWN, METHOD_SYSTEM_STATUS, METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    SystemHelloParams, SystemHelloResult, SystemShutdownResult, SystemStatusResult,
    SystemSubscribeEventsParams, SystemSubscribeEventsResult,
};
use crate::thread::{
    DiffNoteAttachmentOrigin, DiffNoteAttachmentRef, METHOD_THREAD_ANSWER_QUESTION,
    METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE, METHOD_THREAD_DELETE, METHOD_THREAD_EVENTS,
    METHOD_THREAD_LIST, METHOD_THREAD_MARK_READ, METHOD_THREAD_QUEUE,
    METHOD_THREAD_RECONCILE_REQUEST, METHOD_THREAD_RESOLVE_APPROVAL, METHOD_THREAD_SEND_MESSAGE,
    MarkReadMode, MarkReadOutcome, PromptAttachment, PromptContext, Thread,
    ThreadAnswerQuestionParams, ThreadAnswerQuestionResult, ThreadCancelTurnParams,
    ThreadCancelTurnResult, ThreadCreateParams, ThreadCreateResult, ThreadDeleteParams,
    ThreadDeleteResult, ThreadEvent, ThreadEventCursor, ThreadEventsParams, ThreadEventsResult,
    ThreadListParams, ThreadListResult, ThreadMarkReadParams, ThreadMarkReadResult,
    ThreadQueueParams, ThreadReconcileRequestParams, ThreadReconcileRequestResult,
    ThreadResolveApprovalParams, ThreadResolveApprovalResult, ThreadSendMessageParams,
    ThreadSendMessageResult,
};
use crate::worker::{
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
use crate::workspace::{
    METHOD_WORKSPACE_CREATE, METHOD_WORKSPACE_DIFF, METHOD_WORKSPACE_LIST,
    METHOD_WORKSPACE_PREFLIGHT_CREATE, METHOD_WORKSPACE_REMOVE, Workspace, WorkspaceChildPolicy,
    WorkspaceCreateMode, WorkspaceCreateParams, WorkspaceCreatePreflightParams,
    WorkspaceCreatePreflightResult, WorkspaceCreateResult, WorkspaceDiffParams,
    WorkspaceDiffResult, WorkspaceListParams, WorkspaceListResult, WorkspaceRemoveParams,
    WorkspaceRemoveResult,
};
use crate::{
    AuthAction, AuthGuidance, DriverAvailability, DriverDescriptor, DriverDiscovery,
    DriverInstallGuidance, DriverIsolationKind, METHOD_PROVIDER_DISCOVER_DRIVERS,
    METHOD_PROVIDER_REMOVAL_IMPACT, METHOD_PROVIDER_UPDATE_INSTANCE, ModelProbeSupport,
    ProviderDiscoverDriversParams, ProviderIsolation, ProviderQuota, ProviderReferencingThread,
    ProviderRemovalImpact, ProviderRemovalImpactParams, ProviderSettings,
    ProviderUpdateInstanceParams, RPC_CODE_AUTHENTICATION_REQUIRED, RPC_CODE_PROVIDER_CONFLICT,
    ReasoningEffortScope, SystemPromptSupport,
};

struct DeclCollector<'a> {
    cfg: &'a Config,
    seen: HashSet<TypeId>,
    decls: BTreeMap<String, String>,
}

impl<'a> DeclCollector<'a> {
    fn new(cfg: &'a Config) -> Self {
        Self {
            cfg,
            seen: HashSet::new(),
            decls: BTreeMap::new(),
        }
    }

    fn collect<T: TS + 'static + ?Sized>(&mut self) {
        if !self.seen.insert(TypeId::of::<T>()) {
            return;
        }
        if T::output_path().is_some() {
            let ident = T::ident(self.cfg);
            let mut rendered = String::new();
            if let Some(docs) = T::docs() {
                rendered.push_str(&docs);
            }
            rendered.push_str("export ");
            rendered.push_str(&T::decl(self.cfg));

            if let Some(existing) = self.decls.get(&ident) {
                assert_eq!(
                    existing, &rendered,
                    "duplicate TypeScript identifier `{ident}` with conflicting declarations"
                );
            } else {
                self.decls.insert(ident, rendered);
            }
        }
        T::visit_dependencies(self);
    }
}

impl TypeVisitor for DeclCollector<'_> {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        self.collect::<T>();
    }
}

const STRING_CONSTANTS: &[(&str, &str)] = &[
    ("JSONRPC_VERSION", JSONRPC_VERSION),
    ("METHOD_SYSTEM_HELLO", METHOD_SYSTEM_HELLO),
    ("METHOD_SYSTEM_SHUTDOWN", METHOD_SYSTEM_SHUTDOWN),
    ("METHOD_SYSTEM_STATUS", METHOD_SYSTEM_STATUS),
    (
        "METHOD_SYSTEM_SUBSCRIBE_EVENTS",
        METHOD_SYSTEM_SUBSCRIBE_EVENTS,
    ),
    ("METHOD_FS_LIST_DIR", METHOD_FS_LIST_DIR),
    ("METHOD_PROJECT_LIST", METHOD_PROJECT_LIST),
    ("METHOD_PROJECT_ADD", METHOD_PROJECT_ADD),
    ("METHOD_PROJECT_REMOVE", METHOD_PROJECT_REMOVE),
    ("METHOD_WORKSPACE_LIST", METHOD_WORKSPACE_LIST),
    ("METHOD_WORKSPACE_CREATE", METHOD_WORKSPACE_CREATE),
    ("METHOD_WORKSPACE_REMOVE", METHOD_WORKSPACE_REMOVE),
    (
        "METHOD_WORKSPACE_PREFLIGHT_CREATE",
        METHOD_WORKSPACE_PREFLIGHT_CREATE,
    ),
    ("METHOD_WORKSPACE_DIFF", METHOD_WORKSPACE_DIFF),
    (
        "METHOD_ANNOTATION_RECONCILE_BATCH",
        METHOD_ANNOTATION_RECONCILE_BATCH,
    ),
    (
        "METHOD_ANNOTATION_SETTLE_BATCH",
        METHOD_ANNOTATION_SETTLE_BATCH,
    ),
    ("METHOD_ANNOTATION_LIST", METHOD_ANNOTATION_LIST),
    ("METHOD_ANNOTATION_CREATE", METHOD_ANNOTATION_CREATE),
    ("METHOD_ANNOTATION_UPDATE", METHOD_ANNOTATION_UPDATE),
    ("METHOD_ANNOTATION_DELETE", METHOD_ANNOTATION_DELETE),
    ("METHOD_ANNOTATION_SEND_BATCH", METHOD_ANNOTATION_SEND_BATCH),
    (
        "METHOD_PROVIDER_LIST_INSTANCES",
        METHOD_PROVIDER_LIST_INSTANCES,
    ),
    (
        "METHOD_PROVIDER_UPDATE_INSTANCE",
        METHOD_PROVIDER_UPDATE_INSTANCE,
    ),
    (
        "METHOD_PROVIDER_REMOVAL_IMPACT",
        METHOD_PROVIDER_REMOVAL_IMPACT,
    ),
    (
        "METHOD_PROVIDER_DISCOVER_DRIVERS",
        METHOD_PROVIDER_DISCOVER_DRIVERS,
    ),
    ("METHOD_PROVIDER_ADD_INSTANCE", METHOD_PROVIDER_ADD_INSTANCE),
    (
        "METHOD_PROVIDER_REMOVE_INSTANCE",
        METHOD_PROVIDER_REMOVE_INSTANCE,
    ),
    ("METHOD_PROVIDER_PROBE_HEALTH", METHOD_PROVIDER_PROBE_HEALTH),
    (
        "METHOD_PROVIDER_REFRESH_QUOTA",
        METHOD_PROVIDER_REFRESH_QUOTA,
    ),
    ("METHOD_THREAD_LIST", METHOD_THREAD_LIST),
    ("METHOD_THREAD_CREATE", METHOD_THREAD_CREATE),
    ("METHOD_THREAD_QUEUE", METHOD_THREAD_QUEUE),
    ("METHOD_THREAD_SEND_MESSAGE", METHOD_THREAD_SEND_MESSAGE),
    (
        "METHOD_THREAD_RECONCILE_REQUEST",
        METHOD_THREAD_RECONCILE_REQUEST,
    ),
    ("METHOD_THREAD_CANCEL_TURN", METHOD_THREAD_CANCEL_TURN),
    ("METHOD_THREAD_DELETE", METHOD_THREAD_DELETE),
    ("METHOD_THREAD_MARK_READ", METHOD_THREAD_MARK_READ),
    (
        "METHOD_THREAD_RESOLVE_APPROVAL",
        METHOD_THREAD_RESOLVE_APPROVAL,
    ),
    (
        "METHOD_THREAD_ANSWER_QUESTION",
        METHOD_THREAD_ANSWER_QUESTION,
    ),
    ("METHOD_THREAD_EVENTS", METHOD_THREAD_EVENTS),
    ("METHOD_WORKER_LIST_TARGETS", METHOD_WORKER_LIST_TARGETS),
    ("METHOD_WORKER_DISPATCH", METHOD_WORKER_DISPATCH),
    ("METHOD_WORKER_STATUS", METHOD_WORKER_STATUS),
    ("METHOD_WORKER_CANCEL", METHOD_WORKER_CANCEL),
    ("METHOD_WORKER_WAKE_NOW", METHOD_WORKER_WAKE_NOW),
    ("METHOD_WORKER_STOP_ALL", METHOD_WORKER_STOP_ALL),
    ("NOTIF_WORKER_BATCH_CHANGED", NOTIF_WORKER_BATCH_CHANGED),
    (
        "NOTIF_PROJECTION_SNAPSHOT_END",
        NOTIF_PROJECTION_SNAPSHOT_END,
    ),
    ("NOTIF_CATALOG_SNAPSHOT", NOTIF_CATALOG_SNAPSHOT),
    ("NOTIF_CATALOG_CHANGED", NOTIF_CATALOG_CHANGED),
    ("NOTIF_EVENT_APPENDED", NOTIF_EVENT_APPENDED),
    ("NOTIF_THREAD_MODEL_CHANGED", NOTIF_THREAD_MODEL_CHANGED),
    ("NOTIF_THREAD_QUEUE_CHANGED", NOTIF_THREAD_QUEUE_CHANGED),
    ("NOTIF_THREAD_STREAM_DELTA", NOTIF_THREAD_STREAM_DELTA),
    ("NOTIF_THREAD_STREAM_SNAPSHOT", NOTIF_THREAD_STREAM_SNAPSHOT),
    ("NOTIF_THREAD_STATUS_CHANGED", NOTIF_THREAD_STATUS_CHANGED),
    ("NOTIF_FOCUS_COUNTS_CHANGED", NOTIF_FOCUS_COUNTS_CHANGED),
    ("NOTIF_QUOTA_UPDATED", NOTIF_QUOTA_UPDATED),
];

const RPC_CODE_CONSTANTS: &[(&str, i32)] = &[
    ("RPC_CODE_PARSE_ERROR", RPC_CODE_PARSE_ERROR),
    ("RPC_CODE_INVALID_REQUEST", RPC_CODE_INVALID_REQUEST),
    ("RPC_CODE_METHOD_NOT_FOUND", RPC_CODE_METHOD_NOT_FOUND),
    ("RPC_CODE_INVALID_PARAMS", RPC_CODE_INVALID_PARAMS),
    ("RPC_CODE_INTERNAL_ERROR", RPC_CODE_INTERNAL_ERROR),
    ("RPC_CODE_NOT_FOUND", RPC_CODE_NOT_FOUND),
    (
        "RPC_CODE_INVALID_STATE_TRANSITION",
        RPC_CODE_INVALID_STATE_TRANSITION,
    ),
    ("RPC_CODE_DAEMON_BUSY", RPC_CODE_DAEMON_BUSY),
    ("RPC_CODE_WORKSPACES_CHANGED", RPC_CODE_WORKSPACES_CHANGED),
    ("RPC_CODE_DIRTY_WORKSPACE", RPC_CODE_DIRTY_WORKSPACE),
    ("RPC_CODE_BRANCH_IN_USE", RPC_CODE_BRANCH_IN_USE),
    ("RPC_CODE_ANNOTATION_CONFLICT", RPC_CODE_ANNOTATION_CONFLICT),
    ("RPC_CODE_ANCHOR_MISMATCH", RPC_CODE_ANCHOR_MISMATCH),
    ("RPC_CODE_ANNOTATION_DETACHED", RPC_CODE_ANNOTATION_DETACHED),
    ("RPC_CODE_PROVIDER_CONFLICT", RPC_CODE_PROVIDER_CONFLICT),
    (
        "RPC_CODE_AUTHENTICATION_REQUIRED",
        RPC_CODE_AUTHENTICATION_REQUIRED,
    ),
    ("RPC_CODE_DRIVER_UNAVAILABLE", RPC_CODE_DRIVER_UNAVAILABLE),
    ("RPC_CODE_RATE_LIMITED", RPC_CODE_RATE_LIMITED),
    ("RPC_CODE_CGROUP_OOM", RPC_CODE_CGROUP_OOM),
    (
        "RPC_CODE_SSH_BOOTSTRAP_FAILED",
        RPC_CODE_SSH_BOOTSTRAP_FAILED,
    ),
];

fn write_constants(out: &mut String) {
    let _ = writeln!(out, "export const PROTOCOL_VERSION = {PROTOCOL_VERSION};");
    let _ = writeln!(out, "export const MAX_FRAME_BYTES = {MAX_FRAME_BYTES};");
    for (name, value) in STRING_CONSTANTS {
        let _ = writeln!(out, "export const {name} = \"{value}\";");
    }
    out.push('\n');

    for (name, code) in RPC_CODE_CONSTANTS {
        let _ = writeln!(out, "export const {name} = {code};");
    }
}

fn collect_core_types(collector: &mut DeclCollector<'_>) {
    // Semantic IDs & cursor
    collector.collect::<EnvironmentId>();
    collector.collect::<ProjectId>();
    collector.collect::<DaemonInstanceId>();
    collector.collect::<WorkspaceId>();
    collector.collect::<ProviderInstanceId>();
    collector.collect::<ThreadId>();
    collector.collect::<TurnId>();
    collector.collect::<ApprovalId>();
    collector.collect::<AnnotationId>();
    collector.collect::<CheckpointId>();
    collector.collect::<ArtifactId>();
    collector.collect::<EventSeq>();

    // Domain types
    collector.collect::<DriverKind>();
    collector.collect::<VcsKind>();
    collector.collect::<EventKind>();
    collector.collect::<ThreadStatus>();
    collector.collect::<ApprovalDecision>();
    collector.collect::<RemoveMode>();
    collector.collect::<FocusCounts>();

    // Diff & VCS snapshot domain types
    collector.collect::<DiffScope>();
    collector.collect::<DiffDetail>();
    collector.collect::<DiffSide>();
    collector.collect::<DiffFileStatus>();
    collector.collect::<DiffLineKind>();
    collector.collect::<DiffLine>();
    collector.collect::<DiffHunk>();
    collector.collect::<FileDiff>();
    collector.collect::<VcsHeadRef>();
    collector.collect::<VcsSnapshotFacts>();

    // Cross-driver agent DTOs (Spike 1 §7 & Spike 2 §4)
    collector.collect::<PermissionModeOption>();
    collector.collect::<PlanStep>();
    collector.collect::<PlanStepStatus>();
    collector.collect::<ContextCompactionPhase>();
    collector.collect::<SubAgentActivityKind>();
    collector.collect::<AgentActivity>();
    collector.collect::<DiffNoteAttachmentOrigin>();
    collector.collect::<DiffNoteAttachmentRef>();
    collector.collect::<PromptAttachment>();
    collector.collect::<PromptContext>();
    collector.collect::<ApprovalOptionKind>();
    collector.collect::<ApprovalOption>();
    collector.collect::<AssistantMessagePhase>();
    collector.collect::<UsageScope>();
    collector.collect::<UsageReport>();
    collector.collect::<QuotaWindow>();
    collector.collect::<QuotaCredits>();
    collector.collect::<QuotaBucket>();
    collector.collect::<ModelQuotaPool>();
    collector.collect::<ModelQuotaGroup>();
    collector.collect::<QuotaSnapshot>();
    collector.collect::<SubscriptionTier>();
    collector.collect::<EnvVar>();
    collector.collect::<HttpHeader>();
    collector.collect::<McpServerSpec>();
    collector.collect::<FileChangeKind>();
    collector.collect::<FileChangeEntry>();
    collector.collect::<ToolAutoReview>();
    collector.collect::<ToolCallKind>();
    collector.collect::<CommandAction>();
    collector.collect::<ToolCallStatus>();
    collector.collect::<ToolCallInput>();
    collector.collect::<ApprovalAction>();
    collector.collect::<ReasoningEffortCatalog>();
    collector.collect::<ReasoningEffortOption>();
    collector.collect::<QuotaDisplayState>();
    collector.collect::<ModelInfo>();
    collector.collect::<AuthAction>();
    collector.collect::<AuthGuidance>();
    collector.collect::<DriverDescriptor>();
    collector.collect::<DriverInstallGuidance>();
    collector.collect::<DriverIsolationKind>();
    collector.collect::<SystemPromptSupport>();
    collector.collect::<ReasoningEffortScope>();
    collector.collect::<ModelProbeSupport>();
    collector.collect::<ProviderIsolation>();
    collector.collect::<ProviderSettings>();
    collector.collect::<ProviderUpdateInstanceParams>();
    collector.collect::<ProviderRemovalImpactParams>();
    collector.collect::<ProviderRemovalImpact>();
    collector.collect::<ProviderReferencingThread>();
    collector.collect::<ProviderQuota>();
    collector.collect::<DriverDiscovery>();
    collector.collect::<DriverAvailability>();
    collector.collect::<ProviderDiscoverDriversParams>();
    collector.collect::<AuthStatus>();
    collector.collect::<QuestionConstraint>();
    collector.collect::<QuestionOption>();
    collector.collect::<QuestionItem>();

    // Canonical thread event payloads
    collector.collect::<UserMessageEvent>();
    collector.collect::<AssistantMessageEvent>();
    collector.collect::<ReasoningEvent>();
    collector.collect::<PlanUpdatedEvent>();
    collector.collect::<AgentActivityEvent>();
    collector.collect::<ToolCallEvent>();
    collector.collect::<ToolResultEvent>();
    collector.collect::<ApprovalRequestedEvent>();
    collector.collect::<ApprovalResolution>();
    collector.collect::<ApprovalResolvedEvent>();
    collector.collect::<QuestionAskedEvent>();
    collector.collect::<QuestionAnsweredEvent>();
    collector.collect::<TurnStartedEvent>();
    collector.collect::<TurnCompletedEvent>();
    collector.collect::<TurnCancelledEvent>();
    collector.collect::<HandoffInEvent>();
    collector.collect::<UsageReportedEvent>();
    collector.collect::<ErrorEvent>();
    collector.collect::<EventPayload>();

    // Wire framing & errors
    collector.collect::<RequestId>();
    collector.collect::<RpcErrorKind>();
    collector.collect::<RpcErrorData>();
    collector.collect::<RpcErrorObject>();
    collector.collect::<RpcRequest>();
    collector.collect::<RpcResponse>();
    collector.collect::<RpcNotification>();
    collector.collect::<RpcFrame>();
}

fn collect_rpc_types(collector: &mut DeclCollector<'_>) {
    // system.* RPC DTOs
    collector.collect::<ClientKind>();
    collector.collect::<LaunchOrigin>();
    collector.collect::<DaemonLogging>();
    collector.collect::<DaemonIdentity>();
    collector.collect::<SystemHelloParams>();
    collector.collect::<SystemHelloResult>();
    collector.collect::<SystemShutdownResult>();
    collector.collect::<SystemStatusResult>();
    collector.collect::<SystemSubscribeEventsParams>();
    collector.collect::<SystemSubscribeEventsResult>();

    // fs.* RPC DTOs
    collector.collect::<FsListDirParams>();
    collector.collect::<FsDirEntry>();
    collector.collect::<FsListDirResult>();

    // project.* RPC DTOs
    collector.collect::<Project>();
    collector.collect::<ProjectListParams>();
    collector.collect::<ProjectListResult>();
    collector.collect::<ProjectAddParams>();
    collector.collect::<ProjectAddResult>();
    collector.collect::<ProjectRemoveParams>();
    collector.collect::<ProjectRemoveResult>();

    // workspace.* RPC DTOs
    collector.collect::<Workspace>();
    collector.collect::<WorkspaceListParams>();
    collector.collect::<WorkspaceListResult>();
    collector.collect::<WorkspaceCreateMode>();
    collector.collect::<WorkspaceCreateParams>();
    collector.collect::<WorkspaceCreateResult>();
    collector.collect::<WorkspaceChildPolicy>();
    collector.collect::<WorkspaceRemoveParams>();
    collector.collect::<WorkspaceRemoveResult>();
    collector.collect::<WorkspaceCreatePreflightParams>();
    collector.collect::<WorkspaceCreatePreflightResult>();
    collector.collect::<WorkspaceDiffParams>();
    collector.collect::<WorkspaceDiffResult>();

    // annotation.* RPC DTOs
    collector.collect::<AnnotationAnchorSnapshot>();
    collector.collect::<PendingBatchState>();
    collector.collect::<BatchSettlement>();
    collector.collect::<PendingAnnotationBatch>();
    collector.collect::<ExpectedAnchor>();
    collector.collect::<AnnotationReanchor>();
    collector.collect::<AnnotationBatchItem>();
    collector.collect::<AnnotationReconcileBatchParams>();
    collector.collect::<AnnotationSettleBatchParams>();
    collector.collect::<AnnotationSettleBatchResult>();
    collector.collect::<AnnotationBatchReceipt>();
    collector.collect::<AnnotationStatus>();
    collector.collect::<AnnotationReconcileMode>();
    collector.collect::<DiffAnnotation>();
    collector.collect::<AnnotationListParams>();
    collector.collect::<AnnotationListResult>();
    collector.collect::<AnnotationCreateParams>();
    collector.collect::<AnnotationCreateResult>();
    collector.collect::<AnnotationUpdateParams>();
    collector.collect::<AnnotationUpdateResult>();
    collector.collect::<AnnotationDeleteParams>();
    collector.collect::<AnnotationDeleteResult>();
    collector.collect::<AnnotationSendBatchParams>();
    collector.collect::<AnnotationSendBatchResult>();

    // provider.* RPC DTOs
    collector.collect::<HomeIsolation>();
    collector.collect::<ProviderInstance>();
    collector.collect::<ProviderAddInstanceParams>();
    collector.collect::<ProviderRemoveInstanceParams>();
    collector.collect::<ProviderRemoveInstanceResult>();
    collector.collect::<ProbeFreshness>();
    collector.collect::<ProviderProbeHealthParams>();
    collector.collect::<ProviderQuotaSupport>();
    collector.collect::<ProviderHealthStatus>();
    collector.collect::<ProviderInstanceHealth>();
    collector.collect::<ProviderRefreshQuotaParams>();

    // thread.* RPC DTOs
    collector.collect::<Thread>();
    collector.collect::<ThreadListParams>();
    collector.collect::<ThreadListResult>();
    collector.collect::<ThreadCreateParams>();
    collector.collect::<ThreadCreateResult>();
    collector.collect::<ThreadQueueParams>();
    collector.collect::<ThreadModelChangedNotification>();
    collector.collect::<ThreadQueueChangedNotification>();
    collector.collect::<ThreadSendMessageParams>();
    collector.collect::<ThreadSendMessageResult>();
    collector.collect::<ThreadReconcileRequestParams>();
    collector.collect::<ThreadReconcileRequestResult>();
    collector.collect::<ThreadCancelTurnParams>();
    collector.collect::<ThreadCancelTurnResult>();
    collector.collect::<ThreadDeleteParams>();
    collector.collect::<ThreadDeleteResult>();
    collector.collect::<MarkReadMode>();
    collector.collect::<MarkReadOutcome>();
    collector.collect::<ThreadEventCursor>();
    collector.collect::<ThreadMarkReadParams>();
    collector.collect::<ThreadMarkReadResult>();
    collector.collect::<ThreadResolveApprovalParams>();
    collector.collect::<ThreadResolveApprovalResult>();
    collector.collect::<ThreadAnswerQuestionParams>();
    collector.collect::<ThreadAnswerQuestionResult>();
    collector.collect::<ThreadEventsParams>();
    collector.collect::<ThreadEvent>();
    collector.collect::<ThreadEventsResult>();

    // Worker dispatch
    collector.collect::<WorkerBatchId>();
    collector.collect::<WorkerRunId>();
    collector.collect::<ThreadRole>();
    collector.collect::<WorkerTaskSpec>();
    collector.collect::<WorkerWorkspaceMode>();
    collector.collect::<WorkerWriteAccess>();
    collector.collect::<WorkerRunWorkspace>();
    collector.collect::<WorkerChangeReport>();
    collector.collect::<WorkerDiffSummary>();
    collector.collect::<WorkerChangedFile>();
    collector.collect::<WorkerProtectionNotes>();
    collector.collect::<WorkerTaskTarget>();
    collector.collect::<DispatchOrigin>();
    collector.collect::<WorkerProviderSnapshot>();
    collector.collect::<WorkerRunStatus>();
    collector.collect::<WorkerRunOutcome>();
    collector.collect::<WorkerResultSummary>();
    collector.collect::<WorkerDeliveryState>();
    collector.collect::<WorkerWakeMode>();
    collector.collect::<WorkerAccess>();
    collector.collect::<AutoWakeHold>();
    collector.collect::<WorkerCancelReason>();
    collector.collect::<WorkerOutcomeKind>();
    collector.collect::<WorkerTurnUsage>();
    collector.collect::<WorkerRunSummary>();
    collector.collect::<WorkerBatchSummary>();
    collector.collect::<WorkerDispatchedRun>();
    collector.collect::<WorkerDispatchedEvent>();
    collector.collect::<WorkerBriefEvent>();
    collector.collect::<WorkerWakeItem>();
    collector.collect::<WorkerWakeEvent>();
    collector.collect::<WorkerListTargetsParams>();
    collector.collect::<WorkerTarget>();
    collector.collect::<WorkerListTargetsResult>();
    collector.collect::<WorkerDispatchParams>();
    collector.collect::<WorkerDispatchResult>();
    collector.collect::<WorkerStatusParams>();
    collector.collect::<WorkerStatusResult>();
    collector.collect::<WorkerCancelParams>();
    collector.collect::<WorkerCancelResult>();
    collector.collect::<WorkerWakeNowParams>();
    collector.collect::<WorkerWakeNowResult>();
    collector.collect::<WorkerStopAllParams>();
    collector.collect::<WorkerStopAllResult>();
    collector.collect::<WorkerBatchChangedNotification>();
    collector.collect::<ProjectionSnapshotEndNotification>();

    // Server push notifications
    collector.collect::<CatalogSnapshotNotification>();
    collector.collect::<CatalogChangedNotification>();
    collector.collect::<EventAppendedNotification>();
    collector.collect::<StreamDelta>();
    collector.collect::<StreamSnapshotItem>();
    collector.collect::<ThreadStreamDeltaNotification>();
    collector.collect::<ThreadStreamSnapshotNotification>();
    collector.collect::<ThreadStatusChangedNotification>();
}

/// Renders the deterministic single-file TypeScript contract matching Rust `harn-protocol` types.
///
/// Uses `number` for 64-bit integers (`EventSeq`, timestamps, byte counts) to match runtime
/// `JSON.parse` values over NDJSON.
#[must_use]
pub fn render_typescript() -> String {
    let cfg = Config::new().with_large_int("number");
    let mut collector = DeclCollector::new(&cfg);
    collect_core_types(&mut collector);
    collect_rpc_types(&mut collector);

    let mut out = String::with_capacity(16_384);
    out.push_str(
        "// @generated by `crates/harn-protocol` via ts-rs. Do not edit manually.\n\
         // Regenerate with: HARN_UPDATE_TS=1 cargo test -p harn-protocol\n\n",
    );
    write_constants(&mut out);

    for decl in collector.decls.values() {
        out.push('\n');
        for line in decl.lines() {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }

    out.push_str("\nexport const DRIVER_DESCRIPTORS: readonly DriverDescriptor[] = ");
    out.push_str(
        &serde_json::to_string_pretty(&crate::driver_descriptors())
            .expect("driver descriptors contain only JSON values"),
    );
    out.push_str(";\n");
    out
}
