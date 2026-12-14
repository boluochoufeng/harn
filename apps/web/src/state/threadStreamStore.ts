import {
  METHOD_THREAD_CREATE,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_SEND_MESSAGE,
  type EventAppendedNotification,
  type EventSeq,
  type PromptAttachment,
  type ProviderInstanceId,
  type QueueAction,
  type Thread,
  type ThreadEvent,
  type ThreadId,
  type TurnId,
  type WorkspaceId,
} from "@/generated/protocol";
import { truncateCodePoints } from "@/lib/format";
import { promptContext, serializeComposerPrompt } from "@/lib/promptAttachments";
import type { RpcTransport } from "@/rpc";
import type { PendingTurnSend, PromptAttachmentDraft, ThreadDraftState } from "./types";

export const EMPTY_THREAD_EVENTS: readonly ThreadEvent[] = [];
export const EMPTY_DRAFT: ThreadDraftState = { text: "", chips: [] };

/** Page size for `thread.events` pagination (keeps each response well below `MAX_FRAME_BYTES`). */
const THREAD_EVENTS_PAGE_LIMIT = 200;

export function threadDraftKey(threadId: ThreadId): string {
  return `thread:${threadId}`;
}

export function newThreadDraftKey(workspaceId: WorkspaceId): string {
  return `new:${workspaceId}`;
}

