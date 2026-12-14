import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react";
import {
  METHOD_ANNOTATION_CREATE,
  METHOD_ANNOTATION_DELETE,
  METHOD_ANNOTATION_LIST,
  METHOD_ANNOTATION_SEND_BATCH,
  METHOD_ANNOTATION_UPDATE,
  METHOD_FS_LIST_DIR,
  METHOD_PROJECT_ADD,
  METHOD_PROJECT_LIST,
  METHOD_PROJECT_REMOVE,
  METHOD_PROVIDER_ADD_INSTANCE,
  METHOD_PROVIDER_SET_SYSTEM_PROMPT,
  METHOD_PROVIDER_LIST_INSTANCES,
  METHOD_PROVIDER_PROBE_HEALTH,
  METHOD_PROVIDER_REFRESH_QUOTA,
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_STATUS,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  METHOD_THREAD_ANSWER_QUESTION,
  METHOD_THREAD_CANCEL_TURN,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_LIST,
  METHOD_THREAD_MARK_READ,
  METHOD_THREAD_QUEUE,
  METHOD_THREAD_RESOLVE_APPROVAL,
  METHOD_THREAD_SEND_MESSAGE,
  METHOD_WORKSPACE_CREATE,
  METHOD_WORKSPACE_DIFF,
  METHOD_WORKSPACE_LIST,
  METHOD_WORKSPACE_REGISTER_LOCAL,
  METHOD_WORKSPACE_REMOVE,
  NOTIF_EVENT_APPENDED,
  NOTIF_FOCUS_COUNTS_CHANGED,
  NOTIF_QUOTA_UPDATED,
  NOTIF_THREAD_MODEL_CHANGED,
  NOTIF_THREAD_QUEUE_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  PROTOCOL_VERSION,
  RPC_CODE_ANNOTATION_DETACHED,
  type AnnotationId,
  type AnnotationReconcileMode,
  type ApprovalDecision,
  type ApprovalId,
  type DiffAnnotation,
  type DiffDetail,
  type DiffScope,
  type DriverKind,
  type EnvironmentId,
  type EventSeq,
  type FocusCounts,
  type FsListDirParams,
  type HomeIsolation,
  type ModelInfo,
  type ProbeFreshness,
  type Project,
  type ProjectId,
  type ProviderInstance,
  type ProviderInstanceHealth,
  type ProviderInstanceId,
  type QueueAction,
  type RemoveMode,
  type SystemHelloResult,
  type SystemStatusResult,
  type Thread,
  type ThreadEvent,
  type ThreadId,
  type ThreadQueue,
  type TurnId,
  type Workspace,
  type WorkspaceChildPolicy,
  type WorkspaceCreateParams,
  type WorkspaceDiffResult,
  type WorkspaceId,
} from "@/generated/protocol";
import { collectDescendantWorkspaces } from "@/lib/workspaceTree";
import { truncateCodePoints } from "@/lib/format";
import { promptContext, serializeComposerPrompt } from "@/lib/promptAttachments";
import {
  createRpcTransport,
  HarnRpcError,
  type EnvironmentConnectionState,
  type EnvironmentInfo,
  type HandOffRequest,
  type RpcTransport,
  type SshConfigCandidate,
} from "@/rpc";
import { parseErrorEvent, parseUserMessage } from "@/rpc/eventPayloads";
import {
  getWorkspaceAggregateStatus,
  type ActiveModal,
  type ComposerChip,
  type ConnectionState,
  type CreateDiffAnnotationInput,
  type DiffReviewOrigin,
  type DiffReviewState,
  type InspectorTab,
  type JumpOrigin,
  type OpenDiffReviewRequest,
  type PendingScrollRestore,
  type PendingTurnJump,
  type PendingTurnSend,
  type RegisterLocalWorkspaceRequest,
  type SendAnnotationsBatchInput,
  type SettingsTab,
  type ShellLogLine,
  type SidePane,
  type ThemeMode,
  type ThreadDraftState,
  type UpdateDiffAnnotationInput,
  type WorkbenchContextValue,
} from "./types";
import { useSidePanes } from "./useSidePanes";

export {
  getWorkspaceAggregateStatus,
  type ActiveModal,
  type ComposerChip,
  type ConnectionState,
  type CreateDiffAnnotationInput,
  type DiffReviewOrigin,
  type DiffReviewState,
  type InspectorTab,
  type JumpOrigin,
  type OpenDiffReviewRequest,
  type PendingScrollRestore,
  type PendingTurnJump,
  type PendingTurnSend,
  type RegisterLocalWorkspaceRequest,
  type SendAnnotationsBatchInput,
  type SettingsTab,
  type ShellLogLine,
  type SidePane,
  type ThemeMode,
  type ThreadDraftState,
  type UpdateDiffAnnotationInput,
  type WorkbenchContextValue,
};

interface ThreadEventsStore {
  subscribe: (threadId: ThreadId, listener: () => void) => () => void;
  getSnapshot: (threadId: ThreadId) => readonly ThreadEvent[];
}

const EMPTY_THREAD_EVENTS: readonly ThreadEvent[] = [];

const WorkbenchContext = createContext<WorkbenchContextValue | null>(null);
const ThreadEventsContext = createContext<ThreadEventsStore | null>(null);

/** Page size for `thread.events` pagination (keeps each response well below `MAX_FRAME_BYTES`). */
const THREAD_EVENTS_PAGE_LIMIT = 200;

const EMPTY_DRAFT: ThreadDraftState = { text: "", chips: [] };

export function threadDraftKey(threadId: ThreadId): string {
  return `thread:${threadId}`;
}

export function newThreadDraftKey(workspaceId: WorkspaceId): string {
  return `new:${workspaceId}`;
}

function isStreamableDelta(ev: ThreadEvent): boolean {
  if (
    ev.kind !== "assistant_message" &&
    ev.kind !== "reasoning" &&
    ev.kind !== "tool_result"
  ) {
    return false;
  }
  const payload = ev.payload;
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
    return false;
  }
  return (payload as Record<string, unknown>).is_delta === true;
}

/** Prepends a failed send's draft back ahead of any follow-up text/chips typed in the meantime. */
function prependDraftContent(
  current: ThreadDraftState,
  restored: Pick<ThreadDraftState, "text" | "chips">,
): ThreadDraftState {
  const curHasText = current.text.trim().length > 0;
  const restoredHasText = restored.text.trim().length > 0;
  return {
    text: !curHasText
      ? restored.text
      : restoredHasText
        ? `${restored.text}\n\n${current.text}`
        : current.text,
    chips:
      restored.chips.length === 0
        ? current.chips
        : current.chips.length === 0
          ? restored.chips
          : [...restored.chips, ...current.chips],
  };
}

/**
 * Merges incoming thread events with an O(k) fast path for strictly-increasing tail appends,
 * falling back to Map deduplication + sort only for out-of-order or historical page overlaps.
 */
export function mergeEventsBatch(
  existing: readonly ThreadEvent[],
  incoming: readonly ThreadEvent[],
): ThreadEvent[] {
  if (incoming.length === 0) return existing as ThreadEvent[];

  let prevSeq = existing.length > 0 ? existing[existing.length - 1]!.seq : -1;
  let strictlyIncreasingTail = true;
  for (let i = 0; i < incoming.length; i += 1) {
    const seq = incoming[i]!.seq;
    if (seq <= prevSeq) {
      strictlyIncreasingTail = false;
      break;
    }
    prevSeq = seq;
  }

  if (strictlyIncreasingTail) {
    if (existing.length === 0) {
      return [...incoming];
    }
    const merged = existing.slice();
    for (let i = 0; i < incoming.length; i += 1) {
      merged.push(incoming[i]!);
    }
    return merged;
  }

  const bySeq = new Map<EventSeq, ThreadEvent>();
  for (const ev of existing) {
    bySeq.set(ev.seq, ev);
  }
  let changed = false;
  for (const ev of incoming) {
    if (!bySeq.has(ev.seq)) {
      bySeq.set(ev.seq, ev);
      changed = true;
    }
  }
  if (!changed) {
    return existing as ThreadEvent[];
  }
  return [...bySeq.values()].sort((a, b) => a.seq - b.seq);
}

function sortAnnotations(list: readonly DiffAnnotation[]): DiffAnnotation[] {
  return [...list].sort(
    (a, b) =>
      a.file_path.localeCompare(b.file_path) ||
      a.start_line - b.start_line ||
      a.created_at_ms - b.created_at_ms ||
      a.id.localeCompare(b.id),
  );
}

function getOrCreateTransportSet(
  map: WeakMap<RpcTransport, Set<ThreadId>>,
  transport: RpcTransport,
): Set<ThreadId> {
  let set = map.get(transport);
  if (!set) {
    set = new Set();
    map.set(transport, set);
  }
  return set;
}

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

export interface WorkbenchProviderProps {
  transport?: RpcTransport;
  children: ReactNode;
}

