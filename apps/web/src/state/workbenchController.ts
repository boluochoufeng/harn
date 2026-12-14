import {
  METHOD_FS_LIST_DIR,
  METHOD_PROJECT_ADD,
  METHOD_PROJECT_REMOVE,
  METHOD_PROVIDER_ADD_INSTANCE,
  METHOD_PROVIDER_PROBE_HEALTH,
  METHOD_PROVIDER_REFRESH_QUOTA,
  METHOD_PROVIDER_SET_SYSTEM_PROMPT,
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_STATUS,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  METHOD_THREAD_ANSWER_QUESTION,
  METHOD_THREAD_CANCEL_TURN,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_MARK_READ,
  METHOD_THREAD_QUEUE,
  METHOD_THREAD_RESOLVE_APPROVAL,
  METHOD_THREAD_SEND_MESSAGE,
  METHOD_WORKSPACE_CREATE,
  METHOD_WORKSPACE_REGISTER_LOCAL,
  METHOD_WORKSPACE_REMOVE,
  NOTIF_CATALOG_CHANGED,
  NOTIF_CATALOG_SNAPSHOT,
  NOTIF_EVENT_APPENDED,
  NOTIF_FOCUS_COUNTS_CHANGED,
  NOTIF_QUOTA_UPDATED,
  NOTIF_THREAD_MODEL_CHANGED,
  NOTIF_THREAD_QUEUE_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  PROTOCOL_VERSION,
  type AnnotationId,
  type AnnotationSendBatchResult,
  type ApprovalDecision,
  type ApprovalId,
  type DiffAnnotation,
  type DiffScope,
  type DriverKind,
  type EnvironmentId,
  type FocusCounts,
  type FsListDirParams,
  type FsListDirResult,
  type HomeIsolation,
  type ModelInfo,
  type ProbeFreshness,
  type Project,
  type ProjectId,
  type ProjectRemoveResult,
  type ProviderInstance,
  type ProviderInstanceHealth,
  type ProviderInstanceId,
  type QueueAction,
  type RemoveMode,
  type SystemHelloResult,
  type SystemStatusResult,
  type Thread,
  type ThreadId,
  type ThreadQueue,
  type TurnId,
  type Workspace,
  type WorkspaceChildPolicy,
  type WorkspaceCreateParams,
  type WorkspaceDiffResult,
  type WorkspaceId,
  type WorkspaceRemoveResult,
} from "@/generated/protocol";
import { truncateCodePoints } from "@/lib/format";
import { promptContext, serializeComposerPrompt } from "@/lib/promptAttachments";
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
import { parseUserMessage } from "@/rpc/eventPayloads";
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
  type CatalogState,
} from "./catalogReducer";
import { DiffAnnotationsStore } from "./diffAnnotationsStore";
import {
  EMPTY_DRAFT,
  newThreadDraftKey,
  prependDraftContent,
  threadDraftKey,
  ThreadStreamStore,
} from "./threadStreamStore";
import type {
  ActiveModal,
  ComposerChip,
  ConnectionState,
  CreateDiffAnnotationInput,
  DiffReviewOrigin,
  DiffReviewState,
  JumpOrigin,
  OpenDiffReviewRequest,
  PendingScrollRestore,
  PendingTurnJump,
  PendingTurnSend,
  RegisterLocalWorkspaceRequest,
  SendAnnotationsBatchInput,
  ShellLogLine,
  ThemeMode,
  UpdateDiffAnnotationInput,
} from "./types";