function isStreamableDelta(ev: ThreadEvent): boolean {
  return (
    (ev.kind === "assistant_message" || ev.kind === "reasoning" || ev.kind === "tool_result") &&
    ev.payload.stage === "delta"
  );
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

export interface ThreadStreamHost {
  getTransport: () => RpcTransport;
  getActiveWorkspaceId: () => WorkspaceId | null;
  getActiveThreadId: () => ThreadId | null;
  isComposingNewThread: () => boolean;
  setComposingNewThread: (value: boolean) => void;
  findThread: (threadId: ThreadId) => Thread | undefined;
  hasThread: (threadId: ThreadId) => boolean;
  selectThread: (workspaceId: WorkspaceId, threadId: ThreadId) => void;
  getQueueRevision: (threadId: ThreadId) => number;
  updateQueue: (threadId: ThreadId, revision: number, action: QueueAction) => Promise<boolean>;
  batch: (fn: () => void) => void;
  notify: (message: string) => void;
  onStateChange: () => void;
}

export interface ThreadStreamSnapshot {
  loadedThreadIds: ReadonlySet<ThreadId>;
  draftsByKey: Record<string, ThreadDraftState>;
  pendingSendsByThreadId: Record<ThreadId, PendingTurnSend>;
  pendingNewSendByWs: Record<WorkspaceId, PendingTurnSend>;
  visualTurnKeys: Record<string, string>;
}

/**
 * Pure TypeScript store owning per-thread event streams, RAF delta batching, history pagination,
 * composer drafts/chips, optimistic pending turn sends, scroll positions, and mark-read dedup.
 *
 * Event stream updates notify ONLY the matching thread's subscribers so 60fps streaming deltas
 * never trigger re-renders in Sidebar, Inspector, or Composer.
 */
export class ThreadStreamStore {
  private eventsByThreadId: Record<ThreadId, ThreadEvent[]> = {};
  private readonly threadEventListeners = new Map<ThreadId, Set<() => void>>();
  private readonly pendingDeltaQueue = new Map<ThreadId, ThreadEvent[]>();
  private deltaFlushHandle: { kind: "raf" | "timeout"; id: number } | null = null;

  private readonly loadedThreadsByTransport = new WeakMap<RpcTransport, Set<ThreadId>>();
  private readonly loadingThreadsByTransport = new WeakMap<RpcTransport, Set<ThreadId>>();
  private readonly threadScrollTops = new Map<ThreadId, number>();
  private readonly markReadSentSeq = new Map<ThreadId, EventSeq>();

  private readonly persistedLocalSendIds = new Set<string>();
  private localSendSeq = 0;
  private readonly inFlightSendKeys = new Set<string>();
  private maxKnownSeq: EventSeq = 0;

  private state: ThreadStreamSnapshot = {
    loadedThreadIds: new Set<ThreadId>(),
    draftsByKey: {},
    pendingSendsByThreadId: {},
    pendingNewSendByWs: {},
    visualTurnKeys: {},
  };

  constructor(private readonly host: ThreadStreamHost) {}

  getState(): ThreadStreamSnapshot {
    return this.state;
  }

  readonly subscribeThreadEvents = (threadId: ThreadId, listener: () => void): (() => void) => {
    let set = this.threadEventListeners.get(threadId);
    if (!set) {
      set = new Set();
      this.threadEventListeners.set(threadId, set);
    }
    set.add(listener);
    return () => {
      const cur = this.threadEventListeners.get(threadId);
      if (!cur) return;
      cur.delete(listener);
      if (cur.size === 0) {
        this.threadEventListeners.delete(threadId);
      }
    };
  };

  readonly getThreadEventsSnapshot = (threadId: ThreadId): readonly ThreadEvent[] =>
    this.eventsByThreadId[threadId] ?? EMPTY_THREAD_EVENTS;

  observeSeq(seq: EventSeq): void {
    if (seq > this.maxKnownSeq) {
      this.maxKnownSeq = seq;
    }
  }

  getLatestObservedEventSeq(): EventSeq {
    return Object.values(this.eventsByThreadId).reduce(
      (acc, list) => Math.max(acc, list[list.length - 1]?.seq ?? 0),
      0,
    );
  }

  readonly sendMessage = async (
    threadId: ThreadId,
    textOverride?: string,
    reasoningEffort?: string,
    queueForTurn?: TurnId,
  ): Promise<boolean> => {
    const draftKey = threadDraftKey(threadId);
    const queueKey = `queue:${draftKey}`;
    if (this.hasInFlightSend(queueKey)) return false;
    if (!queueForTurn && this.hasInFlightSend(draftKey)) return false;

    const currentDraft = this.getDraft(draftKey);
    const rawText = textOverride ?? currentDraft.text;
    const chips = currentDraft.chips;
    const fullText = serializeComposerPrompt(rawText, chips);
    if (!fullText) return false;

    if (queueForTurn) {
      this.addInFlightSend(queueKey);
      try {
        const ok = await this.host.updateQueue(threadId, this.host.getQueueRevision(threadId), {
          kind: "enqueue",
          turn_id: queueForTurn,
          message: {
            text: fullText,
            context: promptContext(rawText, chips),
            reasoning_effort: reasoningEffort?.trim() || undefined,
          },
        });
        if (ok) {
          this.updateDraft(draftKey, (draft) =>
            draft === currentDraft ? EMPTY_DRAFT : draft,
          );
        }
        return ok;
      } finally {
        this.deleteInFlightSend(queueKey);
      }
    }

    this.addInFlightSend(draftKey);
    const thread = this.host.findThread(threadId);
    const existingEvents = this.getThreadEventsSnapshot(threadId);
    // Use the global DB high-water mark (`hello.latest_event_seq` + all observed seqs) so
    // still-paginating historical pages with an identical prompt text can never false-match.
    const baselineSeq = Math.max(
      this.maxKnownSeq,
      existingEvents[existingEvents.length - 1]?.seq ?? 0,
    );
    const pending: PendingTurnSend = {
      localId: this.nextLocalSendId(),
      workspaceId: thread?.workspace_id ?? this.host.getActiveWorkspaceId() ?? "",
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
    this.host.batch(() => {
      this.updateDraft(draftKey, () => EMPTY_DRAFT);
      this.setPendingThreadSend(threadId, pending);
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
    if (this.hasInFlightSend(draftKey)) return false;

    const currentDraft = this.getDraft(draftKey);
    const rawText = params.text ?? currentDraft.text;
    const chips = currentDraft.chips;
    const fullText = serializeComposerPrompt(rawText, chips);
    if (!fullText) return false;

    this.addInFlightSend(draftKey);
    const trimmed = rawText.trim();
    const derivedTitle =
      trimmed.length > 0
        ? truncateCodePoints(trimmed, 26, "...")
        : chips[0]?.label || "New session";

    const localId = this.nextLocalSendId();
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
      baselineSeq: this.maxKnownSeq,
    };

    const callTransport = this.host.getTransport();
    const pinnedEmptyComposing =
      this.host.getActiveWorkspaceId() === params.workspaceId &&
      !this.host.isComposingNewThread() &&
      !this.host.getActiveThreadId();

    // Clear new-thread draft and show local pending prompt immediately (zero white flash).
    // Keep `composingNewThread = true` across `thread.create` when starting on an empty workspace
    // so the pushed `thread_upserted` notification never briefly flashes away `pendingNewSend`.
    this.host.batch(() => {
      this.updateDraft(draftKey, () => EMPTY_DRAFT);
      this.setPendingNewSend(params.workspaceId, pendingNew);
      if (pinnedEmptyComposing) {
        this.host.setComposingNewThread(true);
      }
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
      this.deleteInFlightSend(draftKey);
      this.host.batch(() => {
        this.clearPendingNewSend(params.workspaceId, localId);
        this.updateDraft(draftKey, (cur) =>
          prependDraftContent(cur, { text: rawText, chips }),
        );
        if (
          pinnedEmptyComposing &&
          this.host.getActiveWorkspaceId() === params.workspaceId &&
          !this.host.getActiveThreadId()
        ) {
          this.host.setComposingNewThread(false);
        }
        this.host.notify(err instanceof Error ? err.message : "Failed to create thread");
      });
      return false;
    }

    const createdDraftKey = threadDraftKey(created.id);
    const pendingOnThread: PendingTurnSend = {
      ...pendingNew,
      threadId: created.id,
      stage: "sending",
    };

    this.deleteInFlightSend(draftKey);
    this.addInFlightSend(createdDraftKey);

    this.host.batch(() => {
      // Transfer follow-up draft edits typed during `thread.create` into the newly created thread.
      const followUpDraft = this.getDraft(draftKey);
      if (followUpDraft.text.length > 0 || followUpDraft.chips.length > 0) {
        this.updateDraft(createdDraftKey, () => followUpDraft);
        this.updateDraft(draftKey, () => EMPTY_DRAFT);
      }

      // Transfer pending send atomically with the SAME localId to the new thread before sending.
      this.clearPendingNewSend(params.workspaceId, localId);
      this.setPendingThreadSend(created.id, pendingOnThread);
      this.markThreadLoaded(created.id, callTransport);

      if (
        this.host.getActiveWorkspaceId() === params.workspaceId &&
        (this.host.isComposingNewThread() || !this.host.getActiveThreadId()) &&
        this.host.hasThread(created.id)
      ) {
        this.host.selectThread(params.workspaceId, created.id);
      }
    });

    return this.executePendingSendOnThread(pendingOnThread);
  };

  private async executePendingSendOnThread(pending: PendingTurnSend): Promise<boolean> {
    const threadId = pending.threadId;
    if (!threadId) return false;
    const draftKey = threadDraftKey(threadId);
    const callTransport = this.host.getTransport();

    try {
      const res = await callTransport.call(METHOD_THREAD_SEND_MESSAGE, {
        thread_id: threadId,
        text: pending.fullText,
        context: promptContext(pending.text, pending.chips),
        ...(pending.reasoningEffort ? { reasoning_effort: pending.reasoningEffort } : {}),
      });

      this.flushPendingDeltas(threadId);
      this.host.batch(() => {
        this.recordVisualTurnIdentity(
          `turn:${res.turn_id}`,
          `seq:${res.event_seq}`,
          pending.localId,
        );

        const currentEvents = this.getThreadEventsSnapshot(threadId);
        const alreadyInStream = currentEvents.some(
          (ev) =>
            ev.kind === "user_message" &&
            (ev.seq === res.event_seq || ev.turn_id === res.turn_id),
        );

        if (alreadyInStream || this.isLocalSendPersisted(pending.localId)) {
          this.markLocalSendPersisted(pending.localId);
          this.clearPendingThreadSend(threadId);
        } else {
          const curPending = this.getPendingThreadSend(threadId);
          if (curPending?.localId === pending.localId) {
            this.setPendingThreadSend(threadId, {
              ...curPending,
              reconciledTurnId: res.turn_id,
              reconciledEventSeq: res.event_seq,
            });
          }
        }
      });
      return true;
    } catch (err) {
      this.flushPendingDeltas(threadId);
      const hasPersistedLocally = () => {
        if (this.isLocalSendPersisted(pending.localId)) return true;
        return this.getThreadEventsSnapshot(threadId).some(
          (ev) =>
            ev.kind === "user_message" &&
            ev.seq > pending.baselineSeq &&
            ev.payload.text === pending.fullText,
        );
      };

      // `harnd` may write an error response after persisting `user_message` before the client sees
      // the broadcast event. Query authoritative `thread.events` before deciding whether to restore.
      let persistedBeforeFailure = hasPersistedLocally();
      let verificationSucceeded = persistedBeforeFailure;
      if (!persistedBeforeFailure && this.host.getTransport() === callTransport) {
        try {
          const verifyRes = await callTransport.call(METHOD_THREAD_EVENTS, {
            thread_id: threadId,
            after_seq: pending.baselineSeq > 0 ? pending.baselineSeq : null,
            limit: 50,
          });
          verificationSucceeded = true;
          if (this.host.getTransport() === callTransport && verifyRes.events.length > 0) {
            this.commitEventsMap(new Map([[threadId, verifyRes.events]]));
          }
          persistedBeforeFailure = hasPersistedLocally();
        } catch {
          verificationSucceeded = false;
        }
      }

      const errMessage = err instanceof Error ? err.message : "Failed to send message";

      if (!verificationSucceeded && !persistedBeforeFailure) {
        this.host.batch(() => {
          if (this.getPendingThreadSend(threadId)?.localId === pending.localId) {
            this.setPendingThreadSend(threadId, {
              ...pending,
              unverifiedAfterDisconnect: true,
            });
          }
          this.host.notify(errMessage);
        });
        return false;
      }

      this.host.batch(() => {
        this.clearPendingThreadSend(threadId, pending.localId);
        if (!persistedBeforeFailure) {
          this.updateDraft(draftKey, (cur) => prependDraftContent(cur, pending));
        }
        this.host.notify(errMessage);
      });
      return false;
    } finally {
      this.deleteInFlightSend(draftKey);
    }
  }

  private nextLocalSendId(): string {
    return `pending_${Date.now()}_${++this.localSendSeq}`;
  }

  private hasInFlightSend(key: string): boolean {
    return this.inFlightSendKeys.has(key);
  }

  private addInFlightSend(key: string): void {
    this.inFlightSendKeys.add(key);
  }

  private deleteInFlightSend(key: string): void {
    this.inFlightSendKeys.delete(key);
  }

  private isLocalSendPersisted(localId: string): boolean {
    return this.persistedLocalSendIds.has(localId);
  }

  private markLocalSendPersisted(localId: string): void {
    this.persistedLocalSendIds.add(localId);
  }

  private getPendingThreadSend(threadId: ThreadId): PendingTurnSend | undefined {
    return this.state.pendingSendsByThreadId[threadId];
  }

  getPendingThreadSendIds(): ThreadId[] {
    return Object.keys(this.state.pendingSendsByThreadId);
  }

  private setPendingThreadSend(threadId: ThreadId, entry: PendingTurnSend): void {
    this.patchState({
      pendingSendsByThreadId: { ...this.state.pendingSendsByThreadId, [threadId]: entry },
    });
  }

  private clearPendingThreadSend(threadId: ThreadId, expectedLocalId?: string): void {
    const cur = this.state.pendingSendsByThreadId[threadId];
    if (!cur || (expectedLocalId !== undefined && cur.localId !== expectedLocalId)) return;
    const next = { ...this.state.pendingSendsByThreadId };
    delete next[threadId];
    this.patchState({ pendingSendsByThreadId: next });
  }

  private setPendingNewSend(workspaceId: WorkspaceId, entry: PendingTurnSend): void {
    this.patchState({
      pendingNewSendByWs: { ...this.state.pendingNewSendByWs, [workspaceId]: entry },
    });
  }

  private clearPendingNewSend(workspaceId: WorkspaceId, expectedLocalId?: string): void {
    const cur = this.state.pendingNewSendByWs[workspaceId];
    if (!cur || (expectedLocalId !== undefined && cur.localId !== expectedLocalId)) return;
    const next = { ...this.state.pendingNewSendByWs };
    delete next[workspaceId];
    this.patchState({ pendingNewSendByWs: next });
  }

  private recordVisualTurnIdentity(turnKey: string, seqKey: string, localId: string): void {
    this.patchState({
      visualTurnKeys: {
        ...this.state.visualTurnKeys,
        [turnKey]: localId,
        [seqKey]: localId,
      },
    });
  }

  private markThreadLoaded(threadId: ThreadId, targetTransport: RpcTransport): void {
    getOrCreateTransportSet(this.loadedThreadsByTransport, targetTransport).add(threadId);
    if (this.state.loadedThreadIds.has(threadId)) return;
    const next = new Set(this.state.loadedThreadIds);
    next.add(threadId);
    this.patchState({ loadedThreadIds: next });
  }

  clearTransportLoadState(transport: RpcTransport): void {
    this.loadedThreadsByTransport.delete(transport);
    this.loadingThreadsByTransport.delete(transport);
  }

  resetSession(): void {
    this.cancelScheduledDeltaFlush();
    this.pendingDeltaQueue.clear();
    this.markReadSentSeq.clear();
    if (this.state.loadedThreadIds.size > 0) {
      this.patchState({ loadedThreadIds: new Set<ThreadId>() });
    }
  }

  loadThreadHistory(
    threadId: ThreadId,
    fetchTransport: RpcTransport,
    isCurrentTransport: () => boolean,
    onLoaded: () => void,
  ): void {
    const loadedSet = getOrCreateTransportSet(this.loadedThreadsByTransport, fetchTransport);
    const loadingSet = getOrCreateTransportSet(this.loadingThreadsByTransport, fetchTransport);
    if (loadedSet.has(threadId) || loadingSet.has(threadId)) return;

    loadingSet.add(threadId);
    void (async () => {
      try {
        let afterSeq = 0;
        while (true) {
          const res = await fetchTransport.call(METHOD_THREAD_EVENTS, {
            thread_id: threadId,
            after_seq: afterSeq > 0 ? afterSeq : null,
            limit: THREAD_EVENTS_PAGE_LIMIT,
          });
          if (!isCurrentTransport()) return;
          if (res.events.length === 0) break;

          this.commitEventsMap(new Map([[threadId, res.events]]));
          const lastSeq = res.events[res.events.length - 1]?.seq ?? afterSeq;
          if (lastSeq <= afterSeq) break;
          afterSeq = lastSeq;
        }

        if (isCurrentTransport()) {
          this.markThreadLoaded(threadId, fetchTransport);
          onLoaded();
        }
      } catch {
        // Leave unloaded so returning to the thread or reconnecting can retry.
      } finally {
        loadingSet.delete(threadId);
      }
    })();
  }

  ingestNotificationEvent(notif: EventAppendedNotification): void {
    const { workspace_id: _workspaceId, ...ev } = notif;
    if (isStreamableDelta(ev)) {
      const bucket = this.pendingDeltaQueue.get(ev.thread_id);
      if (bucket) {
        bucket.push(ev);
      } else {
        this.pendingDeltaQueue.set(ev.thread_id, [ev]);
      }
      this.scheduleDeltaFlush();
    } else {
      // Non-delta, decision, and terminal events flush queued deltas for this thread atomically.
      const queued = this.pendingDeltaQueue.get(ev.thread_id);
      if (queued) {
        this.pendingDeltaQueue.delete(ev.thread_id);
        if (this.pendingDeltaQueue.size === 0) {
          this.cancelScheduledDeltaFlush();
        }
      }
      const batch = queued ? [...queued, ev] : [ev];
      this.commitEventsMap(new Map([[ev.thread_id, batch]]));
    }
  }

  flushPendingDeltas(onlyThreadId?: ThreadId): void {
    if (this.pendingDeltaQueue.size === 0) return;

    if (onlyThreadId) {
      const list = this.pendingDeltaQueue.get(onlyThreadId);
      if (!list || list.length === 0) return;
      this.pendingDeltaQueue.delete(onlyThreadId);
      if (this.pendingDeltaQueue.size === 0) {
        this.cancelScheduledDeltaFlush();
      }
      this.commitEventsMap(new Map([[onlyThreadId, list]]));
      return;
    }

    this.cancelScheduledDeltaFlush();
    const snapshot = new Map(this.pendingDeltaQueue);
    this.pendingDeltaQueue.clear();
    this.commitEventsMap(snapshot);
  }

  private commitEventsMap(updates: Map<ThreadId, ThreadEvent[]>): void {
    if (updates.size === 0) return;
    const prev = this.eventsByThreadId;
    let next: Record<ThreadId, ThreadEvent[]> | null = null;
    const changedThreadIds: ThreadId[] = [];
    const incomingUserMessages: Extract<ThreadEvent, { kind: "user_message" }>[] = [];

    for (const [threadId, incoming] of updates.entries()) {
      for (const ev of incoming) {
        if (ev.seq > this.maxKnownSeq) {
          this.maxKnownSeq = ev.seq;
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
      this.eventsByThreadId = next;
      this.notifyThreadEventListeners(changedThreadIds);
    }
    for (const ev of incomingUserMessages) {
      this.reconcileIncomingUserMessage(ev);
    }
  }

  // Restore an unverified disconnected send only once full authoritative replay has completed
  // AND the thread is no longer mid-launch (`running` without a post-baseline terminal event).
  restoreUnverifiedPendingSendIfAbsent(
    threadId: ThreadId,
    activeTransport: RpcTransport,
    thread: Thread | undefined,
  ): void {
    const unverified = this.state.pendingSendsByThreadId[threadId];
    if (!unverified?.unverifiedAfterDisconnect) return;
    const loadedSet = this.loadedThreadsByTransport.get(activeTransport);
    if (!loadedSet?.has(threadId)) return;

    const isStillLaunching =
      thread?.status.state === "running" &&
      !(this.eventsByThreadId[threadId] ?? []).some(
        (ev) =>
          ev.seq > unverified.baselineSeq &&
          (ev.kind === "turn_cancelled" ||
            ev.kind === "turn_completed" ||
            (ev.kind === "error" && !ev.payload.transient)),
      );
    if (isStillLaunching) return;

    this.clearPendingThreadSend(threadId);
    this.updateDraft(threadDraftKey(threadId), (cur) => prependDraftContent(cur, unverified));
  }

  private getDraft(key: string): ThreadDraftState {
    return this.state.draftsByKey[key] ?? EMPTY_DRAFT;
  }

  private updateDraft(key: string, updater: (prev: ThreadDraftState) => ThreadDraftState): void {
    const prevEntry = this.state.draftsByKey[key] ?? EMPTY_DRAFT;
    const nextEntry = updater(prevEntry);
    if (nextEntry === prevEntry) return;
    this.patchState({
      draftsByKey: { ...this.state.draftsByKey, [key]: nextEntry },
    });
  }

  setDraftText(key: string, value: string | ((prev: string) => string)): void {
    this.updateDraft(key, (prev) => {
      const nextText = typeof value === "function" ? value(prev.text) : value;
      return nextText === prev.text ? prev : { ...prev, text: nextText };
    });
  }

  addChip(key: string, chip: PromptAttachmentDraft): void {
    const newChip: PromptAttachment = {
      ...chip,
      id: `chip_${Date.now()}_${Math.random()}`,
    };
    this.updateDraft(key, (prev) => ({
      ...prev,
      chips: [...prev.chips, newChip],
    }));
  }

  prefillDraft(key: string, prefill: { text?: string; chips?: PromptAttachmentDraft[] }): void {
    this.updateDraft(key, (prev) => ({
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

  removeChip(key: string, chipId: string): void {
    this.updateDraft(key, (prev) => ({
      ...prev,
      chips: prev.chips.filter((c) => c.id !== chipId),
    }));
  }

  updateChipPayload(key: string, chipId: string, payload: string): void {
    this.updateDraft(key, (prev) => ({
      ...prev,
      chips: prev.chips.map((c) => (c.id === chipId ? { ...c, payload } : c)),
    }));
  }

  clearChips(key: string): void {
    this.updateDraft(key, (prev) => (prev.chips.length === 0 ? prev : { ...prev, chips: [] }));
  }

  saveScrollTop(threadId: ThreadId, scrollTop: number): void {
    this.threadScrollTops.set(threadId, scrollTop);
  }

  getScrollTop(threadId: ThreadId): number | undefined {
    return this.threadScrollTops.get(threadId);
  }

  clearMarkRead(threadId: ThreadId): void {
    this.markReadSentSeq.delete(threadId);
  }

  confirmThreadOutcomeVisible(
    threadId: ThreadId,
    thread: Thread | undefined,
    isConnected: boolean,
    markRead: (id: ThreadId) => Promise<void>,
  ): void {
    if (!isConnected) return;
    if (
      typeof document !== "undefined" &&
      (document.visibilityState !== "visible" ||
        (typeof document.hasFocus === "function" && !document.hasFocus()))
    ) {
      return;
    }
    if (!thread || thread.status.state !== "ready") return;
    const events = this.eventsByThreadId[threadId] ?? [];
    const latestSeq = events[events.length - 1]?.seq ?? 0;
    if (
      this.markReadSentSeq.get(threadId) === latestSeq &&
      this.markReadSentSeq.has(threadId)
    ) {
      return;
    }
    this.markReadSentSeq.set(threadId, latestSeq);
    void markRead(threadId).catch(() => {
      if (this.markReadSentSeq.get(threadId) === latestSeq) {
        this.markReadSentSeq.delete(threadId);
      }
    });
  }

  pruneRemoved(
    removedWorkspaceIds: ReadonlySet<WorkspaceId>,
    removedThreadIds: ReadonlySet<ThreadId>,
  ): void {
    if (removedThreadIds.size > 0) {
      let eventsChanged = false;
      const nextEvents: Record<ThreadId, ThreadEvent[]> = {};
      const notifiedIds: ThreadId[] = [];
      for (const [threadId, events] of Object.entries(this.eventsByThreadId)) {
        if (removedThreadIds.has(threadId)) {
          eventsChanged = true;
          notifiedIds.push(threadId);
        } else {
          nextEvents[threadId] = events;
        }
      }
      if (eventsChanged) {
        this.eventsByThreadId = nextEvents;
        this.notifyThreadEventListeners(notifiedIds);
      }
      for (const tid of removedThreadIds) {
        this.threadScrollTops.delete(tid);
        this.markReadSentSeq.delete(tid);
        this.pendingDeltaQueue.delete(tid);
      }
    }

    const patch: Partial<ThreadStreamSnapshot> = {};

    let draftsChanged = false;
    const nextDrafts: Record<string, ThreadDraftState> = {};
    for (const [k, v] of Object.entries(this.state.draftsByKey)) {
      const wsMatch = k.startsWith("new:") && removedWorkspaceIds.has(k.slice(4));
      const thrMatch = k.startsWith("thread:") && removedThreadIds.has(k.slice(7));
      if (wsMatch || thrMatch) {
        draftsChanged = true;
      } else {
        nextDrafts[k] = v;
      }
    }
    if (draftsChanged) patch.draftsByKey = nextDrafts;

    let ptChanged = false;
    const nextPendingThreads: Record<ThreadId, PendingTurnSend> = {};
    for (const [tid, pending] of Object.entries(this.state.pendingSendsByThreadId)) {
      if (removedThreadIds.has(tid)) {
        ptChanged = true;
      } else {
        nextPendingThreads[tid] = pending;
      }
    }
    if (ptChanged) patch.pendingSendsByThreadId = nextPendingThreads;

    let pwChanged = false;
    const nextPendingWs: Record<WorkspaceId, PendingTurnSend> = {};
    for (const [wsId, pending] of Object.entries(this.state.pendingNewSendByWs)) {
      if (removedWorkspaceIds.has(wsId)) {
        pwChanged = true;
      } else {
        nextPendingWs[wsId] = pending;
      }
    }
    if (pwChanged) patch.pendingNewSendByWs = nextPendingWs;

    if (Object.keys(patch).length > 0) {
      this.patchState(patch);
    }
  }

  private patchState(patch: Partial<ThreadStreamSnapshot>): void {
    this.state = { ...this.state, ...patch };
    this.host.onStateChange();
  }

  private notifyThreadEventListeners(threadIds: Iterable<ThreadId>): void {
    for (const threadId of threadIds) {
      const listeners = this.threadEventListeners.get(threadId);
      if (!listeners) continue;
      for (const listener of listeners) {
        listener();
      }
    }
  }

  private reconcileIncomingUserMessage(ev: Extract<ThreadEvent, { kind: "user_message" }>): void {
    const pending = this.state.pendingSendsByThreadId[ev.thread_id];
    if (!pending || ev.seq <= pending.baselineSeq) return;
    const hasCanonicalId =
      pending.reconciledEventSeq != null || pending.reconciledTurnId != null;
    const matchesById =
      (pending.reconciledEventSeq != null && ev.seq === pending.reconciledEventSeq) ||
      (pending.reconciledTurnId != null && ev.turn_id === pending.reconciledTurnId);
    const matches = hasCanonicalId ? matchesById : ev.payload.text === pending.fullText;
    if (!matches) return;

    this.markLocalSendPersisted(pending.localId);
    const turnKey = ev.turn_id ? `turn:${ev.turn_id}` : `seq:${ev.seq}`;
    this.recordVisualTurnIdentity(turnKey, `seq:${ev.seq}`, pending.localId);
    this.clearPendingThreadSend(ev.thread_id);
  }

  private cancelScheduledDeltaFlush(): void {
    const handle = this.deltaFlushHandle;
    if (!handle) return;
    this.deltaFlushHandle = null;
    if (handle.kind === "raf" && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(handle.id);
    } else {
      clearTimeout(handle.id);
    }
  }

  private scheduleDeltaFlush(): void {
    if (this.deltaFlushHandle) return;
    if (typeof requestAnimationFrame === "function") {
      const id = requestAnimationFrame(() => {
        this.deltaFlushHandle = null;
        this.flushPendingDeltas();
      });
      this.deltaFlushHandle = { kind: "raf", id };
    } else {
      const id = window.setTimeout(() => {
        this.deltaFlushHandle = null;
        this.flushPendingDeltas();
      }, 16);
      this.deltaFlushHandle = { kind: "timeout", id };
    }
  }
}
