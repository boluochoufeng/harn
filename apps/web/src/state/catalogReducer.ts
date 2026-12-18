import { detachWorkers } from "@/lib/workerThreads";
import type {
  CatalogChangedNotification,
  CatalogSnapshotNotification,
  FocusCounts,
  FocusCountsChangedNotification,
  ModelInfo,
  Project,
  ProjectId,
  ProviderInstance,
  ProviderInstanceId,
  QuotaUpdatedNotification,
  Thread,
  ThreadId,
  ThreadModelChangedNotification,
  ThreadQueue,
  ThreadQueueChangedNotification,
  ThreadStatusChangedNotification,
  WorkerBatchSummary,
  Workspace,
  WorkspaceId,
} from "@/generated/protocol";

export interface CatalogState {
  projects: Project[];
  workspaces: Workspace[];
  threads: Thread[];
  providerInstances: ProviderInstance[];
  focusCounts: FocusCounts;
  sessionModels: Record<ThreadId, ModelInfo | null>;
  workerBatches: Record<ThreadId, WorkerBatchSummary[]>;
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
    workerBatches: {},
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

export interface CatalogRemovals {
  projectIds: ReadonlySet<ProjectId>;
  workspaceIds: ReadonlySet<WorkspaceId>;
  threadIds: ReadonlySet<ThreadId>;
  providerInstanceIds: ReadonlySet<ProviderInstanceId>;
  preferredProjectId: ProjectId | null;
}

export interface CatalogTransition {
  state: CatalogState;
  removed: CatalogRemovals;
}

const EMPTY_CATALOG_REMOVALS: CatalogRemovals = {
  projectIds: new Set(),
  workspaceIds: new Set(),
  threadIds: new Set(),
  providerInstanceIds: new Set(),
  preferredProjectId: null,
};

function removedIds<Id extends string>(
  previous: readonly { id: Id }[],
  next: readonly { id: Id }[],
): ReadonlySet<Id> {
  const removed = new Set(previous.map((item) => item.id));
  for (const item of next) removed.delete(item.id);
  return removed;
}

export function applyCatalogSnapshot(
  prevState: CatalogState,
  snapshot: CatalogSnapshotNotification,
): CatalogTransition {
  const threads = [...snapshot.threads];
  return {
    state: {
      projects: [...snapshot.projects],
      workspaces: [...snapshot.workspaces],
      threads,
      providerInstances: [...snapshot.provider_instances],
      focusCounts: computeFocusCounts(threads),
      sessionModels: {},
      queues: {},
      workerBatches: {},
    },
    removed: {
      projectIds: removedIds(prevState.projects, snapshot.projects),
      workspaceIds: removedIds(prevState.workspaces, snapshot.workspaces),
      threadIds: removedIds(prevState.threads, threads),
      providerInstanceIds: removedIds(prevState.providerInstances, snapshot.provider_instances),
      preferredProjectId: null,
    },
  };
}

export function applyCatalogChanged(
  state: CatalogState,
  change: CatalogChangedNotification,
): CatalogTransition {
  let next: CatalogState;
  switch (change.kind) {
    case "project_upserted":
      next = { ...state, projects: upsertById(state.projects, change.project) };
      break;
    case "workspace_upserted":
      next = { ...state, workspaces: upsertById(state.workspaces, change.workspace) };
      break;
    case "thread_upserted":
      next = { ...state, threads: upsertById(state.threads, change.thread) };
      break;
    case "thread_removed": {
      const id = change.thread_id;
      const threadIds = new Set([id]);
      const detached = new Set(change.detached_child_ids);
      const threads = state.threads.filter((t) => t.id !== id).map((t) =>
        t.parent_thread_id === id || detached.has(t.id) ? { ...t, parent_thread_id: null } : t,
      );
      const workerBatches = removeWorkerLinks(state, threadIds);
      return {
        state: {
          ...state,
          threads,
          workerBatches,
          sessionModels: omitKeys(state.sessionModels, threadIds),
          queues: omitKeys(state.queues, threadIds),
        },
        removed: { ...EMPTY_CATALOG_REMOVALS, threadIds },
      };
    }
    case "provider_instance_upserted":
      next = { ...state, providerInstances: upsertById(state.providerInstances, change.instance) };
      break;
    case "provider_instance_removed": {
      const providerInstanceIds = new Set([change.instance_id]);
      const providerInstances = state.providerInstances.filter((i) => i.id !== change.instance_id);
      return {
        state:
          providerInstances.length === state.providerInstances.length
            ? state
            : { ...state, providerInstances },
        removed: { ...EMPTY_CATALOG_REMOVALS, providerInstanceIds },
      };
    }
    case "thread_hold_auto_wake_updated":
      next = {
        ...state,
        threads: state.threads.map((thread) =>
          thread.id === change.thread_id
            ? { ...thread, hold_auto_wake: change.hold_auto_wake, updated_at_ms: change.updated_at_ms }
            : thread,
        ),
      };
      break;
    case "provider_worker_access_updated":
    case "provider_system_prompt_updated": {
      const idx = state.providerInstances.findIndex((i) => i.id === change.instance_id);
      if (idx < 0) return { state, removed: EMPTY_CATALOG_REMOVALS };
      const providerInstances = state.providerInstances.slice();
      providerInstances[idx] = {
        ...providerInstances[idx]!,
        ...(change.kind === "provider_worker_access_updated"
          ? { allow_as_worker: change.allow_as_worker }
          : { system_prompt_append: change.system_prompt_append }),
        updated_at_ms: change.updated_at_ms,
      };
      next = { ...state, providerInstances };
      break;
    }
    case "project_removed":
    case "workspaces_removed": {
      const workspaceIds = new Set(change.removed_workspace_ids);
      const projectIds = new Set<ProjectId>();
      let projects = state.projects;
      let preferredProjectId: ProjectId | null = null;
      if (change.kind === "project_removed") {
        projectIds.add(change.project_id);
        projects = projects.filter((p) => p.id !== change.project_id);
        for (const ws of state.workspaces) {
          if (ws.project_id === change.project_id) workspaceIds.add(ws.id);
        }
      } else {
        preferredProjectId = state.workspaces.find((ws) => workspaceIds.has(ws.id))?.project_id ?? null;
      }

      let workspaces = state.workspaces.filter((ws) => !workspaceIds.has(ws.id));
      if (change.kind === "workspaces_removed" && change.detached_child_ids.length > 0) {
        const detached = new Set(change.detached_child_ids);
        workspaces = workspaces.map((ws) =>
          detached.has(ws.id) ? { ...ws, parent_workspace_id: null } : ws,
        );
      }
      const threadIds = new Set<ThreadId>();
      const threads = state.threads.filter((thread) => {
        if (!workspaceIds.has(thread.workspace_id)) return true;
        threadIds.add(thread.id);
        return false;
      });
      return {
        state: {
          ...state,
          projects,
          workspaces,
          threads: threads.map((t) => t.parent_thread_id != null && threadIds.has(t.parent_thread_id)
            ? { ...t, parent_thread_id: null } : t),
          sessionModels: omitKeys(state.sessionModels, threadIds),
          workerBatches: removeWorkerLinks(state, threadIds, workspaceIds),
          queues: omitKeys(state.queues, threadIds),
        },
        removed: {
          projectIds,
          workspaceIds,
          threadIds,
          providerInstanceIds: EMPTY_CATALOG_REMOVALS.providerInstanceIds,
          preferredProjectId,
        },
      };
    }
  }
  return { state: next, removed: EMPTY_CATALOG_REMOVALS };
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
  if (!state.threads.some((t) => t.id === notif.thread_id)) return state;
  return {
    ...state,
    sessionModels: { ...state.sessionModels, [notif.thread_id]: notif.model },
  };
}

export function applyThreadQueueChanged(
  state: CatalogState,
  notif: Pick<ThreadQueueChangedNotification, "thread_id" | "queue">,
): CatalogState {
  if (!state.threads.some((t) => t.id === notif.thread_id)) return state;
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

export function mergeWorkerBatch(state: CatalogState, batch: WorkerBatchSummary): CatalogState {
  const parent = batch.parent_thread_id;
  if (!state.threads.some((t) => t.id === parent)) return state;
  const batches = state.workerBatches[parent] ?? [];
  const index = batches.findIndex((b) => b.batch_id === batch.batch_id);
  const previous = batches[index];
  if (previous === batch || (previous && JSON.stringify(previous) === JSON.stringify(batch))) {
    return state;
  }
  const next = batches.slice();
  if (index < 0) next.push(batch);
  else next[index] = batch;
  next.sort((a, b) => a.created_at_ms - b.created_at_ms);
  return { ...state, workerBatches: { ...state.workerBatches, [parent]: next } };
}

function removeWorkerLinks(
  state: CatalogState,
  threadIds: ReadonlySet<ThreadId>,
  workspaceIds?: ReadonlySet<WorkspaceId>,
) {
  let workerBatches = omitKeys(state.workerBatches, threadIds);
  for (const [parent, batches] of Object.entries(workerBatches)) {
    let updated = batches;
    batches.forEach((batch, index) => {
      const nextBatch = detachWorkers(batch, threadIds, workspaceIds);
      if (nextBatch === batch) return;
      if (updated === batches) updated = batches.slice();
      updated[index] = nextBatch;
    });
    if (updated !== batches) {
      if (workerBatches === state.workerBatches) workerBatches = { ...workerBatches };
      workerBatches[parent] = updated;
    }
  }
  return workerBatches;
}
