import { threadDeletionRules } from "@/lib/workerThreads";
import {
  METHOD_FS_LIST_DIR,
  METHOD_PROJECT_ADD,
  METHOD_PROJECT_REMOVE,
  METHOD_PROVIDER_ADD_INSTANCE,
  METHOD_PROVIDER_REMOVE_INSTANCE,
  METHOD_PROVIDER_REFRESH_QUOTA,
  METHOD_PROVIDER_UPDATE_INSTANCE,
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_STATUS,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  METHOD_THREAD_ANSWER_QUESTION,
  METHOD_THREAD_CANCEL_TURN,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_MARK_READ,
  METHOD_THREAD_DELETE,
  RPC_CODE_NOT_FOUND,
  METHOD_THREAD_QUEUE,
  METHOD_THREAD_RESOLVE_APPROVAL,
  METHOD_PROVIDER_DISCOVER_DRIVERS,
  METHOD_PROVIDER_REMOVAL_IMPACT,
  METHOD_WORKER_STATUS,
  METHOD_WORKER_CANCEL,
  METHOD_WORKER_WAKE_NOW,
  METHOD_WORKER_STOP_ALL,
  METHOD_WORKSPACE_CREATE,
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
  PROTOCOL_VERSION,
  type AnnotationId,
  type AnnotationSendBatchResult,
  type ApprovalDecision,
  type ApprovalId,
  type ApprovalOptionKind,
  type DiffAnnotation,
  type DiffScope,
  type DriverKind,
  type EnvironmentId,
  type FocusCounts,
  type FsListDirParams,
  type FsListDirResult,
  type HomeIsolation,
  type ModelInfo,
  type PromptAttachment,
  type Project,
  type ProjectId,
  type ProjectRemoveResult,
  type ProviderInstance,
  type ProviderInstanceHealth,
  type ProviderInstanceId,
  type ProviderRemoveInstanceResult,
  type QueueAction,
  type RemoveMode,
  type SystemHelloResult,
  type SystemStatusResult,
  type Thread,
  type MarkReadMode,
  type ThreadId,
  type ThreadQueue,
  type TurnId,
  type ProviderSettings, type ProviderQuota,
  type WorkerBatchId,
  type WorkerBatchSummary,
  type WorkerRunId,
  type Workspace,
  type WorkspaceChildPolicy,
  type WorkspaceCreateParams,
  type WorkspaceCreatePreflightParams,
  type WorkspaceDiffResult,
  type WorkspaceId,
  type WorkspaceRemoveResult,
} from "@/generated/protocol";
import { isDenial } from "@/lib/approval";
import { nextAttentionThread } from "@/lib/threadAttention";
import { collectDescendantWorkspaces } from "@/lib/workspaceTree";
import {
  createRpcTransport,
  HarnRpcError,
  type EnvironmentConnectionState,
  type EnvironmentInfo,
  type HandOffRequest,
  type RpcNotificationEvent,
  type RpcTransport,
  type SshConfigCandidate,
} from "@/rpc";
import {
  applyCatalogChanged,
  applyCatalogSnapshot,
  applyFocusCountsChanged,
  applyLocalThreadConfig,
  applyQuotaUpdated,
  applyThreadModelChanged,
  applyThreadQueueChanged,
  applyThreadStatusChanged,
  createInitialCatalogState,
  mergeWorkerBatch,
  type CatalogTransition,
  type CatalogRemovals,
  type CatalogState,
} from "./catalogReducer";
import { DiffAnnotationsStore } from "./diffAnnotationsStore";
import { ProviderHealthStore } from "./providerHealthStore";
import {
  EMPTY_DRAFT,
  newThreadDraftKey,
  threadDraftKey,
  ThreadStreamStore,
} from "./threadStreamStore";
import {
  EMPTY_DRAFT_CHOICES,
  type ActiveModal,
  type AnswerQuestionResult,
  type PromptAttachmentDraft,
  type ConnectionState,
  type CreateDiffAnnotationInput,
  type DiffReviewOrigin,
  type DiffReviewState,
  type DraftChoices,
  type JumpOrigin,
  type OpenDiffReviewRequest,
  type PendingScrollRestore,
  type PendingTurnJump,
  type PendingTurnSend,
  type SendAnnotationsBatchInput,
  type ShellLogLine,
  type ThemeMode,
  type UpdateDiffAnnotationInput,
} from "./types";

function synthesizeLocalEnvironment(
  helloRes: SystemHelloResult | null,
  status: EnvironmentConnectionState,
): EnvironmentInfo {
  const os = helloRes?.daemon.host_os ?? "local";
  const arch = helloRes?.daemon.host_arch ?? "";
  return {
    id: "local",
    kind: "local",
    label: "Local",
    hostSummary: arch ? `${os}/${arch}` : os,
    arch: arch || "unknown",
    harndVersion: helloRes?.daemon.version ?? "—",
    status,
  };
}

export interface PaneBridge {
  openDiffPane: () => void;
  appendTerminalLog: (entry: ShellLogLine, paneId?: string) => void;
}

export interface WorkbenchSnapshot {
  booted: boolean;
  transportMode: RpcTransport["mode"];
  transportEndpoint: string | null;
  hasExtensions: boolean;
  connectionState: ConnectionState;
  connectionError: string | null;
  theme: ThemeMode;
  sidebarOpen: boolean;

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
  workerBatches: Record<ThreadId, WorkerBatchSummary[]>;
  sessionModels: Record<ThreadId, ModelInfo | null>;
  providerHealthById: Record<ProviderInstanceId, ProviderInstanceHealth>;
  threads: Thread[];

  activeWorkspaceId: WorkspaceId | null;
  activeThreadId: ThreadId | null;
  activeWorkspace: Workspace | null;
  activeThread: Thread | null;
  composingNewThread: boolean;
  prevJumpOrigin: JumpOrigin | null;

  diffReview: DiffReviewState | null;
  diffReviewOrigin: DiffReviewOrigin | null;
  pendingTurnJump: PendingTurnJump | null;
  diffScope: DiffScope;
  activeDiffResult: WorkspaceDiffResult | null;
  diffLoading: boolean;
  diffRefreshing: boolean;
  diffError: string | null;
  activeAnnotations: DiffAnnotation[];
  annotationsError: string | null;

  activeDraftKey: string | null;
  composerDraft: string;
  composerChips: PromptAttachment[];
  pendingSend: PendingTurnSend | null;
  activeQueue: ThreadQueue | undefined;
  visualTurnKeys: Record<string, string>;
  loadedThreadIds: ReadonlySet<ThreadId>;
  focusJumpNonce: number;
  composerFocusNonce: number;
  pendingScrollRestore: PendingScrollRestore | null;
  activeModal: ActiveModal;
  quotaPopoverOpen: boolean;
  toastMessage: string | null;
}

/**
 * External pure-TypeScript workbench state controller implementing `subscribe` / `getSnapshot`
 * for React's `useSyncExternalStore`. Driven by daemon-pushed `catalog.snapshot` / `catalog.changed`
 * notifications with zero post-mutation list polling.
 */
export class WorkbenchController {
  readonly threadStream: ThreadStreamStore;
  readonly diffStore: DiffAnnotationsStore;
  readonly healthStore: ProviderHealthStore;

  private readonly listeners = new Set<() => void>();
  private batchDepth = 0;
  private batchDirty = false;
  private emitSuppressed = false;

  private transport: RpcTransport;
  private isOwnedTransport: boolean;
  private pendingClose: { transport: RpcTransport; timer: ReturnType<typeof setTimeout> } | null =
    null;
  private readonly helloPromiseByTransport = new WeakMap<
    RpcTransport,
    Promise<SystemHelloResult>
  >();
  private sessionGen = 0;
  private teardownSession: (() => void) | null = null;

  private catalog: CatalogState = createInitialCatalogState();
  private booted = false;
  private pendingResync: { snapshot: CatalogTransition; frames: RpcNotificationEvent[] } | null = null;
  private readonly workerLoads = new Map<WorkerBatchId, Promise<WorkerBatchSummary | null>>();
  private readonly deletedThreadIdsSinceSnapshot = new Set<ThreadId>();
  private readonly refreshedThreads = new Set<ThreadId>();
  private connectionState: ConnectionState = "connecting";
  private connectionError: string | null = null;
  private hello: SystemHelloResult | null = null;
  private systemStatus: SystemStatusResult | null = null;
  private environments: EnvironmentInfo[] = [];
  private sshCandidates: SshConfigCandidate[] = [];

  private theme: ThemeMode = "dark";
  private sidebarOpen = true;
  private activeWorkspaceId: WorkspaceId | null = null;
  private activeThreadByWs: Record<WorkspaceId, ThreadId> = {};
  private composingNewThread = false;
  private prevJumpOrigin: JumpOrigin | null = null;
  private focusJumpNonce = 0;
  private composerFocusNonce = 0;
  private pendingTurnJump: PendingTurnJump | null = null;
  private pendingScrollRestore: PendingScrollRestore | null = null;
  private turnJumpNonce = 0;
  private scrollRestoreNonce = 0;
  private activeModal: ActiveModal = null;
  private quotaPopoverOpen = false;
  private toastMessage: string | null = null;
  private toastTimer: ReturnType<typeof setTimeout> | null = null;