function synthesizeLocalEnvironment(
  helloRes: SystemHelloResult | null,
  status: EnvironmentConnectionState,
): EnvironmentInfo {
  const os = helloRes?.host_os ?? "local";
  const arch = helloRes?.host_arch ?? "";
  return {
    id: "local",
    kind: "local",
    label: "Local",
    hostSummary: arch ? `${os}/${arch}` : os,
    arch: arch || "unknown",
    harndVersion: helloRes?.harnd_version ?? "0.1.0",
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
  composerChips: ComposerChip[];
  pendingSend: PendingTurnSend | null;
  activeQueue: ThreadQueue | undefined;
  visualTurnKeys: Record<string, string>;
  loadedThreadIds: ReadonlySet<ThreadId>;
  focusJumpNonce: number;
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
  private connectionState: ConnectionState = "connecting";
  private connectionError: string | null = null;
  private hello: SystemHelloResult | null = null;
  private systemStatus: SystemStatusResult | null = null;
  private environments: EnvironmentInfo[] = [];
  private sshCandidates: SshConfigCandidate[] = [];

  private providerHealthById: Record<ProviderInstanceId, ProviderInstanceHealth> = {};
  private healthProbeSeq = 0;
  private lastHealthUpdateSeqById: Record<ProviderInstanceId, number> = {};
  private readonly modelProbes = new WeakMap<ModelInfo, Promise<void>>();

  private theme: ThemeMode = "dark";
  private sidebarOpen = true;
  private activeWorkspaceId: WorkspaceId | null = null;
  private activeThreadByWs: Record<WorkspaceId, ThreadId> = {};
  private composingNewThread = false;
  private prevJumpOrigin: JumpOrigin | null = null;
  private focusJumpNonce = 0;
  private focusCycleIdx = 0;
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

    this.threadStream = new ThreadStreamStore(() => this.scheduleEmit());
    this.diffStore = new DiffAnnotationsStore({
      getTransport: () => this.transport,
      isBooted: () => this.booted,
      getConnectionState: () => this.connectionState,
      getActiveWorkspaceId: () => this.activeWorkspaceId,
      getActiveThreadId: () => this.getActiveThreadId(),
      isComposingNewThread: () => this.composingNewThread,
      findThread: (id) => this.catalog.threads.find((t) => t.id === id),
      getThreadScrollTop: (id) => this.threadStream.getScrollTop(id),
      selectThreadAfterBatch: (wsId, thrId) => {
        this.selectThreadInternal(wsId, thrId, {
          fromFocusJump: false,
          preserveDiffReviewOrigin: true,
        });
      },
      openDiffPane: () => this.paneBridge.openDiffPane(),
      notify: this.notify,
      onStateChange: () => this.scheduleEmit(),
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
      this.lastHealthUpdateSeqById = {};
      this.providerHealthById = {};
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
      this.diffStore.clearPendingTurnJump();
      this.composingNewThread = false;
      const preferredId = this.activeThreadByWs[workspaceId];
      const wsThreads = this.catalog.threads.filter((t) => t.workspace_id === workspaceId);
      const targetThread =
        wsThreads.find((t) => t.id === preferredId) ??
        wsThreads.find((t) => t.status.state === "needs_decision") ??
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
      this.diffStore.clearForNewThreadDraft();
      this.composingNewThread = true;
      this.scheduleEmit();
    });
  };

  readonly startNewThreadDraftWith = (prefill: {
    text?: string;
    chips?: Omit<ComposerChip, "id">[];
  }): void => {
    this.batch(() => {
      this.diffStore.clearForNewThreadDraft();
      if (this.activeWorkspaceId) {
        this.threadStream.prefillDraft(newThreadDraftKey(this.activeWorkspaceId), prefill);
      }
      this.composingNewThread = true;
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
    const order: ("needs_decision" | "error" | "ready")[] = preferredState
      ? [preferredState]
      : ["needs_decision", "error", "ready"];
    const candidates: Thread[] = [];
    for (const st of order) {
      for (const t of this.catalog.threads) {
        if (t.status.state === st) candidates.push(t);
      }
    }
    if (candidates.length === 0) {
      this.notify("All clear: no threads awaiting attention");
      return;
    }
    const nextIdx = this.focusCycleIdx % candidates.length;
    this.focusCycleIdx += 1;
    const activeThreadId = this.getActiveThreadId();
    const target =
      candidates.find((c) => c.id !== activeThreadId) ?? candidates[nextIdx] ?? candidates[0];
    if (target) {
      this.selectThread(target.workspace_id, target.id, { fromFocusJump: true });
    }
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
        this.diffStore.scheduleScrollRestore({
          threadId: origin.threadId,
          scrollTop: origin.scrollTop,
        });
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
    const origin = this.diffStore.consumeDiffReviewOrigin();
    if (!origin) return;
    this.batch(() => {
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
        this.diffStore.scheduleScrollRestore({
          threadId: origin.threadId,
          scrollTop: origin.scrollTop,
          turnKey: origin.turnKey,
        });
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
      this.diffStore.schedulePendingTurnJump({
        workspaceId: req.workspaceId,
        threadId: req.threadId,
        turnId: req.turnId ?? null,
        annotationId: req.annotationId,
      });
      this.selectThreadInternal(req.workspaceId, req.threadId, {
        fromFocusJump: false,
        preservePendingTurnJump: true,
        preserveDiffReviewOrigin: true,
      });
    });
  };

  readonly clearPendingTurnJump = (nonce?: number): void => {
    this.diffStore.clearPendingTurnJump(nonce);
  };

  readonly clearPendingScrollRestore = (nonce?: number): void => {
    this.diffStore.clearPendingScrollRestore(nonce);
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

  readonly addComposerChip = (chip: Omit<ComposerChip, "id">, targetKey?: string): void => {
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
        action,
      });
      if (this.transport === callTransport) {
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

  readonly sendMessage = async (
    threadId: ThreadId,
    textOverride?: string,
    reasoningEffort?: string,
    queueForTurn?: TurnId,
  ): Promise<boolean> => {
    const draftKey = threadDraftKey(threadId);
    const queueKey = `queue:${draftKey}`;
    if (this.threadStream.hasInFlightSend(queueKey)) return false;
    if (!queueForTurn && this.threadStream.hasInFlightSend(draftKey)) return false;

    const currentDraft = this.threadStream.getDraft(draftKey);
    const rawText = textOverride ?? currentDraft.text;
    const chips = currentDraft.chips;
    const fullText = serializeComposerPrompt(rawText, chips);
    if (!fullText) return false;

    if (queueForTurn) {
      this.threadStream.addInFlightSend(queueKey);
      try {
        const ok = await this.updateQueue(threadId, this.catalog.queues[threadId]?.revision ?? 0, {
          kind: "enqueue",
          turn_id: queueForTurn,
          message: {
            text: fullText,
            context: promptContext(rawText, chips),
            reasoning_effort: reasoningEffort?.trim() || undefined,
          },
        });
        if (ok) {
          this.threadStream.updateDraft(draftKey, (draft) =>
            draft === currentDraft ? EMPTY_DRAFT : draft,
          );
        }
        return ok;
      } finally {
        this.threadStream.deleteInFlightSend(queueKey);
      }
    }

    this.threadStream.addInFlightSend(draftKey);
    const thread = this.catalog.threads.find((t) => t.id === threadId);
    const existingEvents = this.threadStream.getEvents(threadId);
    // Use the global DB high-water mark (`hello.latest_event_seq` + all observed seqs) so
    // still-paginating historical pages with an identical prompt text can never false-match.
    const baselineSeq = Math.max(
      this.threadStream.getMaxKnownSeq(),
      existingEvents[existingEvents.length - 1]?.seq ?? 0,
    );
    const pending: PendingTurnSend = {
      localId: this.threadStream.nextLocalSendId(),
      workspaceId: thread?.workspace_id ?? this.activeWorkspaceId ?? "",
      threadId,
      stage: "sending",
      text: rawText,
      fullText,
      chips,
      reasoningEffort: reasoningEffort?.trim() || undefined,
      createdAtMs: Date.now(),
      baselineSeq,
    };

    // Optimistic clear + pending prompt on next paint before awaiting daemon cold-start.
    this.batch(() => {
      this.threadStream.updateDraft(draftKey, () => EMPTY_DRAFT);
      this.threadStream.setPendingThreadSend(threadId, pending);
    });

    return this.executePendingSendOnThread(pending);
  };

  readonly startThreadAndSend = async (params: {
    workspaceId: WorkspaceId;
    providerInstanceId: ProviderInstanceId;
    modelId?: string;
    permissionMode?: string;
    reasoningEffort?: string;
    text?: string;
  }): Promise<boolean> => {
    const draftKey = newThreadDraftKey(params.workspaceId);
    if (this.threadStream.hasInFlightSend(draftKey)) return false;

    const currentDraft = this.threadStream.getDraft(draftKey);
    const rawText = params.text ?? currentDraft.text;
    const chips = currentDraft.chips;
    const fullText = serializeComposerPrompt(rawText, chips);
    if (!fullText) return false;

    this.threadStream.addInFlightSend(draftKey);
    const trimmed = rawText.trim();
    const derivedTitle =
      trimmed.length > 0
        ? truncateCodePoints(trimmed, 26, "...")
        : chips[0]?.label || "New session";

    const localId = this.threadStream.nextLocalSendId();
    const pendingNew: PendingTurnSend = {
      localId,
      workspaceId: params.workspaceId,
      threadId: null,
      stage: "creating_thread",
      text: rawText,
      fullText,
      chips,
      reasoningEffort: params.reasoningEffort?.trim() || undefined,
      createdAtMs: Date.now(),
      baselineSeq: this.threadStream.getMaxKnownSeq(),
    };

    const callTransport = this.transport;
    const pinnedEmptyComposing =
      this.activeWorkspaceId === params.workspaceId &&
      !this.composingNewThread &&
      !this.getActiveThreadId();

    // Clear new-thread draft and show local pending prompt immediately (zero white flash).
    // Keep `composingNewThread = true` across `thread.create` when starting on an empty workspace
    // so the pushed `thread_upserted` notification never briefly flashes away `pendingNewSend`.
    this.batch(() => {
      this.threadStream.updateDraft(draftKey, () => EMPTY_DRAFT);
      this.threadStream.setPendingNewSend(params.workspaceId, pendingNew);
      if (pinnedEmptyComposing) {
        this.composingNewThread = true;
      }
      this.scheduleEmit();
    });

    let created: Thread;
    try {
      const res = await callTransport.call(METHOD_THREAD_CREATE, {
        workspace_id: params.workspaceId,
        provider_instance_id: params.providerInstanceId,
        model_id: params.modelId ?? null,
        permission_mode: params.permissionMode ?? null,
        title: derivedTitle,
      });
      created = res.thread;
    } catch (err) {
      this.threadStream.deleteInFlightSend(draftKey);
      this.batch(() => {
        this.threadStream.clearPendingNewSend(params.workspaceId, localId);
        this.threadStream.updateDraft(draftKey, (cur) =>
          prependDraftContent(cur, { text: rawText, chips }),
        );
        if (
          pinnedEmptyComposing &&
          this.activeWorkspaceId === params.workspaceId &&
          !this.getActiveThreadId()
        ) {
          this.composingNewThread = false;
        }
        this.notify(err instanceof Error ? err.message : "Failed to create thread");
      });
      return false;
    }

    const createdDraftKey = threadDraftKey(created.id);
    const pendingOnThread: PendingTurnSend = {
      ...pendingNew,
      threadId: created.id,
      stage: "sending",
    };

    this.threadStream.deleteInFlightSend(draftKey);
    this.threadStream.addInFlightSend(createdDraftKey);

    this.batch(() => {
      // Transfer follow-up draft edits typed during `thread.create` into the newly created thread.
      const followUpDraft = this.threadStream.getDraft(draftKey);
      if (followUpDraft.text.length > 0 || followUpDraft.chips.length > 0) {
        this.threadStream.updateDraft(createdDraftKey, () => followUpDraft);
        this.threadStream.updateDraft(draftKey, () => EMPTY_DRAFT);
      }

      // Transfer pending send atomically with the SAME localId to the new thread before sending.
      this.threadStream.clearPendingNewSend(params.workspaceId, localId);
      this.threadStream.setPendingThreadSend(created.id, pendingOnThread);
      this.threadStream.markThreadLoaded(created.id, callTransport);

      if (
        this.activeWorkspaceId === params.workspaceId &&
        (this.composingNewThread || !this.getActiveThreadId()) &&
        this.catalog.threads.some((t) => t.id === created.id)
      ) {
        this.selectThreadInternal(params.workspaceId, created.id);
      }
    });

    return this.executePendingSendOnThread(pendingOnThread);
  };

  readonly createThread = async (params: {
    workspaceId: WorkspaceId;
    providerInstanceId: ProviderInstanceId;
    modelId?: string;
    permissionMode?: string;
    title?: string;
  }): Promise<Thread> => {
    const res = await this.transport.call(METHOD_THREAD_CREATE, {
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

  readonly cancelTurn = async (threadId: ThreadId): Promise<void> => {
    try {
      await this.transport.call(METHOD_THREAD_CANCEL_TURN, { thread_id: threadId });
      this.notify("Turn interrupted");
    } catch (err) {
      this.notify(err instanceof HarnRpcError ? err.message : "Unable to cancel turn");
    }
  };

  readonly markThreadRead = async (threadId: ThreadId): Promise<void> => {
    await this.transport.call(METHOD_THREAD_MARK_READ, { thread_id: threadId });
  };

  readonly resolveApproval = async (
    threadId: ThreadId,
    approvalId: ApprovalId,
    decision: ApprovalDecision,
  ): Promise<void> => {
    try {
      await this.transport.call(METHOD_THREAD_RESOLVE_APPROVAL, {
        thread_id: threadId,
        approval_id: approvalId,
        decision,
      });
      this.notify(
        decision.decision === "deny"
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
  ): Promise<void> => {
    try {
      await this.transport.call(METHOD_THREAD_ANSWER_QUESTION, {
        thread_id: threadId,
        approval_id: approvalId,
        answers,
      });
      this.notify("Clarification submitted: thread resuming");
    } catch (err) {
      this.notify(err instanceof HarnRpcError ? err.message : "Failed to submit answer");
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

  readonly registerLocalWorkspace = async (
    req: RegisterLocalWorkspaceRequest,
  ): Promise<Workspace> => {
    const res = await this.transport.call(METHOD_WORKSPACE_REGISTER_LOCAL, {
      project_id: req.projectId,
      path: req.path.trim(),
      name: req.name?.trim() || null,
      branch_or_change: req.branchOrChange?.trim() || null,
      base_ref: req.baseRef?.trim() || null,
    });
    this.batch(() => {
      if (this.catalog.workspaces.some((w) => w.id === res.workspace.id)) {
        this.activeWorkspaceId = res.workspace.id;
        this.composingNewThread = false;
        this.syncSelectionAndSideEffects();
      }
      this.notify(`Registered workspace ${res.workspace.name}`);
    });
    return res.workspace;
  };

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
    const trimmedPath = rootPath.trim();
    const res =
      environmentId === "local" || !this.transport.extensions
        ? await this.transport.call(METHOD_PROJECT_ADD, {
            root_path: trimmedPath,
            name: name?.trim() || null,
            default_base_ref: baseRef?.trim() || null,
          })
        : await this.transport.extensions.addProjectToEnvironment(environmentId, {
            root_path: trimmedPath,
            name: name?.trim() || null,
            default_base_ref: baseRef?.trim() || null,
          });

    let registeredWs: Workspace | null = null;
    let registerError: string | null = null;
    if (!this.transport.extensions) {
      try {
        const wsRes = await this.transport.call(METHOD_WORKSPACE_REGISTER_LOCAL, {
          project_id: res.project.id,
          path: res.project.root_path,
          name: res.project.name,
          branch_or_change: res.project.default_base_ref,
          base_ref: res.project.default_base_ref,
        });
        registeredWs = wsRes.workspace;
      } catch (err) {
        registerError = err instanceof Error ? err.message : "unknown error";
      }
    }

    const firstWs =
      this.catalog.workspaces.find((w) =>
        registeredWs ? w.id === registeredWs.id : w.project_id === res.project.id,
      ) ?? null;

    this.batch(() => {
      if (firstWs) {
        this.activeWorkspaceId = firstWs.id;
        this.composingNewThread = false;
        this.syncSelectionAndSideEffects();
      }
      this.notify(
        registeredWs
          ? `Added project ${res.project.name} and registered local workspace`
          : registerError
            ? `Added project ${res.project.name}, but workspace registration failed: ${registerError}. Register it manually from the sidebar.`
            : `Added project ${res.project.name}`,
      );
    });
  };

  readonly removeWorkspace = async (
    workspaceId: WorkspaceId,
    removeMode: RemoveMode,
    childPolicy: WorkspaceChildPolicy,
  ): Promise<WorkspaceRemoveResult> => {
    const targetWs = this.catalog.workspaces.find((w) => w.id === workspaceId) ?? null;
    const lockKeys = [
      `ws:${workspaceId}`,
      ...(childPolicy === "remove_children"
        ? collectDescendantWorkspaces(workspaceId, this.catalog.workspaces).map((d) => `ws:${d.id}`)
        : []),
    ];
    const projectLockKey = targetWs ? `proj:${targetWs.project_id}` : null;
    if (
      (projectLockKey && this.inFlightRemovals.has(projectLockKey)) ||
      lockKeys.some((k) => this.inFlightRemovals.has(k))
    ) {
      throw new Error("Removal is already in progress for this workspace.");
    }
    for (const k of lockKeys) this.inFlightRemovals.add(k);

    try {
      const res = await this.transport.call(METHOD_WORKSPACE_REMOVE, {
        workspace_id: workspaceId,
        remove_mode: removeMode,
        child_policy: childPolicy,
      });

      const actionLabel =
        targetWs !== null &&
        targetWs.vcs_kind !== "git_worktree" &&
        res.removed_workspace_ids.length === 1
          ? `Unregistered workspace ${targetWs.name}`
          : res.removed_workspace_ids.length === 1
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
    }
  };

  readonly removeProject = async (
    projectId: ProjectId,
    removeMode: RemoveMode,
  ): Promise<ProjectRemoveResult> => {
    const targetProject = this.catalog.projects.find((p) => p.id === projectId) ?? null;
    const lockKeys = [
      `proj:${projectId}`,
      ...this.catalog.workspaces
        .filter((w) => w.project_id === projectId)
        .map((w) => `ws:${w.id}`),
    ];
    if (lockKeys.some((k) => this.inFlightRemovals.has(k))) {
      throw new Error("Removal is already in progress for this project.");
    }
    for (const k of lockKeys) this.inFlightRemovals.add(k);

    try {
      const res = await this.transport.call(METHOD_PROJECT_REMOVE, {
        project_id: projectId,
        remove_mode: removeMode,
      });
      this.notify(`Removed project ${targetProject?.name ?? projectId}`);
      return res;
    } finally {
      for (const k of lockKeys) this.inFlightRemovals.delete(k);
    }
  };

  readonly addProviderAccount = async (params: {
    driverKind: DriverKind;
    label: string;
    acpRegistryId?: string;
    isolation: HomeIsolation;
  }): Promise<ProviderInstance> => {
    const callTransport = this.transport;
    const res = await callTransport.call(METHOD_PROVIDER_ADD_INSTANCE, {
      driver_kind: params.driverKind,
      label: params.label.trim(),
      acp_registry_id: params.acpRegistryId?.trim() || null,
      isolation: params.isolation,
    });
    try {
      const probeSeq = ++this.healthProbeSeq;
      const healthRes = await callTransport.call(METHOD_PROVIDER_PROBE_HEALTH, {
        instance_id: res.instance.id,
        freshness: "force_refresh",
      });
      if (this.transport === callTransport) {
        this.applyHealthInstances(healthRes.instances, probeSeq);
      }
    } catch (err) {
      this.notify(
        err instanceof Error
          ? `Added ${res.instance.label}, but follow-up probe failed: ${err.message}`
          : `Added ${res.instance.label}, but follow-up probe failed`,
      );
      return res.instance;
    }
    this.notify(`Added account ${res.instance.label}`);
    return res.instance;
  };

  readonly probeModel = (
    instanceId: ProviderInstanceId,
    model: ModelInfo,
    opts?: { freshness?: ProbeFreshness },
  ): Promise<void> => {
    const freshness: ProbeFreshness = opts?.freshness ?? "cached_or_probe";
    const pending = this.modelProbes.get(model);
    if (pending && freshness !== "force_refresh") return pending;
    const callTransport = this.transport;
    const probe = (async () => {
      const { instances } = await callTransport.call(METHOD_PROVIDER_PROBE_HEALTH, {
        instance_id: instanceId,
        model_id: model.id,
        freshness,
      });
      const health = instances[0]?.health;
      if (health?.state === "unavailable") throw new Error(health.error.message);
      const selected = health?.models.find((entry) => entry.id === model.id);
      if (!selected) throw new Error("Provider did not return the selected model");
      if (this.transport !== callTransport) return;
      // Keep other models and the original default. A full refresh supersedes in-flight probes.
      const entry = this.providerHealthById[instanceId];
      if (entry?.health.state !== "healthy" || !entry.health.models.includes(model)) return;
      const models = entry.health.models.map((item) =>
        item === model
          ? {
              ...selected,
              is_default: item.is_default,
              // An empty list marks a completed probe for a model without effort controls.
              supported_reasoning_efforts: selected.supported_reasoning_efforts ?? [],
            }
          : item,
      );
      this.providerHealthById = {
        ...this.providerHealthById,
        [instanceId]: { ...entry, health: { ...entry.health, models } },
      };
      this.scheduleEmit();
    })().finally(() => {
      if (this.modelProbes.get(model) === probe) {
        this.modelProbes.delete(model);
      }
    });
    this.modelProbes.set(model, probe);
    return probe;
  };

  readonly setProviderSystemPrompt = async (
    instanceId: ProviderInstanceId,
    append: string,
  ): Promise<void> => {
    const updated = await this.transport.call(METHOD_PROVIDER_SET_SYSTEM_PROMPT, {
      instance_id: instanceId,
      system_prompt_append: append,
    });
    this.notify(
      updated.system_prompt_append ? "System instructions saved" : "System instructions cleared",
    );
  };

  readonly probeProviderHealth = async (instanceId?: ProviderInstanceId): Promise<void> => {
    const callTransport = this.transport;
    try {
      const probeSeq = ++this.healthProbeSeq;
      const healthRes = await callTransport.call(METHOD_PROVIDER_PROBE_HEALTH, {
        instance_id: instanceId ?? null,
        freshness: "force_refresh",
      });
      if (this.transport === callTransport) {
        this.applyHealthInstances(healthRes.instances, probeSeq);
      }
      this.notify("Provider health refreshed");
    } catch (err) {
      this.notify(err instanceof Error ? err.message : "Failed to probe provider health");
    }
  };

  readonly refreshQuotas = async (instanceId?: ProviderInstanceId): Promise<string | null> => {
    try {
      const res = await this.transport.call(METHOD_PROVIDER_REFRESH_QUOTA, {
        instance_id: instanceId,
      });
      const error = res.quotas.find((q) => q.refresh_error)?.refresh_error ?? null;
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
    this.selectThread(outcome.workspace.id, outcome.thread.id);
    this.notify(`Hand Off ready (mode reset to ${outcome.effectivePermissionMode})`);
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

    let resolveFirstCatalog!: () => void;
    let rejectFirstCatalog!: (reason: unknown) => void;
    let firstCatalogSettled = false;
    const firstCatalogPromise = new Promise<void>((resolve, reject) => {
      resolveFirstCatalog = () => {
        if (firstCatalogSettled) return;
        firstCatalogSettled = true;
        resolve();
      };
      rejectFirstCatalog = (reason) => {
        if (firstCatalogSettled) return;
        firstCatalogSettled = true;
        reject(reason);
      };
    });
    // Suppress unhandled rejection if teardown occurs before boot awaits `firstCatalogPromise`.
    firstCatalogPromise.catch(() => {});

    const unsubNotif = sessionTransport.onNotification((notif) => {
      if (this.sessionGen !== myGen) return;
      this.handleNotification(notif, sessionTransport, resolveFirstCatalog);
    });

    const unsubClose = sessionTransport.onClose?.((reason) => {
      if (this.sessionGen !== myGen) return;
      rejectFirstCatalog(new Error(reason));
      this.batch(() => {
        this.connectionState = "error";
        this.connectionError = reason;
        if (!sessionTransport.extensions) {
          this.environments = [synthesizeLocalEnvironment(this.hello, "disconnected")];
        }
        this.diffStore.syncDiffContext();
        this.scheduleEmit();
      });
    });

    this.teardownSession = () => {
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
            client_kind: "desktop",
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
          firstCatalogPromise,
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

        const bootProviders = this.catalog.providerInstances;
        if (bootProviders.length === 0) {
          if (Object.keys(this.providerHealthById).length > 0) {
            this.lastHealthUpdateSeqById = {};
            this.providerHealthById = {};
            this.scheduleEmit();
          }
        } else {
          const bootIds = new Set(bootProviders.map((inst) => inst.id));
          const probeSeq = ++this.healthProbeSeq;
          // Prune entries for removed providers immediately, then probe each account
          // independently so a slow or offline provider never stalls fast healthy accounts.
          this.applyHealthInstances([], probeSeq, { pruneToIds: bootIds });
          for (const inst of bootProviders) {
            void sessionTransport
              .call(METHOD_PROVIDER_PROBE_HEALTH, {
                instance_id: inst.id,
                freshness: "cached_or_probe",
              })
              .then((healthRes) => {
                if (this.sessionGen !== myGen || this.transport !== sessionTransport) return;
                this.applyHealthInstances(healthRes.instances, probeSeq);
              })
              .catch(() => {
                // Non-fatal background health probe failure; users can retry in Providers settings.
              });
          }
        }
      } catch (err) {
        this.helloPromiseByTransport.delete(sessionTransport);
        if (this.sessionGen === myGen) {
          const message =
            err instanceof Error ? err.message : "Failed to initialize Harn transport";
          this.batch(() => {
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
    onFirstCatalog: () => void,
  ): void {
    // Suppress emissions while `!this.booted` so boot/reconnect projection bursts
    // emit once atomically when `startSession` flips `this.booted = true`.
    const prevSuppressed = this.emitSuppressed;
    if (!this.booted) {
      this.emitSuppressed = true;
    }
    try {
      switch (notif.method) {
        case NOTIF_CATALOG_SNAPSHOT: {
          const prevCatalog = this.catalog;
          this.batch(() => {
            this.catalog = applyCatalogSnapshot(prevCatalog, notif.params);

            const survivingProjIds = new Set(this.catalog.projects.map((p) => p.id));
            const survivingWsIds = new Set(this.catalog.workspaces.map((w) => w.id));
            const survivingThrIds = new Set(this.catalog.threads.map((t) => t.id));
            const removedWsIds = prevCatalog.workspaces
              .filter((w) => !survivingWsIds.has(w.id))
              .map((w) => w.id);
            const removedProjIds = prevCatalog.projects
              .filter((p) => !survivingProjIds.has(p.id))
              .map((p) => p.id);
            const removedThrIds = new Set(
              prevCatalog.threads.filter((t) => !survivingThrIds.has(t.id)).map((t) => t.id),
            );
            for (const projId of removedProjIds) {
              this.cleanupRemovedSelection([], new Set(), null, projId);
            }
            if (removedWsIds.length > 0 || removedThrIds.size > 0) {
              this.cleanupRemovedSelection(removedWsIds, removedThrIds, null, null);
            }

            if (this.booted) {
              const survivingProvIds = new Set(this.catalog.providerInstances.map((i) => i.id));
              this.pruneProviderHealth(survivingProvIds);
              this.syncSelectionAndSideEffects();
              this.scheduleEmit();
            }
          });
          if (this.booted) {
            this.restoreUnverifiedPendingSends(sessionTransport);
          }
          onFirstCatalog();
          break;
        }

        case NOTIF_CATALOG_CHANGED: {
          const prevCatalog = this.catalog;
          this.batch(() => {
            this.catalog = applyCatalogChanged(prevCatalog, notif.params);

            if (notif.params.kind === "workspaces_removed") {
              const removedSet = new Set(notif.params.removed_workspace_ids);
              const removedThreadIds = new Set(
                prevCatalog.threads.filter((t) => removedSet.has(t.workspace_id)).map((t) => t.id),
              );
              const firstRemovedWs = prevCatalog.workspaces.find((w) => removedSet.has(w.id));
              this.cleanupRemovedSelection(
                notif.params.removed_workspace_ids,
                removedThreadIds,
                firstRemovedWs?.project_id ?? null,
                null,
              );
            } else if (notif.params.kind === "project_removed") {
              const removedSet = new Set(notif.params.removed_workspace_ids);
              for (const ws of prevCatalog.workspaces) {
                if (ws.project_id === notif.params.project_id) {
                  removedSet.add(ws.id);
                }
              }
              const removedThreadIds = new Set(
                prevCatalog.threads.filter((t) => removedSet.has(t.workspace_id)).map((t) => t.id),
              );
              this.cleanupRemovedSelection(
                [...removedSet],
                removedThreadIds,
                null,
                notif.params.project_id,
              );
            }

            if (this.booted) {
              this.syncSelectionAndSideEffects();
              this.scheduleEmit();
            }
          });
          break;
        }

        case NOTIF_EVENT_APPENDED:
          this.threadStream.ingestNotificationEvent(notif.params);
          break;

        case NOTIF_THREAD_MODEL_CHANGED:
          this.catalog = applyThreadModelChanged(this.catalog, notif.params);
          this.scheduleEmit();
          break;

        case NOTIF_THREAD_QUEUE_CHANGED: {
          const next = applyThreadQueueChanged(this.catalog, notif.params);
          if (next !== this.catalog) {
            this.catalog = next;
            this.scheduleEmit();
          }
          break;
        }

        case NOTIF_THREAD_STATUS_CHANGED: {
          const { thread_id, workspace_id, status } = notif.params;
          this.threadStream.flushPendingDeltas(thread_id);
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
          if (
            transitionedToReady &&
            this.booted &&
            this.connectionState === "connected" &&
            workspace_id === this.activeWorkspaceId
          ) {
            void this.diffStore.fetchDiffAndAnnotations(
              workspace_id,
              this.diffStore.getState().diffScope,
              sessionTransport,
              { silent: true },
            );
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

  private async executePendingSendOnThread(pending: PendingTurnSend): Promise<boolean> {
    const threadId = pending.threadId;
    if (!threadId) return false;
    const draftKey = threadDraftKey(threadId);
    const callTransport = this.transport;

    try {
      const res = await callTransport.call(METHOD_THREAD_SEND_MESSAGE, {
        thread_id: threadId,
        text: pending.fullText,
        context: promptContext(pending.text, pending.chips),
        ...(pending.reasoningEffort ? { reasoning_effort: pending.reasoningEffort } : {}),
      });

      this.threadStream.flushPendingDeltas(threadId);
      this.batch(() => {
        this.threadStream.recordVisualTurnIdentity(
          `turn:${res.turn_id}`,
          `seq:${res.event_seq}`,
          pending.localId,
        );

        const currentEvents = this.threadStream.getEvents(threadId);
        const alreadyInStream = currentEvents.some(
          (ev) =>
            ev.kind === "user_message" &&
            (ev.seq === res.event_seq || ev.turn_id === res.turn_id),
        );

        if (alreadyInStream || this.threadStream.isLocalSendPersisted(pending.localId)) {
          this.threadStream.markLocalSendPersisted(pending.localId);
          this.threadStream.clearPendingThreadSend(threadId);
        } else {
          const curPending = this.threadStream.getPendingThreadSend(threadId);
          if (curPending?.localId === pending.localId) {
            this.threadStream.setPendingThreadSend(threadId, {
              ...curPending,
              reconciledTurnId: res.turn_id,
              reconciledEventSeq: res.event_seq,
            });
          }
        }
      });
      return true;
    } catch (err) {
      this.threadStream.flushPendingDeltas(threadId);
      const hasPersistedLocally = () => {
        if (this.threadStream.isLocalSendPersisted(pending.localId)) return true;
        return this.threadStream
          .getEvents(threadId)
          .some(
            (ev) =>
              ev.kind === "user_message" &&
              ev.seq > pending.baselineSeq &&
              parseUserMessage(ev.payload).text === pending.fullText,
          );
      };

      // `harnd` may write an error response after persisting `user_message` before the client sees
      // the broadcast event. Query authoritative `thread.events` before deciding whether to restore.
      let persistedBeforeFailure = hasPersistedLocally();
      let verificationSucceeded = persistedBeforeFailure;
      if (!persistedBeforeFailure && this.transport === callTransport) {
        try {
          const verifyRes = await callTransport.call(METHOD_THREAD_EVENTS, {
            thread_id: threadId,
            after_seq: pending.baselineSeq > 0 ? pending.baselineSeq : null,
            limit: 50,
          });
          verificationSucceeded = true;
          if (this.transport === callTransport && verifyRes.events.length > 0) {
            this.threadStream.commitEventsMap(new Map([[threadId, verifyRes.events]]));
          }
          persistedBeforeFailure = hasPersistedLocally();
        } catch {
          verificationSucceeded = false;
        }
      }

      const errMessage =
        err instanceof HarnRpcError || err instanceof Error
          ? err.message
          : "Failed to send message";

      if (!verificationSucceeded && !persistedBeforeFailure) {
        this.batch(() => {
          if (this.threadStream.getPendingThreadSend(threadId)?.localId === pending.localId) {
            this.threadStream.setPendingThreadSend(threadId, {
              ...pending,
              unverifiedAfterDisconnect: true,
            });
          }
          this.notify(errMessage);
        });
        return false;
      }

      this.batch(() => {
        this.threadStream.clearPendingThreadSend(threadId, pending.localId);
        if (!persistedBeforeFailure) {
          this.threadStream.updateDraft(draftKey, (cur) => prependDraftContent(cur, pending));
        }
        this.notify(errMessage);
      });
      return false;
    } finally {
      this.threadStream.deleteInFlightSend(draftKey);
    }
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
      this.diffStore.onBeforeSelectThread(opts, prevThreadId, threadId);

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

  private cleanupRemovedSelection(
    removedWorkspaceIds: readonly WorkspaceId[],
    removedThreadIds: ReadonlySet<ThreadId>,
    preferredProjectId: ProjectId | null,
    removedProjectId: ProjectId | null,
  ): void {
    const removedSet = new Set(removedWorkspaceIds);
    if (removedSet.size === 0 && !removedProjectId && removedThreadIds.size === 0) return;

    // Clear any open modal whose target was deleted so it cannot stay mounted as an
    // invisible `null` dialog blocking global shortcuts, while keeping unrelated modals intact.
    const modal = this.activeModal;
    if (modal) {
      const shouldClose =
        (modal.kind === "remove_project" &&
          removedProjectId !== null &&
          modal.projectId === removedProjectId) ||
        (modal.kind === "remove_workspace" && removedSet.has(modal.workspaceId)) ||
        (modal.kind === "new_workspace" &&
          ((removedProjectId !== null && modal.projectId === removedProjectId) ||
            (modal.parentWorkspaceId !== undefined && removedSet.has(modal.parentWorkspaceId)))) ||
        (modal.kind === "hand_off" && removedThreadIds.has(modal.threadId));
      if (shouldClose) {
        this.activeModal = null;
      }
    }

    if (removedSet.size === 0 && removedThreadIds.size === 0) return;

    if (removedSet.size > 0) {
      const remainingWorkspaces = this.catalog.workspaces;
      const fallbackWorkspaceId =
        (preferredProjectId
          ? remainingWorkspaces.find((w) => w.project_id === preferredProjectId)?.id
          : undefined) ??
        remainingWorkspaces[0]?.id ??
        null;

      if (this.activeWorkspaceId && removedSet.has(this.activeWorkspaceId)) {
        this.activeWorkspaceId = fallbackWorkspaceId;
        this.composingNewThread = false;
      }

      if (this.prevJumpOrigin && removedSet.has(this.prevJumpOrigin.workspaceId)) {
        this.prevJumpOrigin = null;
      }
    }

    let activeThreadsChanged = false;
    const nextActiveByWs: Record<WorkspaceId, ThreadId> = {};
    for (const [wsId, threadId] of Object.entries(this.activeThreadByWs)) {
      if (removedSet.has(wsId) || removedThreadIds.has(threadId)) {
        activeThreadsChanged = true;
      } else {
        nextActiveByWs[wsId] = threadId;
      }
    }
    if (activeThreadsChanged) {
      this.activeThreadByWs = nextActiveByWs;
    }

    this.diffStore.pruneRemoved(removedSet, removedThreadIds);
    this.threadStream.pruneRemoved(removedSet, removedThreadIds);
  }

  private applyHealthInstances(
    instances: readonly ProviderInstanceHealth[],
    probeSeq: number,
    opts?: { pruneToIds?: ReadonlySet<ProviderInstanceId> },
  ): void {
    const seqById = this.lastHealthUpdateSeqById;
    const accepted: ProviderInstanceHealth[] = [];
    for (const h of instances) {
      if ((seqById[h.instance_id] ?? 0) > probeSeq) continue;
      seqById[h.instance_id] = probeSeq;
      accepted.push(h);
    }
    const next: Record<ProviderInstanceId, ProviderInstanceHealth> = {
      ...this.providerHealthById,
    };
    let changed = accepted.length > 0;
    if (opts?.pruneToIds) {
      for (const id of Object.keys(next)) {
        if (!opts.pruneToIds.has(id) && (seqById[id] ?? 0) <= probeSeq) {
          delete next[id];
          delete seqById[id];
          changed = true;
        }
      }
    }
    for (const h of accepted) {
      next[h.instance_id] = h;
    }
    if (changed) {
      this.providerHealthById = next;
      this.scheduleEmit();
    }
  }

  private pruneProviderHealth(survivingIds: ReadonlySet<ProviderInstanceId>): void {
    let changed = false;
    const next: Record<ProviderInstanceId, ProviderInstanceHealth> = {};
    for (const [id, health] of Object.entries(this.providerHealthById)) {
      if (survivingIds.has(id)) {
        next[id] = health;
      } else {
        delete this.lastHealthUpdateSeqById[id];
        changed = true;
      }
    }
    if (changed) {
      this.providerHealthById = next;
    }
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
    return this.catalog.threads.find((t) => t.workspace_id === this.activeWorkspaceId)?.id ?? null;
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
      sessionModels: this.catalog.sessionModels,
      providerHealthById: this.providerHealthById,
      threads: this.catalog.threads,
      activeWorkspaceId: this.activeWorkspaceId,
      activeThreadId,
      activeWorkspace,
      activeThread,
      composingNewThread: this.composingNewThread,
      prevJumpOrigin: this.prevJumpOrigin,
      diffReview: diff.diffReview,
      diffReviewOrigin: diff.diffReviewOrigin,
      pendingTurnJump: diff.pendingTurnJump,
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
      pendingScrollRestore: diff.pendingScrollRestore,
      activeModal: this.activeModal,
      quotaPopoverOpen: this.quotaPopoverOpen,
      toastMessage: this.toastMessage,
    };
  }
}