export function WorkbenchProvider({
  transport: injectedTransport,
  children,
}: WorkbenchProviderProps) {
  const [transport, setTransport] = useState<RpcTransport>(
    () => injectedTransport ?? createRpcTransport(),
  );
  const [reconnectSeq, setReconnectSeq] = useState(0);
  const activeTransportRef = useRef<RpcTransport>(transport);
  activeTransportRef.current = transport;
  const pendingCloseRef = useRef<{
    transport: RpcTransport;
    timer: ReturnType<typeof setTimeout>;
  } | null>(null);
  const helloPromiseByTransportRef = useRef(
    new WeakMap<RpcTransport, Promise<SystemHelloResult>>(),
  );
  const helloRef = useRef<SystemHelloResult | null>(null);
  const loadedThreadsByTransportRef = useRef(new WeakMap<RpcTransport, Set<ThreadId>>());
  const loadingThreadsByTransportRef = useRef(new WeakMap<RpcTransport, Set<ThreadId>>());
  const isOwnedTransport = !injectedTransport;

  useEffect(() => {
    if (injectedTransport && injectedTransport !== transport) {
      setTransport(injectedTransport);
    }
  }, [injectedTransport, transport]);

  const [booted, setBooted] = useState(false);
  const [connectionState, setConnectionState] = useState<ConnectionState>("connecting");
  const [connectionError, setConnectionError] = useState<string | null>(null);
  const [theme, setThemeState] = useState<ThemeMode>("dark");
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const panes = useSidePanes();

  const [hello, setHello] = useState<SystemHelloResult | null>(null);
  const [systemStatus, setSystemStatus] = useState<SystemStatusResult | null>(null);
  const [focusCounts, setFocusCounts] = useState<FocusCounts>({
    needs_decision: 0,
    ready: 0,
    error: 0,
  });

  const [environments, setEnvironments] = useState<EnvironmentInfo[]>([]);
  const [sshCandidates, setSshCandidates] = useState<SshConfigCandidate[]>([]);
  const [projects, setProjects] = useState<Project[]>([]);
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [providerInstances, setProviderInstances] = useState<ProviderInstance[]>([]);
  const [providerHealthById, setProviderHealthById] = useState<
    Record<ProviderInstanceId, ProviderInstanceHealth>
  >({});
  const healthProbeSeqRef = useRef(0);
  const lastHealthUpdateSeqByIdRef = useRef<Record<ProviderInstanceId, number>>({});
  const applyHealthInstances = useCallback(
    (
      instances: readonly ProviderInstanceHealth[],
      probeSeq: number,
      opts?: { pruneToIds?: ReadonlySet<ProviderInstanceId> },
    ) => {
      const seqById = lastHealthUpdateSeqByIdRef.current;
      const accepted: ProviderInstanceHealth[] = [];
      for (const h of instances) {
        if ((seqById[h.instance_id] ?? 0) > probeSeq) continue;
        seqById[h.instance_id] = probeSeq;
        accepted.push(h);
      }
      setProviderHealthById((prev) => {
        const next: Record<ProviderInstanceId, ProviderInstanceHealth> = { ...prev };
        if (opts?.pruneToIds) {
          for (const id of Object.keys(next)) {
            if (!opts.pruneToIds.has(id) && (seqById[id] ?? 0) <= probeSeq) {
              delete next[id];
              delete seqById[id];
            }
          }
        }
        for (const h of accepted) {
          next[h.instance_id] = h;
        }
        return next;
      });
    },
    [],
  );
  const [sessionModels, setSessionModels] = useState<Record<ThreadId, ModelInfo | null>>({});
  const [queues, setQueues] = useState<Record<ThreadId, ThreadQueue>>({});
  const applyQueue = useCallback((id: ThreadId, queue: ThreadQueue) => {
    setQueues((prev) => (prev[id]?.revision ?? -1) >= queue.revision ? prev : { ...prev, [id]: queue });
  }, []);
  const [threads, setThreads] = useState<Thread[]>([]);
  // Stored outside React state so 60fps streaming deltas notify only the active thread's
  // `useThreadEvents` subscriber without re-rendering Sidebar, Inspector, or Composer.
  const eventsByThreadIdRef = useRef<Record<ThreadId, ThreadEvent[]>>({});
  const threadEventListenersRef = useRef(new Map<ThreadId, Set<() => void>>());
  const notifyThreadEventListeners = useCallback((threadIds: Iterable<ThreadId>) => {
    const map = threadEventListenersRef.current;
    for (const threadId of threadIds) {
      const listeners = map.get(threadId);
      if (!listeners) continue;
      for (const listener of listeners) {
        listener();
      }
    }
  }, []);
  const threadEventsStore = useMemo<ThreadEventsStore>(
    () => ({
      subscribe: (threadId, listener) => {
        const map = threadEventListenersRef.current;
        let set = map.get(threadId);
        if (!set) {
          set = new Set();
          map.set(threadId, set);
        }
        set.add(listener);
        return () => {
          const cur = map.get(threadId);
          if (!cur) return;
          cur.delete(listener);
          if (cur.size === 0) {
            map.delete(threadId);
          }
        };
      },
      getSnapshot: (threadId) => eventsByThreadIdRef.current[threadId] ?? EMPTY_THREAD_EVENTS,
    }),
    [],
  );
  const [loadedThreadIds, setLoadedThreadIds] = useState<ReadonlySet<ThreadId>>(() => new Set());

  const [activeWorkspaceId, setActiveWorkspaceId] = useState<WorkspaceId | null>(null);
  const [activeThreadByWs, setActiveThreadByWs] = useState<Record<WorkspaceId, ThreadId>>({});
  const [composingNewThread, setComposingNewThread] = useState(false);
  const [prevJumpOrigin, setPrevJumpOrigin] = useState<JumpOrigin | null>(null);
  const [focusJumpNonce, setFocusJumpNonce] = useState(0);
  const [pendingScrollRestore, setPendingScrollRestore] = useState<PendingScrollRestore | null>(
    null,
  );
  const threadScrollTopsRef = useRef(new Map<ThreadId, number>());
  const markReadSentSeqRef = useRef(new Map<ThreadId, EventSeq>());
  const sessionGenRef = useRef(0);
  const coreEpochRef = useRef(0);
  const lastAppliedCoreEpochRef = useRef(0);
  const providerEpochRef = useRef(0);
  const lastAppliedProviderEpochRef = useRef(0);
  const pendingDeltaQueueRef = useRef(new Map<ThreadId, ThreadEvent[]>());
  const deltaFlushHandleRef = useRef<{ kind: "raf" | "timeout"; id: number } | null>(null);

  const [diffReview, setDiffReview] = useState<DiffReviewState | null>(null);
  const [diffReviewOrigin, setDiffReviewOrigin] = useState<DiffReviewOrigin | null>(null);
  const diffReviewOriginRef = useRef(diffReviewOrigin);
  diffReviewOriginRef.current = diffReviewOrigin;
  const [pendingTurnJump, setPendingTurnJump] = useState<PendingTurnJump | null>(null);
  const diffReviewNonceRef = useRef(0);
  const turnJumpNonceRef = useRef(0);
  const scrollRestoreNonceRef = useRef(0);
  const navScopeSwitchOnlyRef = useRef<DiffScope | null>(null);
  const navDiffOpenOnlyRef = useRef(false);
  const isDiffPaneVisible = panes.inspectorOpen && panes.inspectorTab === "diff";
  const isDiffPaneVisibleRef = useRef(isDiffPaneVisible);
  isDiffPaneVisibleRef.current = isDiffPaneVisible;
  const inFlightBatchSendByWsRef = useRef(new Set<WorkspaceId>());
  const [diffScope, setDiffScopeState] = useState<DiffScope>("working_tree");
  const [activeDiffResult, setActiveDiffResult] = useState<WorkspaceDiffResult | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffRefreshing, setDiffRefreshing] = useState(false);
  const [diffError, setDiffError] = useState<string | null>(null);
  const [activeAnnotations, setActiveAnnotations] = useState<DiffAnnotation[]>([]);
  const [annotationsError, setAnnotationsError] = useState<string | null>(null);

  const bootedRef = useRef(booted);
  bootedRef.current = booted;
  const connectionStateRef = useRef(connectionState);
  connectionStateRef.current = connectionState;
  const projectsRef = useRef(projects);
  projectsRef.current = projects;
  const workspacesRef = useRef(workspaces);
  workspacesRef.current = workspaces;
  const threadsRef = useRef(threads);
  threadsRef.current = threads;
  const providerInstancesRef = useRef(providerInstances);
  providerInstancesRef.current = providerInstances;
  const activeWorkspaceIdRef = useRef(activeWorkspaceId);
  activeWorkspaceIdRef.current = activeWorkspaceId;
  const composingNewThreadRef = useRef(composingNewThread);
  composingNewThreadRef.current = composingNewThread;
  const diffScopeRef = useRef(diffScope);
  diffScopeRef.current = diffScope;
  const inFlightRemovalsRef = useRef(new Set<string>());
  const diffFetchSeqRef = useRef(0);
  const annReqSeqRef = useRef(0);
  const latestAnnFetchSeqRef = useRef(0);
  const latestAnnMutCommitSeqRef = useRef(0);
  const annLoadedWsRef = useRef<WorkspaceId | null>(null);
  const annLiveReconciledWsRef = useRef<WorkspaceId | null>(null);
  const diffDetailRequestedRef = useRef<DiffDetail | null>(null);
  const lastDiffContextRef = useRef<{
    workspaceId: WorkspaceId | null;
    scope: DiffScope;
    wasDiffVisible: boolean;
  }>({
    workspaceId: null,
    scope: "working_tree",
    wasDiffVisible: false,
  });

  const [draftsByKey, setDraftsByKey] = useState<Record<string, ThreadDraftState>>({});
  const draftsByKeyRef = useRef(draftsByKey);
  draftsByKeyRef.current = draftsByKey;
  const [pendingSendsByThreadId, setPendingSendsByThreadId] = useState<
    Record<ThreadId, PendingTurnSend>
  >({});
  const pendingSendsByThreadIdRef = useRef(pendingSendsByThreadId);
  pendingSendsByThreadIdRef.current = pendingSendsByThreadId;
  const [pendingNewSendByWs, setPendingNewSendByWs] = useState<
    Record<WorkspaceId, PendingTurnSend>
  >({});
  const pendingNewSendByWsRef = useRef(pendingNewSendByWs);
  pendingNewSendByWsRef.current = pendingNewSendByWs;
  const [visualTurnKeys, setVisualTurnKeys] = useState<Record<string, string>>({});
  const persistedLocalSendIdsRef = useRef(new Set<string>());
  const localSendSeqRef = useRef(0);
  const inFlightSendKeysRef = useRef(new Set<string>());
  const maxKnownSeqRef = useRef<EventSeq>(0);
  const [activeModal, setActiveModal] = useState<ActiveModal>(null);
  const [quotaPopoverOpen, setQuotaPopoverOpen] = useState(false);
  const [toastMessage, setToastMessage] = useState<string | null>(null);
  const toastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const focusCycleIdxRef = useRef(0);

  const notify = useCallback((message: string) => {
    setToastMessage(message);
    if (toastTimerRef.current) clearTimeout(toastTimerRef.current);
    toastTimerRef.current = setTimeout(() => setToastMessage(null), 2600);
  }, []);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current) clearTimeout(toastTimerRef.current);
    };
  }, []);

  const setTheme = useCallback((next: ThemeMode) => {
    setThemeState(next);
    document.documentElement.setAttribute("data-theme", next);
  }, []);

  const toggleTheme = useCallback(() => {
    setThemeState((prev) => {
      const next = prev === "dark" ? "light" : "dark";
      document.documentElement.setAttribute("data-theme", next);
      return next;
    });
  }, []);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
  }, [theme]);

  const activeThreadId = useMemo(() => {
    if (!activeWorkspaceId) return null;
    const picked = activeThreadByWs[activeWorkspaceId];
    if (picked && threads.some((t) => t.id === picked && t.workspace_id === activeWorkspaceId)) {
      return picked;
    }
    return threads.find((t) => t.workspace_id === activeWorkspaceId)?.id ?? null;
  }, [activeWorkspaceId, activeThreadByWs, threads]);

  const activeWorkspace = useMemo(
    () => workspaces.find((w) => w.id === activeWorkspaceId) ?? null,
    [workspaces, activeWorkspaceId],
  );

  const prevWsForReviewRef = useRef<WorkspaceId | null>(null);
  useEffect(() => {
    const wsChanged = prevWsForReviewRef.current !== activeWorkspaceId;
    prevWsForReviewRef.current = activeWorkspaceId;
    setDiffReview(null);
    if (wsChanged) {
      setDiffReviewOrigin(null);
      setPendingTurnJump(null);
    }
  }, [activeWorkspaceId, activeThreadId]);

  const activeThreadIdRef = useRef(activeThreadId);
  activeThreadIdRef.current = activeThreadId;

  const activeThread = useMemo(
    () => threads.find((t) => t.id === activeThreadId) ?? null,
    [threads, activeThreadId],
  );

  const isEffectiveComposingNew =
    composingNewThread || (Boolean(activeWorkspaceId) && !activeThread);

  const activeDraftKey = useMemo(() => {
    if (!activeWorkspaceId) return null;
    if (isEffectiveComposingNew) {
      return newThreadDraftKey(activeWorkspaceId);
    }
    return activeThread ? threadDraftKey(activeThread.id) : newThreadDraftKey(activeWorkspaceId);
  }, [activeWorkspaceId, isEffectiveComposingNew, activeThread]);

  const activeDraftKeyRef = useRef(activeDraftKey);
  activeDraftKeyRef.current = activeDraftKey;

  const activeDraft = activeDraftKey ? (draftsByKey[activeDraftKey] ?? EMPTY_DRAFT) : EMPTY_DRAFT;
  const composerDraft = activeDraft.text;
  const composerChips = activeDraft.chips;

  const pendingSend = useMemo(() => {
    if (!activeWorkspaceId) return null;
    if (isEffectiveComposingNew) {
      return pendingNewSendByWs[activeWorkspaceId] ?? null;
    }
    return activeThread ? (pendingSendsByThreadId[activeThread.id] ?? null) : null;
  }, [
    activeWorkspaceId,
    isEffectiveComposingNew,
    activeThread,
    pendingNewSendByWs,
    pendingSendsByThreadId,
  ]);

  const cancelScheduledDeltaFlush = useCallback(() => {
    const handle = deltaFlushHandleRef.current;
    if (!handle) return;
    deltaFlushHandleRef.current = null;
    if (handle.kind === "raf" && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(handle.id);
    } else {
      clearTimeout(handle.id);
    }
  }, []);

  const setPendingThreadSend = useCallback((threadId: ThreadId, entry: PendingTurnSend) => {
    const next = { ...pendingSendsByThreadIdRef.current, [threadId]: entry };
    pendingSendsByThreadIdRef.current = next;
    setPendingSendsByThreadId(next);
  }, []);

  const clearPendingThreadSend = useCallback((threadId: ThreadId, expectedLocalId?: string) => {
    const cur = pendingSendsByThreadIdRef.current[threadId];
    if (!cur || (expectedLocalId !== undefined && cur.localId !== expectedLocalId)) return;
    const next = { ...pendingSendsByThreadIdRef.current };
    delete next[threadId];
    pendingSendsByThreadIdRef.current = next;
    setPendingSendsByThreadId(next);
  }, []);

  const setPendingNewSend = useCallback((workspaceId: WorkspaceId, entry: PendingTurnSend) => {
    const next = { ...pendingNewSendByWsRef.current, [workspaceId]: entry };
    pendingNewSendByWsRef.current = next;
    setPendingNewSendByWs(next);
  }, []);

  const clearPendingNewSend = useCallback((workspaceId: WorkspaceId, expectedLocalId?: string) => {
    const cur = pendingNewSendByWsRef.current[workspaceId];
    if (!cur || (expectedLocalId !== undefined && cur.localId !== expectedLocalId)) return;
    const next = { ...pendingNewSendByWsRef.current };
    delete next[workspaceId];
    pendingNewSendByWsRef.current = next;
    setPendingNewSendByWs(next);
  }, []);

  const recordVisualTurnIdentity = useCallback(
    (turnKey: string, seqKey: string, localId: string) => {
      setVisualTurnKeys((prev) => ({ ...prev, [turnKey]: localId, [seqKey]: localId }));
    },
    [],
  );

  const markThreadLoaded = useCallback((threadId: ThreadId, targetTransport: RpcTransport) => {
    getOrCreateTransportSet(loadedThreadsByTransportRef.current, targetTransport).add(threadId);
    setLoadedThreadIds((prev) => {
      if (prev.has(threadId)) return prev;
      const next = new Set(prev);
      next.add(threadId);
      return next;
    });
  }, []);

  const reconcileIncomingUserMessage = useCallback(
    (ev: ThreadEvent) => {
      const pending = pendingSendsByThreadIdRef.current[ev.thread_id];
      if (!pending || ev.seq <= pending.baselineSeq) return;
      const hasCanonicalId =
        pending.reconciledEventSeq != null || pending.reconciledTurnId != null;
      const matchesById =
        (pending.reconciledEventSeq != null && ev.seq === pending.reconciledEventSeq) ||
        (pending.reconciledTurnId != null && ev.turn_id === pending.reconciledTurnId);
      const matches = hasCanonicalId
        ? matchesById
        : parseUserMessage(ev.payload).text === pending.fullText;
      if (!matches) return;

      persistedLocalSendIdsRef.current.add(pending.localId);
      const turnKey = ev.turn_id ? `turn:${ev.turn_id}` : `seq:${ev.seq}`;
      recordVisualTurnIdentity(turnKey, `seq:${ev.seq}`, pending.localId);
      clearPendingThreadSend(ev.thread_id);
    },
    [recordVisualTurnIdentity, clearPendingThreadSend],
  );

  const commitEventsMap = useCallback(
    (updates: Map<ThreadId, ThreadEvent[]>) => {
      if (updates.size === 0) return;
      const prev = eventsByThreadIdRef.current;
      let next: Record<ThreadId, ThreadEvent[]> | null = null;
      const changedThreadIds: ThreadId[] = [];
      const incomingUserMessages: ThreadEvent[] = [];

      for (const [threadId, incoming] of updates.entries()) {
        for (const ev of incoming) {
          if (ev.seq > maxKnownSeqRef.current) {
            maxKnownSeqRef.current = ev.seq;
          }
          if (ev.kind === "user_message") {
            incomingUserMessages.push(ev);
          }
        }
        const existing = prev[threadId] ?? [];
        const merged = mergeEventsBatch(existing, incoming);
        if (merged !== existing) {
          if (!next) next = { ...prev };
          next[threadId] = merged;
          changedThreadIds.push(threadId);
        }
      }
      if (next) {
        eventsByThreadIdRef.current = next;
        notifyThreadEventListeners(changedThreadIds);
      }
      for (const ev of incomingUserMessages) {
        reconcileIncomingUserMessage(ev);
      }
    },
    [reconcileIncomingUserMessage, notifyThreadEventListeners],
  );

  const flushPendingDeltas = useCallback(
    (onlyThreadId?: ThreadId) => {
      const queue = pendingDeltaQueueRef.current;
      if (queue.size === 0) return;

      if (onlyThreadId) {
        const list = queue.get(onlyThreadId);
        if (!list || list.length === 0) return;
        queue.delete(onlyThreadId);
        if (queue.size === 0) {
          cancelScheduledDeltaFlush();
        }
        commitEventsMap(new Map([[onlyThreadId, list]]));
        return;
      }

      cancelScheduledDeltaFlush();
      const snapshot = new Map(queue);
      queue.clear();
      commitEventsMap(snapshot);
    },
    [cancelScheduledDeltaFlush, commitEventsMap],
  );

  const scheduleDeltaFlush = useCallback(() => {
    if (deltaFlushHandleRef.current) return;
    if (typeof requestAnimationFrame === "function") {
      const id = requestAnimationFrame(() => {
        deltaFlushHandleRef.current = null;
        flushPendingDeltas();
      });
      deltaFlushHandleRef.current = { kind: "raf", id };
    } else {
      const id = window.setTimeout(() => {
        deltaFlushHandleRef.current = null;
        flushPendingDeltas();
      }, 16);
      deltaFlushHandleRef.current = { kind: "timeout", id };
    }
  }, [flushPendingDeltas]);

  const updateDraftEntry = useCallback(
    (key: string, updater: (prev: ThreadDraftState) => ThreadDraftState) => {
      const prevMap = draftsByKeyRef.current;
      const prevEntry = prevMap[key] ?? EMPTY_DRAFT;
      const nextEntry = updater(prevEntry);
      if (nextEntry === prevEntry) return;
      const nextMap = { ...prevMap, [key]: nextEntry };
      draftsByKeyRef.current = nextMap;
      setDraftsByKey(nextMap);
    },
    [],
  );

  // Restore an unverified disconnected send only once full authoritative replay has completed
  // AND the thread is no longer mid-launch (`running` without a post-baseline terminal event).
  const restoreUnverifiedPendingSendIfAbsent = useCallback(
    (threadId: ThreadId, activeTransport: RpcTransport) => {
      const unverified = pendingSendsByThreadIdRef.current[threadId];
      if (!unverified?.unverifiedAfterDisconnect) return;
      const loadedSet = loadedThreadsByTransportRef.current.get(activeTransport);
      if (!loadedSet?.has(threadId)) return;

      const thread = threadsRef.current.find((t) => t.id === threadId);
      const isStillLaunching =
        thread?.status.state === "running" &&
        !(eventsByThreadIdRef.current[threadId] ?? []).some(
          (ev) =>
            ev.seq > unverified.baselineSeq &&
            (ev.kind === "turn_cancelled" ||
              ev.kind === "turn_completed" ||
              (ev.kind === "error" && !parseErrorEvent(ev.payload).transient)),
        );
      if (isStillLaunching) return;

      clearPendingThreadSend(threadId);
      updateDraftEntry(threadDraftKey(threadId), (cur) => prependDraftContent(cur, unverified));
    },
    [clearPendingThreadSend, updateDraftEntry],
  );

  const refreshProviderInstances = useCallback(async () => {
    const startSessionGen = sessionGenRef.current;
    const maxAttempts = 4;
    for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
      const startEpoch = attempt === 0 ? ++providerEpochRef.current : providerEpochRef.current;
      let provRes: { instances: ProviderInstance[] };
      try {
        provRes = await transport.call(METHOD_PROVIDER_LIST_INSTANCES, {});
      } catch (err) {
        if (attempt === 0) throw err;
        return providerInstancesRef.current;
      }
      if (
        activeTransportRef.current !== transport ||
        sessionGenRef.current !== startSessionGen
      ) {
        return providerInstancesRef.current;
      }
      if (providerEpochRef.current === startEpoch) {
        lastAppliedProviderEpochRef.current = startEpoch;
        providerInstancesRef.current = provRes.instances;
        setProviderInstances(provRes.instances);
        return provRes.instances;
      }
      if (lastAppliedProviderEpochRef.current === providerEpochRef.current) {
        return providerInstancesRef.current;
      }
    }
    return providerInstancesRef.current;
  }, [transport]);

  const refreshCore = useCallback(
    async (helloOverride?: SystemHelloResult | null) => {
      const startSessionGen = sessionGenRef.current;
      const maxAttempts = 4;
      for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
        const startEpoch = attempt === 0 ? ++coreEpochRef.current : coreEpochRef.current;
        let projRes: { projects: Project[] };
        let wsRes: { workspaces: Workspace[] };
        let thrRes: { threads: Thread[] };
        try {
          [projRes, wsRes, thrRes] = await Promise.all([
            transport.call(METHOD_PROJECT_LIST, {}),
            transport.call(METHOD_WORKSPACE_LIST, {}),
            transport.call(METHOD_THREAD_LIST, {}),
          ]);
        } catch (err) {
          if (attempt === 0) throw err;
          return {
            projects: projectsRef.current,
            workspaces: workspacesRef.current,
            threads: threadsRef.current,
          };
        }
        if (
          activeTransportRef.current !== transport ||
          sessionGenRef.current !== startSessionGen
        ) {
          return {
            projects: projectsRef.current,
            workspaces: workspacesRef.current,
            threads: threadsRef.current,
          };
        }
        if (coreEpochRef.current === startEpoch) {
          lastAppliedCoreEpochRef.current = startEpoch;
          projectsRef.current = projRes.projects;
          workspacesRef.current = wsRes.workspaces;
          threadsRef.current = thrRes.threads;
          setProjects(projRes.projects);
          setWorkspaces(wsRes.workspaces);
          setThreads(thrRes.threads);
          for (const tid of Object.keys(pendingSendsByThreadIdRef.current)) {
            restoreUnverifiedPendingSendIfAbsent(tid, transport);
          }
          if (transport.extensions) {
            const [envs, cands] = await Promise.all([
              transport.extensions.listEnvironments(),
              transport.extensions.listSshCandidates(),
            ]);
            if (
              activeTransportRef.current === transport &&
              sessionGenRef.current === startSessionGen &&
              coreEpochRef.current === startEpoch
            ) {
              setEnvironments(envs);
              setSshCandidates(cands);
            }
          } else {
            setEnvironments([
              synthesizeLocalEnvironment(helloOverride ?? helloRef.current, "online"),
            ]);
            setSshCandidates([]);
          }
          return {
            projects: projRes.projects,
            workspaces: wsRes.workspaces,
            threads: thrRes.threads,
          };
        }
        if (lastAppliedCoreEpochRef.current === coreEpochRef.current) {
          return {
            projects: projectsRef.current,
            workspaces: workspacesRef.current,
            threads: threadsRef.current,
          };
        }
      }
      return {
        projects: projectsRef.current,
        workspaces: workspacesRef.current,
        threads: threadsRef.current,
      };
    },
    [transport, restoreUnverifiedPendingSendIfAbsent],
  );

  const refreshCoreLists = useCallback(
    async (helloOverride?: SystemHelloResult | null) => {
      const [core, providerInstances] = await Promise.all([
        refreshCore(helloOverride),
        refreshProviderInstances(),
      ]);
      return {
        ...core,
        providerInstances,
      };
    },
    [refreshCore, refreshProviderInstances],
  );

  const refreshAnnotationsSilent = useCallback(
    async (
      targetWsId: WorkspaceId,
      fetchTransport: RpcTransport,
      reconcile: AnnotationReconcileMode = "live",
    ) => {
      const annSeq = ++annReqSeqRef.current;
      latestAnnFetchSeqRef.current = annSeq;
      if (reconcile === "live") {
        annLiveReconciledWsRef.current = targetWsId;
      }
      try {
        const listRes = await fetchTransport.call(METHOD_ANNOTATION_LIST, {
          workspace_id: targetWsId,
          reconcile,
        });
        if (
          activeTransportRef.current !== fetchTransport ||
          activeWorkspaceIdRef.current !== targetWsId ||
          annSeq !== latestAnnFetchSeqRef.current ||
          annSeq < latestAnnMutCommitSeqRef.current
        ) {
          return;
        }
        annLoadedWsRef.current = targetWsId;
        setActiveAnnotations(listRes.annotations);
        setAnnotationsError(null);
      } catch {
        if (reconcile === "live" && annLiveReconciledWsRef.current === targetWsId) {
          annLiveReconciledWsRef.current = null;
        }
        // Silent follow-up refresh never masks a committed mutation.
      }
    },
    [],
  );

  const applyCommittedAnnotationMutation = useCallback(
    (
      targetWsId: WorkspaceId,
      callTransport: RpcTransport,
      patchFn: (prev: readonly DiffAnnotation[]) => DiffAnnotation[],
    ) => {
      if (
        activeTransportRef.current !== callTransport ||
        activeWorkspaceIdRef.current !== targetWsId
      ) {
        return;
      }
      // Advance the commit watermark at commit time so any concurrently started read (including
      // lock-free `reconcile: "skip"` fetches that observed pre-commit rows) is discarded rather
      // than overwriting this committed mutation.
      const commitSeq = ++annReqSeqRef.current;
      latestAnnMutCommitSeqRef.current = commitSeq;
      if (annLoadedWsRef.current === targetWsId) {
        setActiveAnnotations((prev) => patchFn(prev));
        setAnnotationsError(null);
      } else {
        void refreshAnnotationsSilent(
          targetWsId,
          callTransport,
          isDiffPaneVisibleRef.current ? "live" : "skip",
        );
      }
    },
    [refreshAnnotationsSilent],
  );

  const fetchDiffAndAnnotations = useCallback(
    async (
      targetWsId: WorkspaceId,
      targetScope: DiffScope,
      fetchTransport: RpcTransport,
      opts?: {
        silent?: boolean;
        clearDiff?: boolean;
        clearAnnotations?: boolean;
        detail?: DiffDetail;
        reconcile?: AnnotationReconcileMode;
      },
    ) => {
      const targetDetail: DiffDetail =
        opts?.detail ?? (isDiffPaneVisibleRef.current ? "full" : "summary");
      const targetReconcile: AnnotationReconcileMode =
        opts?.reconcile ?? (isDiffPaneVisibleRef.current ? "live" : "skip");
      const diffSeq = ++diffFetchSeqRef.current;
      const annSeq = ++annReqSeqRef.current;
      latestAnnFetchSeqRef.current = annSeq;
      diffDetailRequestedRef.current = targetDetail;
      if (targetReconcile === "live") {
        annLiveReconciledWsRef.current = targetWsId;
      } else {
        annLiveReconciledWsRef.current = null;
      }
      if (opts?.clearDiff) {
        setActiveDiffResult(null);
        setDiffError(null);
      }
      if (opts?.clearAnnotations) {
        annLoadedWsRef.current = null;
        latestAnnMutCommitSeqRef.current = 0;
        setActiveAnnotations([]);
        setAnnotationsError(null);
      }
      if (!opts?.silent) {
        setDiffLoading(true);
      }
      setDiffRefreshing(true);

      const [diffRes, annRes] = await Promise.allSettled([
        fetchTransport.call(METHOD_WORKSPACE_DIFF, {
          workspace_id: targetWsId,
          scope: targetScope,
          detail: targetDetail,
        }),
        fetchTransport.call(METHOD_ANNOTATION_LIST, {
          workspace_id: targetWsId,
          reconcile: targetReconcile,
        }),
      ]);

      if (
        activeTransportRef.current !== fetchTransport ||
        activeWorkspaceIdRef.current !== targetWsId
      ) {
        return;
      }

      if (diffSeq === diffFetchSeqRef.current && diffScopeRef.current === targetScope) {
        if (diffRes.status === "fulfilled") {
          setActiveDiffResult(diffRes.value);
          setDiffError(null);
        } else {
          diffDetailRequestedRef.current = null;
          setActiveDiffResult(null);
          setDiffError(
            diffRes.reason instanceof Error
              ? diffRes.reason.message
              : "Failed to load workspace diff",
          );
        }
        setDiffLoading(false);
        setDiffRefreshing(false);
      }

      if (annSeq === latestAnnFetchSeqRef.current) {
        if (annSeq < latestAnnMutCommitSeqRef.current) {
          if (annLoadedWsRef.current !== targetWsId || targetReconcile === "live") {
            void refreshAnnotationsSilent(
              targetWsId,
              fetchTransport,
              isDiffPaneVisibleRef.current ? "live" : targetReconcile,
            );
          }
          return;
        }
        if (annRes.status === "fulfilled") {
          annLoadedWsRef.current = targetWsId;
          setActiveAnnotations(annRes.value.annotations);
          setAnnotationsError(null);
        } else {
          if (targetReconcile === "live" && annLiveReconciledWsRef.current === targetWsId) {
            annLiveReconciledWsRef.current = null;
          }
          setAnnotationsError(
            annRes.reason instanceof Error
              ? annRes.reason.message
              : "Failed to load diff annotations",
          );
        }
      }
    },
    [refreshAnnotationsSilent],
  );

  // Read-only `workspace.diff` refresh for precision navigation: never calls `annotation.list`
  // so navigating never triggers daemon reconciliation or mutates open annotations.
  const fetchDiffOnlySilent = useCallback(
    async (targetWsId: WorkspaceId, targetScope: DiffScope, fetchTransport: RpcTransport) => {
      const diffSeq = ++diffFetchSeqRef.current;
      diffDetailRequestedRef.current = "full";
      setDiffRefreshing(true);
      try {
        const diffRes = await fetchTransport.call(METHOD_WORKSPACE_DIFF, {
          workspace_id: targetWsId,
          scope: targetScope,
          detail: "full",
        });
        if (
          activeTransportRef.current !== fetchTransport ||
          activeWorkspaceIdRef.current !== targetWsId
        ) {
          return;
        }
        if (diffSeq === diffFetchSeqRef.current && diffScopeRef.current === targetScope) {
          setActiveDiffResult(diffRes);
          setDiffError(null);
          setDiffLoading(false);
          setDiffRefreshing(false);
        }
      } catch (err) {
        if (
          activeTransportRef.current !== fetchTransport ||
          activeWorkspaceIdRef.current !== targetWsId
        ) {
          return;
        }
        if (diffSeq === diffFetchSeqRef.current && diffScopeRef.current === targetScope) {
          diffDetailRequestedRef.current = null;
          setActiveDiffResult(null);
          setDiffError(
            err instanceof Error ? err.message : "Failed to load workspace diff",
          );
          setDiffLoading(false);
          setDiffRefreshing(false);
        }
      }
    },
    [],
  );

  const retryConnection = useCallback(() => {
    setBooted(false);
    setConnectionState("connecting");
    setConnectionError(null);
    lastHealthUpdateSeqByIdRef.current = {};
    setProviderHealthById({});
    if (pendingCloseRef.current) {
      clearTimeout(pendingCloseRef.current.timer);
      pendingCloseRef.current = null;
    }
    if (isOwnedTransport) {
      transport.close();
      setTransport(createRpcTransport());
    } else {
      helloPromiseByTransportRef.current.delete(transport);
      loadedThreadsByTransportRef.current.delete(transport);
      loadingThreadsByTransportRef.current.delete(transport);
      setReconnectSeq((n) => n + 1);
    }
  }, [isOwnedTransport, transport]);

  useEffect(() => {
    let cancelled = false;
    // Cancel any StrictMode-deferred close targeting this still-mounted transport.
    if (pendingCloseRef.current && pendingCloseRef.current.transport === transport) {
      clearTimeout(pendingCloseRef.current.timer);
      pendingCloseRef.current = null;
    }
    setConnectionState("connecting");
    setConnectionError(null);

    const unsub = transport.onNotification((notif) => {
      if (cancelled) return;
      if (notif.method === NOTIF_EVENT_APPENDED) {
        const ev: ThreadEvent = {
          seq: notif.params.seq,
          thread_id: notif.params.thread_id,
          turn_id: notif.params.turn_id,
          kind: notif.params.kind,
          payload: notif.params.payload,
          created_at_ms: notif.params.created_at_ms,
        };
        if (isStreamableDelta(ev)) {
          const queue = pendingDeltaQueueRef.current;
          const bucket = queue.get(ev.thread_id);
          if (bucket) {
            bucket.push(ev);
          } else {
            queue.set(ev.thread_id, [ev]);
          }
          scheduleDeltaFlush();
        } else {
          // Non-delta, decision, and terminal events flush queued deltas for this thread atomically.
          const queued = pendingDeltaQueueRef.current.get(ev.thread_id);
          if (queued) {
            pendingDeltaQueueRef.current.delete(ev.thread_id);
            if (pendingDeltaQueueRef.current.size === 0) {
              cancelScheduledDeltaFlush();
            }
          }
          const batch = queued ? [...queued, ev] : [ev];
          commitEventsMap(new Map([[ev.thread_id, batch]]));
        }
      } else if (notif.method === NOTIF_THREAD_MODEL_CHANGED) {
        const { thread_id, model } = notif.params;
        setSessionModels((prev) => ({ ...prev, [thread_id]: model }));
      } else if (notif.method === NOTIF_THREAD_QUEUE_CHANGED) {
        applyQueue(notif.params.thread_id, notif.params.queue);
      } else if (notif.method === NOTIF_THREAD_STATUS_CHANGED) {
        const { thread_id, workspace_id, status } = notif.params;
        flushPendingDeltas(thread_id);
        const prevThread = threadsRef.current.find((t) => t.id === thread_id);
        const transitionedToReady =
          status.state === "ready" &&
          prevThread !== undefined &&
          prevThread.status.state !== "ready";
        if (status.state !== "ready") {
          markReadSentSeqRef.current.delete(thread_id);
        }
        coreEpochRef.current += 1;
        threadsRef.current = threadsRef.current.map((t) =>
          t.id === thread_id ? { ...t, status } : t,
        );
        setThreads((prev) => prev.map((t) => (t.id === thread_id ? { ...t, status } : t)));
        if (status.state !== "running" && activeTransportRef.current === transport) {
          restoreUnverifiedPendingSendIfAbsent(thread_id, transport);
        }
        if (
          transitionedToReady &&
          bootedRef.current &&
          connectionStateRef.current === "connected" &&
          workspace_id === activeWorkspaceIdRef.current
        ) {
          void fetchDiffAndAnnotations(workspace_id, diffScopeRef.current, transport, {
            silent: true,
          });
        }
      } else if (notif.method === NOTIF_FOCUS_COUNTS_CHANGED) {
        setFocusCounts({
          needs_decision: notif.params.needs_decision,
          ready: notif.params.ready,
          error: notif.params.error,
        });
      } else if (notif.method === NOTIF_QUOTA_UPDATED) {
        const { provider_instance_id, quota_snapshot, updated_at_ms } = notif.params;
        const currentInst = providerInstancesRef.current.find((i) => i.id === provider_instance_id);
        if (!currentInst || updated_at_ms >= (currentInst.quota_updated_at_ms ?? 0)) {
          providerEpochRef.current += 1;
        }
        providerInstancesRef.current = providerInstancesRef.current.map((inst) =>
          inst.id === provider_instance_id && updated_at_ms >= (inst.quota_updated_at_ms ?? 0)
            ? { ...inst, quota_snapshot, quota_updated_at_ms: updated_at_ms }
            : inst,
        );
        setProviderInstances((prev) =>
          prev.map((inst) =>
            inst.id === provider_instance_id && updated_at_ms >= (inst.quota_updated_at_ms ?? 0)
              ? { ...inst, quota_snapshot, quota_updated_at_ms: updated_at_ms }
              : inst,
          ),
        );
      }
    });

    const unsubClose = transport.onClose?.((reason) => {
      if (cancelled) return;
      setConnectionState("error");
      setConnectionError(reason);
      if (!transport.extensions) {
        setEnvironments([synthesizeLocalEnvironment(helloRef.current, "disconnected")]);
      }
    });

    void (async () => {
      try {
        let helloPromise = helloPromiseByTransportRef.current.get(transport);
        if (!helloPromise) {
          helloPromise = transport.call(METHOD_SYSTEM_HELLO, {
            protocol_version: PROTOCOL_VERSION,
            client_kind: "desktop",
          });
          helloPromiseByTransportRef.current.set(transport, helloPromise);
        }
        const helloRes = await helloPromise;
        if (cancelled) return;
        helloRef.current = helloRes;
        maxKnownSeqRef.current = Math.max(maxKnownSeqRef.current, helloRes.latest_event_seq);
        setHello(helloRes);

        const [statusRes, core] = await Promise.all([
          transport.call(METHOD_SYSTEM_STATUS, {}),
          refreshCoreLists(helloRes),
        ]);
        if (cancelled) return;
        setSystemStatus(statusRes);
        setFocusCounts(statusRes.focus_counts);
        setSessionModels({});

        const decisionThread = core.threads.find((t) => t.status.state === "needs_decision");
        const initialWs = decisionThread?.workspace_id ?? core.workspaces[0]?.id ?? null;
        if (initialWs) {
          setActiveWorkspaceId(initialWs);
          if (decisionThread) {
            setActiveThreadByWs((prev) => ({ ...prev, [initialWs]: decisionThread.id }));
          }
        } else {
          setActiveWorkspaceId(null);
        }

        const subRes = await transport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, {
          after_seq: helloRes.latest_event_seq,
        });
        maxKnownSeqRef.current = Math.max(maxKnownSeqRef.current, subRes.latest_event_seq);
        if (!cancelled) {
          // Clear any pre-disconnect cached diff in the same batch as entering `connected` so
          // precision jumps never flash or scroll to stale cached rows before the reconnect fetch.
          setActiveDiffResult(null);
          setConnectionState("connected");
          setConnectionError(null);
          setBooted(true);

          if (core.providerInstances.length === 0) {
            lastHealthUpdateSeqByIdRef.current = {};
            setProviderHealthById({});
          } else {
            const bootIds = new Set(core.providerInstances.map((inst) => inst.id));
            const probeSeq = ++healthProbeSeqRef.current;
            const probeTransport = transport;
            // Prune entries for removed providers immediately, then probe each account
            // independently so a slow or offline provider never stalls fast healthy accounts.
            applyHealthInstances([], probeSeq, { pruneToIds: bootIds });
            for (const inst of core.providerInstances) {
              void probeTransport
                .call(METHOD_PROVIDER_PROBE_HEALTH, {
                  instance_id: inst.id,
                  freshness: "cached_or_probe",
                })
                .then((healthRes) => {
                  if (cancelled || activeTransportRef.current !== probeTransport) return;
                  applyHealthInstances(healthRes.instances, probeSeq);
                })
                .catch(() => {
                  // Non-fatal background health probe failure; users can retry in Providers settings.
                });
            }
          }
        }
      } catch (err) {
        helloPromiseByTransportRef.current.delete(transport);
        if (!cancelled) {
          const message =
            err instanceof Error ? err.message : "Failed to initialize Harn transport";
          setConnectionState("error");
          setConnectionError(message);
          if (!transport.extensions) {
            setEnvironments([synthesizeLocalEnvironment(helloRef.current, "disconnected")]);
          }
        }
      }
    })();

    return () => {
      cancelled = true;
      unsub();
      unsubClose?.();
      cancelScheduledDeltaFlush();
      pendingDeltaQueueRef.current.clear();
      markReadSentSeqRef.current.clear();
      sessionGenRef.current += 1;
      lastAppliedCoreEpochRef.current = ++coreEpochRef.current;
      lastAppliedProviderEpochRef.current = ++providerEpochRef.current;
      setLoadedThreadIds(new Set());
      if (isOwnedTransport) {
        // Defer closing by one macrotask so React StrictMode's synchronous double-effect remount
        // cancels the close and reuses the open socket, while genuine unmount closes cleanly.
        const closingTransport = transport;
        const timer = setTimeout(() => {
          if (pendingCloseRef.current?.transport === closingTransport) {
            pendingCloseRef.current = null;
          }
          closingTransport.close();
        }, 0);
        pendingCloseRef.current = { transport: closingTransport, timer };
      }
    };
  }, [
    transport,
    reconnectSeq,
    refreshCoreLists,
    applyHealthInstances,
    isOwnedTransport,
    fetchDiffAndAnnotations,
    applyQueue,
    scheduleDeltaFlush,
    cancelScheduledDeltaFlush,
    commitEventsMap,
    flushPendingDeltas,
    restoreUnverifiedPendingSendIfAbsent,
  ]);

  useEffect(() => {
    if (!booted || !activeThreadId || connectionState !== "connected") return;
    const fetchTransport = transport;
    const targetThreadId = activeThreadId;
    const loadedSet = getOrCreateTransportSet(loadedThreadsByTransportRef.current, fetchTransport);
    const loadingSet = getOrCreateTransportSet(
      loadingThreadsByTransportRef.current,
      fetchTransport,
    );
    if (loadedSet.has(targetThreadId) || loadingSet.has(targetThreadId)) {
      return;
    }

    loadingSet.add(targetThreadId);
    void (async () => {
      try {
        let afterSeq = 0;
        while (true) {
          const res = await fetchTransport.call(METHOD_THREAD_EVENTS, {
            thread_id: targetThreadId,
            after_seq: afterSeq > 0 ? afterSeq : null,
            limit: THREAD_EVENTS_PAGE_LIMIT,
          });
          // Ignore late responses from a retired transport after reconnect/replacement.
          if (activeTransportRef.current !== fetchTransport) {
            return;
          }

          if (res.events.length === 0) {
            break;
          }

          commitEventsMap(new Map([[targetThreadId, res.events]]));
          const lastSeq = res.events[res.events.length - 1]?.seq ?? afterSeq;
          if (lastSeq <= afterSeq) {
            break;
          }
          afterSeq = lastSeq;
        }

        if (activeTransportRef.current === fetchTransport) {
          markThreadLoaded(targetThreadId, fetchTransport);
          restoreUnverifiedPendingSendIfAbsent(targetThreadId, fetchTransport);
        }
      } catch {
        // Leave unloaded so returning to the thread or reconnecting can retry.
      } finally {
        loadingSet.delete(targetThreadId);
      }
    })();
  }, [
    booted,
    activeThreadId,
    connectionState,
    transport,
    commitEventsMap,
    markThreadLoaded,
    restoreUnverifiedPendingSendIfAbsent,
  ]);

  const refreshDiff = useCallback(async () => {
    const targetWsId = activeWorkspaceIdRef.current;
    if (!targetWsId || !bootedRef.current || connectionStateRef.current !== "connected") {
      return;
    }
    await fetchDiffAndAnnotations(targetWsId, diffScopeRef.current, activeTransportRef.current);
  }, [fetchDiffAndAnnotations]);

  useEffect(() => {
    if (!booted || connectionState !== "connected" || !activeWorkspaceId) {
      diffFetchSeqRef.current += 1;
      navScopeSwitchOnlyRef.current = null;
      navDiffOpenOnlyRef.current = false;
      const cancelSeq = ++annReqSeqRef.current;
      latestAnnFetchSeqRef.current = cancelSeq;
      latestAnnMutCommitSeqRef.current = 0;
      annLoadedWsRef.current = null;
      annLiveReconciledWsRef.current = null;
      diffDetailRequestedRef.current = null;
      lastDiffContextRef.current = {
        workspaceId: null,
        scope: diffScope,
        wasDiffVisible: isDiffPaneVisible,
      };
      if (!activeWorkspaceId) {
        setActiveDiffResult(null);
        setDiffError(null);
        setActiveAnnotations([]);
        setAnnotationsError(null);
      }
      setDiffLoading(false);
      setDiffRefreshing(false);
      return;
    }

    const prev = lastDiffContextRef.current;
    const workspaceChanged = prev.workspaceId !== activeWorkspaceId;
    const scopeChanged = prev.scope !== diffScope;
    const diffPaneOpened = !prev.wasDiffVisible && isDiffPaneVisible;
    lastDiffContextRef.current = {
      workspaceId: activeWorkspaceId,
      scope: diffScope,
      wasDiffVisible: isDiffPaneVisible,
    };

    if (workspaceChanged || scopeChanged) {
      // Navigation-driven scope switches (`Open Diff` / `Switch to ...`) must stay read-only so
      // navigation never calls `annotation.list` and triggers daemon reconciliation/detachment.
      const isNavOnlyScopeSwitch =
        !workspaceChanged && scopeChanged && navScopeSwitchOnlyRef.current === diffScope;
      navScopeSwitchOnlyRef.current = null;
      navDiffOpenOnlyRef.current = false;

      if (isNavOnlyScopeSwitch) {
        setActiveDiffResult(null);
        setDiffError(null);
        void fetchDiffOnlySilent(activeWorkspaceId, diffScope, transport);
      } else {
        const detail: DiffDetail = isDiffPaneVisible ? "full" : "summary";
        const reconcile: AnnotationReconcileMode = isDiffPaneVisible ? "live" : "skip";
        void fetchDiffAndAnnotations(activeWorkspaceId, diffScope, transport, {
          clearDiff: workspaceChanged || scopeChanged,
          clearAnnotations: workspaceChanged,
          detail,
          reconcile,
        });
      }
      return;
    }

    if (diffPaneOpened) {
      const isNavDiffOpenOnly = navDiffOpenOnlyRef.current;
      navDiffOpenOnlyRef.current = false;
      if (isNavDiffOpenOnly) {
        // Precision jump from a closed Diff panel already launched `fetchDiffOnlySilent(..., "full")`.
        return;
      }
      const needsFullDiff = diffDetailRequestedRef.current !== "full";
      const needsLiveReconcile = annLiveReconciledWsRef.current !== activeWorkspaceId;
      if (needsFullDiff) {
        void fetchDiffAndAnnotations(activeWorkspaceId, diffScope, transport, {
          detail: "full",
          reconcile: "live",
        });
      } else if (needsLiveReconcile) {
        void refreshAnnotationsSilent(activeWorkspaceId, transport, "live");
      }
    }
  }, [
    booted,
    connectionState,
    activeWorkspaceId,
    diffScope,
    isDiffPaneVisible,
    transport,
    fetchDiffAndAnnotations,
    fetchDiffOnlySilent,
    refreshAnnotationsSilent,
  ]);

  const markThreadRead = useCallback(
    async (threadId: ThreadId) => {
      await transport.call(METHOD_THREAD_MARK_READ, { thread_id: threadId });
    },
    [transport],
  );

  const confirmThreadOutcomeVisible = useCallback(
    (threadId: ThreadId) => {
      if (connectionStateRef.current !== "connected") return;
      if (
        typeof document !== "undefined" &&
        (document.visibilityState !== "visible" ||
          (typeof document.hasFocus === "function" && !document.hasFocus()))
      ) {
        return;
      }
      const target = threadsRef.current.find((t) => t.id === threadId);
      if (!target || target.status.state !== "ready") return;
      const events = eventsByThreadIdRef.current[threadId] ?? [];
      const latestSeq = events[events.length - 1]?.seq ?? 0;
      if (markReadSentSeqRef.current.get(threadId) === latestSeq && markReadSentSeqRef.current.has(threadId)) {
        return;
      }
      markReadSentSeqRef.current.set(threadId, latestSeq);
      void markThreadRead(threadId).catch(() => {
        if (markReadSentSeqRef.current.get(threadId) === latestSeq) {
          markReadSentSeqRef.current.delete(threadId);
        }
      });
    },
    [markThreadRead],
  );

  const saveThreadScrollTop = useCallback((threadId: ThreadId, scrollTop: number) => {
    threadScrollTopsRef.current.set(threadId, scrollTop);
  }, []);

  const getThreadScrollTop = useCallback(
    (threadId: ThreadId) => threadScrollTopsRef.current.get(threadId),
    [],
  );

  const setDiffScope = useCallback((nextScope: DiffScope) => {
    // Manual scope change cancels any pending or active precision jump so coordinates from
    // the previous diff scope are never applied onto the newly selected scope.
    setDiffReview((prev) => {
      if (!prev) return null;
      if (prev.awaitingScope || prev.lineTarget || prev.target) {
        return prev.paths
          ? {
              nonce: ++diffReviewNonceRef.current,
              workspaceId: prev.workspaceId,
              paths: prev.paths,
            }
          : null;
      }
      return prev;
    });
    navScopeSwitchOnlyRef.current = null;
    setDiffScopeState(nextScope);
  }, []);

  const clearPendingTurnJump = useCallback((nonce?: number) => {
    setPendingTurnJump((prev) => {
      if (!prev) return null;
      if (nonce !== undefined && prev.nonce !== nonce) return prev;
      return null;
    });
  }, []);

  const clearPendingScrollRestore = useCallback((nonce?: number) => {
    setPendingScrollRestore((prev) => {
      if (!prev) return null;
      if (nonce !== undefined && prev.nonce !== nonce) return prev;
      return null;
    });
  }, []);

  const selectThreadInternal = useCallback(
    (
      workspaceId: WorkspaceId,
      threadId: ThreadId,
      opts?: {
        fromFocusJump?: boolean;
        preservePendingTurnJump?: boolean;
        preserveDiffReviewOrigin?: boolean;
      },
    ) => {
      if (!opts?.preservePendingTurnJump) {
        setPendingTurnJump(null);
      }
      if (!opts?.preserveDiffReviewOrigin && activeThreadIdRef.current !== threadId) {
        setDiffReviewOrigin(null);
      }
      if (opts?.fromFocusJump && activeWorkspaceId) {
        const wasComposingNew = composingNewThreadRef.current || !activeThreadId;
        if (wasComposingNew) {
          setPrevJumpOrigin({
            workspaceId: activeWorkspaceId,
            threadId: activeThreadId,
            composingNewThread: true,
          });
        } else if (
          activeThreadId &&
          (activeWorkspaceId !== workspaceId || activeThreadId !== threadId)
        ) {
          setPrevJumpOrigin({
            workspaceId: activeWorkspaceId,
            threadId: activeThreadId,
            composingNewThread: false,
            scrollTop: threadScrollTopsRef.current.get(activeThreadId),
          });
        }
      }
      if (opts?.fromFocusJump) {
        setFocusJumpNonce((n) => n + 1);
      }
      setComposingNewThread(false);
      setActiveWorkspaceId(workspaceId);
      setActiveThreadByWs((prev) => ({ ...prev, [workspaceId]: threadId }));
    },
    [activeWorkspaceId, activeThreadId],
  );

  const selectThread = useCallback(
    (workspaceId: WorkspaceId, threadId: ThreadId, opts?: { fromFocusJump?: boolean }) => {
      selectThreadInternal(workspaceId, threadId, opts);
    },
    [selectThreadInternal],
  );

  const openDiffReview = useCallback(
    (req: OpenDiffReviewRequest) => {
      const wsId = req.lineTarget?.workspaceId ?? activeWorkspaceIdRef.current;
      if (!wsId) return;
      const nonce = ++diffReviewNonceRef.current;
      const needsScopeSwitch = Boolean(
        req.switchScope && req.lineTarget && req.lineTarget.scope !== diffScopeRef.current,
      );
      if (req.origin !== undefined) {
        // Keep an outstanding cross-thread origin (e.g. Thread A -> send/view Thread B -> Open Diff
        // from B's attachment) so the user can still return directly to A.
        const existing = diffReviewOriginRef.current;
        const preserveCrossThreadOrigin = Boolean(
          req.origin &&
            existing &&
            existing.workspaceId === req.origin.workspaceId &&
            existing.threadId !== req.origin.threadId,
        );
        if (!preserveCrossThreadOrigin) {
          setDiffReviewOrigin(req.origin);
        }
      }
      setDiffReview({
        nonce,
        workspaceId: wsId,
        paths: req.paths,
        target: req.target,
        lineTarget: req.lineTarget,
        awaitingScope: needsScopeSwitch ? req.lineTarget!.scope : undefined,
      });
      if (needsScopeSwitch && req.lineTarget) {
        navScopeSwitchOnlyRef.current = req.lineTarget.scope;
        navDiffOpenOnlyRef.current = !isDiffPaneVisibleRef.current;
        setDiffScopeState(req.lineTarget.scope);
      } else if (
        req.lineTarget &&
        req.lineTarget.scope === diffScopeRef.current &&
        bootedRef.current &&
        connectionStateRef.current === "connected"
      ) {
        navDiffOpenOnlyRef.current = !isDiffPaneVisibleRef.current;
        void fetchDiffOnlySilent(wsId, diffScopeRef.current, activeTransportRef.current);
      }
      panes.setInspectorTab("diff");
    },
    [panes, fetchDiffOnlySilent],
  );

  const returnFromDiffReview = useCallback(() => {
    const origin = diffReviewOriginRef.current;
    if (!origin) return;
    setDiffReviewOrigin(null);
    setPendingTurnJump(null);
    if (origin.composingNewThread) {
      setActiveWorkspaceId(origin.workspaceId);
      setComposingNewThread(true);
      return;
    }
    if (!origin.threadId) {
      setActiveWorkspaceId(origin.workspaceId);
      return;
    }
    const exists = threadsRef.current.some((t) => t.id === origin.threadId);
    if (!exists) {
      notify("Originating thread is no longer available.");
      return;
    }
    if (origin.scrollTop !== undefined || origin.turnKey) {
      const nonce = ++scrollRestoreNonceRef.current;
      setPendingScrollRestore({
        threadId: origin.threadId!,
        scrollTop: origin.scrollTop,
        turnKey: origin.turnKey,
        nonce,
      });
    }
    selectThreadInternal(origin.workspaceId, origin.threadId, {
      fromFocusJump: false,
      preservePendingTurnJump: false,
    });
  }, [selectThreadInternal, notify]);

  const jumpToThreadTurn = useCallback(
    (req: {
      workspaceId: WorkspaceId;
      threadId: ThreadId;
      turnId?: TurnId | null;
      annotationId?: AnnotationId;
    }) => {
      const targetThread = threadsRef.current.find(
        (t) => t.id === req.threadId && t.workspace_id === req.workspaceId,
      );
      if (!targetThread) {
        notify("Receiving thread is no longer available.");
        return;
      }
      const curWsId = activeWorkspaceIdRef.current;
      const curThreadId = activeThreadIdRef.current;
      if (!diffReviewOriginRef.current && curWsId) {
        const wasComposingNew = composingNewThreadRef.current || !curThreadId;
        if (wasComposingNew || curThreadId !== req.threadId || curWsId !== req.workspaceId) {
          const curThread = wasComposingNew
            ? undefined
            : threadsRef.current.find((t) => t.id === curThreadId);
          setDiffReviewOrigin({
            workspaceId: curWsId,
            threadId: wasComposingNew ? null : curThreadId,
            threadTitle: curThread?.title,
            composingNewThread: wasComposingNew,
            scrollTop:
              !wasComposingNew && curThreadId
                ? threadScrollTopsRef.current.get(curThreadId)
                : undefined,
          });
        }
      }
      const nonce = ++turnJumpNonceRef.current;
      setPendingTurnJump({
        workspaceId: req.workspaceId,
        threadId: req.threadId,
        turnId: req.turnId ?? null,
        annotationId: req.annotationId,
        nonce,
      });
      selectThreadInternal(req.workspaceId, req.threadId, {
        fromFocusJump: false,
        preservePendingTurnJump: true,
        preserveDiffReviewOrigin: true,
      });
    },
    [selectThreadInternal, notify],
  );

  const selectWorkspace = useCallback(
    (workspaceId: WorkspaceId, opts?: { fromFocusJump?: boolean }) => {
      setPendingTurnJump(null);
      setComposingNewThread(false);
      const preferredId = activeThreadByWs[workspaceId];
      const wsThreads = threads.filter((t) => t.workspace_id === workspaceId);
      const targetThread =
        wsThreads.find((t) => t.id === preferredId) ??
        wsThreads.find((t) => t.status.state === "needs_decision") ??
        wsThreads[0];
      if (targetThread) {
        selectThread(workspaceId, targetThread.id, opts);
      } else {
        setActiveWorkspaceId(workspaceId);
      }
    },
    [activeThreadByWs, threads, selectThread],
  );

  const startNewThreadDraft = useCallback(() => {
    setPendingTurnJump(null);
    setDiffReview(null);
    setDiffReviewOrigin(null);
    setComposingNewThread(true);
  }, []);

  const startNewThreadDraftWith = useCallback(
    (prefill: { text?: string; chips?: Omit<ComposerChip, "id">[] }) => {
      setPendingTurnJump(null);
      setDiffReview(null);
      setDiffReviewOrigin(null);
      const wsId = activeWorkspaceIdRef.current;
      if (wsId) {
        const key = newThreadDraftKey(wsId);
        updateDraftEntry(key, (prev) => ({
          text: prefill.text !== undefined ? prefill.text : prev.text,
          chips: prefill.chips
            ? [
                ...prev.chips,
                ...prefill.chips.map((c, idx) => ({
                  ...c,
                  id: `chip_${Date.now()}_${idx}_${Math.random()}`,
                })),
              ]
            : prev.chips,
        }));
      }
      setComposingNewThread(true);
    },
    [updateDraftEntry],
  );

  const cancelNewThreadDraft = useCallback(() => {
    setComposingNewThread(false);
  }, []);

  const jumpNextFocus = useCallback(
    (preferredState?: "needs_decision" | "ready" | "error") => {
      const order: ("needs_decision" | "error" | "ready")[] = preferredState
        ? [preferredState]
        : ["needs_decision", "error", "ready"];
      const candidates: Thread[] = [];
      for (const st of order) {
        for (const t of threads) {
          if (t.status.state === st) candidates.push(t);
        }
      }
      if (candidates.length === 0) {
        notify("All clear: no threads awaiting attention");
        return;
      }
      const nextIdx = focusCycleIdxRef.current % candidates.length;
      focusCycleIdxRef.current += 1;
      const target =
        candidates.find((c) => c.id !== activeThreadId) ?? candidates[nextIdx] ?? candidates[0];
      if (target) {
        selectThread(target.workspace_id, target.id, { fromFocusJump: true });
      }
    },
    [threads, activeThreadId, selectThread, notify],
  );

  const returnToPrevOrigin = useCallback(() => {
    if (!prevJumpOrigin) return;
    const origin = prevJumpOrigin;
    setPrevJumpOrigin(null);
    if (origin.composingNewThread) {
      setActiveWorkspaceId(origin.workspaceId);
      setComposingNewThread(true);
      return;
    }
    if (!origin.threadId) {
      setActiveWorkspaceId(origin.workspaceId);
      return;
    }
    if (origin.scrollTop !== undefined) {
      const nonce = ++scrollRestoreNonceRef.current;
      setPendingScrollRestore({
        threadId: origin.threadId!,
        scrollTop: origin.scrollTop!,
        nonce,
      });
    }
    selectThread(origin.workspaceId, origin.threadId, { fromFocusJump: false });
  }, [prevJumpOrigin, selectThread]);

  const toggleSidebar = useCallback(() => setSidebarOpen((prev) => !prev), []);

  const setComposerDraft = useCallback(
    (value: string | ((prev: string) => string), targetKey?: string) => {
      const key = targetKey ?? activeDraftKeyRef.current;
      if (!key) return;
      updateDraftEntry(key, (prev) => {
        const nextText = typeof value === "function" ? value(prev.text) : value;
        if (nextText === prev.text) return prev;
        return { ...prev, text: nextText };
      });
    },
    [updateDraftEntry],
  );

  const addComposerChip = useCallback(
    (chip: Omit<ComposerChip, "id">, targetKey?: string) => {
      const key = targetKey ?? activeDraftKeyRef.current;
      if (!key) return;
      const newChip: ComposerChip = {
        ...chip,
        id: `chip_${Date.now()}_${Math.random()}`,
      };
      updateDraftEntry(key, (prev) => ({
        ...prev,
        chips: [...prev.chips, newChip],
      }));
    },
    [updateDraftEntry],
  );

  const removeComposerChip = useCallback(
    (chipId: string, targetKey?: string) => {
      const key = targetKey ?? activeDraftKeyRef.current;
      if (!key) return;
      updateDraftEntry(key, (prev) => ({
        ...prev,
        chips: prev.chips.filter((c) => c.id !== chipId),
      }));
    },
    [updateDraftEntry],
  );

  const updateComposerChipPayload = useCallback(
    (chipId: string, payload: string, targetKey?: string) => {
      const key = targetKey ?? activeDraftKeyRef.current;
      if (!key) return;
      updateDraftEntry(key, (prev) => ({
        ...prev,
        chips: prev.chips.map((c) => (c.id === chipId ? { ...c, payload } : c)),
      }));
    },
    [updateDraftEntry],
  );

  const clearComposerChips = useCallback(
    (targetKey?: string) => {
      const key = targetKey ?? activeDraftKeyRef.current;
      if (!key) return;
      updateDraftEntry(key, (prev) => (prev.chips.length === 0 ? prev : { ...prev, chips: [] }));
    },
    [updateDraftEntry],
  );

  const executePendingSendOnThread = useCallback(
    async (pending: PendingTurnSend): Promise<boolean> => {
      const threadId = pending.threadId;
      if (!threadId) return false;
      const draftKey = threadDraftKey(threadId);
      const callTransport = transport;

      try {
        const res = await callTransport.call(METHOD_THREAD_SEND_MESSAGE, {
          thread_id: threadId,
          text: pending.fullText,
          context: promptContext(pending.text, pending.chips),
          ...(pending.reasoningEffort ? { reasoning_effort: pending.reasoningEffort } : {}),
        });

        flushPendingDeltas(threadId);
        recordVisualTurnIdentity(
          `turn:${res.turn_id}`,
          `seq:${res.event_seq}`,
          pending.localId,
        );

        const currentEvents = eventsByThreadIdRef.current[threadId] ?? [];
        const alreadyInStream = currentEvents.some(
          (ev) =>
            ev.kind === "user_message" &&
            (ev.seq === res.event_seq || ev.turn_id === res.turn_id),
        );

        if (alreadyInStream || persistedLocalSendIdsRef.current.has(pending.localId)) {
          persistedLocalSendIdsRef.current.add(pending.localId);
          clearPendingThreadSend(threadId);
        } else if (pendingSendsByThreadIdRef.current[threadId]?.localId === pending.localId) {
          setPendingThreadSend(threadId, {
            ...pendingSendsByThreadIdRef.current[threadId]!,
            reconciledTurnId: res.turn_id,
            reconciledEventSeq: res.event_seq,
          });
        }
        return true;
      } catch (err) {
        flushPendingDeltas(threadId);
        const hasPersistedLocally = () => {
          if (persistedLocalSendIdsRef.current.has(pending.localId)) return true;
          const evs = eventsByThreadIdRef.current[threadId] ?? [];
          return evs.some(
            (ev) =>
              ev.kind === "user_message" &&
              ev.seq > pending.baselineSeq &&
              parseUserMessage(ev.payload).text === pending.fullText,
          );
        };

        // `harnd` writes the JSON-RPC error response before draining its broadcast channel
        // (`crates/harn-daemon/src/rpc.rs`), so a post-persistence failure may reject before
        // `event.appended (user_message)` reaches the client. Query authoritative `thread.events`
        // before deciding whether to restore the draft.
        let persistedBeforeFailure = hasPersistedLocally();
        let verificationSucceeded = persistedBeforeFailure;
        if (!persistedBeforeFailure && activeTransportRef.current === callTransport) {
          try {
            const verifyRes = await callTransport.call(METHOD_THREAD_EVENTS, {
              thread_id: threadId,
              after_seq: pending.baselineSeq > 0 ? pending.baselineSeq : null,
              limit: 50,
            });
            verificationSucceeded = true;
            if (activeTransportRef.current === callTransport && verifyRes.events.length > 0) {
              commitEventsMap(new Map([[threadId, verifyRes.events]]));
            }
            persistedBeforeFailure = hasPersistedLocally();
          } catch {
            // Transport closed before verification could confirm whether `user_message` persisted.
            verificationSucceeded = false;
          }
        }

        if (!verificationSucceeded && !persistedBeforeFailure) {
          // Keep the pending send marked unverified so reconnect history replay can either
          // reconcile it (if persisted before socket close) or restore the draft (if not).
          if (pendingSendsByThreadIdRef.current[threadId]?.localId === pending.localId) {
            setPendingThreadSend(threadId, { ...pending, unverifiedAfterDisconnect: true });
          }
          notify(
            err instanceof HarnRpcError || err instanceof Error
              ? err.message
              : "Failed to send message",
          );
          return false;
        }

        clearPendingThreadSend(threadId, pending.localId);

        // Restore draft only when failure occurred before `user_message` persistence so
        // post-persistence launch failures never duplicate an already persisted prompt.
        if (!persistedBeforeFailure) {
          updateDraftEntry(draftKey, (cur) => prependDraftContent(cur, pending));
        }

        notify(
          err instanceof HarnRpcError || err instanceof Error
            ? err.message
            : "Failed to send message",
        );
        return false;
      } finally {
        inFlightSendKeysRef.current.delete(draftKey);
      }
    },
    [
      transport,
      flushPendingDeltas,
      commitEventsMap,
      recordVisualTurnIdentity,
      setPendingThreadSend,
      clearPendingThreadSend,
      updateDraftEntry,
      notify,
    ],
  );

  const updateQueue = useCallback(
    async (threadId: ThreadId, revision: number, action: QueueAction) => {
      try {
        const queue = await transport.call(METHOD_THREAD_QUEUE, { thread_id: threadId, revision, action });
        if (activeTransportRef.current === transport) applyQueue(threadId, queue);
        return true;
      } catch (err) {
        notify(err instanceof HarnRpcError ? err.message : "Check the queue after reconnecting.");
        return false;
      }
    },
    [transport, applyQueue, notify],
  );

  const sendMessage = useCallback(
    async (
      threadId: ThreadId,
      textOverride?: string,
      reasoningEffort?: string,
      queueForTurn?: TurnId,
    ): Promise<boolean> => {
      const draftKey = threadDraftKey(threadId);
      const queueKey = `queue:${draftKey}`;
      if (inFlightSendKeysRef.current.has(queueKey)) return false;
      if (!queueForTurn && inFlightSendKeysRef.current.has(draftKey)) return false;

      const currentDraft = draftsByKeyRef.current[draftKey] ?? EMPTY_DRAFT;
      const rawText = textOverride ?? currentDraft.text;
      const chips = currentDraft.chips;
      const fullText = serializeComposerPrompt(rawText, chips);
      if (!fullText) return false;

      if (queueForTurn) {
        inFlightSendKeysRef.current.add(queueKey);
        try {
          const ok = await updateQueue(threadId, queues[threadId]?.revision ?? 0, {
            kind: "enqueue",
            turn_id: queueForTurn,
            message: {
              text: fullText,
              context: promptContext(rawText, chips),
              reasoning_effort: reasoningEffort?.trim() || undefined,
            },
          });
          if (ok) updateDraftEntry(draftKey, (draft) => draft === currentDraft ? EMPTY_DRAFT : draft);
          return ok;
        } finally {
          inFlightSendKeysRef.current.delete(queueKey);
        }
      }

      inFlightSendKeysRef.current.add(draftKey);
      const thread = threadsRef.current.find((t) => t.id === threadId);
      const existingEvents = eventsByThreadIdRef.current[threadId] ?? [];
      // Use the global DB high-water mark (`hello.latest_event_seq` + all observed seqs) so
      // still-paginating historical pages with an identical prompt text can never false-match.
      const baselineSeq = Math.max(
        maxKnownSeqRef.current,
        existingEvents[existingEvents.length - 1]?.seq ?? 0,
      );
      const localId = `pending_${Date.now()}_${++localSendSeqRef.current}`;

      const pending: PendingTurnSend = {
        localId,
        workspaceId: thread?.workspace_id ?? activeWorkspaceIdRef.current ?? "",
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
      updateDraftEntry(draftKey, () => EMPTY_DRAFT);
      setPendingThreadSend(threadId, pending);

      return executePendingSendOnThread(pending);
    },
    [updateDraftEntry, setPendingThreadSend, executePendingSendOnThread, updateQueue, queues],
  );

  const createThread = useCallback(
    async (params: {
      workspaceId: WorkspaceId;
      providerInstanceId: ProviderInstanceId;
      modelId?: string;
      permissionMode?: string;
      title?: string;
    }) => {
      const res = await transport.call(METHOD_THREAD_CREATE, {
        workspace_id: params.workspaceId,
        provider_instance_id: params.providerInstanceId,
        model_id: params.modelId ?? null,
        permission_mode: params.permissionMode ?? null,
        title: params.title ?? null,
      });
      const core = await refreshCore();
      if (core.threads.some((t) => t.id === res.thread.id)) {
        selectThread(params.workspaceId, res.thread.id);
      }
      return res.thread;
    },
    [transport, refreshCore, selectThread],
  );

  const startThreadAndSend = useCallback(
    async (params: {
      workspaceId: WorkspaceId;
      providerInstanceId: ProviderInstanceId;
      modelId?: string;
      permissionMode?: string;
      reasoningEffort?: string;
      text?: string;
    }): Promise<boolean> => {
      const draftKey = newThreadDraftKey(params.workspaceId);
      if (inFlightSendKeysRef.current.has(draftKey)) return false;

      const currentDraft = draftsByKeyRef.current[draftKey] ?? EMPTY_DRAFT;
      const rawText = params.text ?? currentDraft.text;
      const chips = currentDraft.chips;
      const fullText = serializeComposerPrompt(rawText, chips);
      if (!fullText) return false;

      inFlightSendKeysRef.current.add(draftKey);
      const trimmed = rawText.trim();
      const derivedTitle =
        trimmed.length > 0
          ? truncateCodePoints(trimmed, 26, "...")
          : chips[0]?.label || "New session";

      const localId = `pending_${Date.now()}_${++localSendSeqRef.current}`;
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
        baselineSeq: maxKnownSeqRef.current,
      };

      // Clear new-thread draft and show local pending prompt immediately (zero white flash).
      updateDraftEntry(draftKey, () => EMPTY_DRAFT);
      setPendingNewSend(params.workspaceId, pendingNew);

      let created: Thread;
      try {
        const res = await transport.call(METHOD_THREAD_CREATE, {
          workspace_id: params.workspaceId,
          provider_instance_id: params.providerInstanceId,
          model_id: params.modelId ?? null,
          permission_mode: params.permissionMode ?? null,
          title: derivedTitle,
        });
        created = res.thread;
      } catch (err) {
        inFlightSendKeysRef.current.delete(draftKey);
        clearPendingNewSend(params.workspaceId, localId);
        updateDraftEntry(draftKey, (cur) =>
          prependDraftContent(cur, { text: rawText, chips }),
        );
        notify(err instanceof Error ? err.message : "Failed to create thread");
        return false;
      }

      // Transfer follow-up draft edits typed during `thread.create` into the newly created thread.
      const followUpDraft = draftsByKeyRef.current[draftKey] ?? EMPTY_DRAFT;
      const createdDraftKey = threadDraftKey(created.id);
      if (followUpDraft.text.length > 0 || followUpDraft.chips.length > 0) {
        updateDraftEntry(createdDraftKey, () => followUpDraft);
        updateDraftEntry(draftKey, () => EMPTY_DRAFT);
      }
      inFlightSendKeysRef.current.delete(draftKey);
      inFlightSendKeysRef.current.add(createdDraftKey);

      // Transfer pending send atomically with the SAME localId to the new thread before sending.
      const pendingOnThread: PendingTurnSend = {
        ...pendingNew,
        threadId: created.id,
        stage: "sending",
      };

      clearPendingNewSend(params.workspaceId, localId);
      setPendingThreadSend(created.id, pendingOnThread);

      // Upsert created thread locally and bump `coreEpochRef` so any in-flight list refresh
      // re-reads post-creation state instead of overwriting this thread.
      coreEpochRef.current += 1;
      if (!threadsRef.current.some((t) => t.id === created.id)) {
        const updatedThreads = [...threadsRef.current, created];
        threadsRef.current = updatedThreads;
        setThreads(updatedThreads);
      }
      markThreadLoaded(created.id, transport);

      if (
        activeWorkspaceIdRef.current === params.workspaceId &&
        (composingNewThreadRef.current || !activeThreadIdRef.current)
      ) {
        selectThread(params.workspaceId, created.id);
      }

      return executePendingSendOnThread(pendingOnThread);
    },
    [
      transport,
      updateDraftEntry,
      setPendingNewSend,
      clearPendingNewSend,
      setPendingThreadSend,
      markThreadLoaded,
      selectThread,
      executePendingSendOnThread,
      notify,
    ],
  );

  const cancelTurn = useCallback(
    async (threadId: ThreadId) => {
      try {
        await transport.call(METHOD_THREAD_CANCEL_TURN, { thread_id: threadId });
        notify("Turn interrupted");
      } catch (err) {
        notify(err instanceof HarnRpcError ? err.message : "Unable to cancel turn");
      }
    },
    [transport, notify],
  );

  const resolveApproval = useCallback(
    async (threadId: ThreadId, approvalId: ApprovalId, decision: ApprovalDecision) => {
      try {
        await transport.call(METHOD_THREAD_RESOLVE_APPROVAL, {
          thread_id: threadId,
          approval_id: approvalId,
          decision,
        });
        notify(
          decision.decision === "deny"
            ? "Approval denied: agent notified"
            : "Approval granted: thread resuming",
        );
      } catch (err) {
        notify(err instanceof HarnRpcError ? err.message : "Failed to resolve approval");
      }
    },
    [transport, notify],
  );

  const answerQuestion = useCallback(
    async (threadId: ThreadId, approvalId: ApprovalId, answers: Record<string, string[]>) => {
      try {
        await transport.call(METHOD_THREAD_ANSWER_QUESTION, {
          thread_id: threadId,
          approval_id: approvalId,
          answers,
        });
        notify("Clarification submitted: thread resuming");
      } catch (err) {
        notify(err instanceof HarnRpcError ? err.message : "Failed to submit answer");
      }
    },
    [transport, notify],
  );

  const updateThreadLocalConfig = useCallback(
    (
      threadId: ThreadId,
      patch: Partial<Pick<Thread, "provider_instance_id" | "model_id" | "permission_mode">>,
    ) => {
      setThreads((prev) => prev.map((t) => (t.id === threadId ? { ...t, ...patch } : t)));
    },
    [],
  );

  const listDirectory = useCallback(
    async (params?: Partial<FsListDirParams>) =>
      transport.call(METHOD_FS_LIST_DIR, {
        path: params?.path ?? null,
        show_hidden: params?.show_hidden ?? false,
      }),
    [transport],
  );

  const registerLocalWorkspace = useCallback(
    async (req: RegisterLocalWorkspaceRequest) => {
      const res = await transport.call(METHOD_WORKSPACE_REGISTER_LOCAL, {
        project_id: req.projectId,
        path: req.path.trim(),
        name: req.name?.trim() || null,
        branch_or_change: req.branchOrChange?.trim() || null,
        base_ref: req.baseRef?.trim() || null,
      });
      const core = await refreshCore();
      if (core.workspaces.some((w) => w.id === res.workspace.id)) {
        setActiveWorkspaceId(res.workspace.id);
        setComposingNewThread(false);
      }
      notify(`Registered workspace ${res.workspace.name}`);
      return res.workspace;
    },
    [transport, refreshCore, notify],
  );

  const addProject = useCallback(
    async (environmentId: EnvironmentId, rootPath: string, name?: string, baseRef?: string) => {
      const trimmedPath = rootPath.trim();
      const res =
        environmentId === "local" || !transport.extensions
          ? await transport.call(METHOD_PROJECT_ADD, {
              root_path: trimmedPath,
              name: name?.trim() || null,
              default_base_ref: baseRef?.trim() || null,
            })
          : await transport.extensions.addProjectToEnvironment(environmentId, {
              root_path: trimmedPath,
              name: name?.trim() || null,
              default_base_ref: baseRef?.trim() || null,
            });

      let registeredWs: Workspace | null = null;
      let registerError: string | null = null;
      if (!transport.extensions) {
        try {
          const wsRes = await transport.call(METHOD_WORKSPACE_REGISTER_LOCAL, {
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

      const core = await refreshCore();
      const firstWs =
        core.workspaces.find((w) =>
          registeredWs ? w.id === registeredWs.id : w.project_id === res.project.id,
        ) ?? null;
      if (firstWs) {
        setActiveWorkspaceId(firstWs.id);
        setComposingNewThread(false);
      }
      notify(
        registeredWs
          ? `Added project ${res.project.name} and registered local workspace`
          : registerError
            ? `Added project ${res.project.name}, but workspace registration failed: ${registerError}. Register it manually from the sidebar.`
            : `Added project ${res.project.name}`,
      );
    },
    [transport, refreshCore, notify],
  );

  const addProviderAccount = useCallback(
    async (params: {
      driverKind: DriverKind;
      label: string;
      acpRegistryId?: string;
      isolation: HomeIsolation;
    }) => {
      const res = await transport.call(METHOD_PROVIDER_ADD_INSTANCE, {
        driver_kind: params.driverKind,
        label: params.label.trim(),
        acp_registry_id: params.acpRegistryId?.trim() || null,
        isolation: params.isolation,
      });
      try {
        await refreshProviderInstances();
        const probeSeq = ++healthProbeSeqRef.current;
        const healthRes = await transport.call(METHOD_PROVIDER_PROBE_HEALTH, {
          instance_id: res.instance.id,
          freshness: "force_refresh",
        });
        applyHealthInstances(healthRes.instances, probeSeq);
        await refreshProviderInstances();
      } catch (err) {
        notify(
          err instanceof Error
            ? `Added ${res.instance.label}, but follow-up refresh/probe failed: ${err.message}`
            : `Added ${res.instance.label}, but follow-up refresh/probe failed`,
        );
        return res.instance;
      }
      notify(`Added account ${res.instance.label}`);
      return res.instance;
    },
    [transport, refreshProviderInstances, applyHealthInstances, notify],
  );

  // Each catalog entry belongs to one instance and model. A full refresh replaces its identity.
  const modelProbes = useRef(new WeakMap<ModelInfo, Promise<void>>());
  const probeModel = useCallback(
    (
      instanceId: ProviderInstanceId,
      model: ModelInfo,
      opts?: { freshness?: ProbeFreshness },
    ) => {
      const freshness: ProbeFreshness = opts?.freshness ?? "cached_or_probe";
      const pending = modelProbes.current.get(model);
      if (pending && freshness !== "force_refresh") return pending;
      const probe = (async () => {
        const { instances } = await transport.call(METHOD_PROVIDER_PROBE_HEALTH, {
          instance_id: instanceId,
          model_id: model.id,
          freshness,
        });
        const health = instances[0]?.health;
        if (health?.state === "unavailable") throw new Error(health.error.message);
        const selected = health?.models.find((entry) => entry.id === model.id);
        if (!selected) throw new Error("Provider did not return the selected model");
        // Keep other models and the original default. A full refresh supersedes in-flight probes.
        setProviderHealthById((prev) => {
          const entry = prev[instanceId];
          if (entry?.health.state !== "healthy" || !entry.health.models.includes(model)) return prev;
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
          return { ...prev, [instanceId]: { ...entry, health: { ...entry.health, models } } };
        });
      })().finally(() => {
        if (modelProbes.current.get(model) === probe) {
          modelProbes.current.delete(model);
        }
      });
      modelProbes.current.set(model, probe);
      return probe;
    },
    [transport],
  );

  const setProviderSystemPrompt = useCallback(
    async (instanceId: ProviderInstanceId, append: string) => {
      const updated = await transport.call(METHOD_PROVIDER_SET_SYSTEM_PROMPT, {
        instance_id: instanceId,
        system_prompt_append: append,
      });
      providerEpochRef.current += 1;
      providerInstancesRef.current = providerInstancesRef.current.map((inst) =>
        inst.id === instanceId
          ? {
              ...inst,
              system_prompt_append: updated.system_prompt_append,
              updated_at_ms: Math.max(inst.updated_at_ms, updated.updated_at_ms),
            }
          : inst,
      );
      setProviderInstances((prev) =>
        prev.map((inst) => inst.id === instanceId
          ? { ...inst, system_prompt_append: updated.system_prompt_append,
              updated_at_ms: Math.max(inst.updated_at_ms, updated.updated_at_ms) }
          : inst),
      );
      notify(updated.system_prompt_append ? "System instructions saved" : "System instructions cleared");
    },
    [transport, notify],
  );

  const probeProviderHealth = useCallback(
    async (instanceId?: ProviderInstanceId) => {
      try {
        const probeSeq = ++healthProbeSeqRef.current;
        const healthRes = await transport.call(METHOD_PROVIDER_PROBE_HEALTH, {
          instance_id: instanceId ?? null,
          freshness: "force_refresh",
        });
        applyHealthInstances(healthRes.instances, probeSeq);
        await refreshProviderInstances();
        notify("Provider health refreshed");
      } catch (err) {
        notify(err instanceof Error ? err.message : "Failed to probe provider health");
      }
    },
    [transport, applyHealthInstances, refreshProviderInstances, notify],
  );

  const refreshQuotas = useCallback(async (instanceId?: ProviderInstanceId) => {
    try {
      const startSessionGen = sessionGenRef.current;
      const startEpoch = providerEpochRef.current;
      const res = await transport.call(METHOD_PROVIDER_REFRESH_QUOTA, { instance_id: instanceId });
      if (
        res.quotas.length > 0 &&
        activeTransportRef.current === transport &&
        sessionGenRef.current === startSessionGen &&
        providerEpochRef.current === startEpoch
      ) {
        providerEpochRef.current += 1;
        const byId = new Map(res.quotas.map((q) => [q.instance_id, q]));
        const applyQuotaEntries = (list: readonly ProviderInstance[]) =>
          list.map((inst) => {
            const updated = byId.get(inst.id);
            if (!updated || (updated.updated_at_ms ?? 0) < (inst.quota_updated_at_ms ?? 0)) {
              return inst;
            }
            return {
              ...inst,
              quota_snapshot: updated.quota_snapshot ?? inst.quota_snapshot,
              quota_updated_at_ms: updated.updated_at_ms ?? inst.quota_updated_at_ms,
            };
          });
        providerInstancesRef.current = applyQuotaEntries(providerInstancesRef.current);
        setProviderInstances((prev) => applyQuotaEntries(prev));
      }
      const error = res.quotas.find((q) => q.refresh_error)?.refresh_error ?? null;
      if (!instanceId) notify(error ?? "Quota snapshots refreshed");
      return error;
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to refresh quota snapshots";
      if (!instanceId) notify(message);
      return message;
    }
  }, [transport, notify]);

  const createWorkspace = useCallback(
    async (params: WorkspaceCreateParams) => {
      const res = await transport.call(METHOD_WORKSPACE_CREATE, params);
      const core = await refreshCore();
      if (core.workspaces.some((w) => w.id === res.workspace.id)) {
        setActiveWorkspaceId(res.workspace.id);
        setComposingNewThread(false);
      }
      notify(`Created workspace ${res.workspace.name}`);
      return res.workspace;
    },
    [transport, refreshCore, notify],
  );

  const cleanupRemovedWorkspaceSelection = useCallback(
    (
      removedWorkspaceIds: readonly WorkspaceId[],
      removedThreadIds: ReadonlySet<ThreadId>,
      remainingWorkspaces: readonly Workspace[],
      preferredProjectId: ProjectId | null,
      removedProjectId: ProjectId | null = null,
    ) => {
      const removedSet = new Set(removedWorkspaceIds);
      if (removedSet.size === 0 && !removedProjectId) return;

      // Clear any open modal whose target was deleted so it cannot stay mounted as an
      // invisible `null` dialog blocking global shortcuts, while keeping unrelated modals intact.
      setActiveModal((current) => {
        if (!current) return null;
        if (
          current.kind === "remove_project" &&
          removedProjectId !== null &&
          current.projectId === removedProjectId
        ) {
          return null;
        }
        if (current.kind === "remove_workspace" && removedSet.has(current.workspaceId)) {
          return null;
        }
        if (
          current.kind === "new_workspace" &&
          ((removedProjectId !== null && current.projectId === removedProjectId) ||
            (current.parentWorkspaceId !== undefined && removedSet.has(current.parentWorkspaceId)))
        ) {
          return null;
        }
        if (current.kind === "hand_off" && removedThreadIds.has(current.threadId)) {
          return null;
        }
        return current;
      });

      if (removedSet.size === 0) return;

      const fallbackWorkspaceId =
        (preferredProjectId
          ? remainingWorkspaces.find((w) => w.project_id === preferredProjectId)?.id
          : undefined) ??
        remainingWorkspaces[0]?.id ??
        null;

      setActiveWorkspaceId((current) => {
        if (current && removedSet.has(current)) {
          return fallbackWorkspaceId;
        }
        return current;
      });

      if (activeWorkspaceIdRef.current && removedSet.has(activeWorkspaceIdRef.current)) {
        setComposingNewThread(false);
      }

      setActiveThreadByWs((prev) => {
        let changed = false;
        const next: Record<WorkspaceId, ThreadId> = {};
        for (const [wsId, threadId] of Object.entries(prev)) {
          if (removedSet.has(wsId)) {
            changed = true;
          } else {
            next[wsId] = threadId;
          }
        }
        return changed ? next : prev;
      });

      setPrevJumpOrigin((prev) => (prev && removedSet.has(prev.workspaceId) ? null : prev));
      setDiffReview((prev) => (prev && removedSet.has(prev.workspaceId) ? null : prev));
      setDiffReviewOrigin((prev) =>
        prev && (removedSet.has(prev.workspaceId) || (prev.threadId && removedThreadIds.has(prev.threadId)))
          ? null
          : prev,
      );
      setPendingTurnJump((prev) =>
        prev && (removedSet.has(prev.workspaceId) || removedThreadIds.has(prev.threadId)) ? null : prev,
      );

      if (removedThreadIds.size > 0) {
        const prevEvents = eventsByThreadIdRef.current;
        let changed = false;
        const nextEvents: Record<ThreadId, ThreadEvent[]> = {};
        const notifiedIds: ThreadId[] = [];
        for (const [threadId, events] of Object.entries(prevEvents)) {
          if (removedThreadIds.has(threadId)) {
            changed = true;
            notifiedIds.push(threadId);
          } else {
            nextEvents[threadId] = events;
          }
        }
        if (changed) {
          eventsByThreadIdRef.current = nextEvents;
          notifyThreadEventListeners(notifiedIds);
        }

        for (const tid of removedThreadIds) {
          threadScrollTopsRef.current.delete(tid);
          markReadSentSeqRef.current.delete(tid);
          pendingDeltaQueueRef.current.delete(tid);
        }
      }

      // Prune per-thread and per-workspace drafts & pending sends for removed targets.
      const prevDrafts = draftsByKeyRef.current;
      let draftsChanged = false;
      const nextDrafts: Record<string, ThreadDraftState> = {};
      for (const [k, v] of Object.entries(prevDrafts)) {
        const wsMatch = k.startsWith("new:") && removedSet.has(k.slice(4));
        const thrMatch = k.startsWith("thread:") && removedThreadIds.has(k.slice(7));
        if (wsMatch || thrMatch) {
          draftsChanged = true;
        } else {
          nextDrafts[k] = v;
        }
      }
      if (draftsChanged) {
        draftsByKeyRef.current = nextDrafts;
        setDraftsByKey(nextDrafts);
      }

      const prevPendingThreads = pendingSendsByThreadIdRef.current;
      let ptChanged = false;
      const nextPendingThreads: Record<ThreadId, PendingTurnSend> = {};
      for (const [tid, pending] of Object.entries(prevPendingThreads)) {
        if (removedThreadIds.has(tid)) {
          ptChanged = true;
        } else {
          nextPendingThreads[tid] = pending;
        }
      }
      if (ptChanged) {
        pendingSendsByThreadIdRef.current = nextPendingThreads;
        setPendingSendsByThreadId(nextPendingThreads);
      }

      const prevPendingWs = pendingNewSendByWsRef.current;
      let pwChanged = false;
      const nextPendingWs: Record<WorkspaceId, PendingTurnSend> = {};
      for (const [wsId, pending] of Object.entries(prevPendingWs)) {
        if (removedSet.has(wsId)) {
          pwChanged = true;
        } else {
          nextPendingWs[wsId] = pending;
        }
      }
      if (pwChanged) {
        pendingNewSendByWsRef.current = nextPendingWs;
        setPendingNewSendByWs(nextPendingWs);
      }
    },
    [notifyThreadEventListeners],
  );

  const removeWorkspace = useCallback(
    async (
      workspaceId: WorkspaceId,
      removeMode: RemoveMode,
      childPolicy: WorkspaceChildPolicy,
    ) => {
      const targetWs = workspacesRef.current.find((w) => w.id === workspaceId) ?? null;
      const lockKeys = [
        `ws:${workspaceId}`,
        ...(childPolicy === "remove_children"
          ? collectDescendantWorkspaces(workspaceId, workspacesRef.current).map(
              (d) => `ws:${d.id}`,
            )
          : []),
      ];
      const projectLockKey = targetWs ? `proj:${targetWs.project_id}` : null;
      if (
        (projectLockKey && inFlightRemovalsRef.current.has(projectLockKey)) ||
        lockKeys.some((k) => inFlightRemovalsRef.current.has(k))
      ) {
        throw new Error("Removal is already in progress for this workspace.");
      }
      for (const k of lockKeys) inFlightRemovalsRef.current.add(k);

      try {
        const res = await transport.call(METHOD_WORKSPACE_REMOVE, {
          workspace_id: workspaceId,
          remove_mode: removeMode,
          child_policy: childPolicy,
        });

        const removedSet = new Set(res.removed_workspace_ids);
        const detachedSet = new Set(res.detached_child_ids);
        const removedThreadIds = new Set(
          threadsRef.current.filter((t) => removedSet.has(t.workspace_id)).map((t) => t.id),
        );
        const preferredProjectId = targetWs?.project_id ?? null;

        let remainingWorkspaces: Workspace[];
        let refreshError: string | null = null;
        try {
          const core = await refreshCore();
          remainingWorkspaces = core.workspaces;
        } catch (err) {
          refreshError = err instanceof Error ? err.message : "unknown error";
          // Bump `coreEpochRef` without advancing `lastAppliedCoreEpochRef` so any pre-removal
          // read discards its stale snapshot and converges to authoritative daemon state.
          coreEpochRef.current += 1;
          remainingWorkspaces = workspacesRef.current
            .filter((w) => !removedSet.has(w.id))
            .map((w) => (detachedSet.has(w.id) ? { ...w, parent_workspace_id: null } : w));
          workspacesRef.current = remainingWorkspaces;
          threadsRef.current = threadsRef.current.filter((t) => !removedSet.has(t.workspace_id));
          setWorkspaces((prev) =>
            prev
              .filter((w) => !removedSet.has(w.id))
              .map((w) => (detachedSet.has(w.id) ? { ...w, parent_workspace_id: null } : w)),
          );
          setThreads((prev) => prev.filter((t) => !removedSet.has(t.workspace_id)));
        }

        cleanupRemovedWorkspaceSelection(
          res.removed_workspace_ids,
          removedThreadIds,
          remainingWorkspaces,
          preferredProjectId,
        );

        const actionLabel =
          targetWs !== null &&
          targetWs.vcs_kind !== "git_worktree" &&
          res.removed_workspace_ids.length === 1
            ? `Unregistered workspace ${targetWs.name}`
            : res.removed_workspace_ids.length === 1
              ? `Removed workspace ${targetWs?.name ?? workspaceId}`
              : `Removed ${res.removed_workspace_ids.length} workspaces`;

        notify(
          refreshError
            ? `${actionLabel}, but failed to refresh lists: ${refreshError}`
            : res.detached_child_ids.length > 0
              ? `${actionLabel} (detached ${res.detached_child_ids.length} child workspace(s))`
              : actionLabel,
        );

        return res;
      } finally {
        for (const k of lockKeys) inFlightRemovalsRef.current.delete(k);
      }
    },
    [transport, refreshCore, cleanupRemovedWorkspaceSelection, notify],
  );

  const removeProject = useCallback(
    async (projectId: ProjectId, removeMode: RemoveMode) => {
      const targetProject = projectsRef.current.find((p) => p.id === projectId) ?? null;
      const lockKeys = [
        `proj:${projectId}`,
        ...workspacesRef.current
          .filter((w) => w.project_id === projectId)
          .map((w) => `ws:${w.id}`),
      ];
      if (lockKeys.some((k) => inFlightRemovalsRef.current.has(k))) {
        throw new Error("Removal is already in progress for this project.");
      }
      for (const k of lockKeys) inFlightRemovalsRef.current.add(k);

      try {
        const res = await transport.call(METHOD_PROJECT_REMOVE, {
          project_id: projectId,
          remove_mode: removeMode,
        });

        const removedSet = new Set(res.removed_workspace_ids);
        const removedThreadIds = new Set(
          threadsRef.current.filter((t) => removedSet.has(t.workspace_id)).map((t) => t.id),
        );

        let remainingWorkspaces: Workspace[];
        let refreshError: string | null = null;
        try {
          const core = await refreshCore();
          remainingWorkspaces = core.workspaces;
        } catch (err) {
          refreshError = err instanceof Error ? err.message : "unknown error";
          coreEpochRef.current += 1;
          projectsRef.current = projectsRef.current.filter((p) => p.id !== res.project_id);
          setProjects((prev) => prev.filter((p) => p.id !== res.project_id));
          remainingWorkspaces = workspacesRef.current.filter(
            (w) => !removedSet.has(w.id) && w.project_id !== res.project_id,
          );
          workspacesRef.current = remainingWorkspaces;
          threadsRef.current = threadsRef.current.filter((t) => !removedSet.has(t.workspace_id));
          setWorkspaces((prev) =>
            prev.filter((w) => !removedSet.has(w.id) && w.project_id !== res.project_id),
          );
          setThreads((prev) => prev.filter((t) => !removedSet.has(t.workspace_id)));
        }

        cleanupRemovedWorkspaceSelection(
          res.removed_workspace_ids,
          removedThreadIds,
          remainingWorkspaces,
          null,
          res.project_id,
        );

        const projLabel = targetProject?.name ?? projectId;
        notify(
          refreshError
            ? `Removed project ${projLabel}, but failed to refresh lists: ${refreshError}`
            : `Removed project ${projLabel}`,
        );

        return res;
      } finally {
        for (const k of lockKeys) inFlightRemovalsRef.current.delete(k);
      }
    },
    [transport, refreshCore, cleanupRemovedWorkspaceSelection, notify],
  );

  const connectSshHost = useCallback(
    async (aliasOrSpec: string, onStage?: (stageIndex: number, label: string) => void) => {
      if (!transport.extensions) {
        throw new Error(
          "SSH remote host bootstrap requires Gate 4 extensions (not yet in Gate 1 harnd)",
        );
      }
      const env = await transport.extensions.connectSshHost(aliasOrSpec, onStage);
      await refreshCoreLists();
      notify(`Connected ${env.label} (${env.arch})`);
    },
    [transport, refreshCoreLists, notify],
  );

  const setEnvironmentStatus = useCallback(
    async (envId: EnvironmentId, status: EnvironmentConnectionState) => {
      if (!transport.extensions) {
        if (envId === "local" && status === "online") {
          retryConnection();
        } else {
          notify("Remote environment controls require Gate 4 extensions");
        }
        return;
      }
      await transport.extensions.setEnvironmentStatus(envId, status);
      await refreshCoreLists();
      if (status === "online") {
        const maxSeq: EventSeq = Object.values(eventsByThreadIdRef.current).reduce(
          (acc, list) => Math.max(acc, list[list.length - 1]?.seq ?? 0),
          0,
        );
        await transport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, { after_seq: maxSeq });
        notify(`Reconnected ${envId} and resynced events`);
      } else {
        notify(`${envId} disconnected: remote harnd remains running`);
      }
    },
    [transport, refreshCoreLists, notify, retryConnection],
  );

  const createDiffAnnotation = useCallback(
    async (input: CreateDiffAnnotationInput): Promise<DiffAnnotation> => {
      const targetWsId = input.workspaceId ?? activeWorkspaceIdRef.current;
      if (!targetWsId) {
        throw new Error("Select a workspace before creating a review note");
      }
      const callTransport = transport;
      const res = await callTransport.call(METHOD_ANNOTATION_CREATE, {
        workspace_id: targetWsId,
        file_path: input.filePath,
        side: input.side,
        scope: input.scope,
        start_line: input.startLine,
        end_line: input.endLine,
        hunk_fingerprint: input.hunkFingerprint ?? null,
        body_md: input.bodyMd,
      });

      applyCommittedAnnotationMutation(targetWsId, callTransport, (prev) => {
        const withoutDup = prev.filter((item) => item.id !== res.annotation.id);
        return sortAnnotations([...withoutDup, res.annotation]);
      });
      const rangeLabel =
        res.annotation.end_line !== res.annotation.start_line
          ? `${res.annotation.start_line}-${res.annotation.end_line}`
          : `${res.annotation.start_line}`;
      notify(`Anchored note on ${res.annotation.file_path}:${rangeLabel}`);
      return res.annotation;
    },
    [transport, applyCommittedAnnotationMutation, notify],
  );

  const updateDiffAnnotation = useCallback(
    async (input: UpdateDiffAnnotationInput): Promise<DiffAnnotation> => {
      const callTransport = transport;
      const res = await callTransport.call(METHOD_ANNOTATION_UPDATE, {
        annotation_id: input.annotationId,
        body_md: input.bodyMd ?? null,
        status: input.status ?? null,
        start_line: input.startLine ?? null,
        end_line: input.endLine ?? null,
        hunk_fingerprint: input.hunkFingerprint ?? null,
      });
      applyCommittedAnnotationMutation(res.annotation.workspace_id, callTransport, (prev) =>
        sortAnnotations(
          prev.map((item) => (item.id === res.annotation.id ? res.annotation : item)),
        ),
      );
      notify(
        input.status === "resolved"
          ? "Marked note resolved"
          : input.status === "open"
            ? "Reopened review note"
            : "Updated review note",
      );
      return res.annotation;
    },
    [transport, applyCommittedAnnotationMutation, notify],
  );

  const deleteDiffAnnotation = useCallback(
    async (annotationId: AnnotationId): Promise<void> => {
      const targetWsId = activeWorkspaceIdRef.current;
      const callTransport = transport;
      await callTransport.call(METHOD_ANNOTATION_DELETE, { annotation_id: annotationId });
      if (targetWsId) {
        applyCommittedAnnotationMutation(targetWsId, callTransport, (prev) =>
          prev.filter((item) => item.id !== annotationId),
        );
      }
      notify("Deleted review note");
    },
    [transport, applyCommittedAnnotationMutation, notify],
  );

  const sendAnnotationsBatch = useCallback(
    async (input: SendAnnotationsBatchInput) => {
      const targetWsId = input.workspaceId ?? activeWorkspaceIdRef.current;
      if (!targetWsId) {
        throw new Error("Select a workspace before sending review notes");
      }
      if (inFlightBatchSendByWsRef.current.has(targetWsId)) {
        throw new Error("Sending review notes is already in progress for this workspace.");
      }
      inFlightBatchSendByWsRef.current.add(targetWsId);
      const callTransport = transport;
      const startThreadId = activeThreadIdRef.current;
      try {
        const res = await callTransport.call(METHOD_ANNOTATION_SEND_BATCH, {
          workspace_id: targetWsId,
          annotation_ids: input.annotationIds,
          target_thread_id: input.targetThreadId,
          extra_note: input.extraNote?.trim() ? input.extraNote.trim() : null,
        });

        // Batch is committed and turn dispatched; advance commit watermark so older in-flight
        // reads cannot regress state, and silently reconcile with the visible pane policy.
        const wasLoaded = annLoadedWsRef.current === targetWsId;
        const updatedById = new Map(res.annotations.map((ann) => [ann.id, ann]));
        applyCommittedAnnotationMutation(targetWsId, callTransport, (prev) =>
          sortAnnotations(prev.map((ann) => updatedById.get(ann.id) ?? ann)),
        );
        if (
          wasLoaded &&
          activeTransportRef.current === callTransport &&
          activeWorkspaceIdRef.current === targetWsId
        ) {
          void refreshAnnotationsSilent(
            targetWsId,
            callTransport,
            isDiffPaneVisibleRef.current ? "live" : "skip",
          );
        }
        // Do not hijack navigation if the user switched workspaces, switched threads, or opened
        // a new-thread draft while `annotation.send_batch` was in flight.
        if (
          activeTransportRef.current === callTransport &&
          activeWorkspaceIdRef.current === targetWsId &&
          !composingNewThreadRef.current &&
          activeThreadIdRef.current === startThreadId
        ) {
          if (startThreadId && input.targetThreadId !== startThreadId && !diffReviewOriginRef.current) {
            const startThread = threadsRef.current.find((t) => t.id === startThreadId);
            setDiffReviewOrigin({
              workspaceId: targetWsId,
              threadId: startThreadId,
              threadTitle: startThread?.title,
              composingNewThread: false,
              scrollTop: threadScrollTopsRef.current.get(startThreadId),
            });
          }
          selectThreadInternal(targetWsId, input.targetThreadId, {
            fromFocusJump: false,
            preserveDiffReviewOrigin: true,
          });
        }
        notify(`Sent ${res.sent_count} review ${res.sent_count === 1 ? "note" : "notes"} to thread`);
        return res;
      } catch (err) {
        if (
          err instanceof HarnRpcError &&
          (err.code === RPC_CODE_ANNOTATION_DETACHED ||
            err.structuredKind?.kind === "annotation_detached") &&
          activeTransportRef.current === callTransport &&
          activeWorkspaceIdRef.current === targetWsId
        ) {
          await fetchDiffAndAnnotations(targetWsId, diffScopeRef.current, callTransport, {
            silent: true,
          });
        }
        throw err;
      } finally {
        inFlightBatchSendByWsRef.current.delete(targetWsId);
      }
    },
    [
      transport,
      applyCommittedAnnotationMutation,
      refreshAnnotationsSilent,
      selectThreadInternal,
      notify,
      fetchDiffAndAnnotations,
    ],
  );

  const handOffThread = useCallback(
    async (req: HandOffRequest) => {
      if (!transport.extensions) {
        throw new Error(
          "Tab Hand Off requires Gate 3b extensions (not yet implemented in Gate 1 harnd)",
        );
      }
      const outcome = await transport.extensions.handOffThread(req);
      await refreshCoreLists();
      selectThread(outcome.workspace.id, outcome.thread.id);
      notify(`Hand Off ready (mode reset to ${outcome.effectivePermissionMode})`);
    },
    [transport, refreshCoreLists, selectThread, notify],
  );

  const adjustMemoryLimit = useCallback(
    async (workspaceId: WorkspaceId, limitMb: number) => {
      if (!transport.extensions) {
        notify("Workspace cgroups v2 cap updates require Gate 2a extensions");
        return;
      }
      await transport.extensions.setWorkspaceMemoryLimit(workspaceId, limitMb);
      await refreshCoreLists();
      notify(`Updated workspace cgroups v2 memory cap to ${limitMb} MiB`);
    },
    [transport, refreshCoreLists, notify],
  );

  const runAuxShellCommand = useCallback(
    async (command: string, paneId?: string) => {
      if (!transport.extensions) {
        const entry: ShellLogLine = {
          id: `sh_${Date.now()}_${Math.random()}`,
          command,
          output:
            "[gate-1] Embedded PTY terminal requires Gate 2b extensions (not yet available in Gate 1 harnd).",
        };
        panes.appendTerminalLog(entry, paneId);
        return;
      }
      if (!activeWorkspaceId) {
        notify("Select a workspace before running terminal commands");
        return;
      }
      const output = await transport.extensions.runAuxShellCommand(activeWorkspaceId, command);
      const entry: ShellLogLine = { id: `sh_${Date.now()}_${Math.random()}`, command, output };
      panes.appendTerminalLog(entry, paneId);
    },
    [activeWorkspaceId, transport, panes, notify],
  );

  const value: WorkbenchContextValue = {
    booted,
    transportMode: transport.mode,
    transportEndpoint: transport.endpoint ?? null,
    hasExtensions: Boolean(transport.extensions),
    connectionState,
    connectionError,
    retryConnection,
    theme,
    setTheme,
    toggleTheme,
    sidebarOpen,
    toggleSidebar,
    inspectorWidth: panes.inspectorWidth,
    setInspectorWidth: panes.setInspectorWidth,
    hello,
    systemStatus,
    focusCounts,
    environments,
    sshCandidates,
    projects,
    workspaces,
    providerInstances,
    providerHealthById,
    sessionModels,
    probeModel,
    threads,
    activeWorkspaceId,
    activeThreadId,
    activeWorkspace,
    activeThread,
    composingNewThread,
    prevJumpOrigin,
    inspectorOpen: panes.inspectorOpen,
    inspectorTab: panes.inspectorTab,
    sidePanes: panes.sidePanes,
    activePaneId: panes.activePaneId,
    diffReview,
    diffReviewOrigin,
    pendingTurnJump,
    setDiffReview,
    openDiffReview,
    returnFromDiffReview,
    jumpToThreadTurn,
    clearPendingTurnJump,
    clearPendingScrollRestore,
    diffScope,
    activeDiffResult,
    diffLoading,
    diffRefreshing,
    diffError,
    activeAnnotations,
    annotationsError,
    auxShellOpen: panes.auxShellOpen,
    auxShellLogs: panes.auxShellLogs,
    terminalLogsByPaneId: panes.terminalLogsByPaneId,
    activeDraftKey,
    composerDraft,
    composerChips,
    pendingSend,
    activeQueue: activeThread && !isEffectiveComposingNew ? queues[activeThread.id] : undefined,
    updateQueue,
    visualTurnKeys,
    loadedThreadIds,
    focusJumpNonce,
    pendingScrollRestore,
    activeModal,
    quotaPopoverOpen,
    toastMessage,
    selectWorkspace,
    selectThread,
    startNewThreadDraft,
    startNewThreadDraftWith,
    cancelNewThreadDraft,
    jumpNextFocus,
    returnToPrevOrigin,
    saveThreadScrollTop,
    getThreadScrollTop,
    confirmThreadOutcomeVisible,
    setInspectorOpen: panes.setInspectorOpen,
    setInspectorTab: panes.setInspectorTab,
    toggleInspector: panes.toggleInspector,
    openNewLauncherPane: panes.openNewLauncherPane,
    assignPaneKind: panes.assignPaneKind,
    selectSidePane: panes.selectSidePane,
    closeSidePane: panes.closeSidePane,
    setDiffScope,
    setAuxShellOpen: panes.setAuxShellOpen,
    toggleAuxShell: panes.toggleAuxShell,
    clearAuxShellLogs: panes.clearAuxShellLogs,
    setActiveModal,
    setQuotaPopoverOpen,
    notify,
    setComposerDraft,
    addComposerChip,
    removeComposerChip,
    updateComposerChipPayload,
    clearComposerChips,
    sendMessage,
    startThreadAndSend,
    cancelTurn,
    markThreadRead,
    resolveApproval,
    answerQuestion,
    createThread,
    updateThreadLocalConfig,
    addProject,
    removeProject,
    addProviderAccount,
    setProviderSystemPrompt,
    probeProviderHealth,
    refreshQuotas,
    listDirectory,
    registerLocalWorkspace,
    createWorkspace,
    removeWorkspace,
    refreshDiff,
    createDiffAnnotation,
    updateDiffAnnotation,
    deleteDiffAnnotation,
    sendAnnotationsBatch,
    connectSshHost,
    setEnvironmentStatus,
    handOffThread,
    adjustMemoryLimit,
    runAuxShellCommand,
  };

  return (
    <ThreadEventsContext.Provider value={threadEventsStore}>
      <WorkbenchContext.Provider value={value}>{children}</WorkbenchContext.Provider>
    </ThreadEventsContext.Provider>
  );
}

export function useWorkbench(): WorkbenchContextValue {
  const ctx = useContext(WorkbenchContext);
  if (!ctx) {
    throw new Error("useWorkbench must be used inside WorkbenchProvider");
  }
  return ctx;
}

const NOOP_SUBSCRIBE = () => () => {};
const EMPTY_SNAPSHOT = () => EMPTY_THREAD_EVENTS;

/**
 * Subscribes exclusively to the canonical event stream for a single thread so streaming
 * deltas never trigger re-renders outside the active stage.
 */
export function useThreadEvents(threadId: ThreadId | null): readonly ThreadEvent[] {
  const store = useContext(ThreadEventsContext);
  if (!store) {
    throw new Error("useThreadEvents must be used inside WorkbenchProvider");
  }
  const subscribe = useCallback(
    (onStoreChange: () => void) =>
      threadId ? store.subscribe(threadId, onStoreChange) : NOOP_SUBSCRIBE(),
    [store, threadId],
  );
  const getSnapshot = useCallback(
    () => (threadId ? store.getSnapshot(threadId) : EMPTY_SNAPSHOT()),
    [store, threadId],
  );
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}