  private readonly inFlightRemovals = new Set<string>();
  private prevReviewSelection: {
    workspaceId: WorkspaceId | null;
    threadId: ThreadId | null;
  } = { workspaceId: null, threadId: null };

  private paneBridge: PaneBridge = {
    openDiffPane: () => {},
    appendTerminalLog: () => {},
  };

  private snapshot: WorkbenchSnapshot;

  constructor(injectedTransport?: RpcTransport) {
    this.isOwnedTransport = !injectedTransport;
    this.transport = injectedTransport ?? createRpcTransport();

    const storeHost = {
      getTransport: () => this.transport,
      notify: this.notify,
      onStateChange: () => this.scheduleEmit(),
    };
    this.healthStore = new ProviderHealthStore({ ...storeHost, getProviders: () => this.catalog.providerInstances });
    const threadHost = {
      ...storeHost,
      getActiveWorkspaceId: () => this.activeWorkspaceId,
      getActiveThreadId: () => this.getActiveThreadId(),
      isComposingNewThread: () => this.composingNewThread,
      findThread: (id: ThreadId) => this.catalog.threads.find((t) => t.id === id),
    };
    this.threadStream = new ThreadStreamStore({
      ...threadHost,
      setComposingNewThread: (value) => {
        this.composingNewThread = value;
      },
      hasWorkspace: (id) => this.catalog.workspaces.some((w) => w.id === id),
      hasThread: (id) => this.catalog.threads.some((t) => t.id === id),
      selectThread: this.selectThread,
      getQueueRevision: (id) => this.catalog.queues[id]?.revision ?? 0,
      updateQueue: this.updateQueue,
      batch: (fn) => this.batch(fn),
    });
    this.diffStore = new DiffAnnotationsStore({
      ...threadHost,
      isBooted: () => this.booted,
      isConnected: () => this.connectionState === "connected" && this.hello !== null,
      getThreadScrollTop: (id) => this.threadStream.getScrollTop(id),
      selectThreadAfterBatch: (wsId, thrId) => {
        this.selectThreadInternal(wsId, thrId, {
          fromFocusJump: false,
          preserveDiffReviewOrigin: true,
        });
      },
      openDiffPane: () => this.paneBridge.openDiffPane(),
    });

    this.snapshot = this.buildSnapshot();
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  readonly getSnapshot = (): WorkbenchSnapshot => this.snapshot;

  setPaneBridge(bridge: PaneBridge): void {
    this.paneBridge = bridge;
  }

  setDiffPaneVisible(visible: boolean): void {
    this.diffStore.setDiffPaneVisible(visible);
  }

  connect(injectedTransport?: RpcTransport): void {
    this.isOwnedTransport = !injectedTransport;
    if (injectedTransport && injectedTransport !== this.transport) {
      this.transport = injectedTransport;
    }
    this.startSession();
  }

  disconnect(): void {
    this.teardownCurrentSession(true);
    if (this.toastTimer) {
      clearTimeout(this.toastTimer);
      this.toastTimer = null;
    }
  }

  readonly retryConnection = (): void => {
    this.batch(() => {
      this.booted = false;
      this.connectionState = "connecting";
      this.connectionError = null;
      this.healthStore.reset();
      this.diffStore.syncDiffContext();
    });
    if (this.pendingClose) {
      clearTimeout(this.pendingClose.timer);
      this.pendingClose = null;
    }
    this.teardownCurrentSession(false);
    if (this.isOwnedTransport) {
      this.transport.close();
      this.transport = createRpcTransport();
    } else {
      this.helloPromiseByTransport.delete(this.transport);
      this.threadStream.clearTransportLoadState(this.transport);
    }
    this.startSession();
  };

  readonly notify = (message: string): void => {
    this.toastMessage = message;
    if (this.toastTimer) clearTimeout(this.toastTimer);
    this.toastTimer = setTimeout(() => {
      this.toastTimer = null;
      this.toastMessage = null;
      this.scheduleEmit();
    }, 2600);
    this.scheduleEmit();
  };

  readonly setTheme = (next: ThemeMode): void => {
    this.theme = next;
    if (typeof document !== "undefined") {
      document.documentElement.setAttribute("data-theme", next);
    }
    this.scheduleEmit();
  };

  readonly toggleTheme = (): void => {
    this.setTheme(this.theme === "dark" ? "light" : "dark");
  };

  readonly toggleSidebar = (): void => {
    this.sidebarOpen = !this.sidebarOpen;
    this.scheduleEmit();
  };

  readonly setActiveModal = (
    modal: ActiveModal | ((prev: ActiveModal) => ActiveModal),
  ): void => {
    const next = typeof modal === "function" ? modal(this.activeModal) : modal;
    if (next === this.activeModal) return;
    this.activeModal = next;
    this.scheduleEmit();
  };

  readonly setQuotaPopoverOpen = (open: boolean): void => {
    if (this.quotaPopoverOpen === open) return;
    this.quotaPopoverOpen = open;
    this.scheduleEmit();
  };

  // --- Navigation & focus actions ---

  readonly selectWorkspace = (
    workspaceId: WorkspaceId,
    opts?: { fromFocusJump?: boolean },
  ): void => {
    this.batch(() => {
      this.pendingTurnJump = null;
      this.composingNewThread = false;
      const preferredId = this.activeThreadByWs[workspaceId];
      const wsThreads = this.catalog.threads.filter((t) => t.workspace_id === workspaceId);
      const targetThread =
        wsThreads.find((t) => t.id === preferredId) ??
        wsThreads.find((t) => t.status.state === "needs_decision") ??
        wsThreads.find((t) => t.role.kind !== "worker") ??
        wsThreads[0];
      if (targetThread) {
        this.selectThreadInternal(workspaceId, targetThread.id, opts);
      } else {
        this.activeWorkspaceId = workspaceId;
        this.syncSelectionAndSideEffects();
        this.scheduleEmit();
      }
    });
  };

  readonly selectThread = (
    workspaceId: WorkspaceId,
    threadId: ThreadId,
    opts?: { fromFocusJump?: boolean },
  ): void => {
    this.selectThreadInternal(workspaceId, threadId, opts);
  };

  readonly startNewThreadDraft = (): void => {
    this.batch(() => {
      this.pendingTurnJump = null;
      this.diffStore.clearForNewThreadDraft();
      this.composingNewThread = true;
      this.composerFocusNonce += 1;
      this.scheduleEmit();
    });
  };

  readonly startNewThreadDraftInWorkspace = (workspaceId: WorkspaceId): void => {
    if (!this.catalog.workspaces.some((w) => w.id === workspaceId)) return;
    this.batch(() => {
      this.pendingTurnJump = null;
      this.diffStore.clearForNewThreadDraft();
      this.activeWorkspaceId = workspaceId;
      this.composingNewThread = true;
      this.composerFocusNonce += 1;
      this.syncSelectionAndSideEffects();
      this.scheduleEmit();
    });
  };

  readonly startNewThreadDraftWith = (prefill: {
    text?: string;
    chips?: PromptAttachmentDraft[];
  }): void => {
    this.batch(() => {
      this.pendingTurnJump = null;
      this.diffStore.clearForNewThreadDraft();
      if (this.activeWorkspaceId) {
        this.threadStream.prefillDraft(newThreadDraftKey(this.activeWorkspaceId), prefill);
      }
      this.composingNewThread = true;
      this.composerFocusNonce += 1;
      this.scheduleEmit();
    });
  };

  readonly cancelNewThreadDraft = (): void => {
    this.batch(() => {
      this.composingNewThread = false;
      this.syncSelectionAndSideEffects();
      this.scheduleEmit();
    });
  };

  readonly jumpNextFocus = (preferredState?: "needs_decision" | "ready" | "error"): void => {
    const target = nextAttentionThread(this.catalog.threads, this.getActiveThreadId(), preferredState);
    if (!target) {
      this.notify("All clear: no threads awaiting attention");
      return;
    }
    this.selectThread(target.workspace_id, target.id, { fromFocusJump: true });
  };

  readonly returnToPrevOrigin = (): void => {
    const origin = this.prevJumpOrigin;
    if (!origin) return;
    this.batch(() => {
      this.prevJumpOrigin = null;
      if (origin.composingNewThread) {
        this.activeWorkspaceId = origin.workspaceId;
        this.composingNewThread = true;
        this.syncSelectionAndSideEffects();
        this.scheduleEmit();
        return;
      }
      if (!origin.threadId) {
        this.activeWorkspaceId = origin.workspaceId;
        this.syncSelectionAndSideEffects();
        this.scheduleEmit();
        return;
      }
      if (origin.scrollTop !== undefined) {
        this.pendingScrollRestore = {
          nonce: ++this.scrollRestoreNonce,
          threadId: origin.threadId,
          scrollTop: origin.scrollTop,
        };
      }
      this.selectThread(origin.workspaceId, origin.threadId, { fromFocusJump: false });
    });
  };

  readonly saveThreadScrollTop = (threadId: ThreadId, scrollTop: number): void => {
    this.threadStream.saveScrollTop(threadId, scrollTop);
  };

  readonly getThreadScrollTop = (threadId: ThreadId): number | undefined =>
    this.threadStream.getScrollTop(threadId);

  readonly confirmThreadOutcomeVisible = (threadId: ThreadId): void => {
    const target = this.catalog.threads.find((t) => t.id === threadId);
    this.threadStream.confirmThreadOutcomeVisible(
      threadId,
      target,
      this.connectionState === "connected",
      this.markThreadRead,
    );
  };

  // --- Diff & review navigation ---

  readonly setDiffReview = (review: DiffReviewState | null): void => {
    this.diffStore.setDiffReview(review);
  };

  readonly openDiffReview = (req: OpenDiffReviewRequest): void => {
    this.diffStore.openDiffReview(req);
  };

  readonly returnFromDiffReview = (): void => {
    const origin = this.diffStore.getState().diffReviewOrigin;
    if (!origin) return;
    this.batch(() => {
      this.pendingTurnJump = null;
      this.diffStore.setDiffReviewOrigin(null);
      if (origin.composingNewThread) {
        this.activeWorkspaceId = origin.workspaceId;
        this.composingNewThread = true;
        this.syncSelectionAndSideEffects();
        this.scheduleEmit();
        return;
      }
      if (!origin.threadId) {
        this.activeWorkspaceId = origin.workspaceId;
        this.syncSelectionAndSideEffects();
        this.scheduleEmit();
        return;
      }
      const exists = this.catalog.threads.some((t) => t.id === origin.threadId);
      if (!exists) {
        this.notify("Originating thread is no longer available.");
        return;
      }
      if (origin.scrollTop !== undefined || origin.turnKey) {
        this.pendingScrollRestore = {
          nonce: ++this.scrollRestoreNonce,
          threadId: origin.threadId,
          scrollTop: origin.scrollTop,
          turnKey: origin.turnKey,
        };
      }
      this.selectThreadInternal(origin.workspaceId, origin.threadId, {
        fromFocusJump: false,
        preservePendingTurnJump: false,
      });
    });
  };

  readonly jumpToThreadTurn = (req: {
    workspaceId: WorkspaceId;
    threadId: ThreadId;
    turnId?: TurnId | null;
    annotationId?: AnnotationId;
  }): void => {
    const targetThread = this.catalog.threads.find(
      (t) => t.id === req.threadId && t.workspace_id === req.workspaceId,
    );
    if (!targetThread) {
      this.notify("Receiving thread is no longer available.");
      return;
    }
    this.batch(() => {
      const curWsId = this.activeWorkspaceId;
      const curThreadId = this.getActiveThreadId();
      if (!this.diffStore.getState().diffReviewOrigin && curWsId) {
        const wasComposingNew = this.composingNewThread || !curThreadId;
        if (wasComposingNew || curThreadId !== req.threadId || curWsId !== req.workspaceId) {
          const curThread = wasComposingNew
            ? undefined
            : this.catalog.threads.find((t) => t.id === curThreadId);
          this.diffStore.setDiffReviewOrigin({
            workspaceId: curWsId,
            threadId: wasComposingNew ? null : curThreadId,
            threadTitle: curThread?.title,
            composingNewThread: wasComposingNew,
            scrollTop:
              !wasComposingNew && curThreadId
                ? this.threadStream.getScrollTop(curThreadId)
                : undefined,
          });
        }
      }
      this.pendingTurnJump = {
        nonce: ++this.turnJumpNonce,
        workspaceId: req.workspaceId,
        threadId: req.threadId,
        turnId: req.turnId ?? null,
        annotationId: req.annotationId,
      };
      this.selectThreadInternal(req.workspaceId, req.threadId, {
        fromFocusJump: false,
        preservePendingTurnJump: true,
        preserveDiffReviewOrigin: true,
      });
    });
  };

  readonly clearPendingTurnJump = (nonce?: number): void => {
    const pending = this.pendingTurnJump;
    if (!pending || (nonce !== undefined && pending.nonce !== nonce)) return;
    this.pendingTurnJump = null;
    this.scheduleEmit();
  };

  readonly clearPendingScrollRestore = (nonce?: number): void => {
    const pending = this.pendingScrollRestore;
    if (!pending || (nonce !== undefined && pending.nonce !== nonce)) return;
    this.pendingScrollRestore = null;
    this.scheduleEmit();
  };

  readonly setDiffScope = (scope: DiffScope): void => {
    this.diffStore.setDiffScope(scope);
  };

  readonly refreshDiff = (): Promise<void> => this.diffStore.refreshDiff();

  readonly createDiffAnnotation = (input: CreateDiffAnnotationInput): Promise<DiffAnnotation> =>
    this.diffStore.createDiffAnnotation(input);

  readonly updateDiffAnnotation = (input: UpdateDiffAnnotationInput): Promise<DiffAnnotation> =>
    this.diffStore.updateDiffAnnotation(input);

  readonly deleteDiffAnnotation = (annotationId: AnnotationId): Promise<void> =>
    this.diffStore.deleteDiffAnnotation(annotationId);

  readonly sendAnnotationsBatch = (
    input: SendAnnotationsBatchInput,
  ): Promise<AnnotationSendBatchResult> => this.diffStore.sendAnnotationsBatch(input);

  // --- Composer drafts & chips ---

  readonly setComposerDraft = (
    value: string | ((prev: string) => string),
    targetKey?: string,
  ): void => {
    const key = targetKey ?? this.getActiveDraftKey();
    if (!key) return;
    this.threadStream.setDraftText(key, value);
  };

  readonly addComposerChip = (chip: PromptAttachmentDraft, targetKey?: string): void => {
    const key = targetKey ?? this.getActiveDraftKey();
    if (!key) return;
    this.threadStream.addChip(key, chip);
  };

  readonly removeComposerChip = (chipId: string, targetKey?: string): void => {
    const key = targetKey ?? this.getActiveDraftKey();
    if (!key) return;
    this.threadStream.removeChip(key, chipId);
  };

  readonly updateComposerChipPayload = (
    chipId: string,
    payload: string,
    targetKey?: string,
  ): void => {
    const key = targetKey ?? this.getActiveDraftKey();
    if (!key) return;
    this.threadStream.updateChipPayload(key, chipId, payload);
  };

  readonly clearComposerChips = (targetKey?: string): void => {
    const key = targetKey ?? this.getActiveDraftKey();
    if (!key) return;
    this.threadStream.clearChips(key);
  };

  // --- Gate 1 RPC operations ---

  readonly updateQueue = async (
    threadId: ThreadId,
    revision: number,
    action: QueueAction,
  ): Promise<boolean> => {
    const callTransport = this.transport;
    try {
      const queue = await callTransport.call(METHOD_THREAD_QUEUE, {
        thread_id: threadId,
        revision,
        action: action.kind === "enqueue" && !action.client_request_id
          ? { ...action, client_request_id: crypto.randomUUID() } : action,
      });
      if (this.transport === callTransport) {
        if (!this.catalog.threads.some((t) => t.id === threadId)) return false;
        const next = applyThreadQueueChanged(this.catalog, { thread_id: threadId, queue });
        if (next !== this.catalog) {
          this.catalog = next;
          this.scheduleEmit();
        }
      }
      return true;
    } catch (err) {
      this.notify(
        err instanceof HarnRpcError ? err.message : "Check the queue after reconnecting.",
      );
      return false;
    }
  };

  readonly sendMessage: ThreadStreamStore["sendMessage"] = (...args) =>
    this.threadStream.sendMessage(...args);

  readonly startThreadAndSend: ThreadStreamStore["startThreadAndSend"] = (params) =>
    this.threadStream.startThreadAndSend(params);

  readonly createThread = async (params: {
    workspaceId: WorkspaceId;
    providerInstanceId: ProviderInstanceId;
    modelId?: string;
    permissionMode?: string;
    title?: string;
  }): Promise<Thread> => {
    const res = await this.transport.call(METHOD_THREAD_CREATE, {
      client_request_id: crypto.randomUUID(),
      workspace_id: params.workspaceId,
      provider_instance_id: params.providerInstanceId,
      model_id: params.modelId ?? null,
      permission_mode: params.permissionMode ?? null,
      title: params.title ?? null,
    });
    if (this.catalog.threads.some((t) => t.id === res.thread.id)) {
      this.selectThread(params.workspaceId, res.thread.id);
    }
    return res.thread;
  };

  readonly cancelTurn = async (threadId: ThreadId, turnId: TurnId): Promise<void> => {
    try {
      await this.transport.call(METHOD_THREAD_CANCEL_TURN, { thread_id: threadId, target: { kind: "turn", turn_id: turnId } });
      this.notify("Cancellation requested");
    } catch (err) {
      this.notify(err instanceof HarnRpcError ? err.message : "Unable to cancel turn");
    }
  };

  readonly markThreadRead = async (threadId: ThreadId, mode: MarkReadMode): Promise<void> => {
    await this.transport.call(METHOD_THREAD_MARK_READ, { thread_id: threadId, mode });
  };

  readonly resolveApproval = async (
    threadId: ThreadId,
    approvalId: ApprovalId,
    decision: ApprovalDecision,
    optionKind: ApprovalOptionKind,
  ): Promise<void> => {
    try {
      await this.transport.call(METHOD_THREAD_RESOLVE_APPROVAL, {
        thread_id: threadId,
        approval_id: approvalId,
        decision,
      });
      this.notify(
        isDenial(optionKind)
          ? "Approval denied: agent notified"
          : "Approval granted: thread resuming",
      );
    } catch (err) {
      this.notify(err instanceof HarnRpcError ? err.message : "Failed to resolve approval");
    }
  };

  readonly answerQuestion = async (
    threadId: ThreadId,
    approvalId: ApprovalId,
    answers: Record<string, string[]>,
  ): Promise<AnswerQuestionResult> => {
    try {
      await this.transport.call(METHOD_THREAD_ANSWER_QUESTION, {
        thread_id: threadId,
        approval_id: approvalId,
        answers,
      });
      this.notify("Clarification submitted: thread resuming");
      return { ok: true };
    } catch (err) {
      const error = err instanceof HarnRpcError ? err.message : "Failed to submit answer";
      return { ok: false, error };
    }
  };

  readonly updateThreadLocalConfig = (
    threadId: ThreadId,
    patch: Partial<Pick<Thread, "provider_instance_id" | "model_id" | "permission_mode">>,
  ): void => {
    const next = applyLocalThreadConfig(this.catalog, threadId, patch);
    if (next !== this.catalog) {
      this.catalog = next;
      this.scheduleEmit();
    }
  };

  readonly listDirectory = async (
    params?: Partial<FsListDirParams>,
  ): Promise<FsListDirResult> =>
    this.transport.call(METHOD_FS_LIST_DIR, {
      path: params?.path ?? null,
      show_hidden: params?.show_hidden ?? false,
    });

  readonly preflightCreateWorkspace = (params: WorkspaceCreatePreflightParams) =>
    this.transport.call(METHOD_WORKSPACE_PREFLIGHT_CREATE, params);

  readonly createWorkspace = async (params: WorkspaceCreateParams): Promise<Workspace> => {
    const res = await this.transport.call(METHOD_WORKSPACE_CREATE, params);
    this.batch(() => {
      if (this.catalog.workspaces.some((w) => w.id === res.workspace.id)) {
        this.activeWorkspaceId = res.workspace.id;
        this.composingNewThread = false;
        this.syncSelectionAndSideEffects();
      }
      this.notify(`Created workspace ${res.workspace.name}`);
    });
    return res.workspace;
  };

  readonly addProject = async (
    environmentId: EnvironmentId,
    rootPath: string,
    name?: string,
    baseRef?: string,
  ): Promise<void> => {
    const params = {
      root_path: rootPath,
      name: name?.trim() || null,
      default_base_ref: baseRef?.trim() || null,
    };
    const res =
      environmentId === "local" || !this.transport.extensions
        ? await this.transport.call(METHOD_PROJECT_ADD, params)
        : await this.transport.extensions.addProjectToEnvironment(environmentId, params);

    this.batch(() => {
      if (this.catalog.workspaces.some((w) => w.id === res.workspace.id)) {
        this.activeWorkspaceId = res.workspace.id;
        this.composingNewThread = false;
        this.syncSelectionAndSideEffects();
      }
      this.notify(`Added project ${res.project.name}`);
    });
  };

  readonly getThreadDeleteState = (threadId: ThreadId) => {
    const thread = this.catalog.threads.find((t) => t.id === threadId);
    const ws = this.catalog.workspaces.find((w) => w.id === thread?.workspace_id);
    if (!thread || !ws) {
      return { blocker: "Thread no longer exists.", undeliveredWorkerCount: 0, detachedChildCount: 0 };
    }
    const project = this.catalog.projects.find((p) => p.id === ws.project_id);
    const env = this.environments.find((e) => e.id === project?.environment_id);
    const rules = threadDeletionRules(
      thread, this.catalog.queues[threadId]?.items.length ?? 0, Object.values(this.catalog.workerBatches).flat(),
    );
    let blocker = rules.blocker;
    if (this.connectionState !== "connected" || env?.status !== "online") {
      blocker = "Reconnect before deleting this thread.";
    } else if (this.inFlightRemovals.has(`proj:${ws.project_id}`) ||
               this.inFlightRemovals.has(`ws:${ws.id}`) ||
               this.inFlightRemovals.has(`thr:${threadId}`)) {
      blocker = "Removal is already in progress.";
    } else if (this.threadStream.getState().pendingSendsByThreadId[threadId] ||
               this.threadStream.hasInFlightSendForThread(threadId)) {
      blocker = "Wait for the message to finish sending.";
    }
    return {
      blocker,
      undeliveredWorkerCount: rules.undeliveredWorkerCount,
      detachedChildCount: this.catalog.threads.filter((t) => t.parent_thread_id === threadId).length,
    };
  };

  readonly deleteThread = async (threadId: ThreadId) => {
    const { blocker } = this.getThreadDeleteState(threadId);
    if (blocker) throw new Error(blocker);
    const key = `thr:${threadId}`;
    this.inFlightRemovals.add(key);
    this.scheduleEmit();
    try {
      return await this.transport.call(METHOD_THREAD_DELETE, { thread_id: threadId });
    } finally {
      this.inFlightRemovals.delete(key);
      this.scheduleEmit();
    }
  };

  private hasRemovalConflict(keys: string[]): boolean {
    return keys.some((key) => this.inFlightRemovals.has(key)) ||
      this.catalog.threads.some((t) =>
        this.inFlightRemovals.has(`thr:${t.id}`) && keys.includes(`ws:${t.workspace_id}`),
      );
  }

  readonly removeWorkspace = async (
    workspaceId: WorkspaceId,
    removeMode: RemoveMode,
    childPolicy: WorkspaceChildPolicy,
  ): Promise<WorkspaceRemoveResult> => {
    const targetWs = this.catalog.workspaces.find((w) => w.id === workspaceId) ?? null;
    const ids = new Set([workspaceId]);
    if (childPolicy.kind === "remove_children") {
      for (const ws of collectDescendantWorkspaces(workspaceId, this.catalog.workspaces))
        ids.add(ws.id);
      for (const id of childPolicy.expected_descendant_ids) ids.add(id);
    }
    const lockKeys = [...ids].map((id) => `ws:${id}`);
    const projectLockKey = targetWs ? `proj:${targetWs.project_id}` : null;
    if (
      (projectLockKey && this.inFlightRemovals.has(projectLockKey)) ||
      this.hasRemovalConflict(lockKeys)
    ) {
      throw new Error("Removal is already in progress for this workspace.");
    }
    for (const k of lockKeys) this.inFlightRemovals.add(k);
    this.scheduleEmit();

    try {
      const res = await this.transport.call(METHOD_WORKSPACE_REMOVE, {
        workspace_id: workspaceId,
        remove_mode: removeMode,
        child_policy: childPolicy,
      });

      const actionLabel =
        res.removed_workspace_ids.length === 1
            ? `Removed workspace ${targetWs?.name ?? workspaceId}`
            : `Removed ${res.removed_workspace_ids.length} workspaces`;

      this.notify(
        res.detached_child_ids.length > 0
          ? `${actionLabel} (detached ${res.detached_child_ids.length} child workspace(s))`
          : actionLabel,
      );
      return res;
    } finally {
      for (const k of lockKeys) this.inFlightRemovals.delete(k);
      this.scheduleEmit();
    }
  };

  readonly removeProject = async (
    projectId: ProjectId,
    removeMode: RemoveMode,
    expectedWorkspaceIds: WorkspaceId[],
  ): Promise<ProjectRemoveResult> => {
    const targetProject = this.catalog.projects.find((p) => p.id === projectId) ?? null;
    const lockKeys = [
      ...new Set([
        `proj:${projectId}`,
        ...expectedWorkspaceIds.map((id) => `ws:${id}`),
        ...this.catalog.workspaces
          .filter((w) => w.project_id === projectId)
          .map((w) => `ws:${w.id}`),
      ]),
    ];
    if (this.hasRemovalConflict(lockKeys)) {
      throw new Error("Removal is already in progress for this project.");
    }
    for (const k of lockKeys) this.inFlightRemovals.add(k);
    this.scheduleEmit();

    try {
      const res = await this.transport.call(METHOD_PROJECT_REMOVE, {
        project_id: projectId,
        expected_workspace_ids: expectedWorkspaceIds,
        remove_mode: removeMode,
      });
      this.notify(`Removed project ${targetProject?.name ?? projectId}`);
      return res;
    } finally {
      for (const k of lockKeys) this.inFlightRemovals.delete(k);
      this.scheduleEmit();
    }
  };

  readonly addProviderAccount = async (params: {
    driverKind: DriverKind;
    label: string;
    isolation: HomeIsolation;
  }): Promise<ProviderInstance> => {
    const callTransport = this.transport;
    const res = await callTransport.call(METHOD_PROVIDER_ADD_INSTANCE, {
      driver_kind: params.driverKind,
      settings: { label: params.label.trim(), worker_access: "enabled" },
      isolation: params.isolation,
    });
    if (this.transport === callTransport) this.notify("Added account " + res.settings.label);
    return res;
  };

  readonly removeProviderAccount = async (
    instanceId: ProviderInstanceId, revision: number,
  ): Promise<ProviderRemoveInstanceResult> => {
    const key = `prv:${instanceId}`;
    if (this.inFlightRemovals.has(key)) {
      throw new Error("Removal is already in progress for this provider.");
    }
    const target = this.catalog.providerInstances.find((i) => i.id === instanceId);
    this.inFlightRemovals.add(key);
    this.scheduleEmit();
    try {
      const res = await this.transport.call(METHOD_PROVIDER_REMOVE_INSTANCE, {
        expected_revision: revision,
        instance_id: instanceId,
      });
      this.notify(`Removed provider ${target?.settings.label ?? instanceId}`);
      return res;
    } finally {
      this.inFlightRemovals.delete(key);
      this.scheduleEmit();
    }
  };

  readonly probeModel: ProviderHealthStore["probeModel"] = (...args) =>
    this.healthStore.probeModel(...args);

  readonly loadWorkerBatch = (parentThreadId: ThreadId, batchId: WorkerBatchId) => {
    const existing = this.workerLoads.get(batchId);
    if (existing) return existing;
    const generation = this.sessionGen;
    const previous = this.catalog.workerBatches[parentThreadId]?.find((b) => b.batch_id === batchId);
    const request = this.transport.call(METHOD_WORKER_STATUS, {
      parent_thread_id: parentThreadId,
      batch_id: batchId,
    }).then(({ batches }) => {
      if (generation !== this.sessionGen || !this.catalog.threads.some((t) => t.id === parentThreadId)) {
        return null;
      }
      // A live update may have overtaken this historical lookup.
      const live = this.catalog.workerBatches[parentThreadId]?.find((b) => b.batch_id === batchId);
      if (live && live !== previous) return live;
      const batch = batches.find((b) => b.batch_id === batchId);
      if (!batch) return null;
      this.catalog = mergeWorkerBatch(this.catalog, batch);
      this.scheduleEmit();
      return batch;
    }).catch((err) => {
      if (err instanceof HarnRpcError && err.code === RPC_CODE_NOT_FOUND &&
          !this.catalog.threads.some((t) => t.id === parentThreadId)) return null;
      if (generation === this.sessionGen) this.notify(err instanceof Error ? err.message : "Failed to load workers");
      return null;
    }).finally(() => {
      if (generation === this.sessionGen) this.workerLoads.delete(batchId);
    });
    this.workerLoads.set(batchId, request);
    return request;
  };

  private async workerAction(request: Promise<unknown>): Promise<boolean> {
    try {
      await request;
      return true;
    } catch (err) {
      this.notify(err instanceof Error ? err.message : "Worker action failed");
      return false;
    }
  }

  readonly wakeWorkers = (
    parentThreadId: ThreadId,
    opts?: { batchId?: WorkerBatchId; retryParentTurnId?: TurnId },
  ) => this.workerAction(this.transport.call(METHOD_WORKER_WAKE_NOW, {
    parent_thread_id: parentThreadId,
    batch_id: opts?.batchId,
    retry_parent_turn_id: opts?.retryParentTurnId,
  }));

  readonly stopAllWorkers = (parentThreadId: ThreadId) =>
    this.workerAction(this.transport.call(METHOD_WORKER_STOP_ALL, { parent_thread_id: parentThreadId }));

  readonly cancelWorkerRun = (parentThreadId: ThreadId, runId: WorkerRunId) =>
    this.workerAction(this.transport.call(METHOD_WORKER_CANCEL, { parent_thread_id: parentThreadId, run_id: runId }));

  readonly discoverDrivers = () => this.transport.call(METHOD_PROVIDER_DISCOVER_DRIVERS, {});

  readonly providerRemovalImpact = (instance_id: ProviderInstanceId) =>
    this.transport.call(METHOD_PROVIDER_REMOVAL_IMPACT, { instance_id });

  readonly updateProviderAccount = (instance_id: ProviderInstanceId, expected_revision: number, settings: ProviderSettings) =>
    this.transport.call(METHOD_PROVIDER_UPDATE_INSTANCE, { instance_id, expected_revision, settings });

  private readonly draftChoicesByWs = new Map<WorkspaceId, DraftChoices>();

  readonly selectDraftAccount = (id: ProviderInstanceId, modelId?: string): void => {
    if (!this.activeWorkspaceId) return;
    const prev = this.draftChoicesByWs.get(this.activeWorkspaceId);
    const sameAccount = prev?.account.kind === "selected" && prev.account.id === id;
    this.draftChoicesByWs.set(this.activeWorkspaceId, {
      account: { kind: "selected", id },
      modelId: modelId !== undefined ? modelId : sameAccount ? prev.modelId : null,
      permissionMode: sameAccount ? prev.permissionMode : null,
    });
    this.scheduleEmit();
  };

  readonly selectDraftPermissionMode = (modeId: string): void => {
    if (!this.activeWorkspaceId) return;
    const prev = this.draftChoicesByWs.get(this.activeWorkspaceId);
    if (!prev || prev.account.kind !== "selected") return;
    if (prev.permissionMode === modeId) return;
    this.draftChoicesByWs.set(this.activeWorkspaceId, {
      ...prev,
      permissionMode: modeId,
    });
    this.scheduleEmit();
  };

  readonly probeProviderHealth: ProviderHealthStore["probeProviderHealth"] = (instanceId) =>
    this.healthStore.probeProviderHealth(instanceId);

  readonly refreshQuotas = async (instanceId?: ProviderInstanceId): Promise<string | null> => {
    try {
      const transport = this.transport;
      const targets = this.catalog.providerInstances.filter((p) => !instanceId || p.id === instanceId);
      const results = await Promise.allSettled(targets.map(async (p) => {
        const previous = this.catalog.quotasById[p.id];
        const quota = await transport.call(METHOD_PROVIDER_REFRESH_QUOTA, { instance_id: p.id });
        if (this.transport === transport && this.catalog.quotasById[p.id] === previous) {
          this.catalog = applyQuotaUpdated(this.catalog, quota);
          this.scheduleEmit();
        }
      }));
      const failure = results.find((r) => r.status === "rejected");
      const error = failure ? String(failure.reason?.message ?? failure.reason) : null;
      if (!instanceId) this.notify(error ?? "Quota snapshots refreshed");
      return error;
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to refresh quota snapshots";
      if (!instanceId) this.notify(message);
      return message;
    }
  };

  // --- Mock / non-Gate-1 extension operations ---

  readonly connectSshHost = async (
    aliasOrSpec: string,
    onStage?: (stageIndex: number, label: string) => void,
  ): Promise<void> => {
    if (!this.transport.extensions) {
      throw new Error(
        "SSH remote host bootstrap requires Gate 4 extensions (not yet in Gate 1 harnd)",
      );
    }
    const env = await this.transport.extensions.connectSshHost(aliasOrSpec, onStage);
    await this.refreshExtensionEnvironments(this.transport);
    this.notify(`Connected ${env.label} (${env.arch})`);
  };

  readonly setEnvironmentStatus = async (
    envId: EnvironmentId,
    status: EnvironmentConnectionState,
  ): Promise<void> => {
    if (!this.transport.extensions) {
      if (envId === "local" && status === "online") {
        this.retryConnection();
      } else {
        this.notify("Remote environment controls require Gate 4 extensions");
      }
      return;
    }
    await this.transport.extensions.setEnvironmentStatus(envId, status);
    await this.refreshExtensionEnvironments(this.transport);
    if (status === "online") {
      await this.transport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, {
        after_seq: this.threadStream.getLatestObservedEventSeq(),
      });
      this.notify(`Reconnected ${envId} and resynced events`);
    } else {
      this.notify(`${envId} disconnected: remote harnd remains running`);
    }
  };

