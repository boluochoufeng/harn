import type {
  CatalogChangedNotification,
  CatalogSnapshotNotification,
  FocusCounts,
  FocusCountsChangedNotification,
  ModelInfo,
  Project,
  ProviderInstance,
  QuotaUpdatedNotification,
  Thread,
  ThreadId,
  ThreadModelChangedNotification,
  ThreadQueue,
  ThreadQueueChangedNotification,
  ThreadStatusChangedNotification,
  Workspace,
} from "@/generated/protocol";

export interface CatalogState {
  projects: Project[];
  workspaces: Workspace[];
  threads: Thread[];
  providerInstances: ProviderInstance[];
  focusCounts: FocusCounts;
  sessionModels: Record<ThreadId, ModelInfo | null>;
  queues: Record<ThreadId, ThreadQueue>;
}

export function createInitialCatalogState(): CatalogState {
  return {
    projects: [],
    workspaces: [],
    threads: [],
    providerInstances: [],
    focusCounts: { needs_decision: 0, ready: 0, error: 0 },
    sessionModels: {},
    queues: {},
  };
}

function upsertById<T extends { id: string }>(list: readonly T[], item: T): T[] {
  const idx = list.findIndex((existing) => existing.id === item.id);
  if (idx < 0) return [...list, item];
  const next = list.slice();
  next[idx] = item;
  return next;
}

function omitKeys<V>(
  record: Readonly<Record<string, V>>,
  removedIds: ReadonlySet<string>,
): Record<string, V> {
  if (removedIds.size === 0) return record as Record<string, V>;
  let changed = false;
  const next: Record<string, V> = {};
  for (const [key, value] of Object.entries(record)) {
    if (removedIds.has(key)) {
      changed = true;
    } else {
      next[key] = value;
    }
  }
  return changed ? next : (record as Record<string, V>);
}

function computeFocusCounts(threads: readonly Thread[]): FocusCounts {
  let needs_decision = 0;
  let ready = 0;
  let error = 0;
  for (const t of threads) {
    if (t.status.state === "needs_decision") needs_decision += 1;
    else if (t.status.state === "ready") ready += 1;
    else if (t.status.state === "error") error += 1;
  }
  return { needs_decision, ready, error };
}

export function applyCatalogSnapshot(
  _state: CatalogState,
  snapshot: CatalogSnapshotNotification,
): CatalogState {
  const threads = [...snapshot.threads];
  return {
    projects: [...snapshot.projects],
    workspaces: [...snapshot.workspaces],
    threads,
    providerInstances: [...snapshot.provider_instances],
    focusCounts: computeFocusCounts(threads),
    sessionModels: {},
    queues: {},
  };
}

