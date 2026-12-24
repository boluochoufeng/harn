import type {
  AnnotationCreateParams,
  AnnotationCreateResult,
  AnnotationDeleteParams,
  AnnotationDeleteResult,
  AnnotationListParams,
  AnnotationListResult,
  AnnotationSendBatchParams,
  AnnotationBatchReceipt,
  AnnotationReconcileBatchParams,
  AnnotationSettleBatchParams,
  AnnotationSettleBatchResult,
  AnnotationSendBatchResult,
  AnnotationUpdateParams,
  AnnotationUpdateResult,
  CatalogChangedNotification,
  CatalogSnapshotNotification,
  EnvironmentId,
  EventAppendedNotification,
  FocusCountsChangedNotification,
  FsListDirParams,
  FsListDirResult,
  METHOD_ANNOTATION_CREATE,
  METHOD_ANNOTATION_DELETE,
  METHOD_ANNOTATION_LIST,
  METHOD_ANNOTATION_SEND_BATCH,
  METHOD_ANNOTATION_RECONCILE_BATCH,
  METHOD_ANNOTATION_SETTLE_BATCH,
  METHOD_ANNOTATION_UPDATE,
  METHOD_FS_LIST_DIR,
  METHOD_PROJECT_ADD,
  METHOD_PROJECT_LIST,
  METHOD_PROJECT_REMOVE,
  METHOD_PROVIDER_ADD_INSTANCE,
  METHOD_PROVIDER_REMOVE_INSTANCE,
  METHOD_PROVIDER_SET_SYSTEM_PROMPT,
  METHOD_PROVIDER_LIST_INSTANCES,
  METHOD_PROVIDER_PROBE_HEALTH,
  METHOD_PROVIDER_REFRESH_QUOTA,
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_STATUS,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  METHOD_THREAD_ANSWER_QUESTION,
  ThreadReconcileRequestParams, ThreadReconcileRequestResult,
  METHOD_THREAD_CANCEL_TURN,
  METHOD_THREAD_RECONCILE_REQUEST,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_LIST,
  METHOD_THREAD_DELETE,
  METHOD_THREAD_MARK_READ,
  METHOD_THREAD_QUEUE,
  METHOD_THREAD_RESOLVE_APPROVAL,
  METHOD_THREAD_SEND_MESSAGE,
  METHOD_PROVIDER_SET_WORKER_ACCESS,
  METHOD_WORKER_LIST_TARGETS,
  METHOD_WORKER_DISPATCH,
  METHOD_WORKER_STATUS,
  METHOD_WORKER_CANCEL,
  METHOD_WORKER_WAKE_NOW,
  METHOD_WORKER_STOP_ALL,
  METHOD_WORKSPACE_CREATE,
  METHOD_WORKSPACE_DIFF,
  METHOD_WORKSPACE_LIST,
  METHOD_WORKSPACE_PREFLIGHT_CREATE,
  METHOD_WORKSPACE_REMOVE,
  NOTIF_CATALOG_CHANGED,
  NOTIF_CATALOG_SNAPSHOT,
  NOTIF_EVENT_APPENDED,
  NOTIF_FOCUS_COUNTS_CHANGED,
  NOTIF_PROJECTION_SNAPSHOT_END,
  NOTIF_WORKER_BATCH_CHANGED,
  NOTIF_QUOTA_UPDATED,
  NOTIF_THREAD_MODEL_CHANGED,
  NOTIF_THREAD_QUEUE_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  NOTIF_THREAD_STREAM_DELTA,
  NOTIF_THREAD_STREAM_SNAPSHOT,
  ProjectAddParams,
  ProjectAddResult,
  ProjectListParams,
  ProjectListResult,
  ProjectRemoveParams,
  ProjectRemoveResult,
  ProviderAddInstanceParams,
  ProviderAddInstanceResult,
  ProviderRemoveInstanceParams,
  ProviderRemoveInstanceResult,
  ProviderInstance,
  ProviderSetWorkerAccessParams,
  ProviderSetWorkerAccessResult,
  WorkerListTargetsParams,
  WorkerListTargetsResult,
  WorkerDispatchParams,
  WorkerDispatchResult,
  WorkerStatusParams,
  WorkerStatusResult,
  WorkerCancelParams,
  WorkerCancelResult,
  WorkerWakeNowParams,
  WorkerWakeNowResult,
  WorkerStopAllParams,
  WorkerStopAllResult,
  ProviderSetSystemPromptParams,
  ProviderInstanceId,
  ProviderListInstancesResult,
  ProviderProbeHealthParams,
  ProviderProbeHealthResult,
  ProviderRefreshQuotaParams,
  ProviderRefreshQuotaResult,
  QuotaUpdatedNotification,
  RpcErrorKind,
  RpcErrorObject,
  SystemHelloParams,
  SystemHelloResult,
  SystemStatusResult,
  SystemSubscribeEventsParams,
  SystemSubscribeEventsResult,
  Thread,
  ThreadQueue,
  ThreadModelChangedNotification,
  WorkerBatchChangedNotification,
  ProjectionSnapshotEndNotification,
  ThreadQueueChangedNotification,
  ThreadQueueParams,
  ThreadAnswerQuestionParams,
  ThreadAnswerQuestionResult,
  ThreadCancelTurnParams,
  ThreadCancelTurnResult,
  ThreadCreateParams,
  ThreadCreateResult,
  ThreadEventsParams,
  ThreadEventsResult,
  ThreadId,
  ThreadListParams,
  ThreadListResult,
  ThreadDeleteParams,
  ThreadDeleteResult,
  ThreadMarkReadParams,
  ThreadMarkReadResult,
  ThreadResolveApprovalParams,
  ThreadResolveApprovalResult,
  ThreadSendMessageParams,
  ThreadSendMessageResult,
  ThreadStatusChangedNotification,
  ThreadStreamDeltaNotification,
  ThreadStreamSnapshotNotification,
  Workspace,
  WorkspaceCreateParams,
  WorkspaceCreateResult,
  WorkspaceDiffParams,
  WorkspaceDiffResult,
  WorkspaceId,
  WorkspaceListParams,
  WorkspaceListResult,
  WorkspaceCreatePreflightParams,
  WorkspaceCreatePreflightResult,
  WorkspaceRemoveParams,
  WorkspaceRemoveResult,
} from "@/generated/protocol";

