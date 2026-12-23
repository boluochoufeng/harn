import {
  METHOD_THREAD_RECONCILE_REQUEST,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_SEND_MESSAGE,
  type EventAppendedNotification,
  type EventSeq,
  type MarkReadMode,
  type PromptAttachment,
  type ProviderInstanceId,
  type QueueAction,
  type StreamDelta,
  type StreamSnapshotItem,
  type Thread,
  type ThreadEvent,
  type ThreadId,
  type ThreadReconcileRequestParams,
  type ThreadReconcileRequestResult,
  type ThreadStreamDeltaNotification,
  type ThreadStreamSnapshotNotification,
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

export interface LiveThreadStream {
  turnId: TurnId;
  items: readonly StreamSnapshotItem[];
  updatedAtMs: number;
  /** Distinguishes authoritative snapshots from ordinary prefix extensions. */
  snapshotGen: number;
}

function streamItemKey(item: StreamDelta | StreamSnapshotItem): string {
  return item.kind === "tool_output"
    ? `tool_output:${item.tool_call_id}`
    : `${item.kind}:${item.item_id}`;
}

function applyStreamDeltas(
  previous: LiveThreadStream | undefined,
  batch: ThreadStreamDeltaNotification[],
): LiveThreadStream {
  const { turn_id: turnId } = batch[0]!;
  const items = new Map<string, StreamSnapshotItem>();
  if (previous?.turnId === turnId) {
    for (const item of previous.items) items.set(streamItemKey(item), item);
  }
  for (const { delta, created_at_ms } of batch) {
    const key = streamItemKey(delta);
    const current = items.get(key);
    switch (delta.kind) {
      case "assistant_message": {
        const message = current?.kind === delta.kind ? current : undefined;
        items.set(key, {
          kind: delta.kind,
          item_id: delta.item_id,
          started_at_ms: message?.started_at_ms ?? created_at_ms,
          phase: delta.phase ?? message?.phase,
          text: (message?.text ?? "") + delta.delta,
        });
        break;
      }
      case "reasoning": {
        const reasoning = current?.kind === delta.kind ? current : undefined;
        const parts = reasoning?.summary_parts.slice() ?? [];
        parts[delta.summary_index] = (parts[delta.summary_index] ?? "") + delta.delta;
        items.set(key, {
          kind: delta.kind,
          item_id: delta.item_id,
          started_at_ms: reasoning?.started_at_ms ?? created_at_ms,
          summary_parts: parts,
        });
        break;
      }
      case "tool_output": {
        const output = current?.kind === delta.kind ? current.output : "";
        items.set(key, {
          kind: delta.kind,
          tool_call_id: delta.tool_call_id,
          output: output + delta.delta,
          updated_at_ms: created_at_ms,
        });
        break;
      }
    }
  }
  return {
    turnId,
    items: [...items.values()],
    updatedAtMs: batch.at(-1)!.created_at_ms,
    snapshotGen: previous?.turnId === turnId ? previous.snapshotGen : 0,
  };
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
  hasWorkspace: (workspaceId: WorkspaceId) => boolean;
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
  private readonly eventsByThreadId: Record<ThreadId, ThreadEvent[]> = {};
  private readonly threadEventListeners = new Map<ThreadId, Set<() => void>>();
  private snapshotGen = 0;
  private liveStreamByThreadId: Record<ThreadId, LiveThreadStream> = {};
  private readonly pendingStreamDeltaQueue = new Map<ThreadId, ThreadStreamDeltaNotification[]>();
  // A terminal marker replaces the turn's item IDs for as long as we retain its history.
  private readonly completions = new Map<ThreadId, Map<TurnId, Set<string> | "terminal">>();
  private deltaFlushHandle: { kind: "raf" | "timeout"; id: number } | null = null;

  private readonly loadedThreadsByTransport = new WeakMap<RpcTransport, Set<ThreadId>>();
  private readonly loadingThreadsByTransport = new WeakMap<RpcTransport, Set<ThreadId>>();
  private readonly threadScrollTops = new Map<ThreadId, number>();
  private readonly markReadSentSeq = new Map<ThreadId, EventSeq>();

  // Retain only lost create/enqueue responses. Reconnect may verify them but must never repeat them.
  private readonly unresolved = new Map<string, {
    query: ThreadReconcileRequestParams;
    settle: (result: ThreadReconcileRequestResult) => void;
  }>();
  private readonly persistedLocalSendIds = new Set<string>();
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

  readonly getThreadLiveStreamSnapshot = (threadId: ThreadId): LiveThreadStream | null =>
    this.liveStreamByThreadId[threadId] ?? null;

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
    if (this.hasInFlightSend(queueKey) || this.unresolved.has(queueKey)) return false;
    if (!queueForTurn && (this.getPendingThreadSend(threadId) || this.hasInFlightSend(draftKey))) return false;

    const currentDraft = this.getDraft(draftKey);
    const rawText = textOverride ?? currentDraft.text;
    const chips = currentDraft.chips;
    const fullText = serializeComposerPrompt(rawText, chips);
    if (!fullText) return false;

    if (queueForTurn) {
      const requestId = crypto.randomUUID();
      this.addInFlightSend(queueKey);
      try {
        const ok = await this.host.updateQueue(threadId, this.host.getQueueRevision(threadId), {
          kind: "enqueue",
          client_request_id: requestId,
          turn_id: queueForTurn,
          message: {
            text: fullText,
            context: promptContext(rawText, chips),
            reasoning_effort: reasoningEffort?.trim() || undefined,
          },
        });
        const clearOriginal = () => this.updateDraft(draftKey, (draft) =>
          draft === currentDraft ? EMPTY_DRAFT : draft,
        );
        if (ok) {
          clearOriginal();
        } else if (this.host.hasThread(threadId)) {
          this.unresolved.set(queueKey, {
            query: {
              client_request_id: requestId,
              target: { kind: "enqueue", thread_id: threadId, turn_id: queueForTurn },
            },
            settle: (result) => {
              if (result.state === "enqueued") clearOriginal();
            },
          });
          await this.verifyWrite(queueKey, this.host.getTransport());
        }
        return ok;
      } finally {
        this.deleteInFlightSend(queueKey);
      }
    }

    const thread = this.host.findThread(threadId);
    const existingEvents = this.getThreadEventsSnapshot(threadId);
    // Bound the history fetch after a lost response to events newer than this submission.
    const baselineSeq = Math.max(
      this.maxKnownSeq,
      existingEvents[existingEvents.length - 1]?.seq ?? 0,
    );
    const pending: PendingTurnSend = {
      localId: crypto.randomUUID(),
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
      this.addInFlightSend(draftKey);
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
    if (this.hasInFlightSend(draftKey) || this.unresolved.has(draftKey)) return false;

    const currentDraft = this.getDraft(draftKey);
    const rawText = params.text ?? currentDraft.text;
    const chips = currentDraft.chips;
    const fullText = serializeComposerPrompt(rawText, chips);
    if (!fullText) return false;

    const trimmed = rawText.trim();
    const derivedTitle =
      trimmed.length > 0
        ? truncateCodePoints(trimmed, 26, "...")
        : chips[0]?.label || "New session";

    const localId = crypto.randomUUID();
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
      this.addInFlightSend(draftKey);
      this.updateDraft(draftKey, () => EMPTY_DRAFT);
      this.setPendingNewSend(params.workspaceId, pendingNew);
      if (pinnedEmptyComposing) {
        this.host.setComposingNewThread(true);
      }
    });

    const createId = crypto.randomUUID();
    let created: Thread;
    try {
      const res = await callTransport.call(METHOD_THREAD_CREATE, {
        client_request_id: createId,
        workspace_id: params.workspaceId,
        provider_instance_id: params.providerInstanceId,
        model_id: params.modelId ?? null,
        permission_mode: params.permissionMode ?? null,
        title: derivedTitle,
      });
      created = res.thread;
    } catch (err) {
      this.deleteInFlightSend(draftKey);
      this.host.notify(err instanceof Error ? err.message : "Failed to create thread");
      if (this.host.hasWorkspace(params.workspaceId)) {
        this.unresolved.set(draftKey, {
          query: {
            client_request_id: createId,
            target: { kind: "create", workspace_id: params.workspaceId },
          },
          settle: (result) => {
            if (this.state.pendingNewSendByWs[params.workspaceId]?.localId !== localId) return;
            this.clearPendingNewSend(params.workspaceId, localId);
            const recovered = result.state === "created" && this.host.hasThread(result.thread_id)
              ? result.thread_id : null;
            this.updateDraft(recovered ? threadDraftKey(recovered) : draftKey,
              (cur) => prependDraftContent(cur, pendingNew));
            if (this.host.getActiveWorkspaceId() === params.workspaceId) {
              if (recovered && (this.host.isComposingNewThread() || !this.host.getActiveThreadId())) {
                this.host.selectThread(params.workspaceId, recovered);
              } else if (pinnedEmptyComposing && !this.host.getActiveThreadId()) {
                this.host.setComposingNewThread(false);
              }
            }
          },
        });
        await this.verifyWrite(draftKey, this.host.getTransport());
      }
      return false;
    }

    const hasWorkspace = this.host.hasWorkspace(params.workspaceId);
    if (this.host.getTransport() !== callTransport || !hasWorkspace || !this.host.hasThread(created.id)) {
      this.host.batch(() => {
        this.deleteInFlightSend(draftKey);
        if (this.state.pendingNewSendByWs[params.workspaceId]?.localId !== localId) return;
        this.clearPendingNewSend(params.workspaceId, localId);
        if (hasWorkspace) {
          const key = this.host.hasThread(created.id) ? threadDraftKey(created.id) : draftKey;
          this.updateDraft(key, (cur) => prependDraftContent(cur, pendingNew));
        }
        this.host.notify("Connection or thread changed. Message was not sent.");
      });
      return false;
    }

    const createdDraftKey = threadDraftKey(created.id);
    const pendingOnThread: PendingTurnSend = {
      ...pendingNew,
      threadId: created.id,
      stage: "sending",
    };

    this.host.batch(() => {
      this.deleteInFlightSend(draftKey);
      this.addInFlightSend(createdDraftKey);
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

  verifyUnresolvedWrites(transport: RpcTransport): void {
    for (const key of this.unresolved.keys()) void this.verifyWrite(key, transport);
  }

  private async verifyWrite(key: string, transport: RpcTransport): Promise<void> {
    const write = this.unresolved.get(key);
    if (!write) return;
    let result: ThreadReconcileRequestResult;
    try {
      result = await transport.call(METHOD_THREAD_RECONCILE_REQUEST, write.query);
    } catch (error) {
      if (this.host.getTransport() === transport && this.unresolved.get(key) === write) {
        this.host.notify(error instanceof Error ? error.message : "Could not verify request");
      }
      return;
    }
    if (this.host.getTransport() !== transport || this.unresolved.get(key) !== write) return;
    if (result.state !== "not_committed" &&
        result.state !== (write.query.target.kind === "create" ? "created" : "enqueued")) return;
    this.host.batch(() => {
      this.unresolved.delete(key);
      write.settle(result);
      this.host.onStateChange();
    });
  }

  private async executePendingSendOnThread(pending: PendingTurnSend): Promise<boolean> {
    const threadId = pending.threadId;
    if (!threadId) return false;
    const draftKey = threadDraftKey(threadId);
    const callTransport = this.host.getTransport();

    try {
      const res = await callTransport.call(METHOD_THREAD_SEND_MESSAGE, {
        client_request_id: pending.localId,
        thread_id: threadId,
        text: pending.fullText,
        context: promptContext(pending.text, pending.chips),
        ...(pending.reasoningEffort ? { reasoning_effort: pending.reasoningEffort } : {}),
      });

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
            ev.payload.client_request_id === pending.localId,
        );

        if (alreadyInStream || this.isLocalSendPersisted(pending.localId)) {
          this.markLocalSendPersisted(pending.localId);
          this.clearPendingThreadSend(threadId, pending.localId);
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
      const hasPersistedLocally = () => {
        if (this.isLocalSendPersisted(pending.localId)) return true;
        return this.getThreadEventsSnapshot(threadId).some(
          (ev) =>
            ev.kind === "user_message" &&
            ev.seq > pending.baselineSeq &&
            ev.payload.client_request_id === pending.localId,
        );
      };

      // `harnd` may write an error response after persisting `user_message` before the client sees
      // the broadcast event. Query authoritative `thread.events` before deciding whether to restore.
      let persistedBeforeFailure = hasPersistedLocally();
      let verificationSucceeded = persistedBeforeFailure;
      if (!persistedBeforeFailure && this.host.getTransport() === callTransport) {
        try {
          let afterSeq = pending.baselineSeq;
          while (this.host.getTransport() === callTransport) {
            const res = await callTransport.call(METHOD_THREAD_EVENTS, {
              thread_id: threadId,
              cursor: { kind: "after", seq: afterSeq },
              limit: 50,
            });
            if (!this.host.hasThread(threadId)) return false;
            if (this.host.getTransport() !== callTransport) break;
            if (res.events.length) this.commitEvents(threadId, res.events);
            persistedBeforeFailure = hasPersistedLocally();
            if (persistedBeforeFailure || !res.has_more) {
              if (persistedBeforeFailure) {
                verificationSucceeded = true;
              } else {
                const receipt = await callTransport.call(METHOD_THREAD_RECONCILE_REQUEST, {
                  client_request_id: pending.localId,
                  target: { kind: "send_message", thread_id: threadId },
                });
                persistedBeforeFailure = receipt.state === "persisted";
                verificationSucceeded = persistedBeforeFailure || receipt.state === "not_committed";
              }
              break;
            }
            const lastSeq = res.events.at(-1)?.seq;
            if (lastSeq === undefined || lastSeq <= afterSeq) break;
            afterSeq = lastSeq;
          }
        } catch {
          verificationSucceeded = false;
        }
      }

      persistedBeforeFailure ||= hasPersistedLocally();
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

      if (!this.host.hasThread(threadId)) return false;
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

  hasInFlightSendForThread(threadId: ThreadId): boolean {
    const key = threadDraftKey(threadId);
    return this.inFlightSendKeys.has(key) || this.inFlightSendKeys.has(`queue:${key}`);
  }

  private hasInFlightSend(key: string): boolean {
    return this.inFlightSendKeys.has(key);
  }

  private addInFlightSend(key: string): void {
    if (this.inFlightSendKeys.has(key)) return;
    this.inFlightSendKeys.add(key);
    this.host.onStateChange();
  }

  private deleteInFlightSend(key: string): void {
    if (this.inFlightSendKeys.delete(key)) this.host.onStateChange();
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
    this.clearLiveStreams();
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
            cursor: { kind: "after", seq: afterSeq },
            limit: THREAD_EVENTS_PAGE_LIMIT,
          });
          if (!isCurrentTransport() || !this.host.hasThread(threadId)) return;
          if (res.events.length) this.commitEvents(threadId, res.events);
          if (!res.has_more) break;
          const lastSeq = res.events[res.events.length - 1]?.seq ?? afterSeq;
          if (lastSeq <= afterSeq) return;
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

  clearLiveStreams(): void {
    this.cancelScheduledDeltaFlush();
    this.pendingStreamDeltaQueue.clear();
    const changed = Object.keys(this.liveStreamByThreadId);
    this.liveStreamByThreadId = {};
    this.notifyThreadEventListeners(changed);
  }

  clearLiveStream(threadId: ThreadId): void {
    this.pendingStreamDeltaQueue.delete(threadId);
    if (this.liveStreamByThreadId[threadId]) {
      delete this.liveStreamByThreadId[threadId];
      this.notifyThreadEventListeners([threadId]);
    }
  }

  ingestStreamDelta(notif: ThreadStreamDeltaNotification): void {
    const { thread_id, turn_id, delta } = notif;
    const completed = this.completions.get(thread_id)?.get(turn_id);
    if (completed === "terminal" || completed?.has(streamItemKey(delta))) return;

    const queue = this.pendingStreamDeltaQueue.get(thread_id);
    if (queue?.[0]?.turn_id === turn_id) queue.push(notif);
    else this.pendingStreamDeltaQueue.set(thread_id, [notif]);
    this.scheduleDeltaFlush();
  }

  flushPendingDeltas(): void {
    this.cancelScheduledDeltaFlush();
    for (const [id, batch] of this.pendingStreamDeltaQueue) {
      this.pendingStreamDeltaQueue.delete(id);
      this.liveStreamByThreadId[id] = applyStreamDeltas(this.liveStreamByThreadId[id], batch);
      this.notifyThreadEventListeners([id]);
    }
  }

  ingestStreamSnapshot(notif: ThreadStreamSnapshotNotification): void {
    const { thread_id, turn_id, updated_at_ms } = notif;
    const completed = this.completions.get(thread_id)?.get(turn_id);
    if (completed === "terminal") return;
    const items = notif.items.filter((item) => !completed?.has(streamItemKey(item)));
    if (items.length === 0 && notif.items.length > 0) return;

    this.pendingStreamDeltaQueue.delete(thread_id);
    if (items.length > 0) {
      this.liveStreamByThreadId[thread_id] = {
        turnId: turn_id, items, updatedAtMs: updated_at_ms, snapshotGen: ++this.snapshotGen,
      };
    } else {
      delete this.liveStreamByThreadId[thread_id];
    }
    this.notifyThreadEventListeners([thread_id]);
  }

  ingestNotificationEvent(notif: EventAppendedNotification): void {
    const { workspace_id: _workspaceId, ...ev } = notif;
    this.commitEvents(ev.thread_id, [ev]);
  }

  private commitEvents(threadId: ThreadId, incoming: ThreadEvent[]): void {
    const existing = this.eventsByThreadId[threadId] ?? [];
    const merged = mergeEventsBatch(existing, incoming);
    if (merged === existing) return;
    this.eventsByThreadId[threadId] = merged;
    for (const ev of incoming) {
      this.observeSeq(ev.seq);
      this.pruneCompleted(ev);
    }
    this.notifyThreadEventListeners([threadId]);
    for (const ev of incoming) {
      if (ev.kind === "user_message") this.reconcileIncomingUserMessage(ev);
    }
  }

  private pruneCompleted(ev: ThreadEvent): void {
    const { thread_id, turn_id } = ev;
    if (!turn_id) return;
    let key: string | null = null;
    switch (ev.kind) {
      case "assistant_message":
      case "reasoning":
        key = `${ev.kind}:${ev.payload.item_id}`;
        break;
      case "tool_result":
        key = `tool_output:${ev.payload.tool_call_id}`;
        break;
      case "error":
        if (ev.payload.transient) return;
        break;
      case "turn_cancelled":
      case "turn_completed":
        break;
      default:
        return;
    }

    let turns = this.completions.get(thread_id);
    if (!turns) {
      turns = new Map();
      this.completions.set(thread_id, turns);
    }
    const completed = turns.get(turn_id);
    if (completed === "terminal") return;
    if (key === null) turns.set(turn_id, "terminal");
    else turns.set(turn_id, (completed ?? new Set<string>()).add(key));

    const queued = this.pendingStreamDeltaQueue.get(thread_id);
    if (queued?.[0]?.turn_id === turn_id) {
      const pending = key === null ? [] : queued.filter(({ delta }) => streamItemKey(delta) !== key);
      if (pending.length) this.pendingStreamDeltaQueue.set(thread_id, pending);
      else this.pendingStreamDeltaQueue.delete(thread_id);
    }
    const live = this.liveStreamByThreadId[thread_id];
    if (live?.turnId === turn_id) {
      const items = key === null ? [] : live.items.filter((item) => streamItemKey(item) !== key);
      if (!items.length) delete this.liveStreamByThreadId[thread_id];
      else if (items.length !== live.items.length) {
        this.liveStreamByThreadId[thread_id] = { ...live, items };
      }
    }
  }

  // Only a durable fence can prove absence, even after a complete history replay.
  restoreUnverifiedPendingSendIfAbsent(
    threadId: ThreadId,
    activeTransport: RpcTransport,
    thread: Thread | undefined,
  ): void {
    const unverified = this.state.pendingSendsByThreadId[threadId];
    if (!unverified?.unverifiedAfterDisconnect) return;
    const loadedSet = this.loadedThreadsByTransport.get(activeTransport);
    if (!loadedSet?.has(threadId)) return;

    if (!thread) return;
    void activeTransport.call(METHOD_THREAD_RECONCILE_REQUEST, {
      client_request_id: unverified.localId,
      target: { kind: "send_message", thread_id: threadId },
    }).then((receipt) => {
      if (this.host.getTransport() !== activeTransport ||
          this.getPendingThreadSend(threadId) !== unverified) return;
      if (receipt.state === "persisted") {
        this.recordVisualTurnIdentity(`turn:${receipt.turn_id}`, `seq:${receipt.event_seq}`, unverified.localId);
        this.clearPendingThreadSend(threadId, unverified.localId);
      } else if (receipt.state === "not_committed") {
        this.host.batch(() => {
          this.clearPendingThreadSend(threadId, unverified.localId);
          this.updateDraft(threadDraftKey(threadId), (cur) => prependDraftContent(cur, unverified));
        });
      }
    }).catch((error: unknown) => {
      if (this.host.getTransport() === activeTransport && this.getPendingThreadSend(threadId) === unverified) {
        this.host.notify(error instanceof Error ? error.message : "Could not verify send");
      }
    });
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
    markRead: (id: ThreadId, mode: MarkReadMode) => Promise<void>,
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
    let latestSeq: EventSeq | undefined;
    let newestTurn: TurnId | undefined;
    // Ready can precede its completion. Allow trailing metadata only for the same turn.
    for (let i = events.length - 1; i >= 0; i--) {
      const event = events[i]!;
      if (event.kind === "turn_completed") {
        if (newestTurn !== undefined && newestTurn !== event.payload.turn_id) return;
        latestSeq = event.seq;
        break;
      }
      if (
        event.kind === "user_message" || event.kind === "turn_started" ||
        event.kind === "worker_brief" || event.kind === "worker_wake"
      ) return;
      if (event.turn_id != null) {
        if (newestTurn !== undefined && newestTurn !== event.turn_id) return;
        newestTurn = event.turn_id;
      }
    }
    if (latestSeq === undefined || this.markReadSentSeq.get(threadId) === latestSeq) return;
    this.markReadSentSeq.set(threadId, latestSeq);
    void markRead(threadId, { kind: "visible_completion", completed_seq: latestSeq }).catch(() => {
      if (this.markReadSentSeq.get(threadId) === latestSeq) {
        this.markReadSentSeq.delete(threadId);
      }
    });
  }

  pruneToLiveThreads(liveIds: ReadonlySet<ThreadId>): void {
    const stale = new Set([
      ...Object.keys(this.eventsByThreadId),
      ...Object.keys(this.liveStreamByThreadId),
      ...this.pendingStreamDeltaQueue.keys(),
      ...this.completions.keys(),
      ...this.state.loadedThreadIds,
    ].filter((id) => !liveIds.has(id)));
    if (stale.size) this.pruneRemoved(new Set(), stale);
  }

  pruneRemoved(
    removedWorkspaceIds: ReadonlySet<WorkspaceId>,
    removedThreadIds: ReadonlySet<ThreadId>,
  ): void {
    for (const tid of removedThreadIds) this.unresolved.delete(`queue:${threadDraftKey(tid)}`);
    for (const ws of removedWorkspaceIds) this.unresolved.delete(newThreadDraftKey(ws));
    const patch: Partial<ThreadStreamSnapshot> = {};
    let remainingLoaded: Set<ThreadId> | undefined;
    const loaded = this.loadedThreadsByTransport.get(this.host.getTransport());
    if (removedThreadIds.size > 0) {
      for (const tid of removedThreadIds) {
        loaded?.delete(tid);
        if (this.state.loadedThreadIds.has(tid)) {
          remainingLoaded ??= new Set(this.state.loadedThreadIds);
          remainingLoaded.delete(tid);
        }
        delete this.eventsByThreadId[tid];
        delete this.liveStreamByThreadId[tid];
        this.completions.delete(tid);
        this.threadScrollTops.delete(tid);
        this.markReadSentSeq.delete(tid);
        this.pendingStreamDeltaQueue.delete(tid);
      }
      if (remainingLoaded) patch.loadedThreadIds = remainingLoaded;
      this.notifyThreadEventListeners(removedThreadIds);
    }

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
    if (ev.payload.client_request_id !== pending.localId) return;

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
