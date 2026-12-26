import type {
  AnnotationId,
  AnnotationReanchor,
  ExpectedAnchor,
  AnnotationSendBatchResult,
  AnnotationStatus,
  ApprovalDecision,
  ApprovalId,
  ApprovalOptionKind,
  DiffAnnotation,
  DiffScope,
  DiffSide,
  DriverKind,
  EnvironmentId,
  FocusCounts,
  FsListDirParams,
  FsListDirResult,
  HomeIsolation,
  MarkReadMode,
  ModelInfo,
  ProbeFreshness,
  Project,
  ProjectId,
  ProjectRemoveResult,
  PromptAttachment,
  ProviderInstance,
  ProviderInstanceHealth,
  ProviderInstanceId,
  ProviderRemoveInstanceResult,
  QueueAction,
  RemoveMode,
  SystemHelloResult,
  SystemStatusResult,
  Thread,
  ThreadDeleteResult,
  ThreadId,
  ThreadQueue,
  ThreadStatus,
  TurnId,
  ProviderSettings, ProviderQuota, ProviderRemovalImpact, DriverDiscovery,
  WorkerBatchId,
  WorkerBatchSummary,
  WorkerRunId,
  Workspace,
  WorkspaceChildPolicy,
  WorkspaceCreateParams,
  WorkspaceCreatePreflightParams,
  WorkspaceCreatePreflightResult,
  WorkspaceDiffResult,
  WorkspaceId,
  WorkspaceRemoveResult,
} from "@/generated/protocol";
import type { DiffLineTarget } from "@/lib/diffTarget";
import type {
  EnvironmentConnectionState,
  EnvironmentInfo,
  HandOffRequest,
  RpcTransport,
  SshConfigCandidate,
} from "@/rpc";

export type ThemeMode = "dark" | "light";
export type InspectorTab = "launcher" | "diff" | "preview" | "terminal";
export type ConnectionState = "connecting" | "connected" | "error";
export type SettingsTab = "providers" | "workers" | "general" | "daemon";

export interface CreateDiffAnnotationInput {
  expectedAnchor: ExpectedAnchor;
  workspaceId?: WorkspaceId;
  filePath: string;
  side: DiffSide;
  scope: DiffScope;
  startLine: number;
  endLine: number;
  hunkFingerprint?: string | null;
  bodyMd: string;
}

export interface UpdateDiffAnnotationInput {
  annotationId: AnnotationId;
  bodyMd?: string | null;
  status?: AnnotationStatus | null;
  expectedRevision: number;
  reanchor?: AnnotationReanchor;
}

export interface SendAnnotationsBatchInput {
  workspaceId?: WorkspaceId;
  annotationIds: AnnotationId[];
  targetThreadId: ThreadId;
  extraNote?: string | null;
}

export interface SidePane {
  id: string;
  kind: InspectorTab;
}

export type DistributiveOmit<T, K extends PropertyKey> = T extends unknown ? Omit<T, K> : never;
export type PromptAttachmentDraft = DistributiveOmit<PromptAttachment, "id">;

export interface ThreadDraftState {
  text: string;
  chips: PromptAttachment[];
}

export interface PendingTurnSend {
  localId: string;
  workspaceId: WorkspaceId;
  threadId: ThreadId | null;
  stage: "creating_thread" | "sending";
  text: string;
  fullText: string;
  chips: PromptAttachment[];
  reasoningEffort?: string;
  createdAtMs: number;
  baselineSeq: number;
  /** Waits for matching history or a durable request receipt before recovery. */
  unverifiedAfterDisconnect?: boolean;
  reconciledTurnId?: string | null;
  reconciledEventSeq?: number | null;
}

export interface ShellLogLine {
  id: string;
  command: string;
  output: string;
}

export type ActiveModal =
  | null
  | { kind: "add_project"; environmentId: EnvironmentId }
  | { kind: "remove_project"; projectId: ProjectId }
  | { kind: "new_workspace"; projectId: ProjectId; parentWorkspaceId?: WorkspaceId }
  | { kind: "remove_workspace"; workspaceId: WorkspaceId }
  | { kind: "delete_thread"; threadId: ThreadId }
  | { kind: "ssh_hub" }
  | {
      kind: "hand_off";
      threadId: ThreadId;
      prefillProviderId?: ProviderInstanceId;
      prefillInstruction?: string;
    }
  | { kind: "command_palette" }
  | { kind: "settings"; tab?: SettingsTab; addingProvider?: boolean };