export interface RpcMethodMap {
  [METHOD_SYSTEM_HELLO]: { params: SystemHelloParams; result: SystemHelloResult };
  [METHOD_SYSTEM_STATUS]: { params: Record<string, never>; result: SystemStatusResult };
  [METHOD_SYSTEM_SUBSCRIBE_EVENTS]: {
    params: SystemSubscribeEventsParams;
    result: SystemSubscribeEventsResult;
  };
  [METHOD_FS_LIST_DIR]: { params: FsListDirParams; result: FsListDirResult };
  [METHOD_PROJECT_LIST]: { params: ProjectListParams; result: ProjectListResult };
  [METHOD_PROJECT_ADD]: { params: ProjectAddParams; result: ProjectAddResult };
  [METHOD_PROJECT_REMOVE]: { params: ProjectRemoveParams; result: ProjectRemoveResult };
  [METHOD_WORKSPACE_LIST]: { params: WorkspaceListParams; result: WorkspaceListResult };
  [METHOD_WORKSPACE_CREATE]: { params: WorkspaceCreateParams; result: WorkspaceCreateResult };
  [METHOD_WORKSPACE_PREFLIGHT_CREATE]: {
    params: WorkspaceCreatePreflightParams;
    result: WorkspaceCreatePreflightResult;
  };
  [METHOD_WORKSPACE_REMOVE]: { params: WorkspaceRemoveParams; result: WorkspaceRemoveResult };
  [METHOD_WORKSPACE_DIFF]: { params: WorkspaceDiffParams; result: WorkspaceDiffResult };
  [METHOD_ANNOTATION_LIST]: { params: AnnotationListParams; result: AnnotationListResult };
  [METHOD_ANNOTATION_CREATE]: { params: AnnotationCreateParams; result: AnnotationCreateResult };
  [METHOD_ANNOTATION_UPDATE]: { params: AnnotationUpdateParams; result: AnnotationUpdateResult };
  [METHOD_ANNOTATION_DELETE]: { params: AnnotationDeleteParams; result: AnnotationDeleteResult };
  [METHOD_ANNOTATION_RECONCILE_BATCH]: { params: AnnotationReconcileBatchParams; result: AnnotationBatchReceipt };
  [METHOD_ANNOTATION_SETTLE_BATCH]: { params: AnnotationSettleBatchParams; result: AnnotationSettleBatchResult };
  [METHOD_ANNOTATION_SEND_BATCH]: {
    params: AnnotationSendBatchParams;
    result: AnnotationSendBatchResult;
  };
  [METHOD_PROVIDER_LIST_INSTANCES]: {
    params: Record<string, never>;
    result: ProviderListInstancesResult;
  };
  [METHOD_PROVIDER_ADD_INSTANCE]: {
    params: ProviderAddInstanceParams;
    result: ProviderAddInstanceResult;
  };
  [METHOD_PROVIDER_REMOVE_INSTANCE]: {
    params: ProviderRemoveInstanceParams;
    result: ProviderRemoveInstanceResult;
  };
  [METHOD_PROVIDER_SET_WORKER_ACCESS]: {
    params: ProviderSetWorkerAccessParams;
    result: ProviderSetWorkerAccessResult;
  };
  [METHOD_WORKER_LIST_TARGETS]: {
    params: WorkerListTargetsParams;
    result: WorkerListTargetsResult;
  };
  [METHOD_WORKER_DISPATCH]: {
    params: WorkerDispatchParams;
    result: WorkerDispatchResult;
  };
  [METHOD_WORKER_STATUS]: {
    params: WorkerStatusParams;
    result: WorkerStatusResult;
  };
  [METHOD_WORKER_CANCEL]: {
    params: WorkerCancelParams;
    result: WorkerCancelResult;
  };
  [METHOD_WORKER_WAKE_NOW]: {
    params: WorkerWakeNowParams;
    result: WorkerWakeNowResult;
  };
  [METHOD_WORKER_STOP_ALL]: {
    params: WorkerStopAllParams;
    result: WorkerStopAllResult;
  };
  [METHOD_PROVIDER_SET_SYSTEM_PROMPT]: {
    params: ProviderSetSystemPromptParams;
    result: ProviderInstance;
  };
  [METHOD_PROVIDER_PROBE_HEALTH]: {
    params: ProviderProbeHealthParams;
    result: ProviderProbeHealthResult;
  };
  [METHOD_PROVIDER_REFRESH_QUOTA]: {
    params: ProviderRefreshQuotaParams;
    result: ProviderRefreshQuotaResult;
  };
  [METHOD_THREAD_LIST]: { params: ThreadListParams; result: ThreadListResult };
  [METHOD_THREAD_CREATE]: { params: ThreadCreateParams; result: ThreadCreateResult };
  [METHOD_THREAD_QUEUE]: { params: ThreadQueueParams; result: ThreadQueue };
  [METHOD_THREAD_SEND_MESSAGE]: {
    params: ThreadSendMessageParams;
    result: ThreadSendMessageResult;
  };
  [METHOD_THREAD_RECONCILE_REQUEST]: { params: ThreadReconcileRequestParams; result: ThreadReconcileRequestResult };
  [METHOD_THREAD_CANCEL_TURN]: {
    params: ThreadCancelTurnParams;
    result: ThreadCancelTurnResult;
  };
  [METHOD_THREAD_DELETE]: { params: ThreadDeleteParams; result: ThreadDeleteResult };
  [METHOD_THREAD_MARK_READ]: { params: ThreadMarkReadParams; result: ThreadMarkReadResult };
  [METHOD_THREAD_RESOLVE_APPROVAL]: {
    params: ThreadResolveApprovalParams;
    result: ThreadResolveApprovalResult;
  };
  [METHOD_THREAD_ANSWER_QUESTION]: {
    params: ThreadAnswerQuestionParams;
    result: ThreadAnswerQuestionResult;
  };
  [METHOD_THREAD_EVENTS]: { params: ThreadEventsParams; result: ThreadEventsResult };
}