  readonly handOffThread = async (req: HandOffRequest): Promise<void> => {
    if (!this.transport.extensions) {
      throw new Error(
        "Tab Hand Off requires Gate 3b extensions (not yet implemented in Gate 1 harnd)",
      );
    }
    const outcome = await this.transport.extensions.handOffThread(req);
    if (!this.catalog.threads.some((t) => t.id === outcome.thread.id)) return;
    this.selectThread(outcome.workspace.id, outcome.thread.id);
    this.notify(`Hand Off ready (mode reset to ${outcome.effectivePermissionMode ?? "default"})`);
  };

  readonly adjustMemoryLimit = async (
    workspaceId: WorkspaceId,
    limitMb: number,
  ): Promise<void> => {
    if (!this.transport.extensions) {
      this.notify("Workspace cgroups v2 cap updates require Gate 2a extensions");
      return;
    }
    await this.transport.extensions.setWorkspaceMemoryLimit(workspaceId, limitMb);
    this.notify(`Updated workspace cgroups v2 memory cap to ${limitMb} MiB`);
  };

  readonly runAuxShellCommand = async (command: string, paneId?: string): Promise<void> => {
    if (!this.transport.extensions) {
      const entry: ShellLogLine = {
        id: `sh_${Date.now()}_${Math.random()}`,
        command,
        output:
          "[gate-1] Embedded PTY terminal requires Gate 2b extensions (not yet available in Gate 1 harnd).",
      };
      this.paneBridge.appendTerminalLog(entry, paneId);
      return;
    }
    if (!this.activeWorkspaceId) {
      this.notify("Select a workspace before running terminal commands");
      return;
    }
    const output = await this.transport.extensions.runAuxShellCommand(
      this.activeWorkspaceId,
      command,
    );
    const entry: ShellLogLine = { id: `sh_${Date.now()}_${Math.random()}`, command, output };
    this.paneBridge.appendTerminalLog(entry, paneId);
  };