export interface JumpOrigin {
  workspaceId: WorkspaceId;
  threadId: ThreadId | null;
  composingNewThread?: boolean;
  scrollTop?: number;
}

export interface PendingScrollRestore {
  threadId: ThreadId;
  scrollTop?: number;
  turnKey?: string | null;
  nonce: number;
}

export interface DiffReviewOrigin {
  workspaceId: WorkspaceId;
  threadId: ThreadId | null;
  threadTitle?: string;
  composingNewThread?: boolean;
  turnKey?: string | null;
  turnIndex?: number | null;
  scrollTop?: number;
  sourceLabel?: string;
}

export interface DiffReviewState {
  /** Monotonic request nonce so repeated clicks on the same target re-scroll and re-highlight. */
  nonce: number;
  workspaceId: WorkspaceId;
  /** Optional turn-scoped file filter (`visibleFiles` only; notes and totals stay workspace-wide). */
  paths?: string[];
  /** Optional file-level scroll/highlight target (single-file button or fallback view). */
  target?: string;
  /** Optional precision line/hunk/diff-note target. */
  lineTarget?: DiffLineTarget;
  /** Set when this navigation explicitly switched scope and is waiting for the matching diff. */
  awaitingScope?: DiffScope;
}

export interface OpenDiffReviewRequest {
  paths?: string[];
  target?: string;
  lineTarget?: DiffLineTarget;
  origin?: DiffReviewOrigin | null;
  /** When true and `lineTarget.scope !== diffScope`, switch Diff scope to `lineTarget.scope`. */
  switchScope?: boolean;
}

export interface PendingTurnJump {
  workspaceId: WorkspaceId;
  threadId: ThreadId;
  turnId?: TurnId | null;
  annotationId?: AnnotationId;
  nonce: number;
}

export type AnswerQuestionResult = { ok: true } | { ok: false; error: string };

export interface WorkbenchContextValue {
  booted: boolean;
  transportMode: RpcTransport["mode"];
  transportEndpoint: string | null;
  hasExtensions: boolean;
  connectionState: ConnectionState;
  connectionError: string | null;
  retryConnection: () => void;
  theme: ThemeMode;
  setTheme: (theme: ThemeMode) => void;
  toggleTheme: () => void;

  sidebarOpen: boolean;
  toggleSidebar: () => void;
  inspectorWidth: number;
  setInspectorWidth: (width: number) => void;

  hello: SystemHelloResult | null;
  systemStatus: SystemStatusResult | null;
  focusCounts: FocusCounts;

  environments: EnvironmentInfo[];
  sshCandidates: SshConfigCandidate[];
  projects: Project[];
  workspaces: Workspace[];
  providerInstances: ProviderInstance[];
  quotasById: Record<ProviderInstanceId, ProviderQuota>;
  draftChoices: DraftChoices;
  selectDraftAccount: (id: ProviderInstanceId, modelId?: string) => void;
  selectDraftPermissionMode: (modeId: string) => void;
  workerBatches: Record<ThreadId, WorkerBatchSummary[]>;
  sessionModels: Record<ThreadId, ModelInfo | null>;
  probeModel: (
    instanceId: ProviderInstanceId,
    model: ModelInfo,
    opts?: { freshness?: ProbeFreshness },
  ) => Promise<void>;
  providerHealthById: Record<ProviderInstanceId, ProviderInstanceHealth>;
  threads: Thread[];

  activeWorkspaceId: WorkspaceId | null;
  activeThreadId: ThreadId | null;
  activeWorkspace: Workspace | null;
  activeThread: Thread | null;
  composingNewThread: boolean;
  prevJumpOrigin: JumpOrigin | null;

  inspectorOpen: boolean;
  inspectorTab: InspectorTab;
  sidePanes: SidePane[];
  activePaneId: string | null;
  diffReview: DiffReviewState | null;
  diffReviewOrigin: DiffReviewOrigin | null;
  pendingTurnJump: PendingTurnJump | null;
  setDiffReview: (review: DiffReviewState | null) => void;
  openDiffReview: (req: OpenDiffReviewRequest) => void;
  returnFromDiffReview: () => void;
  jumpToThreadTurn: (req: {
    workspaceId: WorkspaceId;
    threadId: ThreadId;
    turnId?: TurnId | null;
    annotationId?: AnnotationId;
  }) => void;
  clearPendingTurnJump: (nonce?: number) => void;
  clearPendingScrollRestore: (nonce?: number) => void;
  diffScope: DiffScope;
  activeDiffResult: WorkspaceDiffResult | null;
  diffLoading: boolean;
  diffRefreshing: boolean;
  diffError: string | null;
  activeAnnotations: DiffAnnotation[];
  annotationsError: string | null;
  auxShellOpen: boolean;
  auxShellLogs: ShellLogLine[];
  terminalLogsByPaneId: Record<string, ShellLogLine[]>;