export type RpcMethodName = keyof RpcMethodMap;

export type RpcNotificationEvent =
  | { method: typeof NOTIF_CATALOG_SNAPSHOT; params: CatalogSnapshotNotification }
  | { method: typeof NOTIF_CATALOG_CHANGED; params: CatalogChangedNotification }
  | { method: typeof NOTIF_EVENT_APPENDED; params: EventAppendedNotification }
  | { method: typeof NOTIF_THREAD_MODEL_CHANGED; params: ThreadModelChangedNotification }
  | { method: typeof NOTIF_WORKER_BATCH_CHANGED; params: WorkerBatchChangedNotification }
  | { method: typeof NOTIF_PROJECTION_SNAPSHOT_END; params: ProjectionSnapshotEndNotification }
  | { method: typeof NOTIF_THREAD_QUEUE_CHANGED; params: ThreadQueueChangedNotification }
  | { method: typeof NOTIF_THREAD_STREAM_DELTA; params: ThreadStreamDeltaNotification }
  | { method: typeof NOTIF_THREAD_STREAM_SNAPSHOT; params: ThreadStreamSnapshotNotification }
  | { method: typeof NOTIF_THREAD_STATUS_CHANGED; params: ThreadStatusChangedNotification }
  | { method: typeof NOTIF_FOCUS_COUNTS_CHANGED; params: FocusCountsChangedNotification }
  | { method: typeof NOTIF_QUOTA_UPDATED; params: QuotaUpdatedNotification };