export function applyCatalogChanged(
  state: CatalogState,
  change: CatalogChangedNotification,
): CatalogState {
  switch (change.kind) {
    case "project_upserted":
      return {
        ...state,
        projects: upsertById(state.projects, change.project),
      };

    case "project_removed": {
      const removedWsSet = new Set(change.removed_workspace_ids);
      for (const ws of state.workspaces) {
        if (ws.project_id === change.project_id) {
          removedWsSet.add(ws.id);
        }
      }
      const removedThreadIds = new Set<ThreadId>();
      const threads = state.threads.filter((t) => {
        if (removedWsSet.has(t.workspace_id)) {
          removedThreadIds.add(t.id);
          return false;
        }
        return true;
      });
      return {
        ...state,
        projects: state.projects.filter((p) => p.id !== change.project_id),
        workspaces: state.workspaces.filter((w) => !removedWsSet.has(w.id)),
        threads,
        sessionModels: omitKeys(state.sessionModels, removedThreadIds),
        queues: omitKeys(state.queues, removedThreadIds),
      };
    }

    case "workspace_upserted":
      return {
        ...state,
        workspaces: upsertById(state.workspaces, change.workspace),
      };

    case "workspaces_removed": {
      const removedSet = new Set(change.removed_workspace_ids);
      const detachedSet = new Set(change.detached_child_ids);
      const removedThreadIds = new Set<ThreadId>();
      const workspaces = state.workspaces
        .filter((w) => !removedSet.has(w.id))
        .map((w) => (detachedSet.has(w.id) ? { ...w, parent_workspace_id: null } : w));
      const threads = state.threads.filter((t) => {
        if (removedSet.has(t.workspace_id)) {
          removedThreadIds.add(t.id);
          return false;
        }
        return true;
      });
      return {
        ...state,
        workspaces,
        threads,
        sessionModels: omitKeys(state.sessionModels, removedThreadIds),
        queues: omitKeys(state.queues, removedThreadIds),
      };
    }

    case "thread_upserted":
      return {
        ...state,
        threads: upsertById(state.threads, change.thread),
      };

    case "provider_instance_upserted":
      return {
        ...state,
        providerInstances: upsertById(state.providerInstances, change.instance),
      };

    case "provider_system_prompt_updated": {
      const idx = state.providerInstances.findIndex((i) => i.id === change.instance_id);
      if (idx < 0) return state;
      const providerInstances = state.providerInstances.slice();
      providerInstances[idx] = {
        ...providerInstances[idx]!,
        system_prompt_append: change.system_prompt_append,
        updated_at_ms: change.updated_at_ms,
      };
      return {
        ...state,
        providerInstances,
      };
    }
  }
}

export function applyThreadStatusChanged(
  state: CatalogState,
  notif: ThreadStatusChangedNotification,
): CatalogState {
  const idx = state.threads.findIndex((t) => t.id === notif.thread_id);
  if (idx < 0) return state;
  const threads = state.threads.slice();
  threads[idx] = { ...threads[idx]!, status: notif.status };
  return { ...state, threads };
}

export function applyQuotaUpdated(
  state: CatalogState,
  notif: QuotaUpdatedNotification,
): CatalogState {
  const idx = state.providerInstances.findIndex((i) => i.id === notif.provider_instance_id);
  if (idx < 0) return state;
  const providerInstances = state.providerInstances.slice();
  const previous = providerInstances[idx]!;
  providerInstances[idx] = {
    ...previous,
    quota_availability: notif.quota_availability,
    quota_snapshot: notif.quota_snapshot ?? previous.quota_snapshot,
    quota_updated_at_ms: notif.updated_at_ms ?? previous.quota_updated_at_ms,
  };
  return { ...state, providerInstances };
}

export function applyFocusCountsChanged(
  state: CatalogState,
  notif: FocusCountsChangedNotification,
): CatalogState {
  return {
    ...state,
    focusCounts: {
      needs_decision: notif.needs_decision,
      ready: notif.ready,
      error: notif.error,
    },
  };
}

export function applyThreadModelChanged(
  state: CatalogState,
  notif: ThreadModelChangedNotification,
): CatalogState {
  return {
    ...state,
    sessionModels: { ...state.sessionModels, [notif.thread_id]: notif.model },
  };
}

export function applyThreadQueueChanged(
  state: CatalogState,
  notif: Pick<ThreadQueueChangedNotification, "thread_id" | "queue">,
): CatalogState {
  const prev = state.queues[notif.thread_id];
  if (prev && prev.revision >= notif.queue.revision) return state;
  return {
    ...state,
    queues: { ...state.queues, [notif.thread_id]: notif.queue },
  };
}

export function applyLocalThreadConfig(
  state: CatalogState,
  threadId: ThreadId,
  patch: Partial<Pick<Thread, "provider_instance_id" | "model_id" | "permission_mode">>,
): CatalogState {
  const idx = state.threads.findIndex((t) => t.id === threadId);
  if (idx < 0) return state;
  const threads = state.threads.slice();
  threads[idx] = { ...threads[idx]!, ...patch };
  return { ...state, threads };
}