  activeDraftKey: string | null;
  composerDraft: string;
  composerChips: PromptAttachment[];
  pendingSend: PendingTurnSend | null;
  activeQueue: ThreadQueue | undefined;
  updateQueue: (threadId: ThreadId, revision: number, action: QueueAction) => Promise<boolean>;
  visualTurnKeys: Record<string, string>;
  loadedThreadIds: ReadonlySet<ThreadId>;
  focusJumpNonce: number;
  composerFocusNonce: number;
  pendingScrollRestore: PendingScrollRestore | null;
  activeModal: ActiveModal;
  quotaPopoverOpen: boolean;
  toastMessage: string | null;

  // Navigation & focus actions
  selectWorkspace: (workspaceId: WorkspaceId, opts?: { fromFocusJump?: boolean }) => void;
  selectThread: (
    workspaceId: WorkspaceId,
    threadId: ThreadId,
    opts?: { fromFocusJump?: boolean },
  ) => void;
  startNewThreadDraft: () => void;
  startNewThreadDraftInWorkspace: (workspaceId: WorkspaceId) => void;
  startNewThreadDraftWith: (prefill: {
    text?: string;
    chips?: PromptAttachmentDraft[];
  }) => void;
  cancelNewThreadDraft: () => void;
  jumpNextFocus: (preferredState?: "needs_decision" | "ready" | "error") => void;
  returnToPrevOrigin: () => void;
  saveThreadScrollTop: (threadId: ThreadId, scrollTop: number) => void;
  getThreadScrollTop: (threadId: ThreadId) => number | undefined;
  confirmThreadOutcomeVisible: (threadId: ThreadId) => void;

  // Layout controls
  setInspectorOpen: (open: boolean) => void;
  setInspectorTab: (tab: InspectorTab) => void;
  toggleInspector: (tab?: InspectorTab) => void;
  openNewLauncherPane: () => void;
  assignPaneKind: (paneId: string, kind: Exclude<InspectorTab, "launcher">) => void;
  selectSidePane: (paneId: string) => void;
  closeSidePane: (paneId: string) => void;
  setDiffScope: (scope: DiffScope) => void;
  setAuxShellOpen: (open: boolean) => void;
  toggleAuxShell: () => void;
  clearAuxShellLogs: (paneId?: string) => void;
  setActiveModal: (modal: ActiveModal | ((prev: ActiveModal) => ActiveModal)) => void;
  setQuotaPopoverOpen: (open: boolean) => void;
  notify: (message: string) => void;

  // Per-thread composer drafts & context chips
  setComposerDraft: (
    value: string | ((prev: string) => string),
    targetKey?: string,
  ) => void;
  addComposerChip: (chip: PromptAttachmentDraft, targetKey?: string) => void;
  removeComposerChip: (chipId: string, targetKey?: string) => void;
  updateComposerChipPayload: (chipId: string, payload: string, targetKey?: string) => void;
  clearComposerChips: (targetKey?: string) => void;