export class HarnRpcError extends Error {
  readonly code: number;
  readonly rpcData: RpcErrorObject["data"];

  constructor(err: RpcErrorObject) {
    super(err.message);
    this.name = "HarnRpcError";
    this.code = err.code;
    this.rpcData = err.data ?? null;
  }

  get structuredKind(): RpcErrorKind | null {
    if (
      this.rpcData &&
      typeof this.rpcData === "object" &&
      !Array.isArray(this.rpcData) &&
      "kind" in this.rpcData &&
      typeof this.rpcData.kind === "string"
    ) {
      return this.rpcData as RpcErrorKind;
    }
    return null;
  }
}

export interface RpcTransport {
  readonly mode: "mock" | "websocket" | "tauri";
  readonly endpoint?: string;
  call<M extends RpcMethodName>(
    method: M,
    params: RpcMethodMap[M]["params"],
  ): Promise<RpcMethodMap[M]["result"]>;
  onNotification(listener: (event: RpcNotificationEvent) => void): () => void;
  onClose?(listener: (reason: string) => void): () => void;
  close(): void;
  readonly extensions?: WorkbenchExtensions;
}

/* ============================================================================
   Non-Gate-1 Workbench Extensions (Gates 2a / 2b / 3a / 3b / 3c / 4 preview)
   Kept strictly outside Gate 1 generated protocol types.
   ============================================================================ */

export type EnvironmentConnectionState = "online" | "reconnecting" | "disconnected";

export interface EnvironmentInfo {
  id: EnvironmentId;
  kind: "local" | "ssh";
  label: string;
  sshAlias?: string;
  hostSummary: string;
  arch: string;
  harndVersion: string;
  status: EnvironmentConnectionState;
}

export interface SshConfigCandidate {
  alias: string;
  hostSpec: string;
  archHint: string;
  connected: boolean;
  simulateFailure?: boolean;
}

export interface HandOffRequest {
  sourceThreadId: ThreadId;
  targetProviderInstanceId: ProviderInstanceId;
  targetModelId?: string;
  destination: "current_workspace_tab" | "new_child_worktree";
  childBranchName?: string;
  instruction: string;
}

export interface HandOffOutcome {
  thread: Thread;
  workspace: Workspace;
  snapshotPath: string;
  effectivePermissionMode?: string;
  downgradedFrom?: string;
}

export interface WorkbenchExtensions {
  listEnvironments(): Promise<EnvironmentInfo[]>;
  listSshCandidates(): Promise<SshConfigCandidate[]>;
  connectSshHost(
    aliasOrSpec: string,
    onStage?: (stageIndex: number, label: string) => void,
  ): Promise<EnvironmentInfo>;
  setEnvironmentStatus(envId: EnvironmentId, status: EnvironmentConnectionState): Promise<EnvironmentInfo>;
  addProjectToEnvironment(
    envId: EnvironmentId,
    params: ProjectAddParams,
  ): Promise<ProjectAddResult>;
  handOffThread(req: HandOffRequest): Promise<HandOffOutcome>;
  setWorkspaceMemoryLimit(workspaceId: WorkspaceId, limitMb: number): Promise<Workspace>;
  runAuxShellCommand(workspaceId: WorkspaceId, command: string): Promise<string>;
}