  // --- Internal lifecycle, notification dispatch & state helpers ---

  private startSession(): void {
    this.teardownCurrentSession(false);

    const sessionTransport = this.transport;
    const myGen = ++this.sessionGen;

    // Cancel any StrictMode-deferred close targeting this still-mounted transport.
    if (this.pendingClose && this.pendingClose.transport === sessionTransport) {
      clearTimeout(this.pendingClose.timer);
      this.pendingClose = null;
    }

    this.batch(() => {
      this.connectionState = "connecting";
      this.connectionError = null;
      this.scheduleEmit();
    });

    const unsubNotif = sessionTransport.onNotification((notif) => {
      if (this.sessionGen !== myGen) return;
      this.handleNotification(notif, sessionTransport);
    });

    const unsubClose = sessionTransport.onClose?.((reason) => {
      if (this.sessionGen !== myGen) return;
      this.batch(() => {
        this.helloPromiseByTransport.delete(sessionTransport);
        this.hello = null;
        this.sessionGen += 1;
        this.connectionState = "error";
        this.pendingResync = null;
        this.connectionError = reason;
        this.threadStream.clearLiveStreams();
        if (!sessionTransport.extensions) {
          this.environments = [synthesizeLocalEnvironment(this.hello, "disconnected")];
        }
        this.diffStore.syncDiffContext();
        this.scheduleEmit();
      });
    });

    this.teardownSession = () => {
      if (this.hello) this.helloPromiseByTransport.delete(sessionTransport);
      this.hello = null;
      this.pendingResync = null;
      this.workerLoads.clear();
      this.refreshedThreads.clear();
      this.deletedThreadIdsSinceSnapshot.clear();
      this.sessionGen += 1;
      unsubNotif();
      unsubClose?.();
      this.threadStream.resetSession();
    };

    void (async () => {
      try {
        let helloPromise = this.helloPromiseByTransport.get(sessionTransport);
        if (!helloPromise) {
          helloPromise = sessionTransport.call(METHOD_SYSTEM_HELLO, {
            protocol_version: PROTOCOL_VERSION,
            client_kind: "web",
          });
          this.helloPromiseByTransport.set(sessionTransport, helloPromise);
        }
        const helloRes = await helloPromise;
        if (this.sessionGen !== myGen) return;
        this.hello = helloRes;
        this.threadStream.observeSeq(helloRes.latest_event_seq);

        const extPromise = sessionTransport.extensions
          ? Promise.all([
              sessionTransport.extensions.listEnvironments(),
              sessionTransport.extensions.listSshCandidates(),
            ])
          : null;

        const [statusRes, subRes] = await Promise.all([
          sessionTransport.call(METHOD_SYSTEM_STATUS, {}),
          sessionTransport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, {
            after_seq: helloRes.latest_event_seq,
          }),
        ]);
        const extRes = extPromise ? await extPromise : null;
        if (this.sessionGen !== myGen) return;

        this.batch(() => {
          this.systemStatus = statusRes;
          this.threadStream.observeSeq(subRes.latest_event_seq);
          if (extRes) {
            this.environments = extRes[0];
            this.sshCandidates = extRes[1];
          } else {
            this.environments = [synthesizeLocalEnvironment(helloRes, "online")];
            this.sshCandidates = [];
          }

          const decisionThread = this.catalog.threads.find(
            (t) => t.status.state === "needs_decision",
          );
          const initialWs = decisionThread?.workspace_id ?? this.catalog.workspaces[0]?.id ?? null;
          if (initialWs) {
            this.activeWorkspaceId = initialWs;
            if (decisionThread) {
              this.activeThreadByWs = { ...this.activeThreadByWs, [initialWs]: decisionThread.id };
            }
          } else {
            this.activeWorkspaceId = null;
          }

          // Clear any pre-disconnect cached diff in the same batch as entering `connected` so
          // precision jumps never flash or scroll to stale cached rows before the reconnect fetch.
          this.diffStore.clearCachedDiffSilently();
          this.connectionState = "connected";
          this.connectionError = null;
          this.booted = true;
          this.syncSelectionAndSideEffects();
          this.scheduleEmit();
        });

        this.restoreUnverifiedPendingSends(sessionTransport);

        this.healthStore.probeInBackground(
          this.catalog.providerInstances,
          sessionTransport,
          () => this.sessionGen === myGen && this.transport === sessionTransport,
        );
      } catch (err) {
        this.helloPromiseByTransport.delete(sessionTransport);
        if (this.sessionGen === myGen) {
          const message =
            err instanceof Error ? err.message : "Failed to initialize Harn transport";
          this.batch(() => {
            this.hello = null;
            this.connectionState = "error";
            this.connectionError = message;
            if (!sessionTransport.extensions) {
              this.environments = [synthesizeLocalEnvironment(this.hello, "disconnected")];
            }
            this.diffStore.syncDiffContext();
            this.scheduleEmit();
          });
        }
      }
    })();
  }

  private teardownCurrentSession(deferOwnedClose: boolean): void {
    const teardown = this.teardownSession;
    this.teardownSession = null;
    teardown?.();

    if (deferOwnedClose && this.isOwnedTransport) {
      // Defer closing by one macrotask so React StrictMode's synchronous double-effect remount
      // cancels the close and reuses the open socket, while genuine unmount closes cleanly.
      const closingTransport = this.transport;
      const timer = setTimeout(() => {
        if (this.pendingClose?.transport === closingTransport) {
          this.pendingClose = null;
        }
        closingTransport.close();
      }, 0);
      this.pendingClose = { transport: closingTransport, timer };
    }
  }

  private handleNotification(
    notif: RpcNotificationEvent,
    sessionTransport: RpcTransport,
  ): void {
    if (notif.method === NOTIF_CATALOG_SNAPSHOT) {
      this.pendingResync = { snapshot: applyCatalogSnapshot(this.catalog, notif.params), frames: [] };
      return;
    }
    if (notif.method === NOTIF_PROJECTION_SNAPSHOT_END) {
      const pending = this.pendingResync;
      if (!pending) return;
      this.pendingResync = null;
      this.batch(() => {
        this.installCatalogSnapshot(pending.snapshot);
        for (const frame of pending.frames) this.applyNotification(frame, sessionTransport);
        this.syncProviderHealth(sessionTransport);
        if (!this.booted) return;
        this.syncSelectionAndSideEffects();
        this.restoreUnverifiedPendingSends(sessionTransport);
        this.scheduleEmit();
      });
      return;
    }
    if (this.pendingResync) {
      this.pendingResync.frames.push(notif);
      return;
    }

    this.applyNotification(notif, sessionTransport);
  }

  private syncProviderHealth(transport: RpcTransport): void {
    const changed = this.healthStore.syncCatalog(this.catalog.providerInstances);
    if (!this.booted) return;
    const generation = this.sessionGen;
    this.healthStore.probeInBackground(
      changed, transport, () => this.sessionGen === generation && this.transport === transport,
    );
  }

  private installCatalogSnapshot(snapshot: CatalogTransition): void {
    this.catalog = snapshot.state;
    this.deletedThreadIdsSinceSnapshot.clear();
    this.cleanupRemovedSelection(snapshot.removed);
    this.threadStream.pruneToLiveThreads(new Set(this.catalog.threads.map((t) => t.id)));
  }

  private applyNotification(notif: RpcNotificationEvent, sessionTransport: RpcTransport): void {
    // Initial subscription frames stay hidden until startSession finishes booting.
    const prevSuppressed = this.emitSuppressed;
    if (!this.booted) this.emitSuppressed = true;
    try {
      switch (notif.method) {
        case NOTIF_CATALOG_SNAPSHOT: {
          const snapshot = applyCatalogSnapshot(this.catalog, notif.params);
          this.installCatalogSnapshot(snapshot);
          break;
        }

        case NOTIF_CATALOG_CHANGED: {
          this.batch(() => {
            const transition = applyCatalogChanged(this.catalog, notif.params);
            this.catalog = transition.state;
            if (notif.params.kind === "provider_instance_upserted") {
              this.syncProviderHealth(sessionTransport);
            }
            for (const id of transition.removed.threadIds) this.deletedThreadIdsSinceSnapshot.add(id);
            if (transition.removed.providerInstanceIds.size > 0) {
              this.healthStore.removeInstances(transition.removed.providerInstanceIds);
            }
            this.cleanupRemovedSelection(transition.removed);

            if (this.booted) {
              this.syncSelectionAndSideEffects();
              this.scheduleEmit();
            }
          });
          break;
        }

        case NOTIF_THREAD_STREAM_DELTA:
          if (this.deletedThreadIdsSinceSnapshot.has(notif.params.thread_id)) break;
          this.threadStream.ingestStreamDelta(notif.params);
          break;

        case NOTIF_THREAD_STREAM_SNAPSHOT:
          if (this.deletedThreadIdsSinceSnapshot.has(notif.params.thread_id)) break;
          this.threadStream.ingestStreamSnapshot(notif.params);
          break;

        case NOTIF_EVENT_APPENDED:
          if (this.deletedThreadIdsSinceSnapshot.has(notif.params.thread_id)) break;
          this.threadStream.ingestNotificationEvent(notif.params);
          if (
            notif.params.kind === "turn_completed" &&
            this.refreshCompletedDiff(notif.params.workspace_id, sessionTransport)
          ) {
            this.refreshedThreads.add(notif.params.thread_id);
          }
          break;

        case NOTIF_THREAD_MODEL_CHANGED:
          this.catalog = applyThreadModelChanged(this.catalog, notif.params);
          this.scheduleEmit();
          break;

        case NOTIF_WORKER_BATCH_CHANGED:
        case NOTIF_THREAD_QUEUE_CHANGED: {
          const next = notif.method === NOTIF_WORKER_BATCH_CHANGED
            ? mergeWorkerBatch(this.catalog, notif.params.batch)
            : applyThreadQueueChanged(this.catalog, notif.params);
          if (next !== this.catalog) {
            this.catalog = next;
            this.scheduleEmit();
          }
          break;
        }

        case NOTIF_THREAD_STATUS_CHANGED: {
          const { thread_id, workspace_id, status } = notif.params;
          if (status.state !== "running" && status.state !== "needs_decision") {
            this.threadStream.clearLiveStream(thread_id);
          }
          const prevThread = this.catalog.threads.find((t) => t.id === thread_id);
          const transitionedToReady =
            status.state === "ready" &&
            prevThread !== undefined &&
            prevThread.status.state !== "ready";
          if (status.state !== "ready") {
            this.threadStream.clearMarkRead(thread_id);
          }
          const next = applyThreadStatusChanged(this.catalog, notif.params);
          if (next !== this.catalog) {
            this.catalog = next;
            this.scheduleEmit();
          }
          if (status.state !== "running" && this.transport === sessionTransport) {
            const updatedThread = this.catalog.threads.find((t) => t.id === thread_id);
            this.threadStream.restoreUnverifiedPendingSendIfAbsent(
              thread_id,
              sessionTransport,
              updatedThread,
            );
          }
          const alreadyRefreshed = this.refreshedThreads.delete(thread_id);
          if (transitionedToReady && !alreadyRefreshed) {
            this.refreshCompletedDiff(workspace_id, sessionTransport);
          }
          break;
        }

        case NOTIF_FOCUS_COUNTS_CHANGED:
          this.catalog = applyFocusCountsChanged(this.catalog, notif.params);
          this.scheduleEmit();
          break;

        case NOTIF_QUOTA_UPDATED: {
          const next = applyQuotaUpdated(this.catalog, notif.params);
          if (next !== this.catalog) {
            this.catalog = next;
            this.scheduleEmit();
          }
          break;
        }
      }
    } finally {
      this.emitSuppressed = prevSuppressed;
    }
  }

  private refreshCompletedDiff(workspaceId: WorkspaceId, transport: RpcTransport): boolean {
    if (!this.booted || this.connectionState !== "connected" || workspaceId !== this.activeWorkspaceId) {
      return false;
    }
    void this.diffStore.fetchDiffAndAnnotations(
      workspaceId,
      this.diffStore.getState().diffScope,
      transport,
      { silent: true },
    );
    return true;
  }

  private selectThreadInternal(
    workspaceId: WorkspaceId,
    threadId: ThreadId,
    opts?: {
      fromFocusJump?: boolean;
      preservePendingTurnJump?: boolean;
      preserveDiffReviewOrigin?: boolean;
    },
  ): void {
    this.batch(() => {
      const prevWsId = this.activeWorkspaceId;
      const prevThreadId = this.getActiveThreadId();
      if (!opts?.preservePendingTurnJump) this.pendingTurnJump = null;
      if (!opts?.preserveDiffReviewOrigin && prevThreadId !== threadId) {
        this.diffStore.setDiffReviewOrigin(null);
      }

      if (opts?.fromFocusJump && prevWsId) {
        const wasComposingNew = this.composingNewThread || !prevThreadId;
        if (wasComposingNew) {
          this.prevJumpOrigin = {
            workspaceId: prevWsId,
            threadId: prevThreadId,
            composingNewThread: true,
          };
        } else if (prevThreadId && (prevWsId !== workspaceId || prevThreadId !== threadId)) {
          this.prevJumpOrigin = {
            workspaceId: prevWsId,
            threadId: prevThreadId,
            composingNewThread: false,
            scrollTop: this.threadStream.getScrollTop(prevThreadId),
          };
        }
      }
      if (opts?.fromFocusJump) {
        this.focusJumpNonce += 1;
      }
      this.composingNewThread = false;
      this.activeWorkspaceId = workspaceId;
      this.activeThreadByWs = { ...this.activeThreadByWs, [workspaceId]: threadId };
      this.syncSelectionAndSideEffects();
      this.scheduleEmit();
    });
  }

  private cleanupRemovedSelection(removed: CatalogRemovals): void {
    for (const [ws, choices] of this.draftChoicesByWs) {
      if (removed.workspaceIds.has(ws)) this.draftChoicesByWs.delete(ws);
      else if (
        choices.account.kind === "selected" &&
        removed.providerInstanceIds.has(choices.account.id)
      ) {
        this.draftChoicesByWs.set(ws, {
          account: { kind: "removed", id: choices.account.id },
          modelId: null,
          permissionMode: null,
        });
      }
    }
    const { projectIds, workspaceIds, threadIds, preferredProjectId } = removed;
    if (projectIds.size === 0 && workspaceIds.size === 0 && threadIds.size === 0) return;

    // Clear any open modal whose target was deleted so it cannot stay mounted as an
    // invisible `null` dialog blocking global shortcuts, while keeping unrelated modals intact.
    const modal = this.activeModal;
    if (modal) {
      const shouldClose =
        (modal.kind === "remove_project" && projectIds.has(modal.projectId)) ||
        (modal.kind === "remove_workspace" && workspaceIds.has(modal.workspaceId)) ||
        (modal.kind === "new_workspace" &&
          (projectIds.has(modal.projectId) ||
            (modal.parentWorkspaceId !== undefined && workspaceIds.has(modal.parentWorkspaceId)))) ||
        ((modal.kind === "delete_thread" || modal.kind === "hand_off") && threadIds.has(modal.threadId));
      if (shouldClose) {
        this.activeModal = null;
      }
    }

    if (workspaceIds.size === 0 && threadIds.size === 0) return;

    if (this.pendingScrollRestore && threadIds.has(this.pendingScrollRestore.threadId)) {
      this.pendingScrollRestore = null;
    }
    if (
      this.pendingTurnJump &&
      (workspaceIds.has(this.pendingTurnJump.workspaceId) ||
        threadIds.has(this.pendingTurnJump.threadId))
    ) {
      this.pendingTurnJump = null;
    }
    if (
      this.prevJumpOrigin &&
      (workspaceIds.has(this.prevJumpOrigin.workspaceId) ||
        (this.prevJumpOrigin.threadId !== null && threadIds.has(this.prevJumpOrigin.threadId)))
    ) {
      this.prevJumpOrigin = null;
    }

    if (this.activeWorkspaceId && workspaceIds.has(this.activeWorkspaceId)) {
      const remainingWorkspaces = this.catalog.workspaces;
      this.activeWorkspaceId =
        (preferredProjectId
          ? remainingWorkspaces.find((w) => w.project_id === preferredProjectId)?.id
          : undefined) ??
        remainingWorkspaces[0]?.id ??
        null;
      this.composingNewThread = false;
    }

    let activeThreadsChanged = false;
    const nextActiveByWs: Record<WorkspaceId, ThreadId> = {};
    for (const [wsId, threadId] of Object.entries(this.activeThreadByWs)) {
      if (workspaceIds.has(wsId) || threadIds.has(threadId)) {
        activeThreadsChanged = true;
      } else {
        nextActiveByWs[wsId] = threadId;
      }
    }
    if (activeThreadsChanged) {
      this.activeThreadByWs = nextActiveByWs;
    }

    for (const id of threadIds) this.refreshedThreads.delete(id);
    this.diffStore.pruneRemoved(workspaceIds, threadIds);
    this.threadStream.pruneRemoved(workspaceIds, threadIds);
  }

  private async refreshExtensionEnvironments(targetTransport: RpcTransport): Promise<void> {
    if (!targetTransport.extensions) return;
    const [envs, cands] = await Promise.all([
      targetTransport.extensions.listEnvironments(),
      targetTransport.extensions.listSshCandidates(),
    ]);
    if (this.transport !== targetTransport) return;
    this.environments = envs;
    this.sshCandidates = cands;
    this.scheduleEmit();
  }

  private restoreUnverifiedPendingSends(targetTransport: RpcTransport): void {
    if (this.transport !== targetTransport) return;
    this.threadStream.verifyUnresolvedWrites(targetTransport);
    for (const tid of this.threadStream.getPendingThreadSendIds()) {
      const thread = this.catalog.threads.find((t) => t.id === tid);
      this.threadStream.restoreUnverifiedPendingSendIfAbsent(tid, targetTransport, thread);
    }
  }

  private syncSelectionAndSideEffects(): void {
    const activeWorkspaceId = this.activeWorkspaceId;
    const activeThreadId = this.getActiveThreadId();

    if (
      this.prevReviewSelection.workspaceId !== activeWorkspaceId ||
      this.prevReviewSelection.threadId !== activeThreadId
    ) {
      const wsChanged = this.prevReviewSelection.workspaceId !== activeWorkspaceId;
      this.prevReviewSelection = { workspaceId: activeWorkspaceId, threadId: activeThreadId };
      if (wsChanged) this.pendingTurnJump = null;
      this.diffStore.onSelectionChanged(wsChanged);
    }

    if (
      this.booted &&
      this.connectionState === "connected" &&
      activeThreadId &&
      !this.composingNewThread
    ) {
      const fetchTransport = this.transport;
      this.threadStream.loadThreadHistory(
        activeThreadId,
        fetchTransport,
        () => this.transport === fetchTransport,
        () => {
          const thread = this.catalog.threads.find((t) => t.id === activeThreadId);
          this.threadStream.restoreUnverifiedPendingSendIfAbsent(
            activeThreadId,
            fetchTransport,
            thread,
          );
        },
      );
    }

    this.diffStore.syncDiffContext();
  }

  private getActiveThreadId(): ThreadId | null {
    if (!this.activeWorkspaceId) return null;
    const picked = this.activeThreadByWs[this.activeWorkspaceId];
    if (
      picked &&
      this.catalog.threads.some(
        (t) => t.id === picked && t.workspace_id === this.activeWorkspaceId,
      )
    ) {
      return picked;
    }
    const inWorkspace = (t: Thread) => t.workspace_id === this.activeWorkspaceId;
    return this.catalog.threads.find((t) => inWorkspace(t) && t.role.kind !== "worker")?.id ??
      this.catalog.threads.find(inWorkspace)?.id ?? null;
  }

  private getActiveDraftKey(): string | null {
    if (!this.activeWorkspaceId) return null;
    const activeThreadId = this.getActiveThreadId();
    const isEffectiveComposingNew = this.composingNewThread || !activeThreadId;
    if (isEffectiveComposingNew) {
      return newThreadDraftKey(this.activeWorkspaceId);
    }
    return threadDraftKey(activeThreadId);
  }

  private batch(fn: () => void): void {
    this.batchDepth += 1;
    try {
      fn();
    } finally {
      this.batchDepth -= 1;
      if (this.batchDepth === 0 && this.batchDirty) {
        this.batchDirty = false;
        this.emitNow();
      }
    }
  }

  private scheduleEmit(): void {
    if (this.emitSuppressed) return;
    if (this.batchDepth > 0) {
      this.batchDirty = true;
      return;
    }
    this.emitNow();
  }

  private emitNow(): void {
    this.snapshot = this.buildSnapshot();
    for (const listener of this.listeners) {
      listener();
    }
  }

  private buildSnapshot(): WorkbenchSnapshot {
    const activeWorkspace =
      this.catalog.workspaces.find((w) => w.id === this.activeWorkspaceId) ?? null;
    const activeThreadId = this.getActiveThreadId();
    const activeThread = this.catalog.threads.find((t) => t.id === activeThreadId) ?? null;
    const isEffectiveComposingNew =
      this.composingNewThread || (Boolean(this.activeWorkspaceId) && !activeThread);
    const activeDraftKey = !this.activeWorkspaceId
      ? null
      : isEffectiveComposingNew
        ? newThreadDraftKey(this.activeWorkspaceId)
        : activeThread
          ? threadDraftKey(activeThread.id)
          : newThreadDraftKey(this.activeWorkspaceId);

    const stream = this.threadStream.getState();
    const diff = this.diffStore.getState();
    const activeDraft = activeDraftKey ? (stream.draftsByKey[activeDraftKey] ?? EMPTY_DRAFT) : EMPTY_DRAFT;
    const pendingSend = !this.activeWorkspaceId
      ? null
      : isEffectiveComposingNew
        ? (stream.pendingNewSendByWs[this.activeWorkspaceId] ?? null)
        : activeThread
          ? (stream.pendingSendsByThreadId[activeThread.id] ?? null)
          : null;

    return {
      booted: this.booted,
      transportMode: this.transport.mode,
      transportEndpoint: this.transport.endpoint ?? null,
      hasExtensions: Boolean(this.transport.extensions),
      connectionState: this.connectionState,
      connectionError: this.connectionError,
      theme: this.theme,
      sidebarOpen: this.sidebarOpen,
      hello: this.hello,
      systemStatus: this.systemStatus,
      focusCounts: this.catalog.focusCounts,
      environments: this.environments,
      sshCandidates: this.sshCandidates,
      projects: this.catalog.projects,
      workspaces: this.catalog.workspaces,
      providerInstances: this.catalog.providerInstances,
      quotasById: this.catalog.quotasById,
      draftChoices:
        this.draftChoicesByWs.get(this.activeWorkspaceId ?? "") ?? EMPTY_DRAFT_CHOICES,
      workerBatches: this.catalog.workerBatches,
      sessionModels: this.catalog.sessionModels,
      providerHealthById: this.healthStore.getHealthById(),
      threads: this.catalog.threads,
      activeWorkspaceId: this.activeWorkspaceId,
      activeThreadId,
      activeWorkspace,
      activeThread,
      composingNewThread: this.composingNewThread,
      prevJumpOrigin: this.prevJumpOrigin,
      diffReview: diff.diffReview,
      diffReviewOrigin: diff.diffReviewOrigin,
      pendingTurnJump: this.pendingTurnJump,
      diffScope: diff.diffScope,
      activeDiffResult: diff.activeDiffResult,
      diffLoading: diff.diffLoading,
      diffRefreshing: diff.diffRefreshing,
      diffError: diff.diffError,
      activeAnnotations: diff.activeAnnotations,
      annotationsError: diff.annotationsError,
      activeDraftKey,
      composerDraft: activeDraft.text,
      composerChips: activeDraft.chips,
      pendingSend,
      activeQueue:
        activeThread && !isEffectiveComposingNew ? this.catalog.queues[activeThread.id] : undefined,
      visualTurnKeys: stream.visualTurnKeys,
      loadedThreadIds: stream.loadedThreadIds,
      focusJumpNonce: this.focusJumpNonce,
      composerFocusNonce: this.composerFocusNonce,
      pendingScrollRestore: this.pendingScrollRestore,
      activeModal: this.activeModal,
      quotaPopoverOpen: this.quotaPopoverOpen,
      toastMessage: this.toastMessage,
    };
  }
}