  // Gate 1 RPC operations
  sendMessage: (
    threadId: ThreadId,
    textOverride?: string,
    reasoningEffort?: string,
    queueForTurn?: TurnId,
  ) => Promise<boolean>;
  startThreadAndSend: (params: {
    workspaceId: WorkspaceId;
    providerInstanceId: ProviderInstanceId;
    modelId?: string;
    permissionMode?: string;
    reasoningEffort?: string;
    text?: string;
  }) => Promise<boolean>;
  cancelTurn: (threadId: ThreadId, turnId: TurnId) => Promise<void>;
  markThreadRead: (threadId: ThreadId, mode: MarkReadMode) => Promise<void>;
  resolveApproval: (
    threadId: ThreadId,
    approvalId: ApprovalId,
    decision: ApprovalDecision,
    optionKind: ApprovalOptionKind,
  ) => Promise<void>;
  answerQuestion: (
    threadId: ThreadId,
    approvalId: ApprovalId,
    answers: Record<string, string[]>,
  ) => Promise<AnswerQuestionResult>;
  createThread: (params: {
    workspaceId: WorkspaceId;
    providerInstanceId: ProviderInstanceId;
    modelId?: string;
    permissionMode?: string;
    title?: string;
  }) => Promise<Thread>;
  updateThreadLocalConfig: (
    threadId: ThreadId,
    patch: Partial<Pick<Thread, "provider_instance_id" | "model_id" | "permission_mode">>,
  ) => void;
  addProject: (
    environmentId: EnvironmentId,
    rootPath: string,
    name?: string,
    baseRef?: string,
  ) => Promise<void>;
  removeProject: (
    projectId: ProjectId,
    removeMode: RemoveMode,
    expectedWorkspaceIds: WorkspaceId[],
  ) => Promise<ProjectRemoveResult>;
  addProviderAccount: (params: {
    driverKind: DriverKind;
    label: string;
    isolation: HomeIsolation;
  }) => Promise<ProviderInstance>;
  removeProviderAccount: (instanceId: ProviderInstanceId, revision: number) => Promise<ProviderRemoveInstanceResult>;
  loadWorkerBatch: (parentThreadId: ThreadId, batchId: WorkerBatchId) => Promise<WorkerBatchSummary | null>;
  wakeWorkers: (parentThreadId: ThreadId, opts?: { batchId?: WorkerBatchId; retryParentTurnId?: TurnId }) => Promise<boolean>;
  stopAllWorkers: (parentThreadId: ThreadId) => Promise<boolean>;
  cancelWorkerRun: (parentThreadId: ThreadId, runId: WorkerRunId) => Promise<boolean>;
  discoverDrivers: () => Promise<DriverDiscovery[]>;
  providerRemovalImpact: (id: ProviderInstanceId) => Promise<ProviderRemovalImpact>;
  updateProviderAccount: (id: ProviderInstanceId, revision: number, settings: ProviderSettings) => Promise<ProviderInstance>;
  probeProviderHealth: (instanceId?: ProviderInstanceId) => Promise<ProviderInstanceHealth[]>;
  refreshQuotas: (instanceId?: ProviderInstanceId) => Promise<string | null>;
  listDirectory: (params?: Partial<FsListDirParams>) => Promise<FsListDirResult>;
  preflightCreateWorkspace: (
    params: WorkspaceCreatePreflightParams,
  ) => Promise<WorkspaceCreatePreflightResult>;
  createWorkspace: (params: WorkspaceCreateParams) => Promise<Workspace>;
  getThreadDeleteState: (threadId: ThreadId) => {
    blocker: string | null;
    undeliveredWorkerCount: number;
    detachedChildCount: number;
  };
  deleteThread: (threadId: ThreadId) => Promise<ThreadDeleteResult>;
  removeWorkspace: (
    workspaceId: WorkspaceId,
    removeMode: RemoveMode,
    childPolicy: WorkspaceChildPolicy,
  ) => Promise<WorkspaceRemoveResult>;
  refreshDiff: () => Promise<void>;
  createDiffAnnotation: (input: CreateDiffAnnotationInput) => Promise<DiffAnnotation>;
  updateDiffAnnotation: (input: UpdateDiffAnnotationInput) => Promise<DiffAnnotation>;
  deleteDiffAnnotation: (annotationId: AnnotationId) => Promise<void>;
  sendAnnotationsBatch: (input: SendAnnotationsBatchInput) => Promise<AnnotationSendBatchResult>;

  // Extension operations
  connectSshHost: (
    aliasOrSpec: string,
    onStage?: (stageIndex: number, label: string) => void,
  ) => Promise<void>;
  setEnvironmentStatus: (
    envId: EnvironmentId,
    status: EnvironmentConnectionState,
  ) => Promise<void>;
  handOffThread: (req: HandOffRequest) => Promise<void>;
  adjustMemoryLimit: (workspaceId: WorkspaceId, limitMb: number) => Promise<void>;
  runAuxShellCommand: (command: string, paneId?: string) => Promise<void>;
}

export function getWorkspaceAggregateStatus(threads: readonly Thread[]): ThreadStatus["state"] {
  const priority: ThreadStatus["state"][] = ["needs_decision", "error", "running", "ready", "idle"];
  const states = new Set(threads.map((t) => t.status.state));
  for (const state of priority) {
    if (states.has(state)) return state;
  }
  return "idle";
}

export type DraftAccount =
  | { kind: "unselected" }
  | { kind: "selected"; id: ProviderInstanceId }
  | { kind: "removed"; id: ProviderInstanceId };

export interface DraftChoices {
  account: DraftAccount;
  modelId: string | null;
  permissionMode: string | null;
}

export const EMPTY_DRAFT_CHOICES: DraftChoices = {
  account: { kind: "unselected" },
  modelId: null,
  permissionMode: null,
};
