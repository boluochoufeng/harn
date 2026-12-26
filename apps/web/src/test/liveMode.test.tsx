import { testDaemon } from "./daemonFixture";
import { StrictMode } from "react";
import { act, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "@/App";
import { workerBatch } from "./workerFixtures";
import { SpatialSidebar } from "@/components/sidebar/SpatialSidebar";
import { WorkspaceStage } from "@/components/stage/WorkspaceStage";
import { useThreadEvents, useThreadLiveStream, useWorkbench, WorkbenchProvider } from "@/state/workbenchStore";
import { WorkbenchController, type WorkbenchSnapshot } from "@/state/workbenchController";
import {
  JSONRPC_VERSION,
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
  METHOD_PROVIDER_REMOVE_INSTANCE,
  DRIVER_DESCRIPTORS,
  METHOD_PROVIDER_DISCOVER_DRIVERS,
  METHOD_PROVIDER_REMOVAL_IMPACT,
  METHOD_PROVIDER_UPDATE_INSTANCE,
  METHOD_PROVIDER_LIST_INSTANCES,
  METHOD_PROVIDER_PROBE_HEALTH,
  METHOD_PROVIDER_REFRESH_QUOTA,
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_STATUS,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  METHOD_THREAD_DELETE,
  METHOD_THREAD_QUEUE,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_LIST,
  METHOD_THREAD_RESOLVE_APPROVAL,
  METHOD_THREAD_RECONCILE_REQUEST,
  METHOD_THREAD_SEND_MESSAGE,
  METHOD_WORKSPACE_CREATE,
  METHOD_WORKSPACE_DIFF,
  METHOD_WORKSPACE_LIST,
  METHOD_WORKSPACE_PREFLIGHT_CREATE,
  METHOD_WORKSPACE_REMOVE,
  NOTIF_CATALOG_CHANGED,
  NOTIF_CATALOG_SNAPSHOT,
  NOTIF_PROJECTION_SNAPSHOT_END,
  NOTIF_WORKER_BATCH_CHANGED,
  NOTIF_EVENT_APPENDED,
  NOTIF_FOCUS_COUNTS_CHANGED,
  NOTIF_QUOTA_UPDATED,
  NOTIF_THREAD_MODEL_CHANGED,
  NOTIF_THREAD_QUEUE_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  NOTIF_THREAD_STREAM_DELTA,
  NOTIF_THREAD_STREAM_SNAPSHOT,
  RPC_CODE_ANNOTATION_DETACHED,
  RPC_CODE_BRANCH_IN_USE,
  RPC_CODE_DIRTY_WORKSPACE,
  RPC_CODE_WORKSPACES_CHANGED,
  type WorkspaceCreatePreflightResult,
  RPC_CODE_INTERNAL_ERROR,
  RPC_CODE_INVALID_PARAMS,
  RPC_CODE_INVALID_STATE_TRANSITION,
  RPC_CODE_NOT_FOUND,
  type AnnotationCreateParams,
  type AnnotationDeleteParams,
  type AnnotationId,
  type AnnotationListParams,
  type AnnotationSendBatchParams,
  type AnnotationUpdateParams,
  type CatalogChangedNotification,
  type CatalogSnapshotNotification,
  type DiffAnnotation,
  type DiffScope,
  type FsDirEntry,
  type Project,
  type ProjectAddParams,
  type ProjectRemoveParams,
  type ProviderAddInstanceParams,
  type ProviderHealthStatus,
  type ProviderInstance,
  type ProviderProbeHealthParams,
  type ProviderQuota,
  type QuotaSnapshot,
  type Thread,
  type ThreadCreateParams,
  type ThreadEvent,
  type ThreadStatus,
  type Workspace,
  type WorkspaceCreateParams,
  type WorkspaceDiffParams,
  type WorkspaceDiffResult,
  type WorkspaceRemoveParams,
} from "@/generated/protocol";
import {
  extractAnchorSnapshotFromDiff,
  formatDiffNoteLabel,
} from "@/lib/promptAttachments";
import { getWorkspaceAggregateStatus } from "@/state/types";
import { getWorkspaceDisplayTitle } from "@/lib/workspaceTree";
import { collectDescendantWorkspaces } from "@/lib/workspaceTree";
import {
  HarnRpcError,
  resolveTransportSelection,
  resolveWebSocketUrl,
  WebSocketRpcTransport,
  type RpcMethodMap,
  type RpcMethodName,
  type RpcNotificationEvent,
  type RpcTransport,
} from "@/rpc";

function expectWorkspaceBrief(branch: string) {
  const briefs = screen.getAllByRole("region", { name: "Workspace brief" });
  const matched = briefs.some((brief) => {
    const heading = within(brief).queryByRole("heading", { level: 1 });
    return Boolean(heading?.textContent?.includes("Let's build") && brief.textContent?.includes(branch));
  });
  expect(matched).toBe(true);
}

class FakeGate1LiveTransport implements RpcTransport {
  readonly mode = "websocket" as const;
  readonly endpoint = "ws://localhost:5173/ws";
  readonly calls: string[] = [];
  quotaError: string | null = null;
  readonly projectAddParams: ProjectAddParams[] = [];
  readonly projectRemoveParams: ProjectRemoveParams[] = [];
  readonly preflights: Promise<WorkspaceCreatePreflightResult>[] = [];
  readonly workspaceCreateParams: WorkspaceCreateParams[] = [];
  readonly workspaceRemoveParams: WorkspaceRemoveParams[] = [];
  readonly workspaceDiffParams: WorkspaceDiffParams[] = [];
  readonly annotationCreateParams: AnnotationCreateParams[] = [];
  readonly sentReasoningEfforts: (string | null | undefined)[] = [];
  readonly annotationListParams: AnnotationListParams[] = [];
  readonly annotationUpdateParams: AnnotationUpdateParams[] = [];
  readonly annotationDeleteParams: AnnotationDeleteParams[] = [];
  readonly annotationSendBatchParams: AnnotationSendBatchParams[] = [];
  readonly providerAddParams: ProviderAddInstanceParams[] = [];
  readonly probeHealthParams: ProviderProbeHealthParams[] = [];
  readonly probeInstanceIds: (string | null)[] = [];
  readonly resolutions: RpcMethodMap[typeof METHOD_THREAD_RESOLVE_APPROVAL]["params"][] = [];
  readonly threadCreateParams: ThreadCreateParams[] = [];

  private failHelloCount: number;
  private failNextSendMessage = false;
  private nextWorkspaceRemoveError: HarnRpcError | null = null;
  private nextProjectRemoveError: HarnRpcError | null = null;
  private nextAnnotationUpdateError: HarnRpcError | null = null;
  private deferredHelloGate: Promise<void> | null = null;
  private deferredSendGate: Promise<void> | null = null;
  private deferredCreateWorkspaceGate: Promise<void> | null = null;
  private deferredProjectAddGate: Promise<void> | null = null;
  private deferredRemoveWorkspaceGate: Promise<void> | null = null;
  private deferredRemoveProjectGate: Promise<void> | null = null;
  private deferredProbeGate: Promise<void> | null = null;
  private deferredProbeByKey = new Map<string, Promise<void>>();
  private probeErrorOnceByKey = new Map<string, ProviderHealthStatus>();
  private quotaOnProbeById = new Map<
    string,
    { quota_snapshot: QuotaSnapshot; updated_at_ms: number }
  >();
  private maxEventsPerPage: number;
  private detectedDefaultBaseRef: string;
  private externalBranchConflicts: Record<string, string>;
  private dirtyFilesByWs: Record<string, number>;
  private conflictTrailingSlash: boolean;
  private healthOverrides: Record<string, ProviderHealthStatus>;
  private virtualDirs: { path: string; isGitRepo: boolean; branch?: string }[];
  private deferredEventGates = new Map<string, Promise<void>>();
  private deferredDiffGates = new Map<string, Promise<void>>();
  private deferredAnnListGates = new Map<string, Promise<void>>();
  private deferredAnnCreateGate: Promise<void> | null = null;
  private deferredAnnSendBatchGate: Promise<void> | null = null;
  private deferredRefreshQuotaGate: Promise<void> | null = null;
  private deferredThreadCreateGate: Promise<void> | null = null;
  private nextRefreshQuotaResult: ProviderQuota | null = null;
  private diffByWsScope: Record<string, Partial<Record<DiffScope, WorkspaceDiffResult>>>;
  private diffErrorByWs: Record<string, HarnRpcError>;
  private annotations: DiffAnnotation[];
  private detachOnNextSendIds = new Set<AnnotationId>();
  private projects: Project[];
  private workspaces: Workspace[];
  private instances: ProviderInstance[];
  private threads: Thread[];
  private events: ThreadEvent[];
  private seq: number;
  private nextThreadSeq = 1;
  private nextAnnSeq = 1;
  private bootProjectionNotifications: RpcNotificationEvent[];
  private listeners = new Set<(event: RpcNotificationEvent) => void>();

  constructor(
    opts: {
      failHelloCount?: number;
      maxEventsPerPage?: number;
      detectedDefaultBaseRef?: string;
      externalBranchConflicts?: Record<string, string>;
      dirtyFilesByWs?: Record<string, number>;
      conflictTrailingSlash?: boolean;
      healthOverrides?: Record<string, ProviderHealthStatus>;
      virtualDirs?: { path: string; isGitRepo: boolean; branch?: string }[];
      diffByWsScope?: Record<string, Partial<Record<DiffScope, WorkspaceDiffResult>>>;
      diffErrorByWs?: Record<string, HarnRpcError>;
      annotations?: DiffAnnotation[];
      projects?: Project[];
      workspaces?: Workspace[];
      instances?: ProviderInstance[];
      threads?: Thread[];
      events?: ThreadEvent[];
      bootProjectionNotifications?: RpcNotificationEvent[];
    } = {},
  ) {
    this.failHelloCount = opts.failHelloCount ?? 0;
    this.maxEventsPerPage = opts.maxEventsPerPage ?? 1000;
    this.detectedDefaultBaseRef = opts.detectedDefaultBaseRef ?? "main";
    this.externalBranchConflicts = { ...(opts.externalBranchConflicts ?? {}) };
    this.dirtyFilesByWs = { ...(opts.dirtyFilesByWs ?? {}) };
    this.conflictTrailingSlash = opts.conflictTrailingSlash ?? false;
    this.healthOverrides = { ...(opts.healthOverrides ?? {}) };
    this.diffByWsScope = { ...(opts.diffByWsScope ?? {}) };
    this.diffErrorByWs = { ...(opts.diffErrorByWs ?? {}) };
    this.annotations = (opts.annotations ?? []).map((a) => ({ ...a }));
    this.virtualDirs = opts.virtualDirs
      ? [...opts.virtualDirs]
      : [
          { path: "/", isGitRepo: false },
          { path: "/home", isGitRepo: false },
          { path: "/home/demo", isGitRepo: false },
          { path: "/home/demo/.hidden-dir", isGitRepo: false },
          { path: "/home/demo/Code", isGitRepo: false },
          { path: "/home/demo/Code/Rust", isGitRepo: false },
          { path: "/home/demo/Code/Rust/harn", isGitRepo: true, branch: "main" },
          { path: "/home/demo/Code/Rust/picked-repo", isGitRepo: true, branch: "master" },
          { path: "/tmp", isGitRepo: false },
          { path: "/tmp/picked-local-ws", isGitRepo: false },
        ];
    this.projects = [...(opts.projects ?? [])];
    this.workspaces = [...(opts.workspaces ?? [])];
    this.instances = (opts.instances ?? []).map((i) => ({ ...i }));
    this.threads = (opts.threads ?? []).map((t) => ({ ...t }));
    for (const thread of this.threads) {
      const match = /^thr_(\d+)$/.exec(thread.id);
      if (match) this.nextThreadSeq = Math.max(this.nextThreadSeq, Number(match[1]) + 1);
    }
    this.events = [...(opts.events ?? [])];
    this.seq = this.events.reduce((max, e) => Math.max(max, e.seq), 0);
    this.bootProjectionNotifications = [...(opts.bootProjectionNotifications ?? [])];
  }

  setFailNextSend(fail: boolean): void {
    this.failNextSendMessage = fail;
  }

  deferNextHello(gate: Promise<void>): void {
    this.deferredHelloGate = gate;
  }

  deferNextSend(gate: Promise<void>): void {
    this.deferredSendGate = gate;
  }

  deferNextWorkspaceCreate(gate: Promise<void>): void {
    this.deferredCreateWorkspaceGate = gate;
  }

  deferNextProjectAdd(gate: Promise<void>): void {
    this.deferredProjectAddGate = gate;
  }

  deferNextWorkspaceRemove(gate: Promise<void>): void {
    this.deferredRemoveWorkspaceGate = gate;
  }

  deferNextProjectRemove(gate: Promise<void>): void {
    this.deferredRemoveProjectGate = gate;
  }

  failNextWorkspaceRemove(err: HarnRpcError): void {
    this.nextWorkspaceRemoveError = err;
  }

  failNextProjectRemove(err: HarnRpcError): void {
    this.nextProjectRemoveError = err;
  }

  setDirtyFiles(workspaceId: string, count: number): void {
    this.dirtyFilesByWs[workspaceId] = count;
  }

  deferNextProbe(gate: Promise<void>): void {
    this.deferredProbeGate = gate;
  }

  deferProbeFor(key: string, gate: Promise<void>): void {
    this.deferredProbeByKey.set(key, gate);
  }

  failNextProbeFor(key: string, status: ProviderHealthStatus): void {
    this.probeErrorOnceByKey.set(key, status);
  }

  setQuotaOnNextProbe(
    instanceId: string,
    quota_snapshot: QuotaSnapshot,
    updated_at_ms: number,
  ): void {
    this.quotaOnProbeById.set(instanceId, { quota_snapshot, updated_at_ms });
  }

  deferThreadEvents(threadId: string, gate: Promise<void>): void {
    this.deferredEventGates.set(threadId, gate);
  }

  deferNextDiff(workspaceId: string, scope: DiffScope, gate: Promise<void>): void {
    this.deferredDiffGates.set(`${workspaceId}:${scope}`, gate);
  }

  deferNextAnnotationList(workspaceId: string, gate: Promise<void>): void {
    this.deferredAnnListGates.set(workspaceId, gate);
  }

  deferNextAnnotationCreate(gate: Promise<void>): void {
    this.deferredAnnCreateGate = gate;
  }

  deferNextAnnotationSendBatch(gate: Promise<void>): void {
    this.deferredAnnSendBatchGate = gate;
  }

  deferNextRefreshQuota(gate: Promise<void>, result?: ProviderQuota): void {
    this.deferredRefreshQuotaGate = gate;
    this.nextRefreshQuotaResult = result ?? null;
  }

  deferNextThreadCreate(gate: Promise<void>): void {
    this.deferredThreadCreateGate = gate;
  }

  pushCatalogSnapshot(snapshot?: CatalogSnapshotNotification): void {
    if (snapshot) {
      this.projects = snapshot.projects.map((p) => ({ ...p }));
      this.workspaces = snapshot.workspaces.map((w) => ({ ...w }));
      this.threads = snapshot.threads.map((t) => ({ ...t }));
      this.instances = snapshot.provider_instances.map((i) => ({ ...i }));
    }
    this.emit({
      method: NOTIF_CATALOG_SNAPSHOT,
      params: {
        projects: this.projects.map((p) => ({ ...p })),
        workspaces: this.workspaces.map((w) => ({ ...w })),
        threads: this.threads.map((t) => ({ ...t })),
        provider_instances: this.instances.map((i) => ({ ...i })),
      },
    });
    this.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
  }

  pushCatalogChanged(change: CatalogChangedNotification): void {
    if (change.kind === "project_upserted") {
      const idx = this.projects.findIndex((p) => p.id === change.project.id);
      if (idx >= 0) this.projects[idx] = { ...change.project };
      else this.projects.push({ ...change.project });
    } else if (change.kind === "project_removed") {
      const removedSet = new Set(change.removed_workspace_ids);
      this.projects = this.projects.filter((p) => p.id !== change.project_id);
      this.workspaces = this.workspaces.filter(
        (w) => !removedSet.has(w.id) && w.project_id !== change.project_id,
      );
      this.threads = this.threads.filter((t) => !removedSet.has(t.workspace_id));
    } else if (change.kind === "workspace_upserted") {
      const idx = this.workspaces.findIndex((w) => w.id === change.workspace.id);
      if (idx >= 0) this.workspaces[idx] = { ...change.workspace };
      else this.workspaces.push({ ...change.workspace });
    } else if (change.kind === "workspaces_removed") {
      const removedSet = new Set(change.removed_workspace_ids);
      const detachedSet = new Set(change.detached_child_ids);
      this.workspaces = this.workspaces
        .filter((w) => !removedSet.has(w.id))
        .map((w) => (detachedSet.has(w.id) ? { ...w, parent_workspace_id: null } : w));
      this.threads = this.threads.filter((t) => !removedSet.has(t.workspace_id));
    } else if (change.kind === "thread_removed") {
      const { thread_id } = change;
      this.threads = this.threads.filter((t) => t.id !== thread_id).map((t) =>
        t.parent_thread_id === thread_id ? { ...t, parent_thread_id: null } : t,
      );
      this.events = this.events.filter((event) => event.thread_id !== thread_id);
    } else if (change.kind === "thread_upserted") {
      const idx = this.threads.findIndex((t) => t.id === change.thread.id);
      if (idx >= 0) this.threads[idx] = { ...change.thread };
      else this.threads.push({ ...change.thread });
    } else if (change.kind === "provider_instance_upserted") {
      const idx = this.instances.findIndex((i) => i.id === change.instance.id);
      if (idx >= 0) this.instances[idx] = { ...change.instance };
      else this.instances.push({ ...change.instance });
    } else if (change.kind === "provider_instance_removed") {
      this.instances = this.instances.filter((i) => i.id !== change.instance_id);
      delete this.healthOverrides[change.instance_id];
      delete this.quotasById[change.instance_id];
    }
    this.emit({ method: NOTIF_CATALOG_CHANGED, params: change });
  }

  private quotasById: Record<string, ProviderQuota> = {};

  setInstanceQuota(instance_id: string, snapshot: QuotaSnapshot | null, snapshot_at_ms: number | null): void {
    this.quotasById[instance_id] = snapshot && snapshot_at_ms != null
      ? { instance_id, state: { state: "available" }, snapshot, snapshot_at_ms }
      : { instance_id, state: { state: "unknown" } };
  }

  setWorkspaceDiff(workspaceId: string, scope: DiffScope, result: WorkspaceDiffResult): void {
    this.diffByWsScope[workspaceId] = {
      ...(this.diffByWsScope[workspaceId] ?? {}),
      [scope]: result,
    };
  }

  setWorkspaceDiffError(workspaceId: string, err: HarnRpcError | null): void {
    if (err) {
      this.diffErrorByWs[workspaceId] = err;
    } else {
      delete this.diffErrorByWs[workspaceId];
    }
  }

  failNextAnnotationUpdate(err: HarnRpcError): void {
    this.nextAnnotationUpdateError = err;
  }

  queueDetachOnNextSend(ids: readonly AnnotationId[]): void {
    for (const id of ids) this.detachOnNextSendIds.add(id);
  }

  pushQuotaUpdated(
    instance_id: string, snapshot: QuotaSnapshot, snapshot_at_ms: number,
    state: ProviderQuota["state"] = { state: "available" },
  ): void {
    const quota = { instance_id, state, snapshot, snapshot_at_ms };
    this.quotasById[instance_id] = quota;
    this.emit({ method: NOTIF_QUOTA_UPDATED, params: quota });
  }


  pushThreadStatus(threadId: string, status: ThreadStatus): void {
    const thread = this.threads.find((t) => t.id === threadId);
    if (!thread) return;
    thread.status = status;
    this.emit({
      method: NOTIF_THREAD_STATUS_CHANGED,
      params: {
        thread_id: thread.id,
        workspace_id: thread.workspace_id,
        status,
      },
    });
  }

  pushThreadEvent(ev: ThreadEvent): void {
    const thread = this.threads.find((t) => t.id === ev.thread_id);
    if (!thread) return;
    this.events.push(ev);
    this.seq = Math.max(this.seq, ev.seq);
    this.emit({
      method: NOTIF_EVENT_APPENDED,
      params: { ...ev, workspace_id: thread.workspace_id },
    });
  }

  private closeListeners = new Set<(reason: string) => void>();

  onNotification(listener: (event: RpcNotificationEvent) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  onClose(listener: (reason: string) => void): () => void {
    this.closeListeners.add(listener);
    return () => this.closeListeners.delete(listener);
  }

  simulateDisconnect(reason = "socket closed"): void {
    for (const l of this.closeListeners) l(reason);
  }

  removeWorkspaceSilently(workspaceId: string): void {
    this.workspaces = this.workspaces.filter((w) => w.id !== workspaceId);
    this.threads = this.threads.filter((t) => t.workspace_id !== workspaceId);
  }

  close(): void {
    this.listeners.clear();
    this.closeListeners.clear();
  }

  emit(event: RpcNotificationEvent): void {
    for (const l of this.listeners) l(event);
  }

  async call<M extends RpcMethodName>(
    method: M,
    params: RpcMethodMap[M]["params"],
  ): Promise<RpcMethodMap[M]["result"]> {
    this.calls.push(method);
    const now = Date.now();

    switch (method) {
      case METHOD_SYSTEM_HELLO: {
        const gate = this.deferredHelloGate;
        this.deferredHelloGate = null;
        if (gate) await gate;
        if (this.failHelloCount > 0) {
          this.failHelloCount -= 1;
          throw new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: `Cannot connect to harnd at ${this.endpoint}`,
          });
        }
        return {
          daemon: testDaemon,
          latest_event_seq: this.seq,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_SYSTEM_STATUS:
        return {
          focus_counts: {
            needs_decision: this.threads.filter((t) => t.status.state === "needs_decision").length,
            ready: this.threads.filter((t) => t.status.state === "ready").length,
            error: this.threads.filter((t) => t.status.state === "error").length,
          },
          active_turns: 0,
          memory_rss_bytes: 24 * 1024 * 1024,
          cgroup_available: true,
        } as RpcMethodMap[M]["result"];
      case METHOD_SYSTEM_SUBSCRIBE_EVENTS: {
        const p = params as RpcMethodMap[typeof METHOD_SYSTEM_SUBSCRIBE_EVENTS]["params"];
        if (!p.workspace_id) {
          this.emit({
            method: NOTIF_CATALOG_SNAPSHOT,
            params: {
              projects: this.projects.map((pr) => ({ ...pr })),
              workspaces: this.workspaces.map((w) => ({ ...w })),
              threads: this.threads.map((t) => ({ ...t })),
              provider_instances: this.instances.map((i) => ({ ...i })),
            },
          });
          for (const params of Object.values(this.quotasById)) {
            this.emit({ method: NOTIF_QUOTA_UPDATED, params });
          }
          for (const notif of this.bootProjectionNotifications) {
            this.emit(notif);
          }
        }
        this.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
        return { latest_event_seq: this.seq } as RpcMethodMap[M]["result"];
      }
      case METHOD_FS_LIST_DIR: {
        const p = params as RpcMethodMap[typeof METHOD_FS_LIST_DIR]["params"];
        const norm = (raw: string) => {
          const collapsed = raw.replace(/\/+/g, "/");
          return collapsed === "/" ? "/" : collapsed.replace(/\/+$/, "");
        };
        const parentOf = (dir: string): string | null => {
          if (dir === "/") return null;
          const idx = dir.lastIndexOf("/");
          return idx <= 0 ? "/" : dir.slice(0, idx);
        };
        const dirMap = new Map(this.virtualDirs.map((d) => [norm(d.path), d.isGitRepo]));
        const requested = p.path?.trim() ? norm(p.path) : "/home/demo";
        if (!dirMap.has(requested)) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: `directory not found: ${requested}`,
          });
        }
        const entries: FsDirEntry[] = [];
        for (const [candidate, isGitRepo] of dirMap.entries()) {
          if (candidate === requested || parentOf(candidate) !== requested) continue;
          const name = candidate.split("/").filter(Boolean).pop() ?? candidate;
          if (!p.show_hidden && name.startsWith(".")) continue;
          entries.push({ name, path: candidate, is_git_repo: isGitRepo });
        }
        entries.sort((a, b) => a.name.localeCompare(b.name));
        return {
          current_path: requested,
          parent_path: parentOf(requested),
          is_git_repo: Boolean(dirMap.get(requested)),
          entries,
          truncated: false,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_PROJECT_LIST:
        return { projects: [...this.projects] } as RpcMethodMap[M]["result"];
      case METHOD_PROJECT_ADD: {
        const p = params as RpcMethodMap[typeof METHOD_PROJECT_ADD]["params"];
        this.projectAddParams.push(p);
        const project: Project = {
          root_workspace_id: `ws_${this.workspaces.length + 1}`,
          id: `prj_${this.projects.length + 1}`,
          environment_id: "local",
          name: p.name ?? p.root_path.split("/").filter(Boolean).pop() ?? "project",
          root_path: p.root_path,
          default_base_ref: p.default_base_ref ?? this.detectedDefaultBaseRef,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.projects.push(project);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "project_upserted", project: { ...project } },
        });
        const directory = this.virtualDirs.find((d) => d.path === p.root_path);
        const isPlainDirectory = directory ? !directory.isGitRepo : false;
        const workspace: Workspace = {
          id: project.root_workspace_id,
          project_id: project.id,
          parent_workspace_id: null,
          name: project.name,
          vcs_kind: isPlainDirectory ? "plain_directory" : "project_folder",
          path: p.root_path,
          branch_or_change: directory?.branch ?? "local",
          base_ref: project.default_base_ref,
          preview_port: null,
          memory_limit_mb: null,
          sort_order: 0,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.pushCatalogChanged({ kind: "workspace_upserted", workspace });
        const gate = this.deferredProjectAddGate;
        this.deferredProjectAddGate = null;
        if (gate) await gate;
        return { project, workspace } as RpcMethodMap[M]["result"];
      }
      case METHOD_PROJECT_REMOVE: {
        if (this.deferredRemoveProjectGate) {
          const gate = this.deferredRemoveProjectGate;
          this.deferredRemoveProjectGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_PROJECT_REMOVE]["params"];
        this.projectRemoveParams.push(p);
        if (this.nextProjectRemoveError) {
          const err = this.nextProjectRemoveError;
          this.nextProjectRemoveError = null;
          throw err;
        }
        const project = this.projects.find((pr) => pr.id === p.project_id);
        if (!project) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `project not found: ${p.project_id}`,
            data: { kind: "not_found" },
          });
        }
        const projectWorkspaces = this.workspaces.filter((w) => w.project_id === project.id);
        if (p.remove_mode === "safe") {
          let totalDirty = 0;
          const dirtyIds: string[] = [];
          for (const ws of projectWorkspaces) {
            if (ws.vcs_kind !== "git_worktree") continue;
            const dirty = this.dirtyFilesByWs[ws.id] ?? 0;
            if (dirty > 0) {
              totalDirty += dirty;
              dirtyIds.push(ws.id);
            }
          }
          if (totalDirty > 0) {
            throw new HarnRpcError({
              code: RPC_CODE_DIRTY_WORKSPACE,
              message: `project \`${project.name}\` has ${totalDirty} uncommitted or untracked file(s) across managed worktrees`,
              data: {
                kind: "dirty_workspace",
                dirty_files: totalDirty,
                dirty_workspace_ids: dirtyIds,
              },
            });
          }
        }
        const removedIds = projectWorkspaces.map((w) => w.id);
        const removedSet = new Set(removedIds);
        this.workspaces = this.workspaces.filter((w) => !removedSet.has(w.id));
        this.threads = this.threads.filter((t) => !removedSet.has(t.workspace_id));
        this.projects = this.projects.filter((pr) => pr.id !== project.id);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: {
            kind: "project_removed",
            project_id: project.id,
            removed_workspace_ids: removedIds,
          },
        });
        this.emit({
          method: NOTIF_FOCUS_COUNTS_CHANGED,
          params: {
            needs_decision: this.threads.filter((t) => t.status.state === "needs_decision").length,
            ready: this.threads.filter((t) => t.status.state === "ready").length,
            error: this.threads.filter((t) => t.status.state === "error").length,
          },
        });
        return {
          project_id: project.id,
          removed_workspace_ids: removedIds,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_WORKSPACE_LIST:
        return { workspaces: this.workspaces.map((w) => ({ ...w })) } as RpcMethodMap[M]["result"];
      case METHOD_WORKSPACE_CREATE: {
        if (this.deferredCreateWorkspaceGate) {
          const gate = this.deferredCreateWorkspaceGate;
          this.deferredCreateWorkspaceGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_CREATE]["params"];
        this.workspaceCreateParams.push(p);
        const project = this.projects.find((pr) => pr.id === p.project_id);
        if (!project) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `project not found: ${p.project_id}`,
            data: { kind: "not_found" },
          });
        }
        const branch = p.mode.branch_name?.trim() ?? "harn-0000000001";
        if (!branch) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "branch_name must not be empty",
          });
        }
        const projectWorkspaces = this.workspaces.filter((w) => w.project_id === project.id);
        let parent: Workspace | null = null;
        if (p.mode.kind === "new_worktree") {
          const parentId = p.mode.parent_workspace_id;
          if (parentId) {
            parent = this.workspaces.find((w) => w.id === parentId) ?? null;
            if (!parent) {
              throw new HarnRpcError({
                code: RPC_CODE_NOT_FOUND,
                message: `parent workspace not found: ${parentId}`,
                data: { kind: "not_found" },
              });
            }
          }
        }

        const externalConflict = this.externalBranchConflicts[branch];
        if (externalConflict) {
          throw new HarnRpcError({
            code: RPC_CODE_BRANCH_IN_USE,
            message: `branch \`${branch}\` is already checked out at \`${externalConflict}\``,
            data: { kind: "branch_in_use", conflict_path: externalConflict },
          });
        }

        const conflict = projectWorkspaces.find((w) => w.branch_or_change === branch);
        if (conflict) {
          const reportedPath = this.conflictTrailingSlash ? `${conflict.path}/` : conflict.path;
          throw new HarnRpcError({
            code: RPC_CODE_BRANCH_IN_USE,
            message: `branch \`${branch}\` is already checked out at \`${reportedPath}\``,
            data: { kind: "branch_in_use", conflict_path: reportedPath },
          });
        }

        const wsId = `ws_${this.workspaces.length + 1}`;
        const slug = branch.replace(/[^a-zA-Z0-9._-]+/g, "-");
        const nextSort =
          projectWorkspaces.reduce((max, w) => Math.max(max, w.sort_order), -1) + 1;
        const workspace: Workspace = {
          id: wsId,
          project_id: project.id,
          parent_workspace_id: parent?.id ?? null,
          name: p.name?.trim() || branch,
          vcs_kind: "git_worktree",
          path: `/tmp/harn-home/worktrees/${project.id}/${slug}-${wsId}`,
          branch_or_change: branch,
          base_ref:
            p.mode.base_ref?.trim() ||
            (p.mode.kind === "new_worktree" ? parent?.branch_or_change : undefined) ||
            project.default_base_ref,
          preview_port: null,
          memory_limit_mb: null,
          sort_order: nextSort,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.workspaces.push(workspace);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "workspace_upserted", workspace: { ...workspace } },
        });
        return { workspace } as RpcMethodMap[M]["result"];
      }
      case METHOD_WORKSPACE_PREFLIGHT_CREATE: {
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_PREFLIGHT_CREATE]["params"];
        const parent = this.workspaces.find((w) => w.id === p.parent_workspace_id);
        const project = this.projects.find((pr) => pr.id === p.project_id);
        const next = this.preflights.shift();
        if (next) return (await next) as RpcMethodMap[M]["result"];
        return {
          kind: "ready",
          resolved_base_ref: p.base_ref ?? parent?.branch_or_change ?? project?.default_base_ref,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_WORKSPACE_REMOVE: {
        if (this.deferredRemoveWorkspaceGate) {
          const gate = this.deferredRemoveWorkspaceGate;
          this.deferredRemoveWorkspaceGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_REMOVE]["params"];
        this.workspaceRemoveParams.push(p);
        if (this.nextWorkspaceRemoveError) {
          const err = this.nextWorkspaceRemoveError;
          this.nextWorkspaceRemoveError = null;
          throw err;
        }
        const target = this.workspaces.find((w) => w.id === p.workspace_id);
        if (!target) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `workspace not found: ${p.workspace_id}`,
            data: { kind: "not_found" },
          });
        }
        const descendants = collectDescendantWorkspaces(target.id, this.workspaces);
        const descendantIds = descendants.map((w) => w.id);
        const directChildIds = descendants
          .filter((w) => w.parent_workspace_id === target.id)
          .map((w) => w.id);
        const toRemove =
          p.child_policy.kind === "remove_children"
            ? [...descendants.slice().reverse(), target]
            : [target];
        if (p.remove_mode === "safe") {
          let totalDirty = 0;
          for (const ws of toRemove) {
            if (ws.vcs_kind !== "git_worktree") continue;
            totalDirty += this.dirtyFilesByWs[ws.id] ?? 0;
          }
          if (totalDirty > 0) {
            throw new HarnRpcError({
              code: RPC_CODE_DIRTY_WORKSPACE,
              message: `workspace \`${target.name}\` cannot be safely removed`,
              data: {
                kind: "dirty_workspace",
                dirty_files: totalDirty,
                dirty_workspace_ids: toRemove
                  .filter((w) => this.dirtyFilesByWs[w.id])
                  .map((w) => w.id),
              },
            });
          }
        }
        const removedIds =
          p.child_policy.kind === "remove_children" ? [target.id, ...descendantIds] : [target.id];
        const detachedIds = p.child_policy.kind === "keep_children" ? directChildIds : [];
        if (p.child_policy.kind === "keep_children") {
          for (const ws of this.workspaces) {
            if (ws.parent_workspace_id === target.id) {
              ws.parent_workspace_id = null;
            }
          }
        }
        const removedSet = new Set(removedIds);
        this.workspaces = this.workspaces.filter((w) => !removedSet.has(w.id));
        this.threads = this.threads.filter((t) => !removedSet.has(t.workspace_id));
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: {
            kind: "workspaces_removed",
            removed_workspace_ids: removedIds,
            detached_child_ids: detachedIds,
          },
        });
        this.emit({
          method: NOTIF_FOCUS_COUNTS_CHANGED,
          params: {
            needs_decision: this.threads.filter((t) => t.status.state === "needs_decision").length,
            ready: this.threads.filter((t) => t.status.state === "ready").length,
            error: this.threads.filter((t) => t.status.state === "error").length,
          },
        });
        return {
          removed_workspace_ids: removedIds,
          detached_child_ids: detachedIds,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_WORKSPACE_DIFF: {
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_DIFF]["params"];
        this.workspaceDiffParams.push(p);
        const gateKey = `${p.workspace_id}:${p.scope}`;
        const gate = this.deferredDiffGates.get(gateKey);
        if (gate) {
          this.deferredDiffGates.delete(gateKey);
          await gate;
        }
        const diffErr = this.diffErrorByWs[p.workspace_id];
        if (diffErr) {
          throw diffErr;
        }
        const ws = this.workspaces.find((w) => w.id === p.workspace_id);
        if (!ws) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `workspace not found: ${p.workspace_id}`,
            data: { kind: "not_found" },
          });
        }
        const configured = this.diffByWsScope[p.workspace_id]?.[p.scope];
        if (configured) {
          const result: WorkspaceDiffResult =
            p.detail === "summary"
              ? {
                  ...configured,
                  detail: "summary",
                  files: configured.files.map((f) => ({ ...f, hunks: [] })),
                }
              : { ...configured, detail: "full" };
          return result as RpcMethodMap[M]["result"];
        }
        return {
          workspace_id: ws.id,
          scope: p.scope,
          detail: p.detail,
          base_ref: ws.base_ref,
          files: [],
          total_additions: 0,
          total_deletions: 0,
          is_truncated: false,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_ANNOTATION_LIST: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_LIST]["params"];
        this.annotationListParams.push(p);
        const listGate = this.deferredAnnListGates.get(p.workspace_id);
        if (listGate) {
          this.deferredAnnListGates.delete(p.workspace_id);
          await listGate;
        }
        const list = this.annotations
          .filter((ann) => {
            if (ann.workspace_id !== p.workspace_id) return false;
            if (p.status && ann.status !== p.status) return false;
            if (p.file_path && ann.file_path !== p.file_path) return false;
            return true;
          })
          .sort(
            (a, b) =>
              a.file_path.localeCompare(b.file_path) ||
              a.start_line - b.start_line ||
              a.created_at_ms - b.created_at_ms ||
              a.id.localeCompare(b.id),
          )
          .map((a) => ({ ...a }));
        return { annotations: list, pending_batches: [] } as RpcMethodMap[M]["result"];
      }
      case METHOD_ANNOTATION_CREATE: {
        if (this.deferredAnnCreateGate) {
          const gate = this.deferredAnnCreateGate;
          this.deferredAnnCreateGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_CREATE]["params"];
        this.annotationCreateParams.push(p);
        let canonicalPath = p.file_path;
        const createDiff = this.diffByWsScope[p.workspace_id]?.[p.scope];
        if (p.side === "old") {
          const matchedFile = createDiff?.files.find(
            (f) => f.old_path === p.file_path || f.new_path === p.file_path,
          );
          if (matchedFile?.old_path) {
            canonicalPath = matchedFile.old_path;
          }
        }
        const anchor = createDiff
          ? extractAnchorSnapshotFromDiff(createDiff.files, {
              file_path: canonicalPath,
              side: p.side,
              start_line: p.start_line,
              end_line: p.end_line,
              hunk_fingerprint: p.hunk_fingerprint ?? "v1:live-default",
            })
          : undefined;
        const ann: DiffAnnotation = {
          id: `ann_live_${this.nextAnnSeq++}`,
          workspace_id: p.workspace_id,
          file_path: canonicalPath,
          side: p.side,
          scope: p.scope,
          start_line: p.start_line,
          end_line: p.end_line,
          hunk_fingerprint: p.hunk_fingerprint ?? "v1:live-default",
          body_md: p.body_md,
          revision: 1,
          status: "open",
          sent_thread_id: null,
          sent_turn_id: null,
          ...(anchor ? { anchor } : {}),
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.annotations.push(ann);
        return { annotation: { ...ann } } as RpcMethodMap[M]["result"];
      }
      case METHOD_ANNOTATION_UPDATE: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_UPDATE]["params"];
        this.annotationUpdateParams.push(p);
        if (this.nextAnnotationUpdateError) {
          const err = this.nextAnnotationUpdateError;
          this.nextAnnotationUpdateError = null;
          throw err;
        }
        const existing = this.annotations.find((a) => a.id === p.annotation_id);
        if (!existing) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `annotation not found: ${p.annotation_id}`,
            data: { kind: "not_found" },
          });
        }
        if (existing.status === "sent" && (p.body_md != null || p.reanchor?.start_line != null || p.reanchor?.end_line != null)) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `annotation \`${existing.id}\` has already been sent and cannot be edited`,
            data: { kind: "invalid_state_transition" },
          });
        }
        existing.revision += 1;
        if (p.body_md != null) existing.body_md = p.body_md;
        if (p.status != null) existing.status = p.status;
        if (p.reanchor?.start_line != null) existing.start_line = p.reanchor?.start_line;
        if (p.reanchor?.end_line != null) existing.end_line = p.reanchor?.end_line;
        existing.updated_at_ms = now;
        return { annotation: { ...existing } } as RpcMethodMap[M]["result"];
      }
      case METHOD_ANNOTATION_DELETE: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_DELETE]["params"];
        this.annotationDeleteParams.push(p);
        const idx = this.annotations.findIndex((a) => a.id === p.annotation_id);
        if (idx < 0) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `annotation not found: ${p.annotation_id}`,
            data: { kind: "not_found" },
          });
        }
        this.annotations.splice(idx, 1);
        return { ok: true } as RpcMethodMap[M]["result"];
      }
      case METHOD_ANNOTATION_SEND_BATCH: {
        if (this.deferredAnnSendBatchGate) {
          const gate = this.deferredAnnSendBatchGate;
          this.deferredAnnSendBatchGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_SEND_BATCH]["params"];
        this.annotationSendBatchParams.push(p);
        const target = this.threads.find((t) => t.id === p.target_thread_id);
        if (!target || target.workspace_id !== p.workspace_id) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: `invalid target thread ${p.target_thread_id}`,
          });
        }
        if (target.status.state === "running" || target.status.state === "needs_decision") {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `cannot send annotations while thread ${target.id} is ${target.status.state}`,
            data: { kind: "invalid_state_transition" },
          });
        }
        const batch = p.items.map(({ id }) => {
          const rec = this.annotations.find((a) => a.id === id && a.workspace_id === p.workspace_id);
          if (!rec) {
            throw new HarnRpcError({
              code: RPC_CODE_NOT_FOUND,
              message: `annotation not found: ${id}`,
              data: { kind: "not_found" },
            });
          }
          return rec;
        });
        for (const rec of batch) {
          if (rec.status === "open" && this.detachOnNextSendIds.delete(rec.id)) {
            rec.status = "detached";
            rec.updated_at_ms = now;
          }
        }
        const detachedIds = batch.filter((r) => r.status === "detached").map((r) => r.id);
        if (detachedIds.length > 0) {
          throw new HarnRpcError({
            code: RPC_CODE_ANNOTATION_DETACHED,
            message: `cannot send batch: ${detachedIds.length} annotation(s) are detached`,
            data: { kind: "annotation_detached", annotation_ids: detachedIds },
          });
        }
        const promptText = [
          p.extra_note?.trim() ? `${p.extra_note.trim()}\n` : "",
          ...batch.map((r) => `- ${r.file_path}:${r.start_line}-${r.end_line} (${r.side}): ${r.body_md}`),
        ]
          .filter(Boolean)
          .join("\n");
        const turnId = `trn_${this.seq + 1}`;
        const promptCtx = {
          body_text: p.extra_note?.trim() ?? "",
          attachments: batch.map((r, idx) => ({
            id: `batch_att_${idx + 1}_${r.id}`,
            kind: "diff_note" as const,
            label: formatDiffNoteLabel(r.file_path, r.side, r.start_line, r.end_line),
            payload: r.body_md.trim(),
            file_path: r.file_path,
            diff_note: {
              annotation_id: r.id,
              scope: r.scope,
              side: r.side,
              start_line: r.start_line,
              end_line: r.end_line,
              hunk_fingerprint: r.hunk_fingerprint,
              origin: "batch" as const,
              ...(r.anchor ? { anchor: r.anchor } : {}),
            },
          })),
        };
        const ev: ThreadEvent = {
          seq: ++this.seq,
          thread_id: target.id,
          turn_id: turnId,
          kind: "user_message",
          payload: { text: promptText, context: promptCtx },
          created_at_ms: now,
        };
        this.events.push(ev);
        this.emit({
          method: NOTIF_EVENT_APPENDED,
          params: { ...ev, workspace_id: target.workspace_id },
        });
        for (const rec of batch) {
          rec.status = "sent";
          rec.sent_thread_id = target.id;
          rec.sent_turn_id = turnId;
          rec.updated_at_ms = now;
        }
        return {
          turn_id: turnId,
          event_seq: ev.seq,
          sent_count: batch.length,
          annotations: batch.map((r) => ({ ...r })),
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_PROVIDER_LIST_INSTANCES:
        return [...this.instances] as RpcMethodMap[M]["result"];
      case METHOD_PROVIDER_DISCOVER_DRIVERS:
        return DRIVER_DESCRIPTORS.map(({ kind, executable }) => ({
          driver_kind: kind,
          availability: { state: "available", executable_path: "/test/" + executable },
        })) as RpcMethodMap[M]["result"];
      case METHOD_PROVIDER_REMOVAL_IMPACT: {
        const { instance_id } = params as RpcMethodMap[typeof METHOD_PROVIDER_REMOVAL_IMPACT]["params"];
        const inst = this.instances.find((i) => i.id === instance_id)!;
        return {
          instance_id, revision: inst.revision,
          retained_home: inst.isolation.mode === "managed" ? inst.isolation.home_dir : undefined,
          referencing_threads: this.threads.filter((t) => t.provider_instance_id === instance_id).map((t) => {
            const ws = this.workspaces.find((w) => w.id === t.workspace_id)!;
            const project = this.projects.find((pr) => pr.id === ws.project_id)!;
            return { thread_id: t.id, title: t.title, role: t.role, status: t.status,
              workspace_id: ws.id, workspace_name: ws.name, project_id: project.id, project_name: project.name };
          }),
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_PROVIDER_ADD_INSTANCE: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_ADD_INSTANCE]["params"];
        this.providerAddParams.push(p);
        const id = `prv_${this.instances.length + 1}`;
        const isolatedHome =
          p.isolation.mode === "managed" ? `/tmp/harn-dev/accounts/${id}` : null;
        const instance: ProviderInstance = {
          id,
          driver_kind: p.driver_kind,
          settings: p.settings, revision: 1,
          isolation: isolatedHome ? { mode: "managed", home_dir: isolatedHome } : { mode: "host_default" },
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.instances.push(instance);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "provider_instance_upserted", instance: { ...instance } },
        });
        this.setInstanceQuota(id, null, null);
        this.emit({ method: NOTIF_QUOTA_UPDATED, params: this.quotasById[id]! });
        return instance as RpcMethodMap[M]["result"];
      }
      case METHOD_PROVIDER_REMOVE_INSTANCE: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_REMOVE_INSTANCE]["params"];
        const idx = this.instances.findIndex((i) => i.id === p.instance_id);
        if (idx < 0) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `provider_instance not found: ${p.instance_id}`,
          });
        }
        if (this.threads.some((t) => t.provider_instance_id === p.instance_id)) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: "cannot remove provider instance while threads still reference it",
          });
        }
        const { isolation } = this.instances[idx]!;
        this.pushCatalogChanged({ kind: "provider_instance_removed", instance_id: p.instance_id });
        return { instance_id: p.instance_id, retained_home: isolation.mode === "managed" ? isolation.home_dir : undefined } as RpcMethodMap[M]["result"];
      }
      case METHOD_PROVIDER_UPDATE_INSTANCE: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_UPDATE_INSTANCE]["params"];
        const current = this.instances.find((i) => i.id === p.instance_id)!;
        if (p.expected_revision !== current.revision) {
          throw new HarnRpcError({ code: -32016, message: "Account changed", data: { kind: "provider_conflict", current } });
        }
        const instance = { ...current, settings: p.settings, revision: current.revision + 1, updated_at_ms: now };
        await Promise.resolve();
        this.pushCatalogChanged({ kind: "provider_instance_upserted", instance });
        return instance as RpcMethodMap[M]["result"];
      }
      case METHOD_PROVIDER_PROBE_HEALTH: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_PROBE_HEALTH]["params"];
        this.probeHealthParams.push(p);
        this.probeInstanceIds.push(p.instance_id ?? null);
        const key = p.instance_id ? (p.model_id ? `${p.instance_id}/${p.model_id}` : p.instance_id) : "";
        const keyedGate = key ? this.deferredProbeByKey.get(key) : undefined;
        if (keyedGate) {
          this.deferredProbeByKey.delete(key);
          await keyedGate;
        } else if (this.deferredProbeGate) {
          const gate = this.deferredProbeGate;
          this.deferredProbeGate = null;
          await gate;
        }
        const inst = this.instances.find((i) => i.id === p.instance_id)!;
        const probeQuota = this.quotaOnProbeById.get(inst.id);
        if (probeQuota) {
          this.quotaOnProbeById.delete(inst.id);
          this.pushQuotaUpdated(inst.id, probeQuota.quota_snapshot, probeQuota.updated_at_ms);
        }
        const lookupKey = p.model_id ? inst.id + "/" + p.model_id : inst.id;
        const onceError = this.probeErrorOnceByKey.get(lookupKey);
        this.probeErrorOnceByKey.delete(lookupKey);
        return {
          instance_id: inst.id,
          health: onceError ?? this.healthOverrides[lookupKey] ?? this.healthOverrides[inst.id] ?? {
            state: "healthy",
            supports_system_prompt_append: inst.driver_kind === "agy" ? true : undefined,
            cli_version: "0.118.0",
            auth: { state: "authenticated" as const, auth_mode: "chatgpt", plan_type: "plus" },
            models: [
              {
                id: "gpt-5.4",
                display_name: "gpt-5.4",
                is_default: true,
                context_window: 272_000,
                reasoning_efforts: { state: "supported", options: [{ id: "low" }, { id: "high" }] },
              },
            ],
            allowed_permission_modes: inst.driver_kind === "codex"
              ? [
                  { id: "read-only", label: "Read-only", description: "Ask before shell" },
                  { id: "workspace-write", label: "Workspace write" },
                  { id: "auto", label: "Approve for me" },
                ]
              : [
                  { id: "default", label: "Default" },
                  { id: "auto", label: "Auto" },
                ],
            default_permission_mode: "auto",
          },
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_PROVIDER_REFRESH_QUOTA:
        if (this.deferredRefreshQuotaGate) {
          const gate = this.deferredRefreshQuotaGate;
          this.deferredRefreshQuotaGate = null;
          await gate;
        }
        if (this.quotaError) throw new Error(this.quotaError);
        if (this.nextRefreshQuotaResult) {
          const result = this.nextRefreshQuotaResult;
          this.nextRefreshQuotaResult = null;
          this.emit({ method: NOTIF_QUOTA_UPDATED, params: result });
          return result as RpcMethodMap[M]["result"];
        }
        const { instance_id } = params as RpcMethodMap[typeof METHOD_PROVIDER_REFRESH_QUOTA]["params"];
        return (this.quotasById[instance_id] ?? { instance_id, state: { state: "unknown" } }) as RpcMethodMap[M]["result"];
      case METHOD_THREAD_LIST:
        return { threads: this.threads.map((t) => ({ ...t })) } as RpcMethodMap[M]["result"];
      case METHOD_THREAD_RESOLVE_APPROVAL:
        this.resolutions.push(params as RpcMethodMap[typeof METHOD_THREAD_RESOLVE_APPROVAL]["params"]);
        return { ok: true } as RpcMethodMap[M]["result"];
      case METHOD_THREAD_DELETE: {
        const { thread_id } = params as RpcMethodMap[typeof METHOD_THREAD_DELETE]["params"];
        const target = this.threads.find((t) => t.id === thread_id);
        if (!target) throw new HarnRpcError({ code: RPC_CODE_NOT_FOUND, message: "Thread not found" });
        const detached_child_ids = this.threads.filter((t) => t.parent_thread_id === thread_id).map((t) => t.id);
        const result = { thread_id, workspace_id: target.workspace_id, detached_child_ids };
        this.pushCatalogChanged({ kind: "thread_removed", ...result });
        return result as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_CREATE: {
        if (this.deferredThreadCreateGate) {
          const gate = this.deferredThreadCreateGate;
          this.deferredThreadCreateGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_THREAD_CREATE]["params"];
        this.threadCreateParams.push(p);
        const inst = this.instances.find((i) => i.id === p.provider_instance_id);
        const h = inst ? this.healthOverrides[inst.id] : undefined;
        const resolvedDefault =
          inst && inst.driver_kind !== "codex"
            ? h?.state === "healthy"
              ? h.default_permission_mode
              : "auto"
            : "auto";
        const thread: Thread = {
          id: `thr_${this.nextThreadSeq++}`,
          workspace_id: p.workspace_id,
          role: { kind: "user" },
          hold_auto_wake: false,
          parent_thread_id: null,
          provider_instance_id: p.provider_instance_id,
          model_id: p.model_id?.trim() || undefined,
          permission_mode: p.permission_mode ?? resolvedDefault,
          provider_session_id: null,
          title: p.title ?? "New thread",
          status: { state: "idle" },
          total_input_tokens: 0,
          total_output_tokens: 0,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.threads.push(thread);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "thread_upserted", thread: { ...thread } },
        });
        return { thread: { ...thread } } as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_RECONCILE_REQUEST:
        return { state: "not_committed" } as RpcMethodMap[M]["result"];
      case METHOD_THREAD_SEND_MESSAGE: {
        if (this.deferredSendGate) {
          const gate = this.deferredSendGate;
          this.deferredSendGate = null;
          await gate;
        }
        if (this.failNextSendMessage) {
          this.failNextSendMessage = false;
          throw new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: "Simulated daemon failure before persistence",
          });
        }
        const p = params as RpcMethodMap[typeof METHOD_THREAD_SEND_MESSAGE]["params"];
        this.sentReasoningEfforts.push(p.reasoning_effort);
        const thread = this.threads.find((t) => t.id === p.thread_id);
        const turnId = `trn_${this.seq + 1}`;
        const ev: ThreadEvent = {
          seq: ++this.seq,
          thread_id: p.thread_id,
          turn_id: turnId,
          kind: "user_message",
          payload: { text: p.text, client_request_id: p.client_request_id },
          created_at_ms: now,
        };
        this.events.push(ev);
        if (thread) {
          thread.status = { state: "ready" };
          this.emit({
            method: NOTIF_EVENT_APPENDED,
            params: { ...ev, workspace_id: thread.workspace_id },
          });
          this.emit({
            method: NOTIF_THREAD_STATUS_CHANGED,
            params: {
              thread_id: thread.id,
              workspace_id: thread.workspace_id,
              status: thread.status,
            },
          });
        }
        return { turn_id: turnId } as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_EVENTS: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_EVENTS]["params"];
        const gate = this.deferredEventGates.get(p.thread_id);
        if (gate) {
          await gate;
        }
        const after = p.cursor.kind === "after" ? p.cursor.seq : 0;
        const limit = Math.min(p.limit ?? 100, this.maxEventsPerPage);
        const matched = this.events
          .filter((e) => e.thread_id === p.thread_id && e.seq > after)
          .sort((a, b) => a.seq - b.seq)
          .slice(0, limit + 1);
        return { events: matched.slice(0, limit), has_more: matched.length > limit } as RpcMethodMap[M]["result"];
      }
      default:
        throw new Error(`Unexpected RPC call in test: ${method}`);
    }
  }
}

function makeBaseSeed() {
  const now = 1_700_000_000_000;
  const project: Project = {
    root_workspace_id: "ws_1",
    id: "prj_1",
    environment_id: "local",
    name: "harn",
    root_path: "/home/demo/Code/Rust/harn",
    default_base_ref: "main",
    created_at_ms: now,
    updated_at_ms: now,
  };
  const workspace: Workspace = {
    id: "ws_1",
    project_id: "prj_1",
    parent_workspace_id: null,
    name: "harn",
    vcs_kind: "project_folder",
    path: "/home/demo/Code/Rust/harn",
    branch_or_change: "main",
    base_ref: "main",
    preview_port: null,
    memory_limit_mb: null,
    sort_order: 0,
    created_at_ms: now,
    updated_at_ms: now,
  };
  const instance: ProviderInstance = {
    id: "prv_1",
    driver_kind: "codex",
    settings: { label: "Codex · Live", worker_access: "enabled" },
    revision: 1, isolation: { mode: "managed", home_dir: "/tmp/harn-dev/accounts/prv_1" },
    created_at_ms: now,
    updated_at_ms: now,
  };
  return { now, project, workspace, instance };
}

class ControllableWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  static instances: ControllableWebSocket[] = [];
  static throwOnConstruct: Error | null = null;

  readonly url: string;
  readyState = ControllableWebSocket.CONNECTING;
  sentFrames: { id: number; method: string; params: Record<string, unknown> }[] = [];
  helloCount = 0;
  closeCalls = 0;

  private listeners = new Map<string, Set<(evt: unknown) => void>>();

  constructor(url: string) {
    if (ControllableWebSocket.throwOnConstruct) {
      throw ControllableWebSocket.throwOnConstruct;
    }
    this.url = url;
    ControllableWebSocket.instances.push(this);
    queueMicrotask(() => {
      if (this.readyState !== ControllableWebSocket.CONNECTING) return;
      this.readyState = ControllableWebSocket.OPEN;
      this.dispatch("open", {});
    });
  }

  addEventListener(type: string, listener: (evt: unknown) => void): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  send(raw: string): void {
    const req = JSON.parse(raw) as { id: number; method: string; params: Record<string, unknown> };
    this.sentFrames.push(req);
    if (req.method === METHOD_SYSTEM_HELLO) {
      this.helloCount += 1;
      if (this.helloCount > 1) {
        this.respondErr(req.id, -32600, "system.hello handshake already completed");
        return;
      }
      this.respondOk(req.id, {
        daemon: testDaemon,
        latest_event_seq: 0,
      });
      return;
    }
    if (req.method === METHOD_SYSTEM_STATUS) {
      this.respondOk(req.id, {
        focus_counts: { needs_decision: 0, ready: 0, error: 0 },
        active_turns: 0,
        memory_rss_bytes: 20 * 1024 * 1024,
        cgroup_available: true,
      });
      return;
    }
    if (req.method === METHOD_SYSTEM_SUBSCRIBE_EVENTS) {
      this.respondOk(req.id, { latest_event_seq: 0 });
      this.pushNotification(NOTIF_CATALOG_SNAPSHOT, {
        projects: [],
        workspaces: [],
        threads: [],
        provider_instances: [],
      });
      this.pushNotification(NOTIF_PROJECTION_SNAPSHOT_END, {});
      return;
    }
    if (req.method === METHOD_PROJECT_LIST) {
      this.respondOk(req.id, { projects: [] });
      return;
    }
    if (req.method === METHOD_WORKSPACE_LIST) {
      this.respondOk(req.id, { workspaces: [] });
      return;
    }
    if (req.method === METHOD_THREAD_LIST) {
      this.respondOk(req.id, { threads: [] });
      return;
    }
    if (req.method === METHOD_PROVIDER_LIST_INSTANCES) {
      this.respondOk(req.id, []);
      return;
    }
    if (req.method === METHOD_PROVIDER_PROBE_HEALTH) {
      this.respondOk(req.id, { instance_id: "prv_1", health: { state: "healthy", models: [] } });
      return;
    }
    this.respondErr(req.id, -32601, `Method not found: ${req.method}`);
  }

  close(): void {
    this.closeCalls += 1;
    if (this.readyState === ControllableWebSocket.CLOSED) return;
    this.readyState = ControllableWebSocket.CLOSED;
    this.dispatch("close", { code: 1000, reason: "" });
  }

  simulateDrop(code = 1006, reason = "harnd restarted"): void {
    this.readyState = ControllableWebSocket.CLOSED;
    this.dispatch("close", { code, reason });
  }

  private respondOk(id: number, result: unknown): void {
    queueMicrotask(() => {
      if (this.readyState !== ControllableWebSocket.OPEN) return;
      this.dispatch("message", {
        data: JSON.stringify({ jsonrpc: JSONRPC_VERSION, id, result }),
      });
    });
  }

  private pushNotification(method: string, params: unknown): void {
    queueMicrotask(() => {
      if (this.readyState !== ControllableWebSocket.OPEN) return;
      this.dispatch("message", {
        data: JSON.stringify({ jsonrpc: JSONRPC_VERSION, method, params }),
      });
    });
  }

  private respondErr(id: number, code: number, message: string): void {
    queueMicrotask(() => {
      if (this.readyState !== ControllableWebSocket.OPEN) return;
      this.dispatch("message", {
        data: JSON.stringify({ jsonrpc: JSONRPC_VERSION, id, error: { code, message } }),
      });
    });
  }

  private dispatch(type: string, evt: unknown): void {
    for (const listener of this.listeners.get(type) ?? []) {
      listener(evt);
    }
  }
}

const originalWebSocket = globalThis.WebSocket;

afterEach(() => {
  globalThis.WebSocket = originalWebSocket;
  ControllableWebSocket.instances = [];
  ControllableWebSocket.throwOnConstruct = null;
});

describe("WebSocket transport selection & URL resolution", () => {
  it("defaults to same-origin /ws and honors ?transport=mock and ?ws overrides", () => {
    expect(resolveWebSocketUrl("/ws", { protocol: "http:", host: "localhost:5173" })).toBe(
      "ws://localhost:5173/ws",
    );
    expect(resolveWebSocketUrl("/ws", { protocol: "https:", host: "harn.local:8443" })).toBe(
      "wss://harn.local:8443/ws",
    );
    expect(resolveWebSocketUrl("ws://127.0.0.1:4869")).toBe("ws://127.0.0.1:4869");

    expect(resolveTransportSelection("")).toEqual({
      kind: "websocket",
      url: expect.stringMatching(/^ws:\/\/.+\/ws$/),
    });
    expect(resolveTransportSelection("?transport=mock")).toEqual({ kind: "mock" });
    expect(resolveTransportSelection("?ws=ws://127.0.0.1:4869")).toEqual({
      kind: "websocket",
      url: "ws://127.0.0.1:4869",
    });
    expect(resolveTransportSelection("", "mock")).toEqual({ kind: "mock" });
  });
});

describe("Live Gate 1 mode without MockTransport extensions", () => {
  it("commits a lag recovery burst in one emission and keeps worker children behind the active root", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace], instances: [instance],
    });
    const controller = new WorkbenchController(transport);
    controller.connect(transport);
    try {
      await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
      const parent = await controller.createThread({ workspaceId: workspace.id, providerInstanceId: instance.id });
      const child: Thread = {
        ...parent, id: "child", parent_thread_id: parent.id, role: { kind: "worker", dispatch_depth: 1 },
      };
      transport.pushCatalogChanged({ kind: "thread_upserted", thread: child });
      expect(controller.getSnapshot().activeThreadId).toBe(parent.id);
      const route = { workspace_id: workspace.id, thread_id: parent.id };
      transport.emit({
        method: NOTIF_THREAD_QUEUE_CHANGED,
        params: { ...route, queue: { revision: 9, paused: false, items: [{ text: "old" }] } },
      });
      const before = controller.getSnapshot();
      expect(before.activeQueue?.revision).toBe(9);
      const changed = vi.fn();
      controller.subscribe(changed);
      transport.emit({
        method: NOTIF_CATALOG_SNAPSHOT,
        params: { projects: [project], workspaces: [workspace], threads: [child, parent], provider_instances: [instance] },
      });
      const queue = { revision: 2, paused: true, items: [{ text: "new" }] };
      transport.emit({ method: NOTIF_THREAD_QUEUE_CHANGED, params: { ...route, queue } });
      const batch = workerBatch(parent.id);
      transport.emit({
        method: NOTIF_WORKER_BATCH_CHANGED,
        params: { parent_thread_id: parent.id, workspace_id: workspace.id, batch },
      });
      const streamChanged = vi.fn();
      controller.threadStream.subscribeThreadEvents(child.id, streamChanged);
      transport.emit({
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: { ...route, thread_id: child.id, status: { state: "running", turn_id: "child-turn" } },
      });
      transport.emit({
        method: NOTIF_THREAD_STREAM_SNAPSHOT,
        params: {
          ...route, thread_id: child.id, turn_id: "child-turn", updated_at_ms: 10,
          items: [{ kind: "assistant_message", item_id: "a", started_at_ms: 9, text: "Restored" }],
        },
      });
      expect(streamChanged).not.toHaveBeenCalled();
      expect(changed).not.toHaveBeenCalled();
      expect(controller.getSnapshot()).toBe(before);
      transport.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
      expect(changed).toHaveBeenCalledTimes(1);
      expect(controller.getSnapshot()).toMatchObject({
        activeQueue: queue, workerBatches: { [parent.id]: [batch] }, activeThreadId: parent.id,
      });
      expect(streamChanged).toHaveBeenCalledTimes(1);
      expect(controller.threadStream.getThreadLiveStreamSnapshot(child.id)?.items[0]).toMatchObject({ text: "Restored" });

      transport.emit({
        method: NOTIF_CATALOG_SNAPSHOT,
        params: { projects: [], workspaces: [], threads: [], provider_instances: [] },
      });
      transport.simulateDisconnect("interrupted resync");
      transport.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
      expect(controller.getSnapshot().activeThreadId).toBe(parent.id);
    } finally {
      controller.disconnect();
    }
  });

  it("silently refreshes the active diff on worker completion to idle and only once on completion to ready", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace], instances: [instance],
    });
    const controller = new WorkbenchController(transport);
    controller.connect(transport);
    try {
      await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
      const parent = await controller.createThread({ workspaceId: workspace.id, providerInstanceId: instance.id });
      transport.pushCatalogChanged({
        kind: "thread_upserted",
        thread: { ...parent, id: "child", parent_thread_id: parent.id, role: { kind: "worker", dispatch_depth: 1 } },
      });
      for (const [thread_id, state, seq] of [["child", "idle", 1], [parent.id, "ready", 2]] as const) {
        const turn_id = `turn-${seq}`;
        transport.pushThreadStatus(thread_id, { state: "running", turn_id });
        const count = transport.workspaceDiffParams.length;
        transport.pushThreadEvent({
          thread_id, turn_id, seq, created_at_ms: seq, kind: "turn_completed", payload: { turn_id },
        });
        expect(transport.workspaceDiffParams).toHaveLength(count + 1);
        expect(controller.getSnapshot().diffLoading).toBe(false);
        transport.pushThreadStatus(thread_id, { state });
        expect(transport.workspaceDiffParams).toHaveLength(count + 1);
      }
    } finally {
      controller.disconnect();
    }
  });

  it("ignores a worker access response after its session is torn down", async () => {
    const { instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({ instances: [instance] });
    const controller = new WorkbenchController(transport);
    controller.connect(transport);
    await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
    const update = controller.updateProviderAccount(instance.id, 1, { ...instance.settings, worker_access: "disabled" });
    controller.disconnect();
    const changed = vi.fn();
    controller.subscribe(changed);
    await update;
    expect(changed).not.toHaveBeenCalled();
    expect(controller.getSnapshot().providerInstances[0]?.settings.worker_access).toBe("enabled");
  });

  it("shows provider-specific worker protection and applies access from a catalog echo", async () => {
    const { instance } = makeBaseSeed();
    const second: ProviderInstance = {
      ...instance,
      id: "prv_2",
      settings: { label: "Codex · Secondary", worker_access: "enabled" },
      revision: 1, isolation: { mode: "managed", home_dir: "/tmp/harn-dev/accounts/prv_2" },
    };
    const transport = new FakeGate1LiveTransport({ instances: [instance, second] });
    const call = vi.spyOn(transport, "call");
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    expect(screen.queryByRole("switch", { name: /Allow as worker/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("tab", { name: "Workers" }));
    const toggle = await screen.findByRole("switch", { name: `Allow as worker for ${instance.settings.label}` });
    // Driver-level protection notes appear once per driver group, not once per account.
    expect(screen.getAllByText("Read-only")).toHaveLength(1);
    expect(screen.getAllByText("Isolated write")).toHaveLength(1);
    expect(screen.getAllByText("Workspace-write sandbox (auto-review on escalation)")).toHaveLength(1);
    expect(screen.getAllByText("Sandboxed read-only (prompts on escalation)")).toHaveLength(1);
    expect(screen.getByText("2 of 2 enabled")).toBeVisible();
    expect(toggle).toBeChecked();
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle).not.toBeChecked());
    expect(screen.getByText("1 of 2 enabled")).toBeVisible();
    expect(call).toHaveBeenCalledWith(METHOD_PROVIDER_UPDATE_INSTANCE, {
      instance_id: instance.id, expected_revision: 1, settings: { ...instance.settings, worker_access: "disabled" },
    });
    act(() => transport.pushCatalogChanged({
      kind: "provider_instance_upserted", instance: { ...instance, revision: 3 },
    }));
    expect(toggle).toBeChecked();
  });

  it("prunes pending scroll, turn and focus navigation when a thread disappears", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [],
    });
    const controller = new WorkbenchController(transport);
    controller.connect(transport);
    try {
      await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
      const params = { workspaceId: workspace.id, providerInstanceId: instance.id };
      const keep = await controller.createThread(params);
      const remove = await controller.createThread(params);
      controller.saveThreadScrollTop(remove.id, 120);
      controller.selectThread(workspace.id, keep.id, { fromFocusJump: true });
      controller.returnToPrevOrigin();
      controller.selectThread(workspace.id, keep.id, { fromFocusJump: true });
      controller.jumpToThreadTurn({ workspaceId: workspace.id, threadId: remove.id });
      expect(controller.getSnapshot()).toMatchObject({
        pendingScrollRestore: { threadId: remove.id, scrollTop: 120 },
        pendingTurnJump: { threadId: remove.id },
        prevJumpOrigin: { threadId: remove.id },
      });

      transport.pushCatalogSnapshot({
        projects: [project],
        workspaces: [workspace],
        provider_instances: [instance],
        threads: [keep],
      });
      expect(controller.getSnapshot()).toMatchObject({
        activeThreadId: keep.id,
        pendingScrollRestore: null,
        pendingTurnJump: null,
        prevJumpOrigin: null,
      });
    } finally {
      controller.disconnect();
    }
  });

  it("reuses the primary concurrent WebSocket for model probes and releases pending state on failure", async () => {
    globalThis.WebSocket = ControllableWebSocket as unknown as typeof WebSocket;
    const { result } = renderHook(useWorkbench, { wrapper: WorkbenchProvider });
    await waitFor(() => expect(result.current.connectionState).toBe("connected"));
    const model = {
      id: "carbon", display_name: "Carbon", is_default: false,
      reasoning_efforts: { state: "requires_model_probe" as const },
    };
    const [chat] = ControllableWebSocket.instances;
    for (let attempt = 1; attempt <= 2; attempt++) {
      // The test socket advertises an empty catalog, so the same model can be retried.
      await expect(result.current.probeModel("prv_1", model)).rejects.toThrow("selected model");
    }
    expect(ControllableWebSocket.instances).toHaveLength(1);
    const probeFrames = chat!.sentFrames.filter((f) => f.method === METHOD_PROVIDER_PROBE_HEALTH);
    expect(probeFrames).toHaveLength(2);
    expect(probeFrames.every((f) => (f.params as { freshness?: string })?.freshness === "cached_or_probe")).toBe(true);
    expect(chat!.closeCalls).toBe(0);
  });

  it("uses the advertised Codex default even when Read-only is available", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace], instances: [instance],
    });
    render(<App transport={transport} />);
    expect(await screen.findByRole("button", { name: "Approve for me" })).toBeEnabled();
    fireEvent.change(screen.getByPlaceholderText(/Ask Codex/i), { target: { value: "Hello" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => expect(transport.threadCreateParams[0]?.permission_mode).toBe("auto"));
  });

  it("shows the target mode ID when the handoff provider supplies an empty label", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace],
      instances: [instance, { ...instance, id: "target", driver_kind: "cursor", settings: { label: "Target", worker_access: "enabled" } }],
      healthOverrides: {
        target: {
          state: "healthy", auth: { state: "unknown" }, models: [],
          allowed_permission_modes: [{ id: "interactive", label: "" }],
          default_permission_mode: "interactive",
        },
      },
      threads: [{
        role: { kind: "user" },
        hold_auto_wake: false,
        id: "thr", workspace_id: workspace.id, provider_instance_id: instance.id,
        model_id: "gpt-5.4", permission_mode: "read-only", title: "Source", status: { state: "idle" },
        total_input_tokens: 0, total_output_tokens: 0, created_at_ms: now, updated_at_ms: now,
      }],
    });
    render(<App transport={transport} />);
    const composer = await screen.findByPlaceholderText(/Ask Codex/i);
    fireEvent.change(composer, { target: { value: "/handoff" } });
    fireEvent.keyDown(composer, { key: "Enter" });
    const modal = await screen.findByRole("dialog", { name: "Tab Hand Off" });
    await waitFor(() => expect(modal).toHaveTextContent("Target thread resets to interactive."));
  });

  it.each([
    ["deny_always", "reject_always", "Reject always", "Approval denied: agent notified"],
    ["cancel_turn", "abort", "Stop turn", "Approval denied: agent notified"],
    ["allow_always", "proceed_always_and_save", "Save and allow", "Approval granted: thread resuming"],
  ] as const)("submits the exact %s option and reports its outcome", async (kind, option_id, label, toast) => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace], instances: [instance],
      threads: [{
        role: { kind: "user" },
        hold_auto_wake: false,
        id: "thr", workspace_id: workspace.id, provider_instance_id: instance.id,
        model_id: "gpt-5.4", permission_mode: "auto", title: "Approval",
        status: { state: "needs_decision", turn_id: "turn", approval_id: "req" },
        total_input_tokens: 0, total_output_tokens: 0, created_at_ms: now, updated_at_ms: now,
      }],
      events: [{
        seq: 1, thread_id: "thr", turn_id: "turn", created_at_ms: now, kind: "approval_requested",
        payload: {
          approval_id: "req", action: { kind: "command_execution", command: "cargo test" },
          options: [{ kind, option_id, label }],
        },
      }],
    });
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: label }));
    expect(await screen.findByText(toast)).toBeInTheDocument();
    expect(transport.resolutions).toEqual([{
      thread_id: "thr", approval_id: "req", decision: { decision: "select_option", option_id },
    }]);
  });

  it("shares pending ACP model probes and consumes each explicit effort once", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const neon = {
      id: "neon", display_name: "Neon", is_default: true,
      reasoning_efforts: {
        state: "supported" as const,
        options: [{ id: "low" }, { id: "high" }, { id: "xhigh", label: "Extra" }],
        default: "high",
      },
    };
    const carbon = {
      id: "carbon", display_name: "Carbon", is_default: false,
      reasoning_efforts: { state: "requires_model_probe" as const },
    };
    const planner = { ...carbon, id: "planner", display_name: "Planner" };
    const health: ProviderHealthStatus = {
      state: "healthy",
      auth: { state: "unknown" },
      models: [neon, carbon, planner],
      allowed_permission_modes: [{ id: "default", label: "Default" }],
    };
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace],
      instances: [{ ...instance, driver_kind: "agy" }],
      healthOverrides: {
        [instance.id]: health,
        [`${instance.id}/carbon`]: {
          ...health,
          models: [{ ...carbon, reasoning_efforts: { state: "supported", options: [{ id: "low" }, { id: "high" }] } }],
        },
        [`${instance.id}/planner`]: {
          ...health,
          models: [{ ...planner, reasoning_efforts: { state: "unsupported" } }],
        },
      },
    });
    render(<App transport={transport} />);
    const pick = (name: string) => {
      fireEvent.click(screen.getByTitle("Select provider and model"));
      fireEvent.click(within(screen.getByRole("menu")).getByRole("button", { name }));
    };
    await screen.findByLabelText("Reasoning effort: High");
    let release!: () => void;
    transport.deferNextProbe(new Promise<void>((resolve) => { release = resolve; }));
    pick("Carbon");
    expect(screen.getByText("Loading effort…")).toBeInTheDocument();
    pick("Planner");
    await waitFor(() => expect(screen.queryByText("Loading effort…")).toBeNull());
    expect(screen.queryByLabelText(/Reasoning effort:/)).toBeNull();
    const probes = () => transport.calls.filter((method) => method === METHOD_PROVIDER_PROBE_HEALTH);
    const count = probes().length;
    pick("Carbon");
    expect(screen.getByText("Loading effort…")).toBeInTheDocument();
    expect(probes()).toHaveLength(count);
    pick("Planner");
    await act(async () => release());
    expect(screen.queryByLabelText(/Reasoning effort:/)).toBeNull();
    pick("Carbon");
    fireEvent.click(await screen.findByLabelText("Reasoning effort: Low"));
    expect(screen.queryByRole("button", { name: "Extra" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Low" }));
    pick("Neon");
    fireEvent.click(screen.getByLabelText("Reasoning effort: High"));
    fireEvent.click(screen.getByRole("button", { name: "Extra" }));
    const send = (text: string) => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: text } });
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    };
    const changeLevel = (level: string) => act(() => transport.emit({
      method: NOTIF_THREAD_MODEL_CHANGED,
      params: { thread_id: "thr_1", workspace_id: workspace.id,
        model: { ...neon, reasoning_efforts: { ...neon.reasoning_efforts, default: level } } },
    }));

    transport.deferNextSend(new Promise<void>((resolve) => { release = resolve; }));
    send("first");
    await screen.findByRole("button", { name: "Stop" });
    await act(async () => release());
    expect(transport.sentReasoningEfforts).toEqual(["xhigh"]);
    changeLevel("low");
    fireEvent.click(screen.getByLabelText("Reasoning effort: Low"));
    fireEvent.click(screen.getByRole("button", { name: "Extra" }));
    send("explicit level");
    await waitFor(() => expect(transport.sentReasoningEfforts).toEqual(["xhigh", "xhigh"]));
    changeLevel("high");
    expect(screen.getByLabelText("Reasoning effort: High")).toBeInTheDocument();
    send("inherit live level");
    await waitFor(() => expect(transport.sentReasoningEfforts).toEqual(["xhigh", "xhigh", undefined]));

    fireEvent.click(screen.getByLabelText("Reasoning effort: High"));
    fireEvent.click(screen.getByRole("button", { name: "Extra" }));
    transport.deferNextSend(new Promise<void>((resolve) => { release = resolve; }));
    send("keep the next selection");
    await screen.findByRole("button", { name: "Stop" });
    fireEvent.click(screen.getByLabelText("Reasoning effort: Extra"));
    fireEvent.click(screen.getByRole("button", { name: "Low" }));
    await act(async () => release());
    expect(screen.getByLabelText("Reasoning effort: Low")).toBeInTheDocument();
  });

  it("handles daemon-offline state with retry, onboards empty DB, locks existing-thread config, preserves failed drafts, and degrades Gate 2-4 controls", async () => {
    const transport = new FakeGate1LiveTransport({ failHelloCount: 1 });
    let releaseInitialHello!: () => void;
    transport.deferNextHello(
      new Promise<void>((resolve) => {
        releaseInitialHello = resolve;
      }),
    );
    render(<App transport={transport} />);
    const sidebar = within(screen.getByLabelText("Spatial Sidebar"));

    // Initial startup handshake shows Connecting banner with Projects header and no Reconnect button
    expect(sidebar.getByText("Connecting…")).toBeInTheDocument();
    expect(sidebar.getByText("Projects")).toBeInTheDocument();
    expect(sidebar.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();

    // First attempt fails -> shows offline alert, sidebar Daemon offline banner, and Reconnect button
    releaseInitialHello();
    await waitFor(() => {
      expect(screen.getByText(/Local harnd daemon is unreachable/i)).toBeInTheDocument();
    });
    expect(sidebar.getByText("Daemon offline")).toBeInTheDocument();
    expect(sidebar.getByRole("button", { name: "Reconnect" })).toBeInTheDocument();

    // Retrying while handshake is in flight switches sidebar banner to Connecting… and hides Reconnect
    let releaseRetryHello!: () => void;
    transport.deferNextHello(
      new Promise<void>((resolve) => {
        releaseRetryHello = resolve;
      }),
    );
    fireEvent.click(sidebar.getByRole("button", { name: "Reconnect" }));
    expect(sidebar.getByText("Connecting…")).toBeInTheDocument();
    expect(sidebar.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();

    // Completing retry connects cleanly to empty DB and clears the daemon banner
    releaseRetryHello();
    await waitFor(() => {
      expect(screen.getByText(/Connected to local harnd 0\.1\.0/i)).toBeInTheDocument();
    });
    expect(sidebar.queryByText("Connecting…")).not.toBeInTheDocument();
    expect(sidebar.queryByText("Daemon offline")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Projects")).toBeInTheDocument();
    expect(screen.queryByLabelText("Environment Local")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Add project" }));
    const pathInput = screen.getByPlaceholderText("/absolute/path/to/project");
    fireEvent.change(pathInput, { target: { value: "/home/demo/Code/Rust/harn" } });
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "Add project" }),
    );

    await waitFor(() => {
      expectWorkspaceBrief("main");
    });
    expect(transport.calls).toContain(METHOD_PROJECT_ADD);
    expect(transport.calls.filter((m) => m === METHOD_PROJECT_ADD)).toHaveLength(1);

    // Add provider account from empty-provider banner -> opens Settings > Providers > Add provider
    fireEvent.click(screen.getByRole("button", { name: "Add provider account" }));
    expect(screen.getByRole("dialog", { name: "Settings" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Add provider" }));

    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Provider Codex" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Close modal" }));

    await waitFor(() => {
      expect(screen.getByRole("button", { name: /gpt-5\.4/i })).toBeInTheDocument();
    });

    // Reasoning effort pill is shown when the active model advertises supported efforts.
    const effortBtn = screen.getByRole("button", { name: /Reasoning effort/i });
    expect(effortBtn).toBeEnabled();
    fireEvent.click(effortBtn);
    fireEvent.click(screen.getByRole("button", { name: "High" }));
    expect(screen.getByRole("button", { name: /Reasoning effort: High/i })).toBeInTheDocument();

    // Send first prompt -> creates thread and appends live user_message
    const composer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    fireEvent.change(composer, { target: { value: "Verify live Gate 1 WS bridge" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));

    await waitFor(() => {
      expect(screen.getByText("Verify live Gate 1 WS bridge")).toBeInTheDocument();
    });
    expect(composer.value).toBe("");
    expect(transport.sentReasoningEfforts).toEqual(["high"]);

    // Existing thread model & permission mode pills are locked read-only in Gate 1,
    // while reasoning effort remains selectable per turn.
    expect(screen.getByRole("button", { name: /gpt-5\.4/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Approve for me" })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Reasoning effort: High/i })).toBeEnabled();

    // Failed send preserves user draft instead of discarding it
    transport.setFailNextSend(true);
    fireEvent.change(composer, { target: { value: "Must not disappear on error" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => {
      expect(screen.getByText(/Simulated daemon failure/i)).toBeInTheDocument();
    });
    expect(composer.value).toBe("Must not disappear on error");

    // Delayed successful send preserves intervening edits typed while RPC is in flight
    let releaseSend!: () => void;
    transport.deferNextSend(
      new Promise<void>((resolve) => {
        releaseSend = resolve;
      }),
    );
    fireEvent.change(composer, { target: { value: "First async prompt" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    fireEvent.change(composer, { target: { value: "Follow-up typed while sending" } });
    releaseSend();
    await waitFor(() => {
      expect(screen.getByText("First async prompt")).toBeInTheDocument();
    });
    expect(composer.value).toBe("Follow-up typed while sending");

    // Changes panel runs live Gate 2b workspace.diff + annotation.list; Preview still degrades honestly
    fireEvent.click(screen.getByRole("button", { name: "Toggle Changes" }));
    await waitFor(() => {
      expect(screen.getByText(/Working tree clean for harn\./i)).toBeInTheDocument();
    });
    expect(transport.calls).toContain(METHOD_WORKSPACE_DIFF);
    expect(transport.calls).toContain(METHOD_ANNOTATION_LIST);
    fireEvent.click(screen.getByRole("button", { name: "Add side panel" }));
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    expect(screen.getByRole("button", { name: "Pick element" })).toBeDisabled();
    expect(screen.getByLabelText("Preview port")).toBeDisabled();
  });

  it("paginates through byte-truncated short pages and displays persisted unknown model_id honestly", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const events: ThreadEvent[] = [];
    for (let seq = 1; seq <= 74; seq += 1) {
      events.push({
        seq,
        thread_id: "thr_big",
        turn_id: "trn_1",
        kind: "user_message",
        payload: { text: `Message ${seq}` },
        created_at_ms: now + seq,
      });
    }
    events.push({
      seq: 75,
      thread_id: "thr_big",
      turn_id: "trn_1",
      kind: "approval_requested",
      payload: {
        approval_id: "apr_tail_75",
        action: { kind: "command_execution", command: "cargo test --workspace" },
        options: [],
      },
      created_at_ms: now + 75,
    });

    const thread: Thread = {
      id: "thr_big",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "o3-pro-legacy",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Long History Thread",
      status: { state: "needs_decision", turn_id: "trn_1", approval_id: "apr_tail_75" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };

    // Simulate a daemon returning byte-budget-truncated short pages (30 < client limit 200)
    const transport = new FakeGate1LiveTransport({
      maxEventsPerPage: 30,
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thread],
      events,
    });

    render(<App transport={transport} />);

    await waitFor(() => {
      expect(screen.getByText(/Allow command execution\?/i)).toBeInTheDocument();
      expect(screen.getByText(/cargo test --workspace/i)).toBeInTheDocument();
    });
    // The third page carries the end of history.
    expect(transport.calls.filter((m) => m === METHOD_THREAD_EVENTS).length).toBe(3);
    // Persisted model_id absent from probe list renders honestly instead of falling back to gpt-5.4
    expect(screen.getByRole("button", { name: "o3-pro-legacy" })).toBeDisabled();
  });

  it("does not poison thread history cache when switching tabs while history fetch is in flight", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const threadA: Thread = {
      id: "thr_a",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Thread Alpha",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const threadB: Thread = {
      ...threadA,
      id: "thr_b",
      title: "Thread Beta",
    };

    let releaseAlpha!: () => void;
    const alphaGate = new Promise<void>((resolve) => {
      releaseAlpha = resolve;
    });

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [threadA, threadB],
      events: [
        {
          seq: 1,
          thread_id: "thr_a",
          turn_id: "trn_a",
          kind: "user_message",
          payload: { text: "Alpha persisted prompt" },
          created_at_ms: now + 1,
        },
        {
          seq: 2,
          thread_id: "thr_b",
          turn_id: "trn_b",
          kind: "user_message",
          payload: { text: "Beta persisted prompt" },
          created_at_ms: now + 2,
        },
      ],
    });
    transport.deferThreadEvents("thr_a", alphaGate);

    render(<App transport={transport} />);

    // Wait for boot and Thread Beta tab to appear while Thread Alpha's history is still pending
    await waitFor(() => {
      expect(screen.getByTitle(/Thread Beta/i)).toBeInTheDocument();
    });

    // Switch to Thread Beta before Alpha resolves
    fireEvent.click(screen.getByTitle(/Thread Beta/i));
    await waitFor(() => {
      expect(screen.getByText("Beta persisted prompt")).toBeInTheDocument();
    });

    // Now resolve Alpha's deferred history and switch back to Alpha
    releaseAlpha();
    fireEvent.click(screen.getByTitle(/Thread Alpha/i));

    await waitFor(() => {
      expect(screen.getByText("Alpha persisted prompt")).toBeInTheDocument();
    });
  });

  it("WebSocketRpcTransport stays lazy on construction, runs cleanly under StrictMode, retries with a fresh socket, closes on unmount, and surfaces malformed URLs", async () => {
    globalThis.WebSocket = ControllableWebSocket as unknown as typeof WebSocket;

    // 1. Constructing WebSocketRpcTransport alone opens zero sockets (prevents StrictMode orphan sockets)
    const unused = new WebSocketRpcTransport("ws://127.0.0.1:4869/ws");
    expect(ControllableWebSocket.instances).toHaveLength(0);
    unused.close();

    // 2. Mounting App in React StrictMode opens exactly 1 socket and sends exactly 1 system.hello
    const { unmount } = render(
      <StrictMode>
        <App />
      </StrictMode>,
    );

    await waitFor(() => {
      expect(screen.getByText(/Connected to local harnd 0\.1\.0/i)).toBeInTheDocument();
    });
    expect(ControllableWebSocket.instances).toHaveLength(1);
    const firstSocket = ControllableWebSocket.instances[0]!;
    expect(firstSocket.helloCount).toBe(1);
    expect(
      firstSocket.sentFrames.filter(
        (f) =>
          f.method === METHOD_PROJECT_LIST ||
          f.method === METHOD_WORKSPACE_LIST ||
          f.method === METHOD_THREAD_LIST ||
          f.method === METHOD_PROVIDER_LIST_INSTANCES,
      ),
    ).toEqual([]);

    // 3. Mid-session drop surfaces error banner; Retry opens a brand-new socket and reconnects
    act(() => {
      firstSocket.simulateDrop(1006, "harnd restarted");
    });
    await waitFor(() => {
      expect(screen.getByText(/harnd restarted/i)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(ControllableWebSocket.instances).toHaveLength(2);
      expect(screen.queryByText(/harnd restarted/i)).not.toBeInTheDocument();
    });
    const secondSocket = ControllableWebSocket.instances[1]!;
    expect(secondSocket.helloCount).toBe(1);

    // 4. Genuine unmount closes the owned socket cleanly
    unmount();
    await new Promise((r) => setTimeout(r, 10));
    expect(secondSocket.closeCalls).toBeGreaterThanOrEqual(1);

    // 5. Synchronous WebSocket constructor errors surface in the offline UI instead of crashing render
    ControllableWebSocket.throwOnConstruct = new Error("SyntaxError: invalid ws url");
    render(<App />);
    await waitFor(() => {
      expect(screen.getByText(/Local harnd daemon is unreachable/i)).toBeInTheDocument();
      expect(screen.getAllByText(/Invalid harnd WebSocket URL/i).length).toBeGreaterThan(0);
    });
  });

  it("shows the checked-out branch in the sidebar and stage header while retaining the project base", async () => {
    const transport = new FakeGate1LiveTransport({
      virtualDirs: [{ path: "/repo", isGitRepo: true, branch: "feature/review" }],
    });
    const { result } = renderHook(() => useWorkbench(), {
      wrapper: ({ children }) => (
        <WorkbenchProvider transport={transport}>
          <SpatialSidebar />
          <WorkspaceStage />
          {children}
        </WorkbenchProvider>
      ),
    });
    await waitFor(() => expect(result.current.booted).toBe(true));
    await act(() => result.current.addProject("local", "/repo"));
    expect(result.current.activeWorkspace?.base_ref).toBe("main");
    const sidebar = screen.getByLabelText("Spatial Sidebar");
    const rootRow = sidebar.querySelector('[data-workspace-kind="project_folder"]')!;
    expect(rootRow).toHaveTextContent("feature/review");
    expect(rootRow).toHaveTextContent("root");
    expect(rootRow).toHaveAttribute("data-workspace-icon", "branch");
    expect(within(sidebar).queryByText(/Project folder/i)).not.toBeInTheDocument();

    act(() => result.current.toggleSidebar());
    const showSidebar = screen.getByRole("button", { name: "Show sidebar" });
    expect(showSidebar.closest("header")).toHaveTextContent("feature/review");
  });

  it("keeps sidebar titles stable across status changes and worker arrivals", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const linked: Workspace = {
      ...workspace,
      id: "ws_linked",
      vcs_kind: "git_worktree",
      name: "My custom label",
      branch_or_change: "feature",
      path: "/tmp/feature",
    };
    const first: Thread = {
      id: "first",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      title: "First conversation",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const second: Thread = {
      ...first,
      id: "second",
      title: "Later conversation",
      created_at_ms: now + 1,
    };
    const gitOnLocalProject: Project = {
      ...project,
      id: "prj_git_local",
      root_workspace_id: "ws_git_local",
      name: "git-on-local",
      root_path: "/tmp/git-on-local",
    };
    const gitOnLocalWs: Workspace = {
      ...workspace,
      id: "ws_git_local",
      project_id: gitOnLocalProject.id,
      name: gitOnLocalProject.name,
      vcs_kind: "project_folder",
      branch_or_change: "local",
      path: gitOnLocalProject.root_path,
    };
    const plainProject: Project = {
      ...project,
      id: "prj_plain",
      root_workspace_id: "ws_plain",
      name: "notes",
      root_path: "/tmp/notes",
    };
    const plainWs: Workspace = {
      ...workspace,
      id: "ws_plain",
      project_id: plainProject.id,
      name: plainProject.name,
      vcs_kind: "plain_directory",
      branch_or_change: "local",
      path: plainProject.root_path,
    };
    const transport = new FakeGate1LiveTransport({
      projects: [project, gitOnLocalProject, plainProject],
      workspaces: [workspace, linked, gitOnLocalWs, plainWs],
      instances: [instance],
      threads: [second, first, { ...first, id: "third", workspace_id: linked.id }],
    });
    render(<App transport={transport} />);
    const sidebarEl = await screen.findByLabelText("Spatial Sidebar");
    const sidebar = within(sidebarEl);
    await waitFor(() => {
      expect(sidebar.getByText(project.name)).toBeInTheDocument();
    });
    expect(sidebar.getAllByText(project.name)).toHaveLength(1);
    expect(sidebar.getByText(workspace.branch_or_change)).toBeInTheDocument();
    expect(sidebar.getByLabelText("2 threads")).toBeInTheDocument();
    expect(sidebar.queryByText("First conversation")).not.toBeInTheDocument();

    // Git root on branch `local` renders the branch icon; only `plain_directory` uses the folder icon.
    const gitLocalRow = sidebarEl
      .querySelector('button[title="/tmp/git-on-local (root)"]')!
      .closest("[data-workspace-icon]")!;
    const plainRow = sidebarEl
      .querySelector('button[title="/tmp/notes (root)"]')!
      .closest("[data-workspace-icon]")!;
    expect(gitLocalRow).toHaveAttribute("data-workspace-icon", "branch");
    expect(plainRow).toHaveAttribute("data-workspace-icon", "folder");

    act(() =>
      transport.pushCatalogChanged({
        kind: "thread_upserted",
        thread: {
          ...first,
          id: "worker",
          created_at_ms: now - 1,
          role: { kind: "worker", dispatch_depth: 1 },
          parent_thread_id: first.id,
          title: "Worker conversation",
        },
      }),
    );
    const rootBtn = () => sidebar.getByText(workspace.branch_or_change).closest("button")!;
    for (const [status, expectedGlyph] of [
      [{ state: "running", turn_id: "turn" }, "running"],
      [{ state: "error", code: "rate_limited", message: "quota" }, "error"],
      [{ state: "idle" }, "idle"],
    ] as const) {
      act(() => transport.pushThreadStatus(second.id, status));
      expect(sidebar.getAllByText(project.name)).toHaveLength(1);
      expect(sidebar.getByText(workspace.branch_or_change)).toBeInTheDocument();
      expect(sidebar.getByText(linked.name)).toBeInTheDocument();
      expect(sidebar.getByText(linked.branch_or_change)).toBeInTheDocument();
      expect(sidebar.getByLabelText("3 threads")).toBeInTheDocument();
      expect(within(rootBtn()).getByLabelText(expectedGlyph)).toBeInTheDocument();
      expect(sidebar.queryByText("Worker conversation")).not.toBeInTheDocument();
    }
  });

  it("opens new root threads from project '+' across worktrees/projects, pins roots first, and disables worktrees for plain directories", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const now = workspace.created_at_ms;
    // Give the linked worktree a lower sort_order and earlier timestamp to verify explicit root pinning.
    const linked: Workspace = {
      ...workspace,
      id: "ws_linked",
      vcs_kind: "git_worktree",
      name: "feat/linked",
      branch_or_change: "feat/linked",
      path: "/tmp/harn-linked",
      sort_order: -5,
      created_at_ms: now - 1000,
    };
    const plainProject: Project = {
      ...project,
      id: "prj_plain",
      root_workspace_id: "ws_plain",
      name: "notes",
      root_path: "/tmp/notes",
      created_at_ms: now + 1,
      updated_at_ms: now + 1,
    };
    const plainWs: Workspace = {
      ...workspace,
      id: "ws_plain",
      project_id: plainProject.id,
      name: plainProject.name,
      vcs_kind: "plain_directory",
      path: plainProject.root_path,
      branch_or_change: "local",
      sort_order: 0,
      created_at_ms: now + 1,
    };
    const existingRootThread: Thread = {
      id: "thr_root_existing",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Earlier root thread",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const linkedThread: Thread = {
      ...existingRootThread,
      id: "thr_linked",
      workspace_id: linked.id,
      title: "Linked thread",
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project, plainProject],
      workspaces: [linked, workspace, plainWs],
      instances: [instance],
      threads: [existingRootThread, linkedThread],
    });
    render(<App transport={transport} />);

    const sidebarEl = await screen.findByLabelText("Spatial Sidebar");
    const sidebar = within(sidebarEl);

    // 1. Root workspace is explicitly pinned at row 0 ahead of lower sort_order linked worktree.
    const harnOrder = () =>
      Array.from(sidebarEl.querySelectorAll<HTMLElement>("[data-tree-depth]")).map(
        (el) => el.querySelector("span.truncate")?.textContent,
      );
    await waitFor(() => {
      expect(harnOrder().slice(0, 2)).toEqual(["main", "feat/linked"]);
    });

    // 2. From a linked worktree while the project is collapsed, project '+' -> New thread
    //    expands the project, switches directly to the root draft without fetching root history,
    //    focuses the composer, and sends a thread in the root directory.
    fireEvent.click(sidebar.getByText("feat/linked"));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /Linked thread/ })).toBeInTheDocument();
    });
    fireEvent.click(sidebar.getByRole("button", { name: project.name }));
    expect(sidebar.queryByText("feat/linked")).not.toBeInTheDocument();

    const historyCallsBefore = transport.calls.filter((m) => m === METHOD_THREAD_EVENTS).length;
    fireEvent.click(sidebar.getByRole("button", { name: `New thread or worktree in ${project.name}` }));
    const projectMenu = screen.getByRole("menu", { name: `New actions for ${project.name}` });
    expect(within(projectMenu).getByRole("menuitem", { name: /New thread/i })).toHaveTextContent(
      "In project root · main",
    );
    expect(within(projectMenu).getByRole("menuitem", { name: /New worktree/i })).toBeEnabled();
    fireEvent.click(within(projectMenu).getByRole("menuitem", { name: /New thread/i }));

    expectWorkspaceBrief("main");
    expect(sidebar.getByText("feat/linked")).toBeInTheDocument();
    expect(transport.calls.filter((m) => m === METHOD_THREAD_EVENTS).length).toBe(
      historyCallsBefore,
    );
    const composer = screen.getByPlaceholderText(/Ask Codex/i);
    expect(composer).toHaveFocus();

    fireEvent.change(composer, { target: { value: "Start in original repo" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => {
      expect(transport.threadCreateParams).toHaveLength(1);
    });
    expect(transport.threadCreateParams[0]?.workspace_id).toBe(workspace.id);
    expect(harnOrder().slice(0, 2)).toEqual(["main", "feat/linked"]);

    // 3. Even when the root workspace is already active and the project is collapsed, '+' -> New thread expands it.
    fireEvent.click(sidebar.getByRole("button", { name: project.name }));
    expect(sidebar.queryByText("main")).not.toBeInTheDocument();
    fireEvent.click(sidebar.getByRole("button", { name: `New thread or worktree in ${project.name}` }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New thread/i }));
    expect(sidebar.getByText("main")).toBeInTheDocument();
    expectWorkspaceBrief("main");

    // 4. Plain non-Git directory: switching while already in draft mode re-focuses composer,
    //    allows direct New thread in the plain directory, and disables worktree actions.
    fireEvent.click(
      sidebar.getByRole("button", { name: `New thread or worktree in ${plainProject.name}` }),
    );
    const plainMenu = screen.getByRole("menu", { name: `New actions for ${plainProject.name}` });
    const plainNewWorktree = within(plainMenu).getByRole("menuitem", { name: /New worktree/i });
    expect(plainNewWorktree).toBeDisabled();
    expect(plainNewWorktree).toHaveTextContent("Requires a Git repository");
    fireEvent.click(within(plainMenu).getByRole("menuitem", { name: /New thread/i }));

    expectWorkspaceBrief("local");
    const plainComposer = screen.getByPlaceholderText(/Ask Codex/i);
    expect(plainComposer).toHaveFocus();

    // Mod+Shift+N on a plain directory notifies instead of opening NewWorkspaceModal.
    fireEvent.keyDown(window, { key: "N", ctrlKey: true, shiftKey: true });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByText("Worktrees require a Git repository")).toBeInTheDocument();

    // Workspace "..." menu disables Create child worktree on plain_directory.
    fireEvent.click(sidebar.getByRole("button", { name: `Workspace actions for ${plainWs.name}` }));
    const plainChildItem = screen.getByRole("menuitem", { name: /Create child worktree/i });
    expect(plainChildItem).toBeDisabled();
    expect(plainChildItem).toHaveTextContent("Requires a Git repository");
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });

    // Send a thread directly in the plain directory.
    fireEvent.change(plainComposer, { target: { value: "Summarize notes folder" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => {
      expect(transport.threadCreateParams).toHaveLength(2);
    });
    expect(transport.threadCreateParams[1]?.workspace_id).toBe(plainWs.id);

    // 5. From the plain directory project, clicking Git project's '+' -> New thread targets Git root.
    fireEvent.click(sidebar.getByRole("button", { name: `New thread or worktree in ${project.name}` }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New thread/i }));
    expectWorkspaceBrief("main");

    // 6. Reopening the same project's '+' -> New thread while already composing refocuses the composer
    //    and preserves unsent draft text.
    const sameDraftComposer = screen.getByPlaceholderText(/Ask Codex/i);
    fireEvent.change(sameDraftComposer, { target: { value: "Keep my root draft" } });
    fireEvent.click(sidebar.getByRole("button", { name: `New thread or worktree in ${project.name}` }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New thread/i }));
    expect(sameDraftComposer).toHaveValue("Keep my root draft");
    expect(sameDraftComposer).toHaveFocus();

    // 7. Permission mode overrides stay isolated per workspace draft when switching across projects.
    await waitFor(() =>
      expect(screen.getByTitle("Driver-native permission modes")).toBeInTheDocument(),
    );
    fireEvent.click(screen.getByTitle("Driver-native permission modes"));
    fireEvent.click(screen.getByRole("button", { name: /Read-only/i }));
    expect(screen.getByTitle("Driver-native permission modes")).toHaveTextContent("Read-only");

    fireEvent.click(
      sidebar.getByRole("button", { name: `New thread or worktree in ${plainProject.name}` }),
    );
    fireEvent.click(screen.getByRole("menuitem", { name: /New thread/i }));
    fireEvent.change(screen.getByPlaceholderText(/Ask Codex/i), {
      target: { value: "Plain project draft" },
    });
    fireEvent.click(screen.getByTitle("Driver-native permission modes"));
    fireEvent.click(screen.getByRole("button", { name: /Workspace write/i }));
    expect(screen.getByTitle("Driver-native permission modes")).toHaveTextContent("Workspace write");

    // Returning to the Git project restores Read-only and sends with read-only (no leakage).
    fireEvent.click(sidebar.getByRole("button", { name: `New thread or worktree in ${project.name}` }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New thread/i }));
    expect(screen.getByPlaceholderText(/Ask Codex/i)).toHaveValue("Keep my root draft");
    expect(screen.getByTitle("Driver-native permission modes")).toHaveTextContent("Read-only");
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => {
      expect(transport.threadCreateParams).toHaveLength(3);
    });
    expect(transport.threadCreateParams[2]).toMatchObject({
      workspace_id: workspace.id,
      permission_mode: "read-only",
    });

    // Returning to the plain project retains Workspace write and sends with workspace-write.
    fireEvent.click(
      sidebar.getByRole("button", { name: `New thread or worktree in ${plainProject.name}` }),
    );
    fireEvent.click(screen.getByRole("menuitem", { name: /New thread/i }));
    expect(screen.getByPlaceholderText(/Ask Codex/i)).toHaveValue("Plain project draft");
    expect(screen.getByTitle("Driver-native permission modes")).toHaveTextContent("Workspace write");
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => {
      expect(transport.threadCreateParams).toHaveLength(4);
    });
    expect(transport.threadCreateParams[3]).toMatchObject({
      workspace_id: plainWs.id,
      permission_mode: "workspace-write",
    });

    // 8. An open project menu updates live when workspace_upserted arrives after project_upserted.
    const latePlainProj: Project = {
      ...plainProject,
      id: "prj_late_plain",
      root_workspace_id: "ws_late_plain",
      name: "late-notes",
      root_path: "/tmp/late-notes",
    };
    act(() => {
      transport.pushCatalogChanged({ kind: "project_upserted", project: latePlainProj });
    });
    fireEvent.click(
      sidebar.getByRole("button", { name: `New thread or worktree in ${latePlainProj.name}` }),
    );
    const lateMenu = screen.getByRole("menu", { name: `New actions for ${latePlainProj.name}` });
    expect(within(lateMenu).getByRole("menuitem", { name: /New thread/i })).toBeDisabled();
    expect(within(lateMenu).getByRole("menuitem", { name: /New worktree/i })).toBeDisabled();

    act(() => {
      transport.pushCatalogChanged({
        kind: "workspace_upserted",
        workspace: {
          ...plainWs,
          id: latePlainProj.root_workspace_id,
          project_id: latePlainProj.id,
          name: latePlainProj.name,
          path: latePlainProj.root_path,
          vcs_kind: "plain_directory",
        },
      });
    });
    expect(within(lateMenu).getByRole("menuitem", { name: /New thread/i })).toBeEnabled();
    expect(within(lateMenu).getByRole("menuitem", { name: /New thread/i })).toHaveTextContent(
      "In project folder",
    );
    expect(within(lateMenu).getByRole("menuitem", { name: /New worktree/i })).toBeDisabled();
    expect(within(lateMenu).getByRole("menuitem", { name: /New worktree/i })).toHaveTextContent(
      "Requires a Git repository",
    );

    // 9. Moving keyboard focus outside an open sidebar menu (e.g. Mod+N focusing composer) dismisses it.
    fireEvent.keyDown(window, { key: "n", ctrlKey: true });
    expect(
      screen.queryByRole("menu", { name: `New actions for ${latePlainProj.name}` }),
    ).not.toBeInTheDocument();

    // 10. While disconnected, Mod+Shift+N on a Git project notifies instead of opening NewWorkspaceModal.
    fireEvent.click(sidebar.getByText("main"));
    act(() => transport.simulateDisconnect("daemon disconnected"));
    fireEvent.keyDown(window, { key: "N", ctrlKey: true, shiftKey: true });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByText("Reconnect before creating a worktree")).toBeInTheDocument();
  });

  it("isolates composer Enter during preflight and focuses zero-input creation when ready", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
    });
    let finish!: (result: WorkspaceCreatePreflightResult) => void;
    transport.preflights.push(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    render(<App transport={transport} />);
    const composer = await screen.findByPlaceholderText(/Ask Codex/i);
    composer.focus();
    fireEvent.change(composer, { target: { value: "Unsent draft" } });
    fireEvent.keyDown(composer, { key: "N", ctrlKey: true, shiftKey: true });
    const dialog = screen.getByRole("dialog");
    expect(dialog).toContainElement(document.activeElement as HTMLElement);
    expect(screen.getByText("Checking Git repository...")).toBeInTheDocument();
    fireEvent.keyDown(document.activeElement!, { key: "Enter" });
    fireEvent.submit(dialog.querySelector("form")!);
    expect(transport.workspaceCreateParams).toEqual([]);
    expect(composer).toHaveValue("Unsent draft");
    await act(async () => finish({ kind: "ready", resolved_base_ref: "main" }));
    const button = screen.getByRole("button", { name: "Create workspace" });
    expect(button).toHaveFocus();
    // jsdom does not synthesize a button click from Enter.
    if (fireEvent.keyDown(document.activeElement!, { key: "Enter" })) fireEvent.click(button);
    await waitFor(() => expect(transport.workspaceCreateParams).toHaveLength(1));
    expect(transport.workspaceCreateParams[0]).toEqual({
      project_id: project.id,
      mode: { kind: "new_worktree" },
    });
    expect(transport.calls).not.toContain(METHOD_THREAD_SEND_MESSAGE);
  });

  it("ignores stale preflight before debounce and preserves focus in Advanced", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
    });
    let finish!: (result: WorkspaceCreatePreflightResult) => void;
    transport.preflights.push(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "New thread or worktree in harn" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New worktree/i }));
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    const input = screen.getByLabelText("Base ref (optional)");
    input.focus();
    fireEvent.change(input, { target: { value: "trunk" } });
    await act(async () => finish({ kind: "ready", resolved_base_ref: "stale" }));
    const submit = screen.getByRole("button", { name: "Create workspace" });
    expect(submit).toBeDisabled();
    expect(screen.getByText("Checking Git repository...")).toBeInTheDocument();
    expect(transport.calls.filter((m) => m === METHOD_WORKSPACE_PREFLIGHT_CREATE)).toHaveLength(1);
    await waitFor(() => expect(submit).toBeEnabled());
    expect(input).toHaveFocus();
    expect(screen.getByText(/new branch from trunk/)).toBeInTheDocument();
  });

  it("blocks unavailable repositories and expands Advanced for a missing base on retry", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
    });
    transport.preflights.push(
      Promise.resolve({ kind: "not_git_repository" }),
      Promise.resolve({ kind: "unborn_repository" }),
      Promise.resolve({ kind: "base_ref_not_found", base_ref: "main" }),
    );
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "New thread or worktree in harn" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New worktree/i }));
    const submit = screen.getByRole("button", { name: "Create workspace" });
    for (const message of [/not a Git repository/i, /has no commits yet/i]) {
      await screen.findByText(message);
      expect(submit).toBeDisabled();
      expect(screen.queryByLabelText("Base ref (optional)")).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Retry check" }));
    }
    await screen.findByText(/could not be resolved/i);
    expect(submit).toBeDisabled();
    expect(screen.getByLabelText("Base ref (optional)")).toBeInTheDocument();
  });

  it.each(["workspace", "project"] as const)(
    "invalidates %s force confirmation on in-flight and later catalog changes",
    async (scope) => {
      const { project, workspace, instance } = makeBaseSeed();
      const parent: Workspace = {
        ...workspace,
        id: "ws_parent",
        vcs_kind: "git_worktree",
        name: "topic",
        branch_or_change: "topic",
        path: "/tmp/topic",
      };
      const child = (id: string): Workspace => ({
        ...parent,
        id,
        name: id,
        path: "/tmp/" + id,
        parent_workspace_id: parent.id,
        branch_or_change: id,
      });
      const transport = new FakeGate1LiveTransport({
        projects: [project],
        workspaces: [workspace, parent, child("a")],
        instances: [instance],
        dirtyFilesByWs: { ws_parent: 2 },
      });
      render(<App transport={transport} />);
      const isProject = scope === "project";
      if (isProject)
        fireEvent.click(await screen.findByRole("button", { name: "Remove project harn" }));
      else {
        fireEvent.click(await screen.findByRole("button", { name: "Workspace actions for topic" }));
        fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));
        fireEvent.click(screen.getByRole("radio", { name: /Remove all descendants/ }));
      }
      const dialog = screen.getByRole("dialog");
      for (const summary of [
        "Will be permanently deleted",
        "Will be kept",
        "artifact index records",
        "external files on disk",
        "Local Git branches",
      ])
        expect(dialog).toHaveTextContent(summary);
      expect(dialog).not.toHaveTextContent(/Unregister|Local branch bindings/);
      const safe = () => fireEvent.click(screen.getByRole("button", { name: "Remove " + scope }));
      const push = (id: string) =>
        act(() =>
          transport.pushCatalogChanged({ kind: "workspace_upserted", workspace: child(id) }),
        );
      const deferRemove = () => {
        let finish!: () => void;
        const gate = new Promise<void>((resolve) => {
          finish = resolve;
        });
        if (isProject) transport.deferNextProjectRemove(gate);
        else transport.deferNextWorkspaceRemove(gate);
        return finish;
      };
      const finish = deferRemove();
      safe();
      push("b");
      await act(async () => finish());
      expect(screen.queryByRole("checkbox")).toBeNull();
      safe();
      fireEvent.click(await screen.findByRole("checkbox"));
      expect(screen.getByRole("alert")).toHaveTextContent("file(s) in topic");
      expect(dialog).toHaveTextContent("locked worktrees and initialized submodules");
      push("c");
      expect(screen.queryByRole("checkbox")).toBeNull();
      safe();
      const confirm = await screen.findByRole("checkbox");
      expect(confirm).not.toBeChecked();
      fireEvent.click(confirm);
      const expected = isProject ? [workspace.id, parent.id, "a", "b", "c"] : ["a", "b", "c"];
      const failChanged = (ids: string[]) => {
        const changed = new HarnRpcError({
          code: RPC_CODE_WORKSPACES_CHANGED,
          message: "changed",
          data: { kind: "workspaces_changed", actual_workspace_ids: ids },
        });
        if (isProject) transport.failNextProjectRemove(changed);
        else transport.failNextWorkspaceRemove(changed);
      };
      failChanged([...expected, "remote"]);
      fireEvent.click(screen.getByRole("button", { name: /^Force remove/ }));
      await screen.findByText(/changed while this dialog was open/);
      expect(dialog).toHaveTextContent("remote");
      expect(screen.queryByRole("checkbox")).toBeNull();
      const requests = isProject ? transport.projectRemoveParams : transport.workspaceRemoveParams;
      expect(requests.map((r) => r.remove_mode)).toEqual(["safe", "safe", "safe", "force"]);
      const snapshot = isProject
        ? { expected_workspace_ids: expected }
        : { child_policy: { kind: "remove_children", expected_descendant_ids: expected } };
      expect(requests.at(-2)).toMatchObject(snapshot);
      expect(requests.at(-1)).toMatchObject(snapshot);
      push("remote");
      expect(screen.getByText(/changed while this dialog was open/)).toBeInTheDocument();

      // The next catalog update arrives before the RPC reports its snapshot mismatch.
      const finishRetry = deferRemove();
      failChanged([...expected, "remote", "early"]);
      safe();
      expect(screen.queryByText(/changed while this dialog was open/)).toBeNull();
      push("early");
      await act(async () => finishRetry());
      expect(screen.getByText(/changed while this dialog was open/)).toBeInTheDocument();
      expect(dialog).toHaveTextContent("early");
      expect(screen.queryByRole("checkbox")).toBeNull();
      expect(requests.at(-1)?.remove_mode).toBe("safe");
      safe();
      expect(screen.queryByText(/changed while this dialog was open/)).toBeNull();
      expect(await screen.findByRole("checkbox")).not.toBeChecked();
      expect(requests.at(-1)?.remove_mode).toBe("safe");
      failChanged(isProject ? [...expected, "remote", "early", "ws_unseen"] : []);
      fireEvent.click(screen.getByRole("checkbox"));
      fireEvent.click(screen.getByRole("button", { name: /^Force remove/ }));
      if (isProject) {
        await screen.findByText(/changed while this dialog was open/);
        transport.failNextProjectRemove(
          new HarnRpcError({
            code: RPC_CODE_DIRTY_WORKSPACE,
            message: "dirty",
            data: {
              kind: "dirty_workspace",
              dirty_files: 3,
              dirty_workspace_ids: [parent.id, "ws_unseen"],
            },
          }),
        );
        safe();
        expect(await screen.findByRole("alert")).toHaveTextContent("file(s) in topic, ws_unseen");
      } else {
        await screen.findByText(/No child workspaces remain/);
        expect(dialog).not.toHaveTextContent("Review the updated list below");
        expect(screen.queryByRole("radiogroup")).toBeNull();
        expect(screen.queryByRole("checkbox")).toBeNull();
      }
    },
  );

  it("auto-detects project default_base_ref, creates multi-level worktrees via workspace.create, handles existing branches and branch_in_use conflicts in live mode", async () => {
    const { instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      detectedDefaultBaseRef: "master",
      conflictTrailingSlash: true,
      externalBranchConflicts: {
        "ext/outside": "/tmp/external-checkout",
      },
      instances: [instance],
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Add project" })).toBeInTheDocument();
    });

    // 1. Leave the base ref empty to detect "master" while checked out on "main".
    fireEvent.click(screen.getByRole("button", { name: "Add project" }));
    fireEvent.change(screen.getByLabelText("Project folder path"), {
      target: { value: "/home/demo/Code/Rust/harn" },
    });
    expect(screen.queryByLabelText("Base ref (optional)")).toBeNull();
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "Add project" }),
    );

    await waitFor(() => {
      expectWorkspaceBrief("main");
    });
    expect(transport.projectAddParams).toEqual([
      {
        root_path: "/home/demo/Code/Rust/harn",
        name: null,
        default_base_ref: null,
      },
    ]);

    fireEvent.click(screen.getByRole("button", { name: "New thread or worktree in harn" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New worktree/i }));
    expect(screen.queryByLabelText("New branch name (optional)")).toBeNull();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    let releaseCreate!: () => void;
    transport.deferNextWorkspaceCreate(
      new Promise<void>((resolve) => {
        releaseCreate = resolve;
      }),
    );
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "feat/parent" },
    });
    fireEvent.change(screen.getByLabelText("Workspace name (optional)"), {
      target: { value: "Parent Feature" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    // Second click while submitting must be ignored, and tabs/inputs stay locked while in flight
    const creatingBtn = screen.getByRole("button", { name: "Creating..." });
    expect(creatingBtn).toBeDisabled();
    expect(screen.getByLabelText("New branch name (optional)")).toBeDisabled();
    expect(screen.getByRole("radio", { name: "Existing local branch" })).toBeDisabled();
    fireEvent.click(creatingBtn);
    releaseCreate();

    await waitFor(() => {
      expectWorkspaceBrief("feat/parent");
    });
    expect(transport.workspaceCreateParams).toHaveLength(1);
    expect(transport.workspaceCreateParams[0]).toEqual({
      project_id: "prj_1",
      name: "Parent Feature",
      mode: {
        kind: "new_worktree",
        branch_name: "feat/parent",
        base_ref: undefined,
        parent_workspace_id: undefined,
      },
    });

    // 3. Open live-mode workspace "..." menu -> both Create child worktree and Remove workspace are available in B2b
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for Parent Feature" }));
    expect(screen.getByRole("menuitem", { name: "Create child worktree" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Remove workspace" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("menuitem", { name: "Create child worktree" }));
    expect(
      screen.getByRole("dialog", { name: "Create child worktree from feat/parent" }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("tablist")).not.toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    expect(screen.queryByRole("radio", { name: "Existing local branch" })).toBeNull();
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "feat/child" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));

    await waitFor(() => {
      expectWorkspaceBrief("feat/child");
    });
    expect(transport.workspaceCreateParams[1]).toEqual({
      project_id: "prj_1",
      name: undefined,
      mode: {
        kind: "new_worktree",
        branch_name: "feat/child",
        base_ref: undefined,
        parent_workspace_id: "ws_2",
      },
    });

    // 4. Create 3rd-level grandchild worktree from feat/child -> all 3 levels render in sidebar
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/child" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Create child worktree" }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "feat/grandchild" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));

    await waitFor(() => {
      expectWorkspaceBrief("feat/grandchild");
    });

    const sidebarRows = Array.from(
      document.querySelectorAll<HTMLElement>(
        'aside[aria-label="Spatial Sidebar"] [data-tree-depth]',
      ),
    ).map((el) => ({
      depth: Number(el.dataset.treeDepth),
      branch: el.querySelector("span.harn-mono.truncate")?.textContent?.split(" · ")[0] ?? "",
    }));
    expect(sidebarRows).toEqual([
      { depth: 0, branch: "main" },
      { depth: 0, branch: "feat/parent" },
      { depth: 1, branch: "feat/child" },
      { depth: 2, branch: "feat/grandchild" },
    ]);

    // 5. Exception #9 (branch_in_use): external conflict shows path without Jump button; internal conflict (with trailing slash) jumps cleanly
    fireEvent.click(screen.getByRole("button", { name: "New thread or worktree in harn" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New worktree/i }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "ext/outside" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    await waitFor(() => {
      expect(screen.getByText("/tmp/external-checkout")).toBeInTheDocument();
      expect(screen.getByText(/checked out outside Harn/i)).toBeInTheDocument();
    });
    expect(screen.queryByRole("button", { name: /Jump to/i })).not.toBeInTheDocument();

    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "feat/parent" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Jump to Parent Feature" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Jump to Parent Feature" }));
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expectWorkspaceBrief("feat/parent");
    });

    fireEvent.click(screen.getByRole("button", { name: "New thread or worktree in harn" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New worktree/i }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    fireEvent.click(screen.getByRole("radio", { name: "Existing local branch" }));
    expect(screen.getByRole("button", { name: "Create workspace" })).toBeDisabled();
    fireEvent.change(screen.getByLabelText("Existing local branch"), {
      target: { value: "release/v1" },
    });
    expect(screen.getByText(/checking out existing branch release\/v1/)).toHaveTextContent(
      "Diffs compare against master",
    );
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    await waitFor(() => expectWorkspaceBrief("release/v1"));
    expect(transport.workspaceCreateParams.at(-1)?.mode).toEqual({
      kind: "existing_branch_worktree",
      branch_name: "release/v1",
    });
  });

  it("does not close a newly opened modal on stale completion, resets retargeted workspace modal on Mod+Shift+N, and preserves trailing spaces in POSIX conflict paths", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      externalBranchConflicts: {
        // Distinct POSIX path with a trailing space must NOT falsely match workspace.path
        "ext/trailing-space": `${workspace.path} `,
      },
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expectWorkspaceBrief("main");
    });

    // 1. POSIX trailing space in conflict_path is preserved (no false Jump to main)
    fireEvent.click(screen.getByRole("button", { name: "New thread or worktree in harn" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /New worktree/i }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "ext/trailing-space" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    await waitFor(() => {
      expect(screen.getByText(/checked out outside Harn/i)).toBeInTheDocument();
    });
    expect(screen.queryByRole("button", { name: /Jump to/i })).not.toBeInTheDocument();

    // 2. Submit a deferred creation, dismiss via Escape, open Add Project -> stale completion must NOT close Add Project
    let releaseDeferred!: () => void;
    transport.deferNextWorkspaceCreate(
      new Promise<void>((resolve) => {
        releaseDeferred = resolve;
      }),
    );
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "feat/in-flight" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    expect(screen.getByRole("button", { name: "Creating..." })).toBeDisabled();

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "New project" }));
    expect(screen.getByRole("dialog", { name: "Add project to Local" })).toBeInTheDocument();

    releaseDeferred();
    await waitFor(() => {
      expectWorkspaceBrief("feat/in-flight");
    });
    // The unrelated Add Project dialog remains open
    expect(screen.getByRole("dialog", { name: "Add project to Local" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close modal" }));

    // 3. Opening a child-worktree modal and pressing Mod+Shift+N remounts with clean top-level state
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for harn" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Create child worktree" }));
    expect(
      screen.getByRole("dialog", { name: "Create child worktree from main" }),
    ).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "stale-child-draft" },
    });

    fireEvent.keyDown(window, { key: "N", ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(
        screen.getByRole("dialog", { name: "New isolated workspace in harn" }),
      ).toBeInTheDocument();
    });
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    expect((screen.getByLabelText("New branch name (optional)") as HTMLInputElement).value).toBe(
      "",
    );
    expect(screen.getByRole("radio", { name: "New branch" })).toBeChecked();
  });

  it("browses host directories via fs.list_dir in AddProjectModal with fallback, hidden toggle, and filter", async () => {
    const { instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      detectedDefaultBaseRef: "master",
      instances: [instance],
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Add project" })).toBeInTheDocument();
    });

    // A missing initial directory falls back to the host home directory.
    fireEvent.click(screen.getByRole("button", { name: "Add project" }));
    fireEvent.change(screen.getByLabelText("Project folder path"), {
      target: { value: "/does/not/exist" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Browse" }));

    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Directory browser" })).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Code" })).toBeInTheDocument();
    });
    expect(screen.queryByRole("button", { name: ".hidden-dir" })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Toggle hidden folders" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: ".hidden-dir" })).toBeInTheDocument();
    });

    const browser = within(screen.getByRole("region", { name: "Directory browser" }));
    const listCalls = () => transport.calls.filter((method) => method === METHOD_FS_LIST_DIR).length;
    const homeCalls = listCalls();
    const current = browser.getByText("demo");
    expect(current).toHaveAttribute("aria-current", "location");
    expect(browser.queryByRole("button", { name: "demo" })).not.toBeInTheDocument();
    expect(browser.queryByRole("button", { name: "Clear selection" })).not.toBeInTheDocument();
    fireEvent.click(browser.getByRole("button", { name: "Code" }));
    fireEvent.click(current);
    expect(browser.getByRole("button", { name: "Code", pressed: true })).toBeInTheDocument();
    expect(browser.getByText("/home/demo/Code")).toBeInTheDocument();

    fireEvent.click(browser.getByRole("button", { name: "Clear selection" }));
    expect(browser.getByText("/home/demo")).toBeInTheDocument();
    expect(browser.getByRole("button", { name: "Use current folder" })).toBeEnabled();
    expect(browser.queryByRole("button", { name: "Clear selection" })).not.toBeInTheDocument();

    fireEvent.click(browser.getByRole("button", { name: "Code" }));
    expect(browser.getByRole("button", { name: "Use selected" })).toBeEnabled();
    fireEvent.click(browser.getByTestId("directory-list"));
    expect(browser.getByText("/home/demo")).toBeInTheDocument();
    expect(browser.getByRole("button", { name: "Use current folder" })).toBeEnabled();
    expect(listCalls()).toBe(homeCalls);

    fireEvent.doubleClick(browser.getByRole("button", { name: "Code" }));
    fireEvent.click(await browser.findByRole("button", { name: "Open Rust" }));
    fireEvent.click(await browser.findByRole("button", { name: "harn" }));
    const filter = browser.getByLabelText("Filter folders");
    fireEvent.change(filter, { target: { value: " HAR " } });
    expect(browser.getByRole("button", { name: "Use selected" })).toBeEnabled();
    fireEvent.change(filter, { target: { value: "picked" } });
    expect(browser.queryByRole("button", { name: "harn" })).not.toBeInTheDocument();
    expect(browser.getByText("/home/demo/Code/Rust")).toBeInTheDocument();
    expect(browser.getByRole("button", { name: "Use current folder" })).toBeEnabled();
    fireEvent.change(filter, { target: { value: "" } });
    expect(browser.getByRole("button", { name: "harn", pressed: false })).toBeInTheDocument();
    expect(browser.getByRole("button", { name: "Use current folder" })).toBeEnabled();
    expect(browser.queryByRole("button", { name: "Clear selection" })).not.toBeInTheDocument();
    fireEvent.change(filter, { target: { value: "picked" } });
    fireEvent.click(browser.getByRole("button", { name: "picked-repo" }));
    expect(browser.getByText("/home/demo/Code/Rust/picked-repo")).toBeInTheDocument();
    expect(listCalls()).toBe(homeCalls + 2);
    fireEvent.click(browser.getByRole("button", { name: "Use selected" }));

    expect(screen.queryByRole("region", { name: "Directory browser" })).not.toBeInTheDocument();
    expect((screen.getByLabelText("Project folder path") as HTMLInputElement).value).toBe(
      "/home/demo/Code/Rust/picked-repo",
    );

    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "Add project" }),
    );
    await waitFor(() => {
      expectWorkspaceBrief("master");
    });
    expect(transport.projectAddParams[0]?.root_path).toBe("/home/demo/Code/Rust/picked-repo");

    fireEvent.click(screen.getByRole("button", { name: "New project" }));
    fireEvent.click(screen.getByRole("button", { name: "Browse" }));
    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Directory browser" })).toBeInTheDocument();
    });
    fireEvent.click(await screen.findByRole("button", { name: "/" }));
    fireEvent.doubleClick(await screen.findByRole("button", { name: "tmp" }));
    fireEvent.doubleClick(await screen.findByRole("button", { name: "picked-local-ws" }));
    expect(await screen.findByText("/tmp/picked-local-ws")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Use current folder" }));
    expect((screen.getByLabelText("Project folder path") as HTMLInputElement).value).toBe(
      "/tmp/picked-local-ws",
    );
    fireEvent.click(screen.getByRole("button", { name: "Add project" }));
    await waitFor(() => {
      expectWorkspaceBrief("local");
    });
  });

  it("preserves trailing spaces when selecting, reopening, and adding a host folder", async () => {
    const path = "/home/demo/Repo ";
    const transport = new FakeGate1LiveTransport({
      virtualDirs: [
        { path: "/home/demo", isGitRepo: false },
        { path, isGitRepo: true },
      ],
    });
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Add project" }));
    const dialog = within(screen.getByRole("dialog"));
    fireEvent.click(dialog.getByRole("button", { name: "Browse" }));
    fireEvent.click(await dialog.findByRole("button", { name: "Repo" }));
    fireEvent.click(dialog.getByRole("button", { name: "Use selected" }));
    expect(dialog.getByLabelText("Project folder path")).toHaveValue(path);

    fireEvent.click(dialog.getByRole("button", { name: "Browse" }));
    expect(await dialog.findByText(path, { trim: false })).toBeInTheDocument();
    fireEvent.click(dialog.getByRole("button", { name: "Use current folder" }));
    fireEvent.click(dialog.getByRole("button", { name: "Add project" }));
    await waitFor(() => expect(transport.projectAddParams[0]?.root_path).toBe(path));
  });

  it("refreshes only accounts advertising independent quota on mount and after Refresh", async () => {
    const { instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      instances: [instance, { ...instance, id: "other", driver_kind: "agy", settings: { label: "Other", worker_access: "enabled" } }],
      healthOverrides: {
        other: {
          state: "healthy",
          auth: { state: "unknown" },
          models: [],
          allowed_permission_modes: [],
        },
      },
    });
    const rpc = vi.spyOn(transport, "call");
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    const queries = () => rpc.mock.calls.filter(([method]) => method === METHOD_PROVIDER_REFRESH_QUOTA);
    const expected = [METHOD_PROVIDER_REFRESH_QUOTA, { instance_id: "other" }];
    await waitFor(() => expect(queries()).toEqual([expected]));
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(queries()).toEqual([expected, expected]));
  });

  it("keeps a removed account draft intact until the author chooses another account", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const other: ProviderInstance = {
      ...instance, id: "prv_other", settings: { label: "Other", worker_access: "enabled" },
    };
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace], instances: [instance, other],
    });
    render(<App transport={transport} />);
    const composer = await screen.findByPlaceholderText(/Ask Codex · Live/);
    fireEvent.change(composer, { target: { value: "Unsent work" } });
    expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
    act(() => transport.pushCatalogChanged({ kind: "provider_instance_removed", instance_id: instance.id }));
    expect(await screen.findByText(/selected account was removed/i)).toBeVisible();
    expect(screen.getByDisplayValue("Unsent work")).toBeVisible();
    expect(screen.getByRole("button", { name: "Send message" })).toBeDisabled();
    fireEvent.keyDown(composer, { key: "Enter" });
    expect(transport.threadCreateParams).toEqual([]);
  });

  it("preserves attachments when a resync drops the selected draft account", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project], workspaces: [workspace], instances: [instance],
    });
    const controller = new WorkbenchController(transport);
    controller.connect(transport);
    try {
      await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
      controller.selectDraftAccount(instance.id);
      controller.setComposerDraft("Review");
      controller.addComposerChip({ kind: "dom", label: "Selection", payload: "body" });
      transport.pushCatalogSnapshot({
        projects: [project], workspaces: [workspace], threads: [],
        provider_instances: [{ ...instance, id: "other" }],
      });
      expect(controller.getSnapshot()).toMatchObject({
        draftChoices: { account: { kind: "removed", id: instance.id }, modelId: null, permissionMode: null },
        composerDraft: "Review",
        composerChips: [{ label: "Selection" }],
      });
      controller.selectDraftAccount("other");
      expect(controller.getSnapshot().draftChoices.account).toEqual({
        kind: "selected",
        id: "other",
      });
    } finally {
      controller.disconnect();
    }
  });

  it("offers reload and explicit overwrite when another client edits the account", async () => {
    const { instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({ instances: [instance] });
    const call = vi.spyOn(transport, "call");
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit provider Codex · Live" }));
    const label = screen.getByLabelText("Account label");
    for (const revision of [2, 3]) {
      fireEvent.change(label, { target: { value: "My edit" } });
      const settings = { ...instance.settings, label: "Remote " + revision };
      act(() => transport.pushCatalogChanged({
        kind: "provider_instance_upserted", instance: { ...instance, settings, revision },
      }));
      fireEvent.click(screen.getByRole("button", { name: "Save changes" }));
      expect(await screen.findByRole("alert")).toHaveTextContent("Your edits are still here");
      expect(label).toHaveValue("My edit");
      if (revision === 2) {
        fireEvent.click(screen.getByRole("button", { name: "Reload latest" }));
        expect(label).toHaveValue("Remote 2");
      }
    }
    fireEvent.click(screen.getByRole("button", { name: "Overwrite latest" }));
    expect(await screen.findByRole("region", { name: "Provider My edit" })).toBeVisible();
    expect(call).toHaveBeenLastCalledWith(METHOD_PROVIDER_PROBE_HEALTH, expect.objectContaining({ instance_id: instance.id }));
    expect(call).toHaveBeenCalledWith(METHOD_PROVIDER_UPDATE_INSTANCE, {
      instance_id: instance.id, expected_revision: 3, settings: { ...instance.settings, label: "My edit" },
    });
  });

  it("saves and clears Agy instructions and explains missing append support", async () => {
    const { instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      instances: [instance, { ...instance, id: "agy", driver_kind: "agy", settings: { label: "Agy", worker_access: "enabled" } }],
      healthOverrides: {
        agy: {
          state: "healthy",
          auth: { state: "unknown" },
          models: [],
          allowed_permission_modes: [],
          supports_system_prompt_append: false,
        },
      },
    });
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit provider Agy" }));
    const input = await screen.findByLabelText("Additional system instructions");
    const save = screen.getByRole("button", { name: "Save changes" });
    expect(save).toBeDisabled();
    fireEvent.change(input, { target: { value: "Use short sentences." } });
    expect(await screen.findByRole("alert")).toHaveTextContent("won’t be applied");
    fireEvent.click(save);
    await screen.findByText("Account saved");
    fireEvent.click(screen.getByRole("button", { name: "Close modal" }));
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit provider Agy" }));
    const saved = await screen.findByLabelText("Additional system instructions");
    expect(saved).toHaveValue("Use short sentences.");
    fireEvent.change(saved, { target: { value: "   " } });
    fireEvent.click(screen.getByRole("button", { name: "Clear instructions" }));
    await waitFor(() => expect(saved).toHaveValue(""));
    fireEvent.click(screen.getByRole("button", { name: "Save changes" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("keeps Agy connected with a depleted model pool and preserves the snapshot on refresh failure", async () => {
    const { now, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      instances: [{
        ...instance,
        driver_kind: "agy",
        settings: { label: "Agy", worker_access: "enabled" },

      }],
      healthOverrides: {
        [instance.id]: {
          state: "healthy",
          auth: { state: "unknown" },
          tier: { id: "test", name: "Test Plan" },
          models: [],
          allowed_permission_modes: [],
        },
      },
    });
    transport.setInstanceQuota(instance.id, {
          buckets: [],
          model_groups: [
            { name: "Gemini", pools: [
              { id: "week", name: "Weekly", remaining_basis_points: 2500, resets_at_ms: now + 1000 },
            ] },
            { name: "Other models", pools: [
              { id: "other", name: "Weekly", remaining_basis_points: 0 },
              { id: "5h", name: "Five hours" },
            ] },
          ],
    }, now);
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    const card = await screen.findByRole("region", { name: "Provider Agy" });
    expect(card).toHaveTextContent("Test Plan");
    expect(card).toHaveTextContent("Connected");
    expect(card).toHaveTextContent("Exhausted");
    expect(card).toHaveTextContent("Unknown");
    expect(card).toHaveTextContent(`Resets ${new Date(now + 1000).toLocaleString()}`);
    transport.quotaError = "agy usage failed";
    fireEvent.click(screen.getByRole("button", { name: "Refresh quota for Agy" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("agy usage failed");
    expect(card).toHaveTextContent(`Updated ${new Date(now).toLocaleString()}`);
    expect(card).toHaveTextContent("25%");
  });

  it("opens unified Settings via gear button and Mod+,, manages providers with verified presets and isolation, keeps navigation/focus/clipboard/probe invariants, and renders neutral QuotaHud wording", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      healthOverrides: {
        [instance.id]: {
          state: "healthy",
          cli_version: "0.173.0",
          auth: {
            state: "unauthenticated",
            guidance: { instructions: "Run `codex login` or configure an OpenAI API key.", action: { kind: "run_command", command: "env CODEX_HOME=/tmp/harn-dev/accounts/prv_1 codex -c 'cli_auth_credentials_store=\"file\"' login" } },
          },
          models: [],
          allowed_permission_modes: [],
          default_permission_mode: null,
        },
        prv_2: {
          state: "healthy",
          cli_version: "0.4.0",
          auth: {
            state: "unauthenticated",
            guidance: { instructions: "Run `qwen auth login` to authenticate.", action: { kind: "open_cli", command: "env HOME=/tmp/harn-dev/accounts/prv_2 XDG_CONFIG_HOME=/tmp/harn-dev/accounts/prv_2/.config XDG_DATA_HOME=/tmp/harn-dev/accounts/prv_2/.local/share XDG_CACHE_HOME=/tmp/harn-dev/accounts/prv_2/.cache XDG_STATE_HOME=/tmp/harn-dev/accounts/prv_2/.local/state qwen" } },
          },
          models: [],
          allowed_permission_modes: [],
          default_permission_mode: null,
        },
      },
    });

    const originalClipboard = navigator.clipboard;
    const copiedTexts: string[] = [];
    let failNextCopy = true;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          if (failNextCopy) {
            failNextCopy = false;
            throw new Error("clipboard denied");
          }
          copiedTexts.push(text);
        },
      },
    });

    try {
      render(<App transport={transport} />);
      await waitFor(() => {
        expect(screen.getByRole("button", { name: "Settings" })).toBeInTheDocument();
      });

      // 0. QuotaHud shows neutral configured count (not "Ready" / "connected") when no quota windows exist
      const quotaTrigger = screen.getByTitle("Quota overview");
      fireEvent.click(quotaTrigger);
      expect(screen.getByText(/1 provider\(s\) configured/i)).toBeInTheDocument();
      expect(screen.queryByText(/connected/i)).not.toBeInTheDocument();
      fireEvent.click(quotaTrigger);

      // 1. Mod+, from focused composer moves focus into Settings dialog and Tab/Shift+Tab stays contained
      const composer = screen.getByPlaceholderText(/Ask Codex · Live/i) as HTMLTextAreaElement;
      composer.focus();
      expect(document.activeElement).toBe(composer);
      fireEvent.keyDown(window, { key: ",", ctrlKey: true });
      await waitFor(() => {
        expect(screen.getByRole("dialog", { name: "Settings" })).toBeInTheDocument();
      });
      const settingsDialog = screen.getByRole("dialog", { name: "Settings" });
      const initialFocus = document.activeElement;
      expect(initialFocus).not.toBe(composer);
      expect(settingsDialog.contains(initialFocus)).toBe(true);
      // Shift+Tab from the dialog container wraps to the last focusable inside Settings, never background composer
      fireEvent.keyDown(initialFocus!, { key: "Tab", shiftKey: true });
      const wrappedLast = document.activeElement;
      expect(wrappedLast).not.toBe(initialFocus);
      expect(settingsDialog.contains(wrappedLast)).toBe(true);
      expect(wrappedLast).not.toBe(composer);
      // Tab from the last focusable wraps to the first focusable inside Settings
      fireEvent.keyDown(wrappedLast!, { key: "Tab" });
      const wrappedFirst = document.activeElement;
      expect(wrappedFirst).not.toBe(wrappedLast);
      expect(settingsDialog.contains(wrappedFirst)).toBe(true);
      expect(wrappedFirst).not.toBe(composer);

      // 2. Unauthenticated isolated Codex card renders exact CODEX_HOME login command & honest copy feedback
      const expectedCmd =
        "env CODEX_HOME=/tmp/harn-dev/accounts/prv_1 codex -c 'cli_auth_credentials_store=\"file\"' login";
      expect(within(settingsDialog).getByText(expectedCmd)).toBeInTheDocument();

      const copyBtn = screen.getByRole("button", { name: "Copy login command for Codex · Live" });
      fireEvent.click(copyBtn);
      await waitFor(() => {
        expect(screen.getByText(/Copy failed/i)).toBeInTheDocument();
      });
      expect(copyBtn).toHaveTextContent("Copy");

      fireEvent.click(copyBtn);
      await waitFor(() => {
        expect(copyBtn).toHaveTextContent("Copied");
      });
      expect(copiedTexts).toEqual([expectedCmd]);

      // 3. Refresh calls only provider.probe_health (no duplicate provider.refresh_quota) and disables row probe
      let releaseRefresh!: () => void;
      transport.deferNextProbe(
        new Promise<void>((resolve) => {
          releaseRefresh = resolve;
        }),
      );
      const quotaRefreshBefore = transport.calls.filter(
        (m) => m === METHOD_PROVIDER_REFRESH_QUOTA,
      ).length;
      fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
      expect(screen.getByRole("button", { name: "Probe health for Codex · Live" })).toBeDisabled();
      releaseRefresh();
      await waitFor(() => {
        expect(
          screen.getByRole("button", { name: "Probe health for Codex · Live" }),
        ).not.toBeDisabled();
      });
      expect(transport.calls.filter((m) => m === METHOD_PROVIDER_REFRESH_QUOTA)).toHaveLength(
        quotaRefreshBefore,
      );

      // Single-row probe passes explicit instance_id
      fireEvent.click(screen.getByRole("button", { name: "Probe health for Codex · Live" }));
      await waitFor(() => {
        expect(transport.probeInstanceIds[transport.probeInstanceIds.length - 1]).toBe(instance.id);
      });

      // 4. Add provider defaults to host_default when a driver has no default login yet (even if an isolated one exists).
      fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
      expect(screen.getByText("Host default login")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /Gemini CLI/i })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /Claude Code/i })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /OpenCode/i })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /Custom ACP/i })).not.toBeInTheDocument();

      fireEvent.click(screen.getByRole("button", { name: /Qwen Code/i }));
      expect((screen.getByLabelText("Display name") as HTMLInputElement).value).toBe("Qwen Code");
      expect(screen.queryByLabelText("ACP command or registry ID")).not.toBeInTheDocument();
      expect(screen.getByText("Host default login")).toBeInTheDocument();

      fireEvent.click(screen.getByRole("button", { name: /Account login/i }));
      expect(screen.queryByRole("button", { name: /Custom home directory/i })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Browse" })).not.toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: /Separate isolated account/i }));

      fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
      await waitFor(() => {
        expect(screen.getByRole("region", { name: "Provider Qwen Code" })).toBeInTheDocument();
      });
      expect(transport.providerAddParams[0]).toStrictEqual({
        driver_kind: "qwen",
        settings: { label: "Qwen Code", worker_access: "enabled" },
        isolation: { mode: "managed" },
      });

      // Unauthenticated isolated ACP provider shows all 5 HOME/XDG isolation env vars and copies them
      const expectedAcpEnv =
        "env HOME=/tmp/harn-dev/accounts/prv_2 XDG_CONFIG_HOME=/tmp/harn-dev/accounts/prv_2/.config XDG_DATA_HOME=/tmp/harn-dev/accounts/prv_2/.local/share XDG_CACHE_HOME=/tmp/harn-dev/accounts/prv_2/.cache XDG_STATE_HOME=/tmp/harn-dev/accounts/prv_2/.local/state qwen";
      expect(screen.getByText("Run `qwen auth login` to authenticate.")).toBeInTheDocument();
      expect(within(settingsDialog).getByText(expectedAcpEnv)).toBeInTheDocument();
      const copyAcpEnvBtn = screen.getByRole("button", {
        name: "Copy login command for Qwen Code",
      });
      fireEvent.click(copyAcpEnvBtn);
      await waitFor(() => {
        expect(copyAcpEnvBtn).toHaveTextContent("Copied");
      });
      expect(copiedTexts).toEqual([expectedCmd, expectedAcpEnv]);

      // 5. Navigating Back while a probe is in flight and reopening Add does not dismiss the new draft
      let releaseDelayedAddProbe!: () => void;
      transport.deferNextProbe(
        new Promise<void>((resolve) => {
          releaseDelayedAddProbe = resolve;
        }),
      );
      fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
      fireEvent.click(screen.getByRole("button", { name: /Antigravity/i }));
      fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
      fireEvent.click(screen.getByRole("button", { name: "Back to providers" }));
      fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
      fireEvent.change(screen.getByLabelText("Display name"), {
        target: { value: "Second Draft" },
      });
      releaseDelayedAddProbe();
      // Wait for the full add + deferred probe completion toast to ensure stale onAdded settled
      await waitFor(() => {
        expect(screen.getByText(/Added account Antigravity/i)).toBeInTheDocument();
      });
      expect((screen.getByLabelText("Display name") as HTMLInputElement).value).toBe("Second Draft");

      // 6. Pending Add that finishes while user is on General tab preserves completion navigation to Providers list
      let releaseOffTabProbe!: () => void;
      transport.deferNextProbe(
        new Promise<void>((resolve) => {
          releaseOffTabProbe = resolve;
        }),
      );
      fireEvent.click(screen.getByRole("button", { name: /Cursor Agent/i }));
      fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
      fireEvent.click(screen.getByRole("tab", { name: "General" }));
      fireEvent.click(screen.getByRole("button", { name: /Light/i }));
      expect(document.documentElement.getAttribute("data-theme")).toBe("light");

      releaseOffTabProbe();
      await waitFor(() => {
        expect(screen.getByText(/Added account Second Draft/i)).toBeInTheDocument();
      });

      fireEvent.click(screen.getByRole("tab", { name: "Daemon" }));
      expect(screen.getByText("Daemon version")).toBeInTheDocument();
      expect(screen.getByText("linux / x86_64")).toBeInTheDocument();

      fireEvent.click(screen.getByRole("tab", { name: /^Providers/i }));
      expect(screen.getByRole("region", { name: "Provider Second Draft" })).toBeInTheDocument();
      expect(screen.queryByLabelText("Display name")).not.toBeInTheDocument();

      // 7. Mod+, closes Settings and restores focus to composer
      fireEvent.keyDown(window, { key: ",", ctrlKey: true });
      await waitFor(() => {
        expect(screen.queryByRole("dialog", { name: "Settings" })).not.toBeInTheDocument();
      });
      expect(document.activeElement).toBe(composer);
    } finally {
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: originalClipboard,
      });
    }
  });

  it("groups providers by driver, blocks duplicate host default and labels, and removes unused accounts", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const codexDefault: ProviderInstance = {
      ...instance,
      id: "prv_codex_default",
      settings: { label: "Codex", worker_access: "enabled" },
      revision: 1, isolation: { mode: "host_default" },
    };
    const codexIsolated: ProviderInstance = {
      ...instance,
      id: "prv_codex_iso",
      settings: { label: "Codex Work", worker_access: "enabled" },
      revision: 1, isolation: { mode: "managed", home_dir: "/tmp/harn-dev/accounts/prv_codex_iso" },
    };
    const thread: Thread = {
      id: "thr_1",
      workspace_id: workspace.id,
      parent_thread_id: null,
      provider_instance_id: codexDefault.id,
      model_id: "gpt-5.4",
      permission_mode: "auto",
      provider_session_id: null,
      title: "Active",
      status: { state: "idle" },
      role: { kind: "user" },
      hold_auto_wake: false,
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      threads: [thread],
      instances: [codexIsolated, codexDefault],
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Settings" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    const codexGroup = await screen.findByRole("region", { name: "Codex" });
    expect(within(codexGroup).getByText("2 accounts")).toBeInTheDocument();
    const cards = within(codexGroup).getAllByRole("region");
    expect(cards.map((el) => el.getAttribute("aria-label"))).toEqual([
      "Provider Codex",
      "Provider Codex Work",
    ]);

    // Referenced account cannot be removed.
    fireEvent.click(within(codexGroup).getByRole("button", { name: "Remove provider Codex" }));
    expect(await within(codexGroup).findByRole("button", { name: /Active · idle/ })).toBeVisible();
    expect(within(codexGroup).queryByRole("button", { name: "Remove" })).toBeNull();
    fireEvent.click(within(codexGroup).getByRole("button", { name: "Cancel" }));

    // Adding from the Codex group defaults to managed and disables host default login.
    fireEvent.click(within(codexGroup).getByRole("button", { name: "Add Codex account" }));
    expect(screen.getByText("Separate isolated account")).toBeInTheDocument();
    expect((screen.getByLabelText("Display name") as HTMLInputElement).value).toBe("Codex #2");
    fireEvent.click(screen.getByRole("button", { name: /Account login/i }));
    expect(screen.getByRole("button", { name: /Use host default login/i })).toBeDisabled();

    // Duplicate label (case-insensitive) is rejected inline before sending RPC.
    fireEvent.change(screen.getByLabelText("Display name"), { target: { value: " codex work " } });
    fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      'A Codex account named "codex work" already exists.',
    );
    expect(transport.providerAddParams).toHaveLength(0);

    fireEvent.click(screen.getByRole("button", { name: "Back to providers" }));

    // Removing the unused isolated account removes it after inline confirmation.
    const groupAgain = await screen.findByRole("region", { name: "Codex" });
    fireEvent.click(within(groupAgain).getByRole("button", { name: "Remove provider Codex Work" }));
    expect(
      await within(groupAgain).findByText(/Credentials will remain on disk/i),
    ).toBeInTheDocument();
    fireEvent.click(within(groupAgain).getByRole("button", { name: "Remove" }));
    await waitFor(() => {
      expect(screen.queryByRole("region", { name: "Provider Codex Work" })).not.toBeInTheDocument();
    });
    expect(within(screen.getByRole("region", { name: "Codex" })).getByText("1 account")).toBeInTheDocument();
  });

  it("removes workspaces (clean/dirty worktree, multi-level keep_children vs remove_children, errors/locks) and projects via standard RPC in live mode", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const projectB: Project = {
      root_workspace_id: "ws_docs_main",
      id: "prj_2",
      environment_id: "local",
      name: "docs-site",
      root_path: "/home/demo/Code/docs-site",
      default_base_ref: "main",
      created_at_ms: now + 1,
      updated_at_ms: now + 1,
    };

    const wsClean: Workspace = {
      id: "ws_clean",
      project_id: project.id,
      parent_workspace_id: null,
      name: "feat/clean",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-clean",
      branch_or_change: "feat/clean",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 1,
      created_at_ms: now + 10,
      updated_at_ms: now + 10,
    };
    const wsParent: Workspace = {
      id: "ws_parent",
      project_id: project.id,
      parent_workspace_id: null,
      name: "feat/parent",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-parent",
      branch_or_change: "feat/parent",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 2,
      created_at_ms: now + 20,
      updated_at_ms: now + 20,
    };
    const wsChild: Workspace = {
      id: "ws_child",
      project_id: project.id,
      parent_workspace_id: "ws_parent",
      name: "feat/child",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-child",
      branch_or_change: "feat/child",
      base_ref: "feat/parent",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 3,
      created_at_ms: now + 30,
      updated_at_ms: now + 30,
    };
    const wsGrandchild: Workspace = {
      id: "ws_grandchild",
      project_id: project.id,
      parent_workspace_id: "ws_child",
      name: "feat/grandchild",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-grandchild",
      branch_or_change: "feat/grandchild",
      base_ref: "feat/child",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 4,
      created_at_ms: now + 40,
      updated_at_ms: now + 40,
    };
    const wsDocsMain: Workspace = {
      id: "ws_docs_main",
      project_id: projectB.id,
      parent_workspace_id: null,
      name: "docs-main",
      vcs_kind: "project_folder",
      path: projectB.root_path,
      branch_or_change: "main",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 0,
      created_at_ms: now + 50,
      updated_at_ms: now + 50,
    };
    const wsDocsDirty: Workspace = {
      id: "ws_docs_dirty",
      project_id: projectB.id,
      parent_workspace_id: null,
      name: "feat/docs-wip",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_2/feat-docs-wip",
      branch_or_change: "feat/docs-wip",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 1,
      created_at_ms: now + 60,
      updated_at_ms: now + 60,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project, projectB],
      workspaces: [
        workspace,
        wsClean,
        wsParent,
        wsChild,
        wsGrandchild,
        wsDocsMain,
        wsDocsDirty,
      ],
      dirtyFilesByWs: {
        ws_parent: 2,
        ws_child: 1,
        ws_docs_dirty: 4,
      },
      instances: [instance],
    });

    const readSidebarTree = () =>
      Array.from(
        document.querySelectorAll<HTMLElement>(
          'aside[aria-label="Spatial Sidebar"] [data-tree-depth]',
        ),
      ).map((el) => ({
        depth: Number(el.dataset.treeDepth),
        branch: el.querySelector("span.harn-mono.truncate")?.textContent?.split(" · ")[0] ?? "",
      }));

    render(<App transport={transport} />);
    await waitFor(() => {
      expectWorkspaceBrief("main");
    });

    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for harn" }));
    expect(screen.getByText("Removed with project")).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "Remove workspace" })).toBeNull();
    // 2. Clean git_worktree: generic error surfaces visibly; retry succeeds in safe mode with submit lock
    transport.failNextWorkspaceRemove(
      new HarnRpcError({
        code: RPC_CODE_INTERNAL_ERROR,
        message: "fatal: worktree is locked",
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/clean" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent("fatal: worktree is locked");
    });

    let releaseCleanRemove!: () => void;
    transport.deferNextWorkspaceRemove(
      new Promise<void>((resolve) => {
        releaseCleanRemove = resolve;
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    expect(screen.getByRole("button", { name: "Removing..." })).toBeDisabled();
    releaseCleanRemove();
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expectWorkspaceBrief("main");
    });

    // 3. Multi-level parent removal with keep_children: lists both child and grandchild, triggers -32010 dirty_workspace,
    // switching policy resets checkbox confirmation, force keep_children promotes child to depth 0 while keeping grandchild at depth 1.
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/parent" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));
    expect(screen.getByText(/Child workspaces \(2\)/i)).toBeInTheDocument();
    expect(screen.getByText(/feat\/child, feat\/grandchild/i)).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /Detach children/i })).toBeChecked();

    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    await waitFor(() => {
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent(/Uncommitted changes detected/i);
      expect(alert).toHaveTextContent(
        /Detected 2 uncommitted or untracked file\(s\) in feat\/parent/i,
      );
    });
    const forceRemoveBtn = screen.getByRole("button", { name: "Force remove" });
    expect(forceRemoveBtn).toBeDisabled();

    // Check confirmation, switch child policy -> prior preflight invalidates and re-runs safe for remove_children (2 + 1 = 3 dirty)
    fireEvent.click(screen.getByRole("checkbox"));
    expect(forceRemoveBtn).not.toBeDisabled();
    fireEvent.click(screen.getByRole("radio", { name: /Remove all descendants/i }));
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
    expect(screen.getByText(/Child workspaces \(2\)/i)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    await waitFor(() => {
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent(
        /Detected 3 uncommitted or untracked file\(s\) in feat\/child, feat\/parent/i,
      );
    });

    // Switch back to Detach children -> invalidates aggregated count and re-runs safe for keep_children (2 dirty, target only)
    fireEvent.click(screen.getByRole("radio", { name: /Detach children/i }));
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    await waitFor(() => {
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent(
        /Detected 2 uncommitted or untracked file\(s\) in feat\/parent/i,
      );
    });
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.click(screen.getByRole("button", { name: "Force remove" }));

    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expectWorkspaceBrief("main");
    });
    expect(transport.workspaceRemoveParams[transport.workspaceRemoveParams.length - 1]).toEqual({
      workspace_id: "ws_parent",
      remove_mode: "force",
      child_policy: { kind: "keep_children" },
    });
    expect(readSidebarTree()).toEqual([
      { depth: 0, branch: "main" },
      { depth: 0, branch: "feat/child" },
      { depth: 1, branch: "feat/grandchild" },
      { depth: 0, branch: "main" },
      { depth: 0, branch: "feat/docs-wip" },
    ]);

    // 4. Cascade remove_children on feat/child (with grandchild) removes both and falls back to docs-site workspace
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/child" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));
    fireEvent.click(screen.getByRole("radio", { name: /Remove all descendants/i }));
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Force remove" })).toBeDisabled();
    });
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.click(screen.getByRole("button", { name: "Force remove" }));
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expectWorkspaceBrief("main");
    });
    expect(transport.workspaceRemoveParams[transport.workspaceRemoveParams.length - 1]).toEqual({
      workspace_id: "ws_child",
      remove_mode: "force",
      child_policy: { kind: "remove_children", expected_descendant_ids: ["ws_grandchild"] },
    });
    expect(readSidebarTree()).toEqual([
      { depth: 0, branch: "main" },
      { depth: 0, branch: "main" },
      { depth: 0, branch: "feat/docs-wip" },
    ]);

    // 5. Remove dirty project `docs-site` via RemoveProjectModal: safe triggers -32010 listing dirty worktree, force removes project & clears active workspace
    fireEvent.click(screen.getByRole("button", { name: "Remove project docs-site" }));
    expect(screen.getByRole("dialog", { name: "Remove project docs-site" })).toBeInTheDocument();
    expect(screen.getByText(/Local Git branches/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Remove project" }));
    await waitFor(() => {
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent(/Uncommitted changes detected/i);
      expect(alert).toHaveTextContent(
        /Detected 4 uncommitted or untracked file\(s\) in feat\/docs-wip/i,
      );
    });
    const forceRemoveProjBtn = screen.getByRole("button", { name: "Force remove project" });
    expect(forceRemoveProjBtn).toBeDisabled();

    // Non-dirty error during project removal surfaces visibly
    transport.failNextProjectRemove(
      new HarnRpcError({
        code: RPC_CODE_INTERNAL_ERROR,
        message: "permission denied removing worktree",
      }),
    );
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.click(forceRemoveProjBtn);
    await waitFor(() => {
      expect(screen.getByText("permission denied removing worktree")).toBeInTheDocument();
    });

    // Retry with deferred RPC locks submit button and completes cleanly
    let releaseProjectRemove!: () => void;
    transport.deferNextProjectRemove(
      new Promise<void>((resolve) => {
        releaseProjectRemove = resolve;
      }),
    );
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.click(forceRemoveProjBtn);
    expect(screen.getByRole("button", { name: "Removing..." })).toBeDisabled();
    releaseProjectRemove();
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Remove project docs-site" })).not.toBeInTheDocument();
    });
    expect(transport.projectRemoveParams).toEqual([
      {
        project_id: "prj_2",
        expected_workspace_ids: ["ws_docs_main", "ws_docs_dirty"],
        remove_mode: "safe",
      },
      {
        project_id: "prj_2",
        expected_workspace_ids: ["ws_docs_main", "ws_docs_dirty"],
        remove_mode: "force",
      },
      {
        project_id: "prj_2",
        expected_workspace_ids: ["ws_docs_main", "ws_docs_dirty"],
        remove_mode: "force",
      },
    ]);

    // 6. Remove empty project `harn` cleanly in safe mode via pushed `catalog.changed` (zero list polling)
    fireEvent.click(screen.getByRole("button", { name: "Remove project harn" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove project" }));
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Remove project harn" })).not.toBeInTheDocument();
      expect(screen.getByText(/Removed project harn/i)).toBeInTheDocument();
    });
    expect(
      transport.calls.filter(
        (m) =>
          m === METHOD_PROJECT_LIST ||
          m === METHOD_WORKSPACE_LIST ||
          m === METHOD_THREAD_LIST ||
          m === METHOD_PROVIDER_LIST_INSTANCES,
      ),
    ).toEqual([]);
    // Empty workspace fallback renders onboarding state instead of crashing
    expect(screen.getByRole("button", { name: "Add project" })).toBeInTheDocument();
  });

  it("clears invalidated modals without breaking shortcuts, blocks overlapping in-flight removals, and reconciles non-empty thread/jump state via catalog.changed", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const wsParent: Workspace = {
      id: "ws_parent",
      project_id: project.id,
      parent_workspace_id: null,
      name: "feat/parent",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-parent",
      branch_or_change: "feat/parent",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 1,
      created_at_ms: now + 10,
      updated_at_ms: now + 10,
    };
    const wsChild: Workspace = {
      id: "ws_child",
      project_id: project.id,
      parent_workspace_id: "ws_parent",
      name: "feat/child",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-child",
      branch_or_change: "feat/child",
      base_ref: "feat/parent",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 2,
      created_at_ms: now + 20,
      updated_at_ms: now + 20,
    };
    const wsGrandchild: Workspace = {
      id: "ws_grandchild",
      project_id: project.id,
      parent_workspace_id: "ws_child",
      name: "feat/grandchild",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-grandchild",
      branch_or_change: "feat/grandchild",
      base_ref: "feat/child",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 3,
      created_at_ms: now + 30,
      updated_at_ms: now + 30,
    };

    const thrMain: Thread = {
      id: "thr_main",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Main Thread",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const thrParent: Thread = {
      ...thrMain,
      id: "thr_parent",
      workspace_id: wsParent.id,
      title: "Parent Ready Thread",
      status: { state: "ready" },
    };
    const thrChild: Thread = {
      ...thrMain,
      id: "thr_child",
      workspace_id: wsChild.id,
      title: "Child Thread",
      status: { state: "error", code: "rate_limited", message: "quota reached" },
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace, wsParent, wsChild, wsGrandchild],
      instances: [instance],
      threads: [thrMain, thrParent, thrChild],
      events: [
        {
          seq: 1,
          thread_id: thrMain.id,
          turn_id: "trn_m",
          kind: "user_message",
          payload: { text: "Main prompt" },
          created_at_ms: now + 1,
        },
        {
          seq: 2,
          thread_id: thrParent.id,
          turn_id: "trn_p",
          kind: "user_message",
          payload: { text: "Parent prompt" },
          created_at_ms: now + 2,
        },
        {
          seq: 3,
          thread_id: thrChild.id,
          turn_id: "trn_c",
          kind: "user_message",
          payload: { text: "Child prompt" },
          created_at_ms: now + 3,
        },
      ],
    });

    const readSidebarTree = () =>
      Array.from(
        document.querySelectorAll<HTMLElement>(
          'aside[aria-label="Spatial Sidebar"] [data-tree-depth]',
        ),
      ).map((el) => ({
        depth: Number(el.dataset.treeDepth),
        branch: el.querySelector("span.harn-mono.truncate")?.textContent?.split(" · ")[0] ?? "",
      }));

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByText("Main prompt")).toBeInTheDocument();
    });

    // 1. Select ws_parent, then focus-jump (Mod+J) to error thread on ws_child so prevJumpOrigin points to ws_parent.
    fireEvent.click(within(screen.getByLabelText("Spatial Sidebar")).getByText("feat/parent"));
    await waitFor(() => {
      expect(screen.getByText("Parent prompt")).toBeInTheDocument();
    });
    fireEvent.keyDown(window, { key: "j", ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByText("Child prompt")).toBeInTheDocument();
    });

    // Remove ws_parent with keep_children -> pushed `catalog.changed (workspaces_removed)` removes
    // ws_parent, detaches ws_child to depth 0, keeps ws_child active, and clears stale prevJumpOrigin.
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/parent" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    await waitFor(() => expect(transport.workspaceRemoveParams.at(-1)?.remove_mode).toBe("safe"));

    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(screen.getByText("Child prompt")).toBeInTheDocument();
      expect(screen.getByText(/Removed workspace feat\/parent \(detached 1 child workspace\(s\)\)/i)).toBeInTheDocument();
    });
    expect(transport.calls.filter((m) => m === METHOD_WORKSPACE_LIST)).toEqual([]);
    // Mod+[ must NOT jump back to the deleted ws_parent origin
    fireEvent.keyDown(window, { key: "[", ctrlKey: true });
    expect(screen.getByText("Child prompt")).toBeInTheDocument();
    expect(readSidebarTree()).toEqual([
      { depth: 0, branch: "main" },
      { depth: 0, branch: "feat/child" },
      { depth: 1, branch: "feat/grandchild" },
    ]);

    // 2. Start new-thread draft (Mod+N) on active ws_child, then defer cascade removal of ws_child (including ws_grandchild);
    // dismiss via Esc, open RemoveWorkspaceModal on ws_grandchild: overlapping submit is blocked, and once ws_child finishes,
    // invalidated ws_grandchild modal clears, active workspace falls back to ws_1 (Main prompt, composingNewThread reset), and shortcuts work!
    fireEvent.keyDown(window, { key: "n", ctrlKey: true });
    expectWorkspaceBrief("feat/child");

    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/child" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));

    fireEvent.click(screen.getByRole("radio", { name: /Remove all descendants/i }));
    let releaseCascade!: () => void;
    transport.deferNextWorkspaceRemove(
      new Promise<void>((resolve) => {
        releaseCascade = resolve;
      }),
    );
    const removeCallsBeforeCascade = transport.workspaceRemoveParams.length;
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    expect(screen.getByRole("button", { name: "Removing..." })).toBeDisabled();

    // Dismiss modal while cascade is in flight, then open modal for descendant ws_grandchild
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/grandchild" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));
    expect(
      screen.getByRole("dialog", { name: "Remove workspace feat/grandchild" }),
    ).toBeInTheDocument();

    // Attempting an overlapping removal on the descendant slated for cascade is rejected without a second RPC
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent(
        /Removal is already in progress for this workspace/i,
      );
    });

    // Complete cascade removal -> invalidated ws_grandchild modal clears automatically (no zombie activeModal!),
    // active workspace falls back to ws_1 with composingNewThread reset (shows Main prompt), and only 1 RPC ran.
    releaseCascade();
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(screen.getByText("Main prompt")).toBeInTheDocument();
      expect(readSidebarTree()).toEqual([{ depth: 0, branch: "main" }]);
    });
    expect(transport.workspaceRemoveParams).toHaveLength(removeCallsBeforeCascade + 1);

    // Global shortcuts (Mod+N) still work immediately after invalidated modal cleanup
    fireEvent.keyDown(window, { key: "n", ctrlKey: true });
    expectWorkspaceBrief("main");

    // 3. Unrelated modal (AddProject) remains open when a deferred removal completes
    let releaseRemoval!: () => void;
    transport.deferNextWorkspaceRemove(
      new Promise<void>((resolve) => {
        releaseRemoval = resolve;
      }),
    );
    act(() => transport.pushCatalogChanged({ kind: "workspace_upserted", workspace: wsParent }));
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/parent" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove workspace" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove workspace" }));
    fireEvent.keyDown(window, { key: "Escape" });
    fireEvent.click(screen.getByRole("button", { name: "New project" }));
    expect(screen.getByRole("dialog", { name: "Add project to Local" })).toBeInTheDocument();

    releaseRemoval();
    await waitFor(() => {
      expect(readSidebarTree()).toEqual([{ depth: 0, branch: "main" }]);
    });
    expect(screen.getByRole("dialog", { name: "Add project to Local" })).toBeInTheDocument();
  });

  it("reviews live diffs across scopes, creates Old/New single and Shift-range annotations, handles CRUD, -32012 detached send_batch, non-Git errors, workspace race guards, and silent ready refreshes (B4.1)", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const wsSecond: Workspace = {
      id: "ws_2",
      project_id: project.id,
      parent_workspace_id: null,
      name: "feat/ws-two",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-ws-two",
      branch_or_change: "feat/ws-two",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 1,
      created_at_ms: now + 10,
      updated_at_ms: now + 10,
    };
    const wsNonGit: Workspace = {
      id: "ws_nongit",
      project_id: project.id,
      parent_workspace_id: null,
      name: "scratch-local",
      vcs_kind: "plain_directory",
      path: "/tmp/plain-folder",
      branch_or_change: "local",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 2,
      created_at_ms: now + 20,
      updated_at_ms: now + 20,
    };

    const thrIdle: Thread = {
      id: "thr_idle",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Review Target",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const thrBusy: Thread = {
      ...thrIdle,
      id: "thr_busy",
      title: "Busy Runner",
      status: { state: "running", turn_id: "trn_busy" },
    };
    const thrSecond: Thread = {
      ...thrIdle,
      id: "thr_ws2",
      workspace_id: wsSecond.id,
      title: "WS2 Thread",
    };

    const ws1WorkingTreeDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 5,
      total_deletions: 3,
      is_truncated: true,
      files: [
        {
          status: "modified",
          old_path: "src/lib.rs",
          new_path: "src/lib.rs",
          additions: 3,
          deletions: 1,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -10,3 +10,5 @@ fn validate",
              old_start: 10,
              old_count: 3,
              new_start: 10,
              new_count: 5,
              hunk_fingerprint: "v1:lib-hunk-1",
              lines: [
                { kind: "context", old_line: 10, new_line: 10, content: "fn validate(x: &str) -> bool {" },
                { kind: "deleted", old_line: 11, new_line: null, content: "    !x.is_empty()" },
                { kind: "added", old_line: null, new_line: 11, content: "    let trimmed = x.trim();" },
                { kind: "added", old_line: null, new_line: 12, content: "    !trimmed.is_empty()" },
                { kind: "added", old_line: null, new_line: 13, content: "        && trimmed.len() <= 128" },
                { kind: "context", old_line: 12, new_line: 14, content: "}" },
              ],
            },
            {
              header: "@@ -40,2 +42,2 @@ fn helper",
              old_start: 40,
              old_count: 2,
              new_start: 42,
              new_count: 2,
              hunk_fingerprint: "v1:lib-hunk-2",
              lines: [
                { kind: "context", old_line: 40, new_line: 42, content: "fn helper() {" },
                { kind: "context", old_line: 41, new_line: 43, content: "}" },
              ],
            },
          ],
        },
        {
          status: "renamed",
          old_path: "src/old_auth.rs",
          new_path: "src/new_auth.rs",
          additions: 2,
          deletions: 2,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -20,4 +20,4 @@ fn check_token",
              old_start: 20,
              old_count: 4,
              new_start: 20,
              new_count: 4,
              hunk_fingerprint: "v1:rename-hunk-1",
              lines: [
                { kind: "context", old_line: 20, new_line: 20, content: "fn check_token(t: &str) {" },
                { kind: "deleted", old_line: 21, new_line: null, content: "    legacy_step_a(t);" },
                { kind: "deleted", old_line: 22, new_line: null, content: "    legacy_step_b(t);" },
                { kind: "added", old_line: null, new_line: 21, content: "    modern_step_a(t);" },
                { kind: "added", old_line: null, new_line: 22, content: "    modern_step_b(t);" },
                { kind: "context", old_line: 23, new_line: 23, content: "}" },
              ],
            },
          ],
        },
        {
          status: "added",
          old_path: null,
          new_path: "assets/logo.png",
          additions: 0,
          deletions: 0,
          is_binary: true,
          is_truncated: false,
          hunks: [],
        },
        {
          status: "modified",
          old_path: "generated/huge.json",
          new_path: "generated/huge.json",
          additions: 0,
          deletions: 0,
          is_binary: false,
          is_truncated: true,
          hunks: [],
        },
      ],
    };

    const ws1AgainstBaseDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "against_base",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 1,
      is_truncated: false,
      files: [
        {
          status: "deleted",
          old_path: "src/deprecated.rs",
          new_path: null,
          additions: 0,
          deletions: 1,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -1,1 +0,0 @@",
              old_start: 1,
              old_count: 1,
              new_start: 0,
              new_count: 0,
              hunk_fingerprint: "v1:deleted-file-hunk",
              lines: [{ kind: "deleted", old_line: 1, new_line: null, content: "pub const OLD: u8 = 1;" }],
            },
          ],
        },
      ],
    };

    const ws2Diff: WorkspaceDiffResult = {
      workspace_id: wsSecond.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 0,
      is_truncated: false,
      files: [
        {
          status: "added",
          old_path: null,
          new_path: "src/ws2_only.rs",
          additions: 1,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -0,0 +1,1 @@",
              old_start: 0,
              old_count: 0,
              new_start: 1,
              new_count: 1,
              hunk_fingerprint: "v1:ws2-hunk",
              lines: [{ kind: "added", old_line: null, new_line: 1, content: "pub fn ws2_marker() {}" }],
            },
          ],
        },
      ],
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace, wsSecond, wsNonGit],
      instances: [instance],
      threads: [thrIdle, thrBusy, thrSecond],
      events: [
        {
          seq: 1,
          thread_id: thrIdle.id,
          turn_id: "trn_0",
          kind: "user_message",
          payload: { text: "Initial live thread message" },
          created_at_ms: now,
        },
      ],
      diffByWsScope: {
        [workspace.id]: {
          working_tree: ws1WorkingTreeDiff,
          against_base: ws1AgainstBaseDiff,
        },
        [wsSecond.id]: {
          working_tree: ws2Diff,
        },
      },
      diffErrorByWs: {
        [wsNonGit.id]: new HarnRpcError({
          code: RPC_CODE_INVALID_PARAMS,
          message: "workspace `/tmp/plain-folder` is not a Git repository or worktree root",
        }),
      },
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByText("Initial live thread message")).toBeInTheDocument();
    });

    // 1. Live stats render directly from WorkspaceDiffResult in StageHeader and LauncherPane (workspace-wide card removed from thread timeline)
    expect(screen.getByRole("button", { name: "Toggle Changes" })).toHaveTextContent("+5 -3");
    expect(screen.queryByText("4 files changed")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Restore checkpoint/i })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Open side panel" }));
    const launcher = within(screen.getByLabelText("Contextual Panel"));
    expect(launcher.getByRole("button", { name: /Changes/i })).toHaveTextContent("+5 -3");
    fireEvent.click(launcher.getByRole("button", { name: /Changes/i }));

    // 2. Multi-hunk, renamed path, binary, truncated file, and result truncation notices render
    await waitFor(() => {
      expect(screen.getByText("src/lib.rs")).toBeInTheDocument();
    });
    expect(screen.getByText("@@ -10,3 +10,5 @@ fn validate")).toBeInTheDocument();
    expect(screen.getByText("@@ -40,2 +42,2 @@ fn helper")).toBeInTheDocument();
    expect(screen.getByText("src/old_auth.rs → src/new_auth.rs")).toBeInTheDocument();
    expect(screen.getByText("Binary file diff is not displayed.")).toBeInTheDocument();
    expect(screen.getByText("File diff truncated due to size limits.")).toBeInTheDocument();
    expect(
      screen.getByText(/Diff truncated to stay within size limits/i),
    ).toBeInTheDocument();

    // 3. Switch working_tree -> against_base -> working_tree (no Last turn option)
    fireEvent.click(screen.getByRole("button", { name: "Diff scope" }));
    expect(screen.getByRole("menuitem", { name: "Working tree" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Against main" })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "Last turn" })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("menuitem", { name: "Against main" }));
    await waitFor(() => {
      expect(screen.getByText("src/deprecated.rs")).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Diff scope" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Working tree" }));
    await waitFor(() => {
      expect(screen.getByText("src/lib.rs")).toBeInTheDocument();
    });

    // 4. New-side Shift+click multi-line range annotation (carries hunk_fingerprint + scope)
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 11" }));
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 13" }), {
      shiftKey: true,
    });
    expect(screen.getByText(/New L11-13/i)).toBeInTheDocument();
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Check max length constant" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));

    await waitFor(() => {
      expect(screen.getByText("Check max length constant")).toBeInTheDocument();
    });
    expect(transport.annotationCreateParams[0]).toEqual({
      workspace_id: workspace.id,
      file_path: "src/lib.rs",
      side: "new",
      scope: "working_tree",
      expected_anchor: {
        target_lines: ["    let trimmed = x.trim();", "    !trimmed.is_empty()", "        && trimmed.len() <= 128"],
        before_context: ["fn validate(x: &str) -> bool {"],
        after_context: ["}"],
      },
      start_line: 11,
      end_line: 13,
      hunk_fingerprint: "v1:lib-hunk-1",
      body_md: "Check max length constant",
    });

    // 5. Old-side Shift+click multi-line range annotation on renamed file (normalized to old_path)
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/old_auth.rs old line 21" }));
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/old_auth.rs old line 22" }), {
      shiftKey: true,
    });
    expect(screen.getByText(/Old L21-22/i)).toBeInTheDocument();
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Ensure old fallback behavior is preserved" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));

    await waitFor(() => {
      expect(screen.getByText("Ensure old fallback behavior is preserved")).toBeInTheDocument();
    });
    expect(transport.annotationCreateParams[1]).toEqual({
      workspace_id: workspace.id,
      file_path: "src/old_auth.rs",
      side: "old",
      scope: "working_tree",
      expected_anchor: {
        target_lines: ["    legacy_step_a(t);", "    legacy_step_b(t);"],
        before_context: ["fn check_token(t: &str) {"],
        after_context: ["}"],
      },
      start_line: 21,
      end_line: 22,
      hunk_fingerprint: "v1:rename-hunk-1",
      body_md: "Ensure old fallback behavior is preserved",
    });

    // 6. Edit open note (failed update preserves edit draft; retry saves), Resolve -> Reopen, Delete third note
    fireEvent.click(screen.getByRole("button", { name: "Edit note src/lib.rs New L11-13" }));
    const editBox = screen.getByLabelText("Edit note body src/lib.rs New L11-13") as HTMLTextAreaElement;
    fireEvent.change(editBox, { target: { value: "Extract 128 into MAX_INPUT_LEN" } });
    transport.failNextAnnotationUpdate(
      new HarnRpcError({ code: RPC_CODE_INTERNAL_ERROR, message: "transient write busy" }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(screen.getByText("transient write busy")).toBeInTheDocument();
    });
    expect(editBox.value).toBe("Extract 128 into MAX_INPUT_LEN");

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(screen.getByText("Extract 128 into MAX_INPUT_LEN")).toBeInTheDocument();
    });

    // Resolve and reopen the New L11-13 note
    fireEvent.click(screen.getByRole("button", { name: "Resolve note src/lib.rs New L11-13" }));
    await waitFor(() => {
      expect(
        screen.getByRole("button", { name: "Reopen note src/lib.rs New L11-13" }),
      ).toBeInTheDocument();
      expect(screen.getByRole("button", { name: /Send 1 note to/i })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Reopen note src/lib.rs New L11-13" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /Send 2 notes to/i })).toBeInTheDocument();
    });

    // Create and immediately delete a third note
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs old line 11" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Temporary note to delete" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await waitFor(() => {
      expect(screen.getByText("Temporary note to delete")).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Delete note src/lib.rs Old L11" }));
    await waitFor(() => {
      expect(screen.queryByText("Temporary note to delete")).not.toBeInTheDocument();
    });

    // 7. Send batch menu blocks busy thread (running) and handles -32012 annotation_detached + extra_note preservation
    fireEvent.click(screen.getByRole("button", { name: /Send 2 notes to/i }));
    const sendDialog = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    const busyThreadBtn = sendDialog.getByRole("button", { name: /Busy Runner/i });
    expect(busyThreadBtn).toBeDisabled();
    expect(busyThreadBtn).toHaveTextContent("running");

    const extraNoteInput = sendDialog.getByLabelText("Extra note for batch") as HTMLTextAreaElement;
    fireEvent.change(extraNoteInput, { target: { value: "Fix both before merge." } });

    // Trigger -32012 on the Old L21-22 note (ann_live_2)
    transport.queueDetachOnNextSend(["ann_live_2"]);
    fireEvent.click(sendDialog.getByRole("button", { name: /Review Target/i }));

    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent(/1 review note detached/i);
      expect(screen.getByText("Detached notes (1)")).toBeInTheDocument();
      expect(screen.getByText("Ensure old fallback behavior is preserved")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: /Send 1 note to/i })).toBeInTheDocument();
    });

    // Resolve detached note, then resend remaining open note with preserved extra_note
    fireEvent.click(screen.getByRole("button", { name: "Resolve note src/old_auth.rs Old L21-22" }));
    await waitFor(() => {
      expect(screen.queryByText("Detached notes (1)")).not.toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const sendDialogRetry = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    expect(
      (sendDialogRetry.getByLabelText("Extra note for batch") as HTMLTextAreaElement).value,
    ).toBe("Fix both before merge.");
    fireEvent.click(sendDialogRetry.getByRole("button", { name: /Review Target/i }));

    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /Send \d+ notes? to/i })).not.toBeInTheDocument();
      expect(screen.getByText(/sent → Review Target/i)).toBeInTheDocument();
    });
    expect(transport.annotationSendBatchParams[1]).toEqual({
      workspace_id: workspace.id,
      client_request_id: expect.any(String), items: [{ id: "ann_live_1", expected_revision: 4 }],
      target_thread_id: thrIdle.id,
      extra_note: "Fix both before merge.",
    });
    // Sent note cannot be edited, but can still be resolved
    expect(
      screen.queryByRole("button", { name: "Edit note src/lib.rs New L11-13" }),
    ).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Resolve note src/lib.rs New L11-13" }));
    await waitFor(() => {
      expect(
        screen.getByRole("button", { name: "Reopen note src/lib.rs New L11-13" }),
      ).toBeInTheDocument();
    });

    // 8. Non-Git workspace renders calm inline error with Retry instead of crashing
    const sidebarEl = screen.getByLabelText("Spatial Sidebar");
    const sidebar = within(sidebarEl);
    const plainFolderRow = sidebarEl.querySelector('[data-workspace-icon="folder"]')!;
    expect(plainFolderRow).toHaveTextContent("local");
    expect(plainFolderRow).toHaveTextContent("root");
    fireEvent.click(sidebar.getByText("local"));
    await waitFor(() => {
      expect(
        screen.getByText(/is not a Git repository or worktree root/i),
      ).toBeInTheDocument();
    });

    // 9. Per-workspace draft isolation + fast workspace-switch race guard (stale ws_1 diff must NOT overwrite ws_2)
    fireEvent.click(sidebar.getByText("main"));
    await waitFor(() => {
      expect(screen.getByText("src/lib.rs")).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 11" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "WS1 isolated draft" },
    });

    let releaseSlowWs1Diff!: () => void;
    transport.deferNextDiff(
      workspace.id,
      "working_tree",
      new Promise<void>((resolve) => {
        releaseSlowWs1Diff = resolve;
      }),
    );
    // Start a slow refresh on ws_1, then immediately switch to ws_2
    fireEvent.click(screen.getByRole("button", { name: "Refresh diff" }));
    fireEvent.click(sidebar.getByText("feat/ws-two"));
    await waitFor(() => {
      expect(screen.getByText("src/ws2_only.rs")).toBeInTheDocument();
    });
    // WS1 draft must NOT leak into WS2
    expect(screen.queryByDisplayValue("WS1 isolated draft")).not.toBeInTheDocument();

    // Now release the stale ws_1 diff response -> WS2 diff must remain intact!
    releaseSlowWs1Diff();
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByText("src/ws2_only.rs")).toBeInTheDocument();
    expect(screen.queryByText("src/lib.rs")).not.toBeInTheDocument();

    // 10. Silent diff refresh when active workspace thread transitions running -> ready
    transport.setWorkspaceDiff(wsSecond.id, "working_tree", {
      ...ws2Diff,
      total_additions: 2,
      files: [
        {
          status: "added",
          old_path: null,
          new_path: "src/ws2_after_turn.rs",
          additions: 2,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [],
        },
      ],
    });
    act(() => {
      transport.pushThreadStatus(thrSecond.id, { state: "running", turn_id: "trn_ws2" });
      transport.pushThreadStatus(thrSecond.id, { state: "ready" });
    });
    await waitFor(() => {
      expect(screen.getByText("src/ws2_after_turn.rs")).toBeInTheDocument();
    });
  });

  it("blocks stale draft saves after ready refresh, preserves full annotation list on slow mutation A->B->A return, guards late send navigation, and protects edits on invalid Old Shift-click and batch send", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const wsSecond: Workspace = {
      id: "ws_2",
      project_id: project.id,
      parent_workspace_id: null,
      name: "feat/other",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_1/feat-other",
      branch_or_change: "feat/other",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 1,
      created_at_ms: now + 10,
      updated_at_ms: now + 10,
    };
    const thrMain: Thread = {
      id: "thr_main",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Main Thread",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const thrSecondary: Thread = {
      ...thrMain,
      id: "thr_secondary",
      title: "Second WS1 Thread",
    };
    const thrOther: Thread = {
      ...thrMain,
      id: "thr_other",
      workspace_id: wsSecond.id,
      title: "Other WS Thread",
    };

    const ws1DiffV1: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 2,
      total_deletions: 2,
      is_truncated: false,
      files: [
        {
          status: "modified",
          old_path: "src/lib.rs",
          new_path: "src/lib.rs",
          additions: 2,
          deletions: 2,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -10,3 +10,3 @@ fn alpha",
              old_start: 10,
              old_count: 3,
              new_start: 10,
              new_count: 3,
              hunk_fingerprint: "v1:alpha-1",
              lines: [
                { kind: "context", old_line: 10, new_line: 10, content: "fn alpha() {" },
                { kind: "deleted", old_line: 11, new_line: null, content: "    old_alpha();" },
                { kind: "added", old_line: null, new_line: 11, content: "    new_alpha_v1();" },
                { kind: "context", old_line: 12, new_line: 12, content: "}" },
              ],
            },
            {
              header: "@@ -40,3 +40,3 @@ fn beta",
              old_start: 40,
              old_count: 3,
              new_start: 40,
              new_count: 3,
              hunk_fingerprint: "v1:beta-1",
              lines: [
                { kind: "context", old_line: 40, new_line: 40, content: "fn beta() {" },
                { kind: "deleted", old_line: 41, new_line: null, content: "    old_beta();" },
                { kind: "added", old_line: null, new_line: 41, content: "    new_beta();" },
                { kind: "context", old_line: 42, new_line: 42, content: "}" },
              ],
            },
          ],
        },
      ],
    };

    const ws1DiffV2: WorkspaceDiffResult = {
      ...ws1DiffV1,
      files: [
        {
          ...ws1DiffV1.files[0]!,
          hunks: [
            {
              header: "@@ -10,3 +10,3 @@ fn alpha",
              old_start: 10,
              old_count: 3,
              new_start: 10,
              new_count: 3,
              hunk_fingerprint: "v1:alpha-2",
              lines: [
                { kind: "context", old_line: 10, new_line: 10, content: "fn alpha() {" },
                { kind: "deleted", old_line: 11, new_line: null, content: "    old_alpha();" },
                { kind: "added", old_line: null, new_line: 11, content: "    completely_rewritten_v2();" },
                { kind: "context", old_line: 12, new_line: 12, content: "}" },
              ],
            },
            ws1DiffV1.files[0]!.hunks[1]!,
          ],
        },
      ],
    };

    const ws2Diff: WorkspaceDiffResult = {
      workspace_id: wsSecond.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 0,
      is_truncated: false,
      files: [
        {
          status: "added",
          old_path: null,
          new_path: "src/other.rs",
          additions: 1,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -0,0 +1,1 @@",
              old_start: 0,
              old_count: 0,
              new_start: 1,
              new_count: 1,
              hunk_fingerprint: "v1:other-1",
              lines: [{ kind: "added", old_line: null, new_line: 1, content: "pub fn other() {}" }],
            },
          ],
        },
      ],
    };

    const existingAnn: DiffAnnotation = {
      id: "ann_existing_ws1",
      workspace_id: workspace.id,
      file_path: "src/lib.rs",
      side: "new",
      scope: "working_tree",
      start_line: 41,
      end_line: 41,
      hunk_fingerprint: "v1:beta-1",
      body_md: "Pre-existing note on WS1",
      revision: 1,
      status: "open",
      sent_thread_id: null,
      created_at_ms: now,
      updated_at_ms: now,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace, wsSecond],
      instances: [instance],
      threads: [thrMain, thrSecondary, thrOther],
      events: [
        {
          seq: 1,
          thread_id: thrSecondary.id,
          turn_id: "trn_sec",
          kind: "user_message",
          payload: { text: "Second WS1 thread timeline" },
          created_at_ms: now,
        },
      ],
      annotations: [existingAnn],
      diffByWsScope: {
        [workspace.id]: { working_tree: ws1DiffV1 },
        [wsSecond.id]: { working_tree: ws2Diff },
      },
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Toggle Changes" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Toggle Changes" }));
    await waitFor(() => {
      expect(screen.getByText("Pre-existing note on WS1")).toBeInTheDocument();
    });

    // 1. In-flight silent ready refresh blocks Save & Mod+Enter; once resolved, stale anchor stays blocked and preserves text
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 11" }));
    const draftBox = screen.getByPlaceholderText("Write Markdown review note...");
    fireEvent.change(draftBox, {
      target: { value: "Check alpha_v1 edge case" },
    });

    let releaseSilentDiff!: () => void;
    transport.deferNextDiff(
      workspace.id,
      "working_tree",
      new Promise<void>((resolve) => {
        releaseSilentDiff = resolve;
      }),
    );
    transport.setWorkspaceDiff(workspace.id, "working_tree", ws1DiffV2);
    act(() => {
      transport.pushThreadStatus(thrMain.id, { state: "running", turn_id: "trn_refresh" });
      transport.pushThreadStatus(thrMain.id, { state: "ready" });
    });

    // While silent refresh is still pending, both Save note button and Mod+Enter must be gated
    expect(screen.getByRole("button", { name: "Save note" })).toBeDisabled();
    fireEvent.keyDown(draftBox, { key: "Enter", ctrlKey: true });
    expect(transport.annotationCreateParams).toHaveLength(0);

    releaseSilentDiff();
    await waitFor(() => {
      expect(screen.getByText(/Selected lines changed after diff refresh/i)).toBeInTheDocument();
    });
    expect(screen.getByRole("button", { name: "Save note" })).toBeDisabled();
    expect(screen.getByDisplayValue("Check alpha_v1 edge case")).toBeInTheDocument();
    expect(transport.annotationCreateParams).toHaveLength(0);

    // Clicking the updated line re-anchors while preserving the user's draft text
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 11" }));
    expect(screen.queryByText(/Selected lines changed after diff refresh/i)).not.toBeInTheDocument();
    expect(screen.getByDisplayValue("Check alpha_v1 edge case")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save note" })).not.toBeDisabled();

    // 2. Invalid Old Shift+click across hunks keeps existing anchor & typed draft intact with inline error
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs old line 11" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Do not erase old-side draft" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs old line 41" }), {
      shiftKey: true,
    });
    expect(
      screen.getByText(/Old-side ranges must cover consecutive deleted lines within the same hunk/i),
    ).toBeInTheDocument();
    expect(screen.getByDisplayValue("Do not erase old-side draft")).toBeInTheDocument();

    // 3. Slow mutation + A -> B -> A switch (serial daemon order: mutation resolves BEFORE return list)
    // must NOT invalidate the return annotation.list or drop pre-existing annotations!
    let releaseCreate!: () => void;
    transport.deferNextAnnotationCreate(
      new Promise<void>((resolve) => {
        releaseCreate = resolve;
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));

    const sidebar = within(screen.getByLabelText("Spatial Sidebar"));
    fireEvent.click(sidebar.getByText("feat/other"));
    await waitFor(() => {
      expect(screen.getByText("src/other.rs")).toBeInTheDocument();
    });

    let releaseReturnList!: () => void;
    transport.deferNextAnnotationList(
      workspace.id,
      new Promise<void>((resolve) => {
        releaseReturnList = resolve;
      }),
    );
    fireEvent.click(sidebar.getByText("main"));

    // Release slow mutation first, then the newer return annotation.list (exact serial daemon order)
    releaseCreate();
    await new Promise((r) => setTimeout(r, 15));
    releaseReturnList();

    await waitFor(() => {
      expect(screen.getByText("Pre-existing note on WS1")).toBeInTheDocument();
      expect(screen.getByText("Do not erase old-side draft")).toBeInTheDocument();
    });

    // 4. Unsaved open note edit blocks batch send until saved or cancelled
    fireEvent.click(screen.getByRole("button", { name: "Edit note src/lib.rs New L41" }));
    fireEvent.change(screen.getByLabelText("Edit note body src/lib.rs New L41"), {
      target: { value: "Unsaved edited text" },
    });
    fireEvent.click(screen.getByRole("button", { name: /Send 2 notes to/i }));
    const blockedDialog = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    expect(
      blockedDialog.getByText(/Save or cancel open note edits before sending/i),
    ).toBeInTheDocument();
    expect(blockedDialog.getByRole("button", { name: /Main Thread/i })).toBeDisabled();

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    const readyDialog = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    expect(
      readyDialog.queryByText(/Save or cancel open note edits before sending/i),
    ).not.toBeInTheDocument();
    expect(readyDialog.getByRole("button", { name: /Main Thread/i })).not.toBeDisabled();

    // 5. Pending send_batch locks Edit on sending notes and does NOT undo switching to another thread in the same workspace
    let releaseSend1!: () => void;
    transport.deferNextAnnotationSendBatch(
      new Promise<void>((resolve) => {
        releaseSend1 = resolve;
      }),
    );
    fireEvent.click(readyDialog.getByRole("button", { name: /Main Thread/i }));
    // Edit/Resolve/Delete on notes in the in-flight batch must be disabled while sending
    expect(screen.getByRole("button", { name: "Edit note src/lib.rs New L41" })).toBeDisabled();

    // Switch to another existing thread tab in the SAME workspace while send_batch is in flight
    fireEvent.click(screen.getByTitle(/Second WS1 Thread \(right-click/i));
    await waitFor(() => {
      expect(screen.getByText("Second WS1 thread timeline")).toBeInTheDocument();
    });

    releaseSend1();
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /Send \d+ notes? to/i })).not.toBeInTheDocument();
    });
    // Must stay on Second WS1 Thread instead of snapping back to Main Thread
    expect(screen.getByText("Second WS1 thread timeline")).toBeInTheDocument();

    // 6. Late send_batch success does NOT cancel an active + New thread draft
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 41" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Send while opening new thread draft" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /Send 1 note to/i })).toBeInTheDocument();
    });

    let releaseSendNewDraft!: () => void;
    transport.deferNextAnnotationSendBatch(
      new Promise<void>((resolve) => {
        releaseSendNewDraft = resolve;
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const sendNewDraftDialog = within(
      screen.getByRole("dialog", { name: "Send review notes batch" }),
    );
    fireEvent.click(sendNewDraftDialog.getByRole("button", { name: /Main Thread/i }));
    fireEvent.click(screen.getByRole("button", { name: "New thread tab" }));
    expectWorkspaceBrief("main");

    releaseSendNewDraft();
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /Send \d+ notes? to/i })).not.toBeInTheDocument();
    });
    expectWorkspaceBrief("main");

    // 7. Late send_batch success does NOT yank user back after switching to another workspace
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 41" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Send while switching workspace" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /Send 1 note to/i })).toBeInTheDocument();
    });

    let releaseSend2!: () => void;
    transport.deferNextAnnotationSendBatch(
      new Promise<void>((resolve) => {
        releaseSend2 = resolve;
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const send2Dialog = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    fireEvent.click(send2Dialog.getByRole("button", { name: /Main Thread/i }));

    // Immediately switch to ws_2 while send_batch is in flight
    fireEvent.click(sidebar.getByText("feat/other"));
    await waitFor(() => {
      expect(screen.getByText("src/other.rs")).toBeInTheDocument();
    });

    releaseSend2();
    await new Promise((r) => setTimeout(r, 20));
    // Must stay on ws_2 instead of being hijacked back to ws_1
    expect(screen.getByText("src/other.rs")).toBeInTheDocument();
    expect(screen.queryByText("src/lib.rs")).not.toBeInTheDocument();
  });

  it("completes the Phase 3A two-thread precision Diff round-trip, backlink jumps across async history, scope/rename checks, relocation, staleness protection, and return-to-origin restore", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const thrA: Thread = {
      id: "thr_a",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Thread A",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const thrB: Thread = {
      ...thrA,
      id: "thr_b",
      title: "Thread B",
      status: { state: "ready" },
      created_at_ms: now + 10,
      updated_at_ms: now + 10,
    };
    const thrC: Thread = {
      ...thrA,
      id: "thr_c",
      title: "Thread C",
      status: { state: "idle" },
      created_at_ms: now + 20,
      updated_at_ms: now + 20,
    };

    const wtDiffV1: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 3,
      total_deletions: 2,
      is_truncated: false,
      files: [
        {
          status: "renamed",
          old_path: "src/old_guard.rs",
          new_path: "src/new_guard.rs",
          additions: 1,
          deletions: 2,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -10,4 +10,3 @@ fn verify",
              old_start: 10,
              old_count: 4,
              new_start: 10,
              new_count: 3,
              hunk_fingerprint: "v1:guard-1",
              lines: [
                { kind: "context", old_line: 10, new_line: 10, content: "fn verify() {" },
                { kind: "deleted", old_line: 11, new_line: null, content: "    check_old_guard();" },
                { kind: "deleted", old_line: 12, new_line: null, content: "    log_old_guard();" },
                { kind: "added", old_line: null, new_line: 11, content: "    check_new_guard();" },
                { kind: "context", old_line: 13, new_line: 12, content: "}" },
              ],
            },
          ],
        },
        {
          status: "modified",
          old_path: "src/worker.rs",
          new_path: "src/worker.rs",
          additions: 2,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -1,3 +1,5 @@ fn run_worker",
              old_start: 1,
              old_count: 3,
              new_start: 1,
              new_count: 5,
              hunk_fingerprint: "v1:worker-1",
              lines: [
                { kind: "context", old_line: 1, new_line: 1, content: "fn run_worker() {" },
                { kind: "added", old_line: null, new_line: 2, content: "    acquire_unique_lock();" },
                { kind: "added", old_line: null, new_line: 3, content: "    dispatch_once();" },
                { kind: "context", old_line: 2, new_line: 4, content: "    cleanup_worker();" },
                { kind: "context", old_line: 3, new_line: 5, content: "}" },
              ],
            },
          ],
        },
      ],
    };

    const againstBaseDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "against_base",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 0,
      is_truncated: false,
      files: [
        {
          status: "added",
          old_path: null,
          new_path: "src/base_only.rs",
          additions: 1,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -0,0 +1,1 @@",
              old_start: 0,
              old_count: 0,
              new_start: 1,
              new_count: 1,
              hunk_fingerprint: "v1:base-only",
              lines: [{ kind: "added", old_line: null, new_line: 1, content: "pub fn base_only() {}" }],
            },
          ],
        },
      ],
    };

    const baseNote: DiffAnnotation = {
      id: "ann_base_only",
      workspace_id: workspace.id,
      file_path: "src/base_only.rs",
      side: "new",
      scope: "against_base",
      start_line: 1,
      end_line: 1,
      hunk_fingerprint: "v1:base-only",
      body_md: "Base-scope annotation check",
      revision: 1,
      status: "open",
      sent_thread_id: null,
      sent_turn_id: null,
      anchor: {
        target_lines: ["pub fn base_only() {}"],
        before_context: [],
        after_context: [],
      },
      created_at_ms: now,
      updated_at_ms: now,
    };

    // Pre-existing persisted sent annotation pointing to Turn 1 of unloaded Thread C (simulates reload).
    const preSentNote: DiffAnnotation = {
      id: "ann_presaved_c",
      workspace_id: workspace.id,
      file_path: "src/worker.rs",
      side: "new",
      scope: "working_tree",
      start_line: 3,
      end_line: 3,
      hunk_fingerprint: "v1:worker-1",
      body_md: "Persisted sent note for Thread C turn 1",
      revision: 1,
      status: "sent",
      sent_thread_id: thrC.id,
      sent_turn_id: "trn_c1",
      anchor: {
        target_lines: ["    dispatch_once();"],
        before_context: ["    acquire_unique_lock();"],
        after_context: ["    cleanup_worker();"],
      },
      created_at_ms: now,
      updated_at_ms: now,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thrA, thrB, thrC],
      annotations: [baseNote, preSentNote],
      events: [
        {
          seq: 1,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "user_message",
          payload: { text: "Refactor guard module in Thread A" },
          created_at_ms: now,
        },
        {
          seq: 2,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "tool_call",
          payload: {
            tool_call_id: "tc_a1",
            kind: "file_change",
            input: { kind: "file_change", changes: [] },
          },
          created_at_ms: now + 1,
        },
        {
          seq: 3,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "tool_result",
          payload: {
            tool_call_id: "tc_a1",
            kind: "file_change",
            status: "completed",
            file_changes: [
              {
                path: workspace.path + "/src/old_guard.rs",
                change: { kind: "update", move_path: workspace.path + "/src/new_guard.rs" },
                diff: [
                  "--- a/src/old_guard.rs",
                  "+++ b/src/new_guard.rs",
                  "@@ -10,4 +10,3 @@ fn verify",
                  " fn verify() {",
                  "-    check_old_guard();",
                  "-    log_old_guard();",
                  "+    check_new_guard();",
                  " }",
                ].join("\n"),
              },
            ],
          },
          created_at_ms: now + 2,
        },
        {
          seq: 4,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "turn_completed",
          payload: { turn_id: "trn_a1" },
          created_at_ms: now + 3,
        },
        {
          seq: 5,
          thread_id: thrB.id,
          turn_id: "trn_b0",
          kind: "user_message",
          payload: { text: "Initial Thread B message" },
          created_at_ms: now + 4,
        },
        {
          seq: 6,
          thread_id: thrC.id,
          turn_id: "trn_c1",
          kind: "user_message",
          payload: { text: "Thread C exact persisted receiving turn" },
          created_at_ms: now + 5,
        },
        {
          seq: 7,
          thread_id: thrC.id,
          turn_id: "trn_c2",
          kind: "user_message",
          payload: { text: "Thread C later unrelated turn" },
          created_at_ms: now + 6,
        },
      ],
      diffByWsScope: {
        [workspace.id]: {
          working_tree: wtDiffV1,
          against_base: againstBaseDiff,
        },
      },
    });

    let releaseThreadCHistory!: () => void;
    transport.deferThreadEvents(
      thrC.id,
      new Promise<void>((resolve) => {
        releaseThreadCHistory = resolve;
      }),
    );

    const { container } = render(<App transport={transport} />);
    await screen.findByText("Refactor guard module in Thread A");

    // Record Thread A reading scroll position and unsent draft before entering Diff.
    const timelineScroll = container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")!;
    timelineScroll.scrollTop = 210;
    fireEvent.scroll(timelineScroll);
    const composerA = screen.getByPlaceholderText(/Ask Codex/i);
    fireEvent.change(composerA, { target: { value: "Unsent draft in Thread A" } });

    // 1. Expand Thread A's inline diff and jump to deleted line 11 on renamed old_guard.rs.
    fireEvent.click(screen.getByTitle("src/old_guard.rs → src/new_guard.rs"));
    fireEvent.click(
      screen.getByRole("button", { name: "Jump to src/old_guard.rs old line 11" }),
    );
    await waitFor(() => {
      const hits = container.querySelectorAll('[data-diff-target-line="true"]');
      expect(hits).toHaveLength(1);
      expect(hits[0]).toHaveAttribute("data-diff-target-side", "old");
      expect(hits[0]).toHaveTextContent("check_old_guard();");
    });

    // 2. Test async history wait on cross-thread View message for unloaded Thread C -> hits Turn 1, then Back to Thread A!
    fireEvent.click(screen.getByRole("button", { name: /Show all/i }));
    const preSentCard = Array.from(container.querySelectorAll<HTMLElement>("[data-annotation-id]")).find(
      (el) => el.getAttribute("data-annotation-id") === "ann_presaved_c",
    )!;
    fireEvent.click(within(preSentCard).getByRole("button", { name: /View message in Thread C/i }));
    // While Thread C history is still loading, no premature "not found" toast should appear.
    await new Promise((r) => setTimeout(r, 15));
    expect(screen.queryByText(/could not be found in thread history/i)).not.toBeInTheDocument();
    releaseThreadCHistory();

    await waitFor(() => {
      const highlighted = container.querySelector<HTMLElement>('[data-turn-jump-highlight="true"]');
      expect(highlighted).not.toBeNull();
      expect(highlighted?.textContent).toContain("Thread C exact persisted receiving turn");
      expect(highlighted?.textContent).not.toContain("Thread C later unrelated turn");
    });

    // Return to Thread A -> restores Thread A reading scrollTop=210 + unsent draft!
    fireEvent.click(screen.getByRole("button", { name: /Back to Thread A/i }));
    await screen.findByText("Refactor guard module in Thread A");
    expect(screen.getByDisplayValue("Unsent draft in Thread A")).toBeInTheDocument();
    await waitFor(() => {
      expect(
        container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")?.scrollTop,
      ).toBe(210);
    });

    // 3. Annotate deleted Old L11 and send batch #1 (with extra note) to Thread B.
    fireEvent.click(screen.getByRole("button", { name: "Resolve note src/base_only.rs New L1" }));
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /Send \d+ notes? to/i })).not.toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "Annotate src/old_guard.rs old line 11" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Keep old guard fallback" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await screen.findByText("Keep old guard fallback");

    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const dlg1 = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    fireEvent.change(dlg1.getByLabelText("Extra note for batch"), {
      target: { value: "Please inspect old guard removal" },
    });
    fireEvent.click(dlg1.getByRole("button", { name: /Thread B/i }));

    // Thread B displays structured diff_note capsule + extra note without duplicating code excerpt.
    await screen.findByText("Please inspect old guard removal");
    const capsule1 = screen.getByTitle("src/old_guard.rs · old_guard.rs:L11 (old)");
    fireEvent.click(capsule1);
    const excerptPres = container.querySelectorAll("pre");
    expect(Array.from(excerptPres).some((el) => el.textContent?.includes("-    check_old_guard();"))).toBe(true);
    expect(screen.getAllByText("Keep old guard fallback")).toHaveLength(2); // 1 in DiffPane + 1 in drawer

    // Clicking Open Diff from Thread B's attachment highlights exact Old L11 in Diff.
    fireEvent.click(screen.getByRole("button", { name: "Open Diff" }));
    await waitFor(() => {
      const hits = container.querySelectorAll('[data-diff-target-line="true"]');
      expect(hits).toHaveLength(1);
      expect(hits[0]).toHaveAttribute("data-diff-target-side", "old");
      expect(hits[0]).toHaveTextContent("check_old_guard();");
    });

    // 4. Send batch #2 to the SAME Thread B -> View message on batch #1 still jumps to exact Turn #1.
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/worker.rs new line 2" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Check unique lock order" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await screen.findByText("Check unique lock order");

    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const dlg2 = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    fireEvent.change(dlg2.getByLabelText("Extra note for batch"), {
      target: { value: "Second batch to Thread B" },
    });
    fireEvent.click(dlg2.getByRole("button", { name: /Thread B/i }));
    await screen.findByText("Second batch to Thread B");

    const oldNoteCard = Array.from(container.querySelectorAll<HTMLElement>("[data-annotation-id]")).find(
      (el) => el.textContent?.includes("Keep old guard fallback"),
    )!;
    fireEvent.click(within(oldNoteCard).getByRole("button", { name: /View message in Thread B/i }));
    await waitFor(() => {
      const highlighted = container.querySelector<HTMLElement>('[data-turn-jump-highlight="true"]');
      expect(highlighted).not.toBeNull();
      expect(highlighted?.textContent).toContain("Please inspect old guard removal");
      expect(highlighted?.textContent).not.toContain("Second batch to Thread B");
    });

    // 5. Scope mismatch & manual scope switch cancellation.
    fireEvent.click(screen.getByRole("button", { name: "Locate src/base_only.rs New L1 in Diff" }));
    await waitFor(() => {
      expect(
        container.querySelector('[data-diff-target-reason="scope_mismatch"]'),
      ).toBeInTheDocument();
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
    });

    fireEvent.click(screen.getByRole("button", { name: /Switch to Against main/i }));
    await waitFor(() => {
      const hits = container.querySelectorAll('[data-diff-target-line="true"]');
      expect(hits).toHaveLength(1);
      expect(hits[0]).toHaveTextContent("+pub fn base_only() {}");
    });

    fireEvent.click(screen.getByRole("button", { name: "Diff scope" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Working tree" }));
    await waitFor(() => {
      expect(screen.getByText("src/worker.rs")).toBeInTheDocument();
    });
    expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);

    // 6. Relocation when lines are inserted above worker.rs, then staleness/ambiguity protection.
    transport.setWorkspaceDiff(workspace.id, "working_tree", {
      ...wtDiffV1,
      files: [
        wtDiffV1.files[0]!,
        {
          ...wtDiffV1.files[1]!,
          hunks: [
            {
              header: "@@ -1,3 +1,7 @@ fn run_worker",
              old_start: 1,
              old_count: 3,
              new_start: 1,
              new_count: 7,
              hunk_fingerprint: "v1:worker-shifted",
              lines: [
                { kind: "added", old_line: null, new_line: 1, content: "// banner 1" },
                { kind: "added", old_line: null, new_line: 2, content: "// banner 2" },
                { kind: "context", old_line: 1, new_line: 3, content: "fn run_worker() {" },
                { kind: "added", old_line: null, new_line: 4, content: "    acquire_unique_lock();" },
                { kind: "added", old_line: null, new_line: 5, content: "    dispatch_once();" },
                { kind: "context", old_line: 2, new_line: 6, content: "    cleanup_worker();" },
                { kind: "context", old_line: 3, new_line: 7, content: "}" },
              ],
            },
          ],
        },
      ],
    });
    fireEvent.click(screen.getByRole("button", { name: "Refresh diff" }));
    await screen.findByText(/\+\/\/ banner 1/);

    fireEvent.click(screen.getByRole("button", { name: "Locate src/worker.rs New L2 in Diff" }));
    await waitFor(() => {
      expect(container.querySelector('[data-diff-target-status="relocated"]')).toBeInTheDocument();
      const hits = container.querySelectorAll('[data-diff-target-line="true"]');
      expect(hits).toHaveLength(1);
      expect(hits[0]).toHaveTextContent("acquire_unique_lock();");
    });

    // Ambiguous duplicate -> refuses to highlight, preserves historical snapshot, allows View current file without mutating status.
    transport.setWorkspaceDiff(workspace.id, "working_tree", {
      ...wtDiffV1,
      files: [
        wtDiffV1.files[0]!,
        {
          ...wtDiffV1.files[1]!,
          hunks: [
            {
              header: "@@ -1,3 +1,9 @@ fn run_worker",
              old_start: 1,
              old_count: 3,
              new_start: 1,
              new_count: 9,
              hunk_fingerprint: "v1:worker-ambig",
              lines: [
                { kind: "added", old_line: null, new_line: 1, content: "// shifted" },
                { kind: "added", old_line: null, new_line: 2, content: "fn run_worker() {" },
                { kind: "added", old_line: null, new_line: 3, content: "    acquire_unique_lock();" },
                { kind: "added", old_line: null, new_line: 4, content: "    dispatch_once();" },
                { kind: "added", old_line: null, new_line: 5, content: "}" },
                { kind: "added", old_line: null, new_line: 6, content: "fn run_worker() {" },
                { kind: "added", old_line: null, new_line: 7, content: "    acquire_unique_lock();" },
                { kind: "added", old_line: null, new_line: 8, content: "    dispatch_once();" },
                { kind: "added", old_line: null, new_line: 9, content: "}" },
              ],
            },
          ],
        },
      ],
    });
    const updateCountBefore = transport.annotationUpdateParams.length;
    fireEvent.click(screen.getByRole("button", { name: "Refresh diff" }));
    await waitFor(() => {
      expect(container.querySelector('[data-diff-target-reason="ambiguous"]')).toBeInTheDocument();
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
      expect(container.querySelector('[data-diff-historical-snapshot="true"]')).toHaveTextContent(
        "acquire_unique_lock();",
      );
    });
    fireEvent.click(screen.getByRole("button", { name: "View current file" }));
    expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
    expect(transport.annotationUpdateParams.length).toBe(updateCountBefore);
  });

  it("guards double-click send_batch idempotency and cancels pending cross-scope jumps on manual scope switch", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const thrMain: Thread = {
      id: "thr_m",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Main",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };

    const wtDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 0,
      is_truncated: false,
      files: [
        {
          status: "modified",
          old_path: "src/app.rs",
          new_path: "src/app.rs",
          additions: 1,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -1,1 +1,2 @@",
              old_start: 1,
              old_count: 1,
              new_start: 1,
              new_count: 2,
              hunk_fingerprint: "v1:app-wt",
              lines: [
                { kind: "context", old_line: 1, new_line: 1, content: "fn app() {}" },
                { kind: "added", old_line: null, new_line: 2, content: "fn added_wt() {}" },
              ],
            },
          ],
        },
      ],
    };

    const baseDiff: WorkspaceDiffResult = {
      ...wtDiff,
      scope: "against_base",
      files: [
        {
          ...wtDiff.files[0]!,
          hunks: [
            {
              header: "@@ -1,1 +1,2 @@",
              old_start: 1,
              old_count: 1,
              new_start: 1,
              new_count: 2,
              hunk_fingerprint: "v1:app-base",
              lines: [
                { kind: "context", old_line: 1, new_line: 1, content: "fn app() {}" },
                { kind: "added", old_line: null, new_line: 2, content: "fn added_base() {}" },
              ],
            },
          ],
        },
      ],
    };

    const openBaseNote: DiffAnnotation = {
      id: "ann_race_1",
      workspace_id: workspace.id,
      file_path: "src/app.rs",
      side: "new",
      scope: "against_base",
      start_line: 2,
      end_line: 2,
      hunk_fingerprint: "v1:app-base",
      body_md: "Check base line",
      revision: 1,
      status: "open",
      sent_thread_id: null,
      sent_turn_id: null,
      anchor: {
        target_lines: ["fn added_base() {}"],
        before_context: ["fn app() {}"],
        after_context: [],
      },
      created_at_ms: now,
      updated_at_ms: now,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thrMain],
      annotations: [openBaseNote],
      diffByWsScope: {
        [workspace.id]: {
          working_tree: wtDiff,
          against_base: baseDiff,
        },
      },
    });

    const { container } = render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Toggle Changes" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Toggle Changes" }));
    await screen.findByText("Check base line");

    // 1. Trigger scope switch jump (working_tree -> against_base) with slow against_base diff,
    // then manually switch back to Working tree before against_base resolves -> late diff must NOT highlight!
    let releaseBaseDiff!: () => void;
    transport.deferNextDiff(
      workspace.id,
      "against_base",
      new Promise<void>((resolve) => {
        releaseBaseDiff = resolve;
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Locate src/app.rs New L2 in Diff" }));
    await screen.findByRole("button", { name: /Switch to Against main/i });
    fireEvent.click(screen.getByRole("button", { name: /Switch to Against main/i }));

    fireEvent.click(screen.getByRole("button", { name: "Diff scope" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Working tree" }));
    releaseBaseDiff();

    await waitFor(() => {
      expect(screen.getByText(/\+fn added_wt\(\)/)).toBeInTheDocument();
    });
    expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);

    // 2. Rapid synchronous double-click on send batch target fires RPC strictly once.
    let releaseBatch!: () => void;
    transport.deferNextAnnotationSendBatch(
      new Promise<void>((resolve) => {
        releaseBatch = resolve;
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const sendDlg = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    const targetBtn = sendDlg.getByRole("button", { name: /Main/i });
    fireEvent.click(targetBtn);
    fireEvent.click(targetBtn);
    releaseBatch();

    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /Send \d+ notes? to/i })).not.toBeInTheDocument();
    });
    expect(transport.annotationSendBatchParams).toHaveLength(1);
  });

  it("preserves cross-thread origin through B Open Diff, restores repeated Back actions, defers View message until history loads, avoids stale same-scope refresh highlights, and clears rapid jump outlines", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const thrA: Thread = {
      id: "thr_reg_a",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Origin A",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const thrB: Thread = {
      ...thrA,
      id: "thr_reg_b",
      title: "Target B",
      created_at_ms: now + 10,
      updated_at_ms: now + 10,
    };
    const thrD: Thread = {
      ...thrA,
      id: "thr_reg_d",
      title: "Unvisited D",
      created_at_ms: now + 20,
      updated_at_ms: now + 20,
    };

    const wtDiffInitial: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 1,
      is_truncated: false,
      files: [
        {
          status: "modified",
          old_path: "src/auth.rs",
          new_path: "src/auth.rs",
          additions: 1,
          deletions: 1,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -1,3 +1,3 @@",
              old_start: 1,
              old_count: 3,
              new_start: 1,
              new_count: 3,
              hunk_fingerprint: "v1:auth-1",
              lines: [
                { kind: "context", old_line: 1, new_line: 1, content: "fn auth() {" },
                { kind: "deleted", old_line: 2, new_line: null, content: "    old_auth();" },
                { kind: "added", old_line: null, new_line: 2, content: "    new_auth();" },
                { kind: "context", old_line: 3, new_line: 3, content: "}" },
              ],
            },
          ],
        },
      ],
    };

    const sentToDTurn1: DiffAnnotation = {
      id: "ann_d1",
      workspace_id: workspace.id,
      file_path: "src/auth.rs",
      side: "new",
      scope: "working_tree",
      start_line: 2,
      end_line: 2,
      hunk_fingerprint: "v1:auth-1",
      body_md: "Jump target D turn 1",
      revision: 1,
      status: "sent",
      sent_thread_id: thrD.id,
      sent_turn_id: "trn_d1",
      anchor: {
        target_lines: ["    new_auth();"],
        before_context: ["fn auth() {"],
        after_context: ["}"],
      },
      created_at_ms: now,
      updated_at_ms: now,
    };
    const sentToDTurn2: DiffAnnotation = {
      ...sentToDTurn1,
      id: "ann_d2",
      body_md: "Jump target D turn 2",
      sent_turn_id: "trn_d2",
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thrA, thrB, thrD],
      annotations: [sentToDTurn1, sentToDTurn2],
      events: [
        {
          seq: 1,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "user_message",
          payload: { text: "Origin A edit" },
          created_at_ms: now,
        },
        {
          seq: 2,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "tool_call",
          payload: {
            tool_call_id: "tc1",
            kind: "file_change",
            input: { kind: "file_change", changes: [] },
          },
          created_at_ms: now + 1,
        },
        {
          seq: 3,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "tool_result",
          payload: {
            tool_call_id: "tc1",
            kind: "file_change",
            status: "completed",
            file_changes: [
              {
                path: workspace.path + "/src/auth.rs",
                change: { kind: "update" },
                diff: "@@ -1,3 +1,3 @@\n fn auth() {\n-    old_auth();\n+    new_auth();\n }",
              },
            ],
          },
          created_at_ms: now + 2,
        },
        {
          seq: 4,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "turn_completed",
          payload: { turn_id: "trn_a1" },
          created_at_ms: now + 3,
        },
        {
          seq: 5,
          thread_id: thrD.id,
          turn_id: "trn_d0",
          kind: "user_message",
          payload: { text: "Older history D turn 0" },
          created_at_ms: now + 4,
        },
        {
          seq: 6,
          thread_id: thrD.id,
          turn_id: "trn_d1",
          kind: "user_message",
          payload: { text: "History D turn 1" },
          created_at_ms: now + 5,
        },
      ],
      diffByWsScope: {
        [workspace.id]: { working_tree: wtDiffInitial },
      },
    });

    const { container } = render(<App transport={transport} />);
    await screen.findByText("Origin A edit");

    // 1. Finding #3: A -> Captured patch -> send batch to B -> B opens attachment Open Diff -> Back to Origin A stays intact!
    const scrollA = container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")!;
    scrollA.scrollTop = 310;
    fireEvent.scroll(scrollA);
    fireEvent.change(screen.getByPlaceholderText(/Ask Codex/i), {
      target: { value: "Draft kept in Origin A" },
    });

    fireEvent.click(screen.getByTitle("src/auth.rs"));
    fireEvent.click(screen.getByRole("button", { name: "Jump to src/auth.rs old line 2" }));
    await waitFor(() => {
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(1);
    });

    fireEvent.click(screen.getByRole("button", { name: "Annotate src/auth.rs old line 2" }));
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Check old auth path" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await screen.findByText("Check old auth path");

    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const sendDlg = within(screen.getByRole("dialog", { name: "Send review notes batch" }));
    fireEvent.click(sendDlg.getByRole("button", { name: /Target B/i }));

    // B opens its diff_note attachment and clicks Open Diff -> must preserve Back to Origin A!
    const capsuleB = await screen.findByTitle("src/auth.rs · auth.rs:L2 (old)");
    fireEvent.click(capsuleB);
    fireEvent.click(await screen.findByRole("button", { name: "Open Diff" }));
    await waitFor(() => {
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(1);
    });
    expect(screen.getByRole("button", { name: /Back to Origin A/i })).toBeInTheDocument();

    // First Back restores Origin A scrollTop=310 and draft!
    fireEvent.click(screen.getByRole("button", { name: /Back to Origin A/i }));
    await screen.findByText("Origin A edit");
    expect(screen.getByDisplayValue("Draft kept in Origin A")).toBeInTheDocument();
    await waitFor(() => {
      expect(
        container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")?.scrollTop,
      ).toBe(310);
    });

    // 2. Finding #4: Repeated same-thread Back must STILL restore scrollTop=310 (monotonic nonce)!
    const scrollA2 = container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")!;
    scrollA2.scrollTop = 310;
    fireEvent.scroll(scrollA2);
    fireEvent.click(screen.getByTitle("src/auth.rs"));
    fireEvent.click(screen.getByRole("button", { name: "Jump to src/auth.rs old line 2" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /Back to Origin A/i })).toBeInTheDocument();
    });
    scrollA2.scrollTop = 520;
    fireEvent.scroll(scrollA2);
    fireEvent.click(screen.getByRole("button", { name: /Back to Origin A/i }));
    await waitFor(() => {
      expect(
        container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")?.scrollTop,
      ).toBe(310);
    });

    // 3. Finding #5 + #7: Live event on unvisited Thread D must NOT consume View message before history loads,
    //    and rapid View message clicks on D turn 2 then D turn 1 must not leave turn 2's outline stuck!
    let releaseDHistory!: () => void;
    transport.deferThreadEvents(
      thrD.id,
      new Promise<void>((resolve) => {
        releaseDHistory = resolve;
      }),
    );
    act(() => {
      transport.pushThreadEvent({
        seq: 50,
        thread_id: thrD.id,
        turn_id: "trn_d2",
        kind: "user_message",
        payload: { text: "Live arrived D turn 2" },
        created_at_ms: now + 50,
      });
    });

    const cardD2 = Array.from(container.querySelectorAll<HTMLElement>("[data-annotation-id]")).find(
      (el) => el.getAttribute("data-annotation-id") === "ann_d2",
    )!;
    fireEvent.click(within(cardD2).getByRole("button", { name: /View message in Unvisited D/i }));
    // Even though live `trn_d2` is already rendered, history is still pending -> must NOT highlight/consume yet!
    await screen.findByText("Live arrived D turn 2");
    expect(container.querySelector('[data-turn-jump-highlight="true"]')).toBeNull();

    releaseDHistory();
    await waitFor(() => {
      expect(screen.getByText("Older history D turn 0")).toBeInTheDocument();
      const hits = container.querySelectorAll<HTMLElement>('[data-turn-jump-highlight="true"]');
      expect(hits).toHaveLength(1);
      expect(hits[0]?.textContent).toContain("Live arrived D turn 2");
    });

    // Immediately click View message for turn 1 within 900ms -> turn 2 highlight MUST clear right away!
    const cardD1 = Array.from(container.querySelectorAll<HTMLElement>("[data-annotation-id]")).find(
      (el) => el.getAttribute("data-annotation-id") === "ann_d1",
    )!;
    fireEvent.click(within(cardD1).getByRole("button", { name: /View message in Unvisited D/i }));
    await waitFor(() => {
      const hits = container.querySelectorAll<HTMLElement>('[data-turn-jump-highlight="true"]');
      expect(hits).toHaveLength(1);
      expect(hits[0]?.textContent).toContain("History D turn 1");
    });

    // 4. Finding #6: Same-scope precision jump fetches fresh read-only `workspace.diff` (never calling
    //    `annotation.list`), refuses to flash stale cached highlight while pending, and surfaces `file_missing`.
    fireEvent.click(screen.getByRole("button", { name: /Back to Origin A/i }));
    await screen.findByText("Origin A edit");
    fireEvent.click(screen.getByTitle("src/auth.rs"));

    let releaseFreshDiff!: () => void;
    transport.setWorkspaceDiff(workspace.id, "working_tree", {
      ...wtDiffInitial,
      total_additions: 0,
      total_deletions: 0,
      files: [],
    });
    transport.deferNextDiff(
      workspace.id,
      "working_tree",
      new Promise<void>((resolve) => {
        releaseFreshDiff = resolve;
      }),
    );
    const annListCallsBefore = transport.calls.filter((c) => c === METHOD_ANNOTATION_LIST).length;
    fireEvent.click(screen.getByRole("button", { name: "Jump to src/auth.rs old line 2" }));
    // While fresh read-only diff is in flight, must NOT highlight stale cached row!
    expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);

    releaseFreshDiff();
    await waitFor(() => {
      expect(
        container.querySelector('[data-diff-target-reason="file_missing"]'),
      ).toBeInTheDocument();
    });
    expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
    // Navigation must never call `annotation.list` (which could reconcile/mutate open annotations).
    expect(transport.calls.filter((c) => c === METHOD_ANNOTATION_LIST).length).toBe(
      annListCallsBefore,
    );
  });

  it("handles new-draft return origins, read-only cross-scope navigation, failed diff locating cleanup, and offline stale highlight refusal", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const thrA: Thread = {
      id: "thr_edge_a",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Thread A",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const thrB: Thread = {
      ...thrA,
      id: "thr_edge_b",
      title: "Thread B",
      created_at_ms: now + 10,
      updated_at_ms: now + 10,
    };

    const wtDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 1,
      is_truncated: false,
      files: [
        {
          status: "modified",
          old_path: "src/auth.rs",
          new_path: "src/auth.rs",
          additions: 1,
          deletions: 1,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -1,3 +1,3 @@",
              old_start: 1,
              old_count: 3,
              new_start: 1,
              new_count: 3,
              hunk_fingerprint: "v1:edge-wt",
              lines: [
                { kind: "context", old_line: 1, new_line: 1, content: "fn auth() {" },
                { kind: "deleted", old_line: 2, new_line: null, content: "    old_edge();" },
                { kind: "added", old_line: null, new_line: 2, content: "    new_edge();" },
                { kind: "context", old_line: 3, new_line: 3, content: "}" },
              ],
            },
          ],
        },
      ],
    };

    const baseDiff: WorkspaceDiffResult = {
      ...wtDiff,
      scope: "against_base",
      files: [],
      total_additions: 0,
      total_deletions: 0,
    };

    const sentNoteB: DiffAnnotation = {
      id: "ann_edge_b",
      workspace_id: workspace.id,
      file_path: "src/auth.rs",
      side: "old",
      scope: "working_tree",
      start_line: 2,
      end_line: 2,
      hunk_fingerprint: "v1:edge-wt",
      body_md: "Check deleted edge",
      revision: 1,
      status: "sent",
      sent_thread_id: thrB.id,
      sent_turn_id: "trn_edge_b1",
      anchor: {
        target_lines: ["    old_edge();"],
        before_context: ["fn auth() {"],
        after_context: ["}"],
      },
      created_at_ms: now,
      updated_at_ms: now,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thrA, thrB],
      annotations: [sentNoteB],
      events: [
        {
          seq: 1,
          thread_id: thrA.id,
          turn_id: "trn_edge_a1",
          kind: "user_message",
          payload: { text: "Edge Thread A edit" },
          created_at_ms: now,
        },
        {
          seq: 2,
          thread_id: thrA.id,
          turn_id: "trn_edge_a1",
          kind: "tool_call",
          payload: {
            tool_call_id: "tc_edge",
            kind: "file_change",
            input: { kind: "file_change", changes: [] },
          },
          created_at_ms: now + 1,
        },
        {
          seq: 3,
          thread_id: thrA.id,
          turn_id: "trn_edge_a1",
          kind: "tool_result",
          payload: {
            tool_call_id: "tc_edge",
            kind: "file_change",
            status: "completed",
            file_changes: [
              {
                path: workspace.path + "/src/auth.rs",
                change: { kind: "update" },
                diff: "@@ -1,3 +1,3 @@\n fn auth() {\n-    old_edge();\n+    new_edge();\n }",
              },
            ],
          },
          created_at_ms: now + 2,
        },
        {
          seq: 4,
          thread_id: thrA.id,
          turn_id: "trn_edge_a1",
          kind: "turn_completed",
          payload: { turn_id: "trn_edge_a1" },
          created_at_ms: now + 3,
        },
        {
          seq: 5,
          thread_id: thrB.id,
          turn_id: "trn_edge_b1",
          kind: "user_message",
          payload: {
            text: "Batch to B",
            context: {
              body_text: "Inspect edge deletion",
              attachments: [
                {
                  id: "att_edge_b1",
                  kind: "diff_note",
                  label: "auth.rs:L2 (old)",
                  payload: "Check deleted edge",
                  file_path: "src/auth.rs",
                  diff_note: {
                    annotation_id: sentNoteB.id,
                    scope: "working_tree",
                    side: "old",
                    start_line: 2,
                    end_line: 2,
                    hunk_fingerprint: "v1:edge-wt",
                    origin: "batch",
                    anchor: {
                      target_lines: ["    old_edge();"],
                      before_context: ["fn auth() {"],
                      after_context: ["}"],
                    },
                  },
                },
              ],
            },
          },
          created_at_ms: now + 4,
        },
      ],
      diffByWsScope: {
        [workspace.id]: {
          working_tree: wtDiff,
          against_base: baseDiff,
        },
      },
    });

    const { container } = render(<App transport={transport} />);
    await screen.findByText("Edge Thread A edit");

    // 1a. After reviewing A, starting a new thread draft clears A's origin; View message in B sets origin to new thread.
    fireEvent.click(screen.getByTitle("src/auth.rs"));
    fireEvent.click(screen.getByRole("button", { name: "Jump to src/auth.rs old line 2" }));
    await screen.findByRole("button", { name: /Back to Thread A/i });

    fireEvent.click(screen.getByRole("button", { name: "New thread tab" }));
    expectWorkspaceBrief("main");
    expect(screen.queryByRole("button", { name: /Back to Thread A/i })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /View message in Thread B/i }));
    await screen.findByText("Inspect edge deletion");
    expect(screen.getByRole("button", { name: /Back to new thread/i })).toBeInTheDocument();

    // 1b. Starting a new draft OVER Thread B -> View message in B -> Open Diff from B's attachment must keep Back to new thread!
    fireEvent.click(screen.getByRole("button", { name: /Back to new thread/i }));
    expectWorkspaceBrief("main");
    fireEvent.click(screen.getByRole("button", { name: /View message in Thread B/i }));
    await screen.findByText("Inspect edge deletion");

    // 2. Scope-changing navigation (`against_base` -> `working_tree` via Open Diff) must stay read-only (0 `annotation.list` calls).
    fireEvent.click(screen.getByRole("button", { name: "Diff scope" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /Against main/i }));
    await waitFor(() => {
      expect(screen.getByText(/No changes against main/i)).toBeInTheDocument();
    });

    const annListBeforeScopeNav = transport.calls.filter(
      (c) => c === METHOD_ANNOTATION_LIST,
    ).length;
    fireEvent.click(screen.getByTitle("src/auth.rs · auth.rs:L2 (old)"));
    fireEvent.click(await screen.findByRole("button", { name: "Open Diff" }));
    await waitFor(() => {
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(1);
    });
    expect(transport.calls.filter((c) => c === METHOD_ANNOTATION_LIST).length).toBe(
      annListBeforeScopeNav,
    );
    // Still preserves Back to new thread (not overwritten to Back to Thread B)!
    expect(screen.getByRole("button", { name: /Back to new thread/i })).toBeInTheDocument();

    // 3. Failed precision lookup hides "Locating..." once diffError settles, showing only Retry error UI.
    fireEvent.click(screen.getByTitle(/Thread A \(right-click/i));
    await screen.findByText("Edge Thread A edit");
    transport.setWorkspaceDiffError(
      workspace.id,
      new HarnRpcError({ code: RPC_CODE_INTERNAL_ERROR, message: "git diff exploded" }),
    );
    fireEvent.click(screen.getByTitle("src/auth.rs"));
    fireEvent.click(screen.getByRole("button", { name: "Jump to src/auth.rs old line 2" }));
    await screen.findByText("git diff exploded");
    expect(screen.queryByText(/Locating src\/auth\.rs/i)).toBeNull();
    expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);

    // Clear error and Retry -> resolves cleanly.
    transport.setWorkspaceDiffError(workspace.id, null);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(1);
    });

    // 4. Disconnected socket refuses to highlight stale cached rows and shows disconnected warning with historical snapshot.
    act(() => {
      transport.simulateDisconnect("daemon stopped");
    });
    fireEvent.click(screen.getByRole("button", { name: "Jump to src/auth.rs old line 2" }));
    await waitFor(() => {
      expect(
        container.querySelector('[data-diff-target-reason="disconnected"]'),
      ).toBeInTheDocument();
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
      expect(container.querySelector('[data-diff-historical-snapshot="true"]')).toHaveTextContent(
        "old_edge();",
      );
    });

    // 5. Reconnecting with a delayed fresh diff (where the file was removed) must NOT flash or
    //    scroll to the pre-disconnect cached row before the fresh diff arrives.
    const scrollSpy = vi.fn();
    const origScrollIntoView = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = scrollSpy;
    try {
      let releaseReconnectDiff!: () => void;
      transport.setWorkspaceDiff(workspace.id, "working_tree", {
        ...wtDiff,
        total_additions: 0,
        total_deletions: 0,
        files: [],
      });
      transport.deferNextDiff(
        workspace.id,
        "working_tree",
        new Promise<void>((resolve) => {
          releaseReconnectDiff = resolve;
        }),
      );
      fireEvent.click(screen.getByRole("button", { name: "Retry" }));
      await screen.findByText(/Locating src\/auth\.rs/i);
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
      expect(scrollSpy).not.toHaveBeenCalled();

      releaseReconnectDiff();
      await waitFor(() => {
        expect(
          container.querySelector('[data-diff-target-reason="file_missing"]'),
        ).toBeInTheDocument();
      });
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
    } finally {
      Element.prototype.scrollIntoView = origScrollIntoView;
    }
  });

  it("boots immediately without awaiting provider.probe_health and applies ACP default mode once health arrives", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const acpInstance: ProviderInstance = {
      ...instance,
      driver_kind: "agy",
      settings: { label: "Agy · Slow Probe", worker_access: "enabled" },
    };
    let releaseProbe!: () => void;
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [acpInstance],
      healthOverrides: {
        [acpInstance.id]: {
          state: "healthy",
          cli_version: "1.2.3",
          auth: { state: "unknown" },
          models: [{ id: "claude-sonnet", display_name: "Claude Sonnet", is_default: true, reasoning_efforts: { state: "unsupported" } }],
          allowed_permission_modes: [
            { id: "autoEdit", label: "Auto Edit" },
            { id: "default", label: "Default" },
          ],
          default_permission_mode: "default",
        },
      },
    });
    transport.deferNextProbe(
      new Promise<void>((resolve) => {
        releaseProbe = resolve;
      }),
    );

    render(<App transport={transport} />);

    // App finishes booting and shows the workspace composer BEFORE provider.probe_health resolves.
    await screen.findByRole("textbox");
    expect(transport.probeHealthParams).toHaveLength(1);
    expect(transport.probeHealthParams[0]).toEqual({
      instance_id: acpInstance.id,
      freshness: "cached_or_probe",
    });

    // Once background probe resolves, ACP default model and driver-recommended default mode apply.
    await act(async () => {
      releaseProbe();
    });
    await screen.findByText("Claude Sonnet");
    await screen.findByText("Default");
  });

  it("loads lightweight diff summary while Diff panel is closed, upgrades on open, and keeps precision jumps read-only", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const thr: Thread = {
      id: "thr_lazy_diff",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      provider_session_id: null,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      title: "Lazy Diff Thread",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const fullDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 2,
      total_deletions: 1,
      is_truncated: false,
      files: [
        {
          status: "modified",
          old_path: "src/fast.rs",
          new_path: "src/fast.rs",
          additions: 2,
          deletions: 1,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -1,2 +1,3 @@",
              old_start: 1,
              old_count: 2,
              new_start: 1,
              new_count: 3,
              hunk_fingerprint: "v1:fast-1",
              lines: [
                { kind: "context", old_line: 1, new_line: 1, content: "fn fast() {" },
                { kind: "deleted", old_line: 2, new_line: null, content: "    slow_path();" },
                { kind: "added", old_line: null, new_line: 2, content: "    fast_path();" },
                { kind: "added", old_line: null, new_line: 3, content: "}" },
              ],
            },
          ],
        },
      ],
    };
    const sentNote: DiffAnnotation = {
      id: "ann_lazy_1",
      workspace_id: workspace.id,
      file_path: "src/fast.rs",
      side: "new",
      scope: "working_tree",
      start_line: 2,
      end_line: 2,
      hunk_fingerprint: "v1:fast-1",
      body_md: "Verify fast_path",
      revision: 1,
      status: "sent",
      sent_thread_id: thr.id,
      sent_turn_id: "trn_lazy_1",
      anchor: {
        target_lines: ["    fast_path();"],
        before_context: ["fn fast() {"],
        after_context: ["}"],
      },
      created_at_ms: now,
      updated_at_ms: now,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
      events: [
        {
          seq: 1,
          thread_id: thr.id,
          turn_id: "trn_lazy_1",
          kind: "user_message",
          payload: {
            text: "Review note",
            context: {
              body_text: "Review note",
              attachments: [
                {
                  id: "att_lazy_1",
                  kind: "diff_note",
                  label: formatDiffNoteLabel(
                    sentNote.file_path,
                    sentNote.side,
                    sentNote.start_line,
                    sentNote.end_line,
                  ),
                  payload: sentNote.body_md,
                  file_path: sentNote.file_path,
                  diff_note: {
                    annotation_id: sentNote.id,
                    scope: sentNote.scope,
                    side: sentNote.side,
                    start_line: sentNote.start_line,
                    end_line: sentNote.end_line,
                    hunk_fingerprint: sentNote.hunk_fingerprint,
                    origin: "batch",
                    anchor: sentNote.anchor ?? undefined,
                  },
                },
              ],
            },
          },
          created_at_ms: now + 1,
        },
      ],
      diffByWsScope: { [workspace.id]: { working_tree: fullDiff } },
      annotations: [sentNote],
    });

    const { container } = render(<App transport={transport} />);
    await screen.findByText("+2");

    // 1. Initial boot with Diff panel closed fetches summary diff + skip-reconcile annotations.
    expect(transport.workspaceDiffParams).toHaveLength(1);
    expect(transport.workspaceDiffParams[0]).toMatchObject({
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "summary",
    });
    expect(transport.annotationListParams).toHaveLength(1);
    expect(transport.annotationListParams[0]).toMatchObject({
      workspace_id: workspace.id,
      reconcile: "skip",
    });

    // 2. Precision jump ("Open Diff") from closed Diff panel upgrades to full diff with 0 annotation.list calls.
    fireEvent.click(screen.getByRole("button", { name: /fast\.rs:L2/i }));
    await screen.findByRole("button", { name: "Open Diff" });
    fireEvent.click(screen.getByRole("button", { name: "Open Diff" }));

    await waitFor(() => {
      expect(container.querySelector('[data-diff-target-line="true"]')).toBeInTheDocument();
    });
    expect(transport.workspaceDiffParams).toHaveLength(2);
    expect(transport.workspaceDiffParams[1]).toMatchObject({
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
    });
    expect(transport.annotationListParams).toHaveLength(1);

    // 3. Closing and reopening Diff panel runs live annotation reconcile once without re-fetching diff.
    const diffToggle = screen.getByRole("button", { name: "Toggle Changes" });
    fireEvent.click(diffToggle);
    fireEvent.click(diffToggle);
    await waitFor(() => {
      expect(transport.annotationListParams).toHaveLength(2);
    });
    expect(transport.annotationListParams[1]).toMatchObject({
      workspace_id: workspace.id,
      reconcile: "live",
    });
    expect(transport.workspaceDiffParams).toHaveLength(2);
  });

  it("upgrades summary diff and skip-reconcile annotations to full + live when opening Diff panel directly", async () => {
    const { project, workspace, instance } = makeBaseSeed();
    const fullDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 1,
      total_deletions: 0,
      is_truncated: false,
      files: [
        {
          status: "added",
          old_path: null,
          new_path: "src/direct_open.rs",
          additions: 1,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -0,0 +1 @@",
              old_start: 0,
              old_count: 0,
              new_start: 1,
              new_count: 1,
              hunk_fingerprint: "v1:direct-1",
              lines: [{ kind: "added", old_line: null, new_line: 1, content: "pub fn direct() {}" }],
            },
          ],
        },
      ],
    };
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      diffByWsScope: { [workspace.id]: { working_tree: fullDiff } },
    });

    render(<App transport={transport} />);
    const diffToggle = await screen.findByRole("button", { name: "Toggle Changes" });
    await waitFor(() => expect(diffToggle).toHaveTextContent("+1"));

    expect(transport.workspaceDiffParams).toHaveLength(1);
    expect(transport.workspaceDiffParams[0]?.detail).toBe("summary");
    expect(transport.annotationListParams).toHaveLength(1);
    expect(transport.annotationListParams[0]?.reconcile).toBe("skip");

    // Click header Diff button to open Diff panel -> upgrades both diff (full) and annotations (live).
    fireEvent.click(diffToggle);

    await screen.findByText("@@ -0,0 +1 @@");
    expect(transport.workspaceDiffParams).toHaveLength(2);
    expect(transport.workspaceDiffParams[1]?.detail).toBe("full");
    expect(transport.annotationListParams).toHaveLength(2);
    expect(transport.annotationListParams[1]?.reconcile).toBe("live");

    // Closing and reopening Diff panel with no intervening workspace change makes 0 extra RPCs.
    fireEvent.click(diffToggle);
    fireEvent.click(diffToggle);
    await screen.findByText("@@ -0,0 +1 @@");
    expect(transport.workspaceDiffParams).toHaveLength(2);
    expect(transport.annotationListParams).toHaveLength(2);
  });

  it("omits unresolved ACP permission_mode on early submit, probes accounts independently, and force-refreshes on effort Retry", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const acpInstance: ProviderInstance = {
      ...instance,
      id: "prv_acp_early",
      driver_kind: "agy",
      settings: { label: "Agy · Early", worker_access: "enabled" },
    };
    const codexInstance: ProviderInstance = {
      id: "prv_codex_fast",
      driver_kind: "codex",
      settings: { label: "Codex · Fast", worker_access: "enabled" },
      revision: 1, isolation: { mode: "host_default" },
      created_at_ms: now,
      updated_at_ms: now,
    };
    const neon = {
      id: "neon",
      display_name: "Neon",
      is_default: true,
      reasoning_efforts: { state: "supported" as const, options: [{ id: "low" }, { id: "high" }], default: "high" },
    };
    const carbon = {
      id: "carbon",
      display_name: "Carbon",
      is_default: false,
      reasoning_efforts: { state: "requires_model_probe" as const },
    };
    const acpHealth: ProviderHealthStatus = {
      state: "healthy",
      cli_version: "1.5.30",
      auth: { state: "unknown" },
      models: [neon, carbon],
      allowed_permission_modes: [
        { id: "autoEdit", label: "Auto Edit" },
        { id: "default", label: "Default" },
      ],
      default_permission_mode: "default",
    };
    const codexHealth: ProviderHealthStatus = {
      state: "healthy",
      cli_version: "0.177.3",
      auth: { state: "authenticated", auth_mode: "chatgpt", plan_type: "pro" },
      models: [{ id: "gpt-5.4-fast", display_name: "GPT-5.4 Fast", is_default: true, reasoning_efforts: { state: "unsupported" } }],
      allowed_permission_modes: [
        { id: "read-only", label: "Read-only" },
        { id: "auto", label: "Approve for me" },
      ],
      default_permission_mode: "auto",
    };

    let releaseAcpProbe!: () => void;
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [acpInstance, codexInstance],
      healthOverrides: {
        [acpInstance.id]: acpHealth,
        [codexInstance.id]: codexHealth,
        [`${acpInstance.id}/carbon`]: {
          ...acpHealth,
          models: [{ ...carbon, reasoning_efforts: neon.reasoning_efforts }],
        },
      },
    });
    transport.deferProbeFor(
      acpInstance.id,
      new Promise<void>((resolve) => {
        releaseAcpProbe = resolve;
      }),
    );

    render(<App transport={transport} />);

    // Both accounts are probed independently on boot; fast Codex resolves while slow ACP is pending.
    const textbox = await screen.findByRole("textbox");
    await waitFor(() => expect(transport.probeHealthParams).toHaveLength(2));
    expect(transport.probeHealthParams).toEqual([
      { instance_id: acpInstance.id, freshness: "cached_or_probe" },
      { instance_id: codexInstance.id, freshness: "cached_or_probe" },
    ]);

    // Fast Codex model is already visible in the model picker while slow ACP probe is still pending.
    fireEvent.click(screen.getByTitle("Select provider and model"));
    await screen.findByText("GPT-5.4 Fast");
    fireEvent.click(screen.getByTitle("Select provider and model"));

    // Submitting early on the still-probing ACP provider omits permission_mode (never sends "ask").
    fireEvent.change(textbox, { target: { value: "Hello before probe resolves" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => expect(transport.threadCreateParams).toHaveLength(1));
    expect(transport.threadCreateParams[0]?.provider_instance_id).toBe(acpInstance.id);
    expect(transport.threadCreateParams[0]?.permission_mode ?? null).toBeNull();

    // Start a fresh draft, release the ACP probe, and verify effort Retry uses `force_refresh`.
    await act(async () => {
      releaseAcpProbe();
    });
    fireEvent.click(screen.getByRole("button", { name: "New thread" }));
    await screen.findByText("Neon");

    transport.failNextProbeFor(`${acpInstance.id}/carbon`, {
      state: "unavailable",
      error: { code: -32020, message: "transient ACP timeout" },
    });
    fireEvent.click(screen.getByTitle("Select provider and model"));
    fireEvent.click(within(screen.getByRole("menu")).getByRole("button", { name: "Carbon" }));

    const retryButton = await screen.findByRole("button", { name: /Effort unavailable/ });
    const firstModelProbe = transport.probeHealthParams.find((p) => p.model_id === "carbon");
    expect(firstModelProbe?.freshness).toBe("cached_or_probe");

    fireEvent.click(retryButton);
    await screen.findByLabelText("Reasoning effort: High");
    const carbonProbes = transport.probeHealthParams.filter((p) => p.model_id === "carbon");
    expect(carbonProbes).toHaveLength(2);
    expect(carbonProbes[1]?.freshness).toBe("force_refresh");
  });

  it("preserves unsaved note edits across hidden Diff summary refresh, keeps approvals/quota intact across push-driven mutations, and keeps committed annotations over skipped reads", async () => {
    const { now, project, workspace, instance } = makeBaseSeed();
    const thr: Thread = {
      id: "thr_round2_ui",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      provider_session_id: null,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      title: "Pending decision thread",
      status: { state: "running", turn_id: "trn_1" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const fullDiff: WorkspaceDiffResult = {
      workspace_id: workspace.id,
      scope: "working_tree",
      detail: "full",
      base_ref: "main",
      total_additions: 2,
      total_deletions: 0,
      is_truncated: false,
      files: [
        {
          status: "modified",
          old_path: "src/lib.rs",
          new_path: "src/lib.rs",
          additions: 2,
          deletions: 0,
          is_binary: false,
          is_truncated: false,
          hunks: [
            {
              header: "@@ -40,1 +40,3 @@",
              old_start: 40,
              old_count: 1,
              new_start: 40,
              new_count: 3,
              hunk_fingerprint: "v1:round2-hunk",
              lines: [
                { kind: "context", old_line: 40, new_line: 40, content: "fn main() {" },
                { kind: "added", old_line: null, new_line: 41, content: "    let x = 1;" },
                { kind: "added", old_line: null, new_line: 42, content: "    let y = 2;" },
              ],
            },
          ],
        },
      ],
    };
    const existingNote: DiffAnnotation = {
      id: "ann_existing_1",
      workspace_id: workspace.id,
      file_path: "src/lib.rs",
      side: "new",
      scope: "working_tree",
      start_line: 41,
      end_line: 41,
      hunk_fingerprint: "v1:round2-hunk",
      body_md: "Saved original text",
      revision: 1,
      status: "open",
      sent_thread_id: null,
      sent_turn_id: null,
      created_at_ms: now,
      updated_at_ms: now,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
      diffByWsScope: { [workspace.id]: { working_tree: fullDiff } },
      annotations: [existingNote],
    });

    render(<App transport={transport} />);

    // 1. P1 #3: Edit an open note, hide Diff panel, trigger hidden summary refresh via
    //    `running -> ready`, then restore Diff panel: unsaved edit text must survive intact.
    const diffToggle = await screen.findByRole("button", { name: "Toggle Changes" });
    fireEvent.click(diffToggle);
    await screen.findByText("@@ -40,1 +40,3 @@");
    const editBtn = await screen.findByRole("button", { name: /Edit note src\/lib\.rs/ });
    fireEvent.click(editBtn);
    const editBox = await screen.findByLabelText(/Edit note body src\/lib\.rs/);
    fireEvent.change(editBox, { target: { value: "Unsaved critical draft edit" } });

    // Hide Diff panel and trigger silent summary refresh via turn completion.
    fireEvent.click(diffToggle);
    await act(async () => {
      transport.emit({
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: {
          thread_id: thr.id,
          workspace_id: workspace.id,
          status: { state: "ready" },
        },
      });
    });
    await waitFor(() =>
      expect(transport.workspaceDiffParams.some((p) => p.detail === "summary")).toBe(true),
    );

    // Reopen Diff panel -> edit box is still open with the unsaved draft preserved!
    fireEvent.click(diffToggle);
    const restoredBox = await screen.findByLabelText(/Edit note body src\/lib\.rs/);
    expect(restoredBox).toHaveValue("Unsaved critical draft edit");

    // Cancel edit to proceed to skipped-read mutation race test.
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    // 2. P2 #5: Start saving a new note, hide Diff, trigger hidden `ready` refresh (where
    //    `annotation.list(skip)` returns pre-commit rows while `workspace.diff(summary)` waits),
    //    finish create, then release summary diff -> newly committed note must NOT be erased!
    let releaseCreate!: () => void;
    let releaseSummaryDiff!: () => void;
    const skipListsBefore = transport.annotationListParams.filter(
      (p) => p.reconcile === "skip",
    ).length;
    transport.deferNextAnnotationCreate(
      new Promise<void>((resolve) => {
        releaseCreate = resolve;
      }),
    );

    // Click line 42 gutter to open note composer and submit.
    fireEvent.click(screen.getByRole("button", { name: "Annotate src/lib.rs new line 42" }));
    const draftTextarea = await screen.findByPlaceholderText("Write Markdown review note...");
    fireEvent.change(draftTextarea, { target: { value: "Committed during skip read" } });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));

    // Hide Diff panel while create is in-flight, then emit running -> ready with slow summary diff.
    fireEvent.click(diffToggle);
    await act(async () => {
      transport.emit({
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: {
          thread_id: thr.id,
          workspace_id: workspace.id,
          status: { state: "running", turn_id: "trn_2" },
        },
      });
    });
    transport.deferNextDiff(
      workspace.id,
      "working_tree",
      new Promise<void>((resolve) => {
        releaseSummaryDiff = resolve;
      }),
    );
    await act(async () => {
      transport.emit({
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: {
          thread_id: thr.id,
          workspace_id: workspace.id,
          status: { state: "ready" },
        },
      });
    });
    // Ensure the lock-free `annotation.list(skip)` has already returned the pre-commit 1-note list
    // before `annotation.create` resolves.
    await waitFor(() =>
      expect(
        transport.annotationListParams.filter((p) => p.reconcile === "skip").length,
      ).toBeGreaterThan(skipListsBefore),
    );

    // Finish create BEFORE summary diff resolves, then release the stale skipped read.
    await act(async () => {
      releaseCreate();
      await Promise.resolve();
    });
    await waitFor(() => expect(transport.annotationCreateParams.length).toBe(1));
    await act(async () => {
      releaseSummaryDiff();
      await Promise.resolve();
    });

    // Defer the reopen `annotation.list(live)` so reopening Diff immediately reveals the in-memory
    // annotation state right after the stale skipped read settled (no fresh server read masking it).
    let releaseReopenAnnList!: () => void;
    transport.deferNextAnnotationList(
      workspace.id,
      new Promise<void>((resolve) => {
        releaseReopenAnnList = resolve;
      }),
    );
    fireEvent.click(diffToggle);
    expect(await screen.findByText("Send 2 notes to ▾")).toBeInTheDocument();
    expect(screen.getByText("Committed during skip read")).toBeInTheDocument();
    await act(async () => {
      releaseReopenAnnList();
    });

    // 3. Push-driven mutations: refreshing health, adding a provider account, and adding a project
    //    never issue legacy list RPCs and keep live `quota.updated` and `needs_decision` intact.
    await act(async () => {
      transport.emit({
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: {
          thread_id: thr.id,
          workspace_id: workspace.id,
          status: { state: "running", turn_id: "trn_3" },
        },
      });
    });

    const listCalls = () =>
      transport.calls.filter(
        (m) =>
          m === METHOD_PROJECT_LIST ||
          m === METHOD_WORKSPACE_LIST ||
          m === METHOD_THREAD_LIST ||
          m === METHOD_PROVIDER_LIST_INSTANCES,
      );
    expect(listCalls()).toEqual([]);

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const refreshProvidersBtn = await screen.findByRole("button", { name: /^Refresh$/ });
    fireEvent.click(refreshProvidersBtn);
    await waitFor(() =>
      expect(
        transport.probeHealthParams.some((p) => p.freshness === "force_refresh"),
      ).toBe(true),
    );
    expect(listCalls()).toEqual([]);

    fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
    fireEvent.change(screen.getByLabelText("Display name"), { target: { value: "Extra Account" } });
    fireEvent.click(screen.getByRole("button", { name: "Add provider" }));
    await waitFor(() =>
      expect(screen.getByRole("region", { name: "Provider Extra Account" })).toBeInTheDocument(),
    );
    const snapshot = {
          model_groups: [],
          plan_type: "pro",
          ordinary_usage_allowed: true,
          buckets: [
            {
              limit_id: "codex",
              limit_name: "Codex",
              primary: { used_percent: 88, window_duration_mins: 300, resets_at_ms: null },
            },
          ],
        };
    await act(async () => {
      transport.pushQuotaUpdated(instance.id, snapshot,
        now + 50_000,
      );
    });
    expect(
      within(screen.getByRole("region", { name: `Provider ${instance.settings.label}` })).getByText(/88%/),
    ).toBeInTheDocument();
    await act(async () => {
      transport.emit({
        method: NOTIF_QUOTA_UPDATED,
        params: { instance_id: instance.id, state: { state: "rate_limited" }, snapshot, snapshot_at_ms: now + 50_000 },
      });
    });
    const provider = within(screen.getByRole("region", { name: `Provider ${instance.settings.label}` }));
    expect(provider.getByText("Rate limited")).toBeInTheDocument();
    expect(provider.getByText(/88%/)).toBeInTheDocument();
    expect(listCalls()).toEqual([]);

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Settings" })).not.toBeInTheDocument(),
    );

    fireEvent.click(screen.getByRole("button", { name: "New project" }));
    fireEvent.change(screen.getByPlaceholderText("/absolute/path/to/project"), {
      target: { value: "/home/demo/Code/Rust/picked-repo" },
    });
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "Add project" }),
    );
    await act(async () => {
      transport.pushThreadStatus(thr.id, {
        state: "needs_decision",
        turn_id: "trn_3",
        approval_id: "apr_live_1",
      });
    });
    await waitFor(() =>
      expect(screen.getByText(/Added project picked-repo/i)).toBeInTheDocument(),
    );
    expect(listCalls()).toEqual([]);

    fireEvent.click(
      within(screen.getByLabelText("Spatial Sidebar")).getByText("main").closest("button")!,
    );
    expect(
      await screen.findByPlaceholderText("Resolve the pending decision above to continue..."),
    ).toBeDisabled();
  });

  it("boots with zero list RPCs, applies live external catalog.changed pushes, resyncs on lag snapshot, guards concurrent removal selection, and keeps Agy prompt/quota disjoint", async () => {
    const now = Date.now();
    const sharedTs = now + 50_000;
    const makeQuota = (usedPercent: number, ordinaryUsageAllowed: boolean): QuotaSnapshot => ({
      model_groups: [],
      plan_type: "pro",
      ordinary_usage_allowed: ordinaryUsageAllowed,
      buckets: [
        {
          limit_id: "codex",
          limit_name: "Codex",
          primary: { used_percent: usedPercent, window_duration_mins: 300, resets_at_ms: null },
        },
      ],
    });
    const project: Project = {
      root_workspace_id: "ws_sync",
      id: "prj_sync",
      environment_id: "local",
      name: "sync-repo",
      root_path: "/home/demo/Code/Rust/sync",
      default_base_ref: "main",
      created_at_ms: now,
      updated_at_ms: now,
    };
    const workspace: Workspace = {
      id: "ws_sync",
      project_id: project.id,
      parent_workspace_id: null,
      name: "main",
      vcs_kind: "project_folder",
      path: project.root_path,
      branch_or_change: "main",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const instance: ProviderInstance = {
      id: "prv_sync_codex",
      driver_kind: "codex",
      settings: { label: "Codex Sync", worker_access: "enabled" },
      revision: 1, isolation: { mode: "host_default" },
      created_at_ms: now,
      updated_at_ms: now,
    };
    const agyInstance: ProviderInstance = {
      id: "prv_sync_agy",
      driver_kind: "agy",
      settings: { label: "Agy Sync", worker_access: "enabled" },
      revision: 1, isolation: { mode: "host_default" },
      created_at_ms: now,
      updated_at_ms: now,
    };
    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance, agyInstance],
      threads: [],
    });
    transport.setInstanceQuota(instance.id, makeQuota(25, true), sharedTs);
    transport.setInstanceQuota(agyInstance.id, makeQuota(10, true), sharedTs);

    const listRpcCalls = () =>
      transport.calls.filter(
        (m) =>
          m === METHOD_PROJECT_LIST ||
          m === METHOD_WORKSPACE_LIST ||
          m === METHOD_THREAD_LIST ||
          m === METHOD_PROVIDER_LIST_INSTANCES,
      );

    const { result } = renderHook(() => useWorkbench(), {
      wrapper: ({ children }) => (
        <WorkbenchProvider transport={transport}>{children}</WorkbenchProvider>
      ),
    });
    await waitFor(() => expect(result.current.booted).toBe(true));

    // 1. Boot succeeds with 0 list RPCs (`project.list`, `workspace.list`, `thread.list`, `provider.list_instances`).
    expect(listRpcCalls()).toEqual([]);
    expect(result.current.projects.map((p) => p.id)).toEqual(["prj_sync"]);
    expect(result.current.workspaces.map((w) => w.id)).toEqual(["ws_sync"]);
    expect(result.current.providerInstances.map((p) => p.id)).toEqual([
      "prv_sync_codex",
      "prv_sync_agy",
    ]);
    expect(result.current.activeWorkspaceId).toBe("ws_sync");

    // 2. External CLI / sibling-client `catalog.changed` pushes update UI live with 0 client polls:
    //    - Remote project + workspace add
    //    - Remote thread add + `needs_decision`
    //    - Remote workspace removal cleans up open RemoveWorkspaceModal & falls back active selection
    const cliProject: Project = {
      root_workspace_id: "ws_cli_root",
      id: "prj_cli",
      environment_id: "local",
      name: "cli-added",
      root_path: "/home/demo/Code/Rust/cli-added",
      default_base_ref: "main",
      created_at_ms: now + 1,
      updated_at_ms: now + 1,
    };
    const cliWorkspace: Workspace = {
      id: "ws_cli",
      project_id: cliProject.id,
      parent_workspace_id: null,
      name: "feat/cli",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_cli/feat-cli",
      branch_or_change: "feat/cli",
      base_ref: "main",
      preview_port: null,
      memory_limit_mb: null,
      sort_order: 0,
      created_at_ms: now + 1,
      updated_at_ms: now + 1,
    };
    const cliThread: Thread = {
      id: "thr_cli",
      workspace_id: cliWorkspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "CLI Thread",
      status: { state: "needs_decision", turn_id: "trn_cli_1", approval_id: "apr_cli_1" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now + 2,
      updated_at_ms: now + 2,
    };

    act(() => {
      transport.pushCatalogChanged({ kind: "project_upserted", project: cliProject });
      transport.pushCatalogChanged({ kind: "workspace_upserted", workspace: cliWorkspace });
      transport.pushCatalogChanged({ kind: "thread_upserted", thread: cliThread });
    });
    expect(result.current.projects.some((p) => p.id === "prj_cli")).toBe(true);
    expect(result.current.workspaces.some((w) => w.id === "ws_cli")).toBe(true);
    expect(result.current.threads.find((t) => t.id === "thr_cli")?.status.state).toBe(
      "needs_decision",
    );

    // Select `ws_cli` and open a remove modal targeting `ws_cli`, then remove `ws_cli` remotely.
    act(() => {
      result.current.selectWorkspace("ws_cli");
      result.current.setActiveModal({ kind: "remove_workspace", workspaceId: "ws_cli" });
    });
    expect(result.current.activeWorkspaceId).toBe("ws_cli");
    expect(result.current.activeModal).toEqual({ kind: "remove_workspace", workspaceId: "ws_cli" });

    act(() => {
      transport.pushCatalogChanged({
        kind: "workspaces_removed",
        removed_workspace_ids: ["ws_cli"],
        detached_child_ids: [],
      });
    });
    expect(result.current.workspaces.some((w) => w.id === "ws_cli")).toBe(false);
    expect(result.current.threads.some((t) => t.id === "thr_cli")).toBe(false);
    expect(result.current.activeModal).toBeNull();
    expect(result.current.activeWorkspaceId).toBe("ws_sync");

    // 3. Lag resync (`NOTIF_CATALOG_SNAPSHOT` mid-session) cleanly replaces stale catalog state
    //    and cleans up invalidated modals/selection.
    const resyncWs: Workspace = {
      ...workspace,
      id: "ws_resynced",
      name: "resynced",
      branch_or_change: "resynced",
    };
    act(() => {
      result.current.setActiveModal({ kind: "remove_project", projectId: "prj_cli" });
    });
    act(() => {
      transport.pushCatalogSnapshot({
        projects: [project],
        workspaces: [resyncWs],
        threads: [],
        provider_instances: [instance, agyInstance],
      });
    });
    expect(result.current.projects.map((p) => p.id)).toEqual(["prj_sync"]);
    expect(result.current.workspaces.map((w) => w.id)).toEqual(["ws_resynced"]);
    expect(result.current.activeWorkspaceId).toBe("ws_resynced");
    expect(result.current.activeModal).toBeNull();

    // 4. Deleted workspace is NEVER selected when a concurrent `addProject` resolves after removal.
    let releaseProjectAdd!: () => void;
    transport.deferNextProjectAdd(
      new Promise<void>((resolve) => {
        releaseProjectAdd = resolve;
      }),
    );
    let addProjPromise!: Promise<void>;
    act(() => {
      addProjPromise = result.current.addProject(
        "local",
        "/home/demo/Code/Rust/ephemeral",
        "Ephemeral",
      );
    });
    await waitFor(() =>
      expect(result.current.workspaces.some((w) => w.name === "Ephemeral")).toBe(true),
    );
    const ephemeralWs = result.current.workspaces.find((w) => w.name === "Ephemeral")!;

    // Remote client removes the ephemeral workspace before `addProject` resolves.
    act(() => {
      transport.pushCatalogChanged({
        kind: "project_removed",
        project_id: ephemeralWs.project_id,
        removed_workspace_ids: [ephemeralWs.id],
      });
    });
    await act(async () => {
      releaseProjectAdd();
      await addProjPromise;
    });
    expect(result.current.activeWorkspaceId).not.toBe(ephemeralWs.id);
    expect(
      result.current.workspaces.some((w) => w.id === result.current.activeWorkspaceId),
    ).toBe(true);

    // 5. Agy `system_prompt_append` and `quota.updated` (including equal-ms ties) never clobber each other.
    await act(async () => {
      await result.current.updateProviderAccount(agyInstance.id, 1, { ...agyInstance.settings, system_prompt: "Use short sentences." });
    });
    act(() => {
      transport.pushQuotaUpdated(agyInstance.id, makeQuota(88, false), sharedTs, { state: "rate_limited" });
    });
    expect(result.current.providerInstances.find((p) => p.id === agyInstance.id)).toMatchObject({
      settings: { system_prompt: "Use short sentences." },
    });
    expect(
      result.current.quotasById[agyInstance.id]?.snapshot
        ?.buckets[0]?.primary?.used_percent,
    ).toBe(88);

    // Subsequent equal-ms quota update via `provider.probe_health` preserves `system_prompt_append`.
    transport.setQuotaOnNextProbe(agyInstance.id, makeQuota(42, true), sharedTs);
    await act(async () => {
      await result.current.probeProviderHealth(agyInstance.id);
    });
    expect(result.current.providerInstances.find((p) => p.id === agyInstance.id)).toMatchObject({
      settings: { system_prompt: "Use short sentences." },
    });
    expect(
      result.current.quotasById[agyInstance.id]?.snapshot
        ?.buckets[0]?.primary?.used_percent,
    ).toBe(42);

    // Subsequent `provider.update_instance` preserves the latest quota snapshot.
    await act(async () => {
      await result.current.updateProviderAccount(agyInstance.id, 2, { ...agyInstance.settings, system_prompt: "Stay terse." });
    });
    expect(result.current.providerInstances.find((p) => p.id === agyInstance.id)).toMatchObject({
      settings: { system_prompt: "Stay terse." },
    });
    expect(
      result.current.quotasById[agyInstance.id]?.snapshot
        ?.buckets[0]?.primary?.used_percent,
    ).toBe(42);

    // Entire session executed with ZERO legacy list polling RPCs.
    expect(listRpcCalls()).toEqual([]);
  });

  it("prunes stale activeModal and deleted workspace/thread state on reconnect catalog.snapshot after disconnect", async () => {
    const { now, project, workspace: wsDeleted, instance } = makeBaseSeed();
    const wsKept: Workspace = {
      ...wsDeleted,
      id: "ws_kept",
      name: "feat/kept",
      branch_or_change: "feat/kept",
      vcs_kind: "git_worktree",
      path: "/tmp/harn-home/worktrees/prj_live/kept",
      sort_order: 1,
    };
    const thrDeleted: Thread = {
      id: "thr_deleted",
      workspace_id: wsDeleted.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Deleted Workspace Thread",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    const thrKept: Thread = {
      id: "thr_kept",
      workspace_id: wsKept.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Kept Workspace Thread",
      status: { state: "ready" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now + 1,
      updated_at_ms: now + 1,
    };

    const transport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [wsDeleted, wsKept],
      instances: [instance],
      threads: [thrDeleted, thrKept],
    });

    const { result } = renderHook(
      () => ({
        wb: useWorkbench(),
        deletedEvents: useThreadEvents(thrDeleted.id),
        live: useThreadLiveStream(thrDeleted.id),
      }),
      {
        wrapper: ({ children }) => (
          <WorkbenchProvider transport={transport}>{children}</WorkbenchProvider>
        ),
      },
    );

    await waitFor(() => expect(result.current.wb.booted).toBe(true));

    // Populate per-workspace/per-thread state targeting `wsDeleted` / `thrDeleted`.
    act(() => {
      result.current.wb.selectThread(wsDeleted.id, thrDeleted.id);
      result.current.wb.setComposerDraft("unsent draft on deleted thread");
      transport.pushThreadEvent({
        seq: 1,
        thread_id: thrDeleted.id,
        turn_id: "trn_1",
        kind: "user_message",
        payload: { text: "hello before disconnect" },
        created_at_ms: now + 2,
      });
    });
    expect(result.current.deletedEvents).toHaveLength(1);
    expect(result.current.wb.composerDraft).toBe("unsent draft on deleted thread");

    const history = result.current.deletedEvents;
    const stream = { thread_id: thrDeleted.id, workspace_id: wsDeleted.id, turn_id: "trn_1" };
    act(() => {
      transport.pushThreadStatus(thrDeleted.id, { state: "running", turn_id: stream.turn_id });
      transport.emit({
        method: NOTIF_THREAD_STREAM_DELTA,
        params: { ...stream, created_at_ms: now, delta: { kind: "assistant_message", item_id: "a", delta: "live" } },
      });
    });
    await waitFor(() => expect(result.current.live?.items[0]).toMatchObject({ text: "live" }));
    expect(result.current.deletedEvents).toBe(history);
    act(() => transport.pushThreadStatus(thrDeleted.id, { state: "idle" }));
    expect(result.current.live).toBeNull();

    // Jump to `wsKept` so `prevJumpOrigin` points to `wsDeleted`, then populate diff review state
    // and open a modal targeting `wsDeleted`.
    act(() => {
      result.current.wb.jumpNextFocus("ready");
    });
    expect(result.current.wb.prevJumpOrigin?.workspaceId).toBe(wsDeleted.id);

    act(() => {
      result.current.wb.openDiffReview({
        lineTarget: {
          workspaceId: wsDeleted.id,
          scope: "working_tree",
          filePath: "src/lib.rs",
          side: "new",
          startLine: 1,
          endLine: 1,
        },
        origin: {
          workspaceId: wsDeleted.id,
          threadId: thrDeleted.id,
          scrollTop: 42,
        },
      });
      result.current.wb.setActiveModal({ kind: "remove_workspace", workspaceId: wsDeleted.id });
    });
    expect(result.current.wb.diffReview?.workspaceId).toBe(wsDeleted.id);
    expect(result.current.wb.diffReviewOrigin?.workspaceId).toBe(wsDeleted.id);
    expect(result.current.wb.activeModal).toEqual({
      kind: "remove_workspace",
      workspaceId: wsDeleted.id,
    });

    act(() => {
      transport.pushThreadStatus(thrDeleted.id, { state: "running", turn_id: "trn_2" });
      transport.emit({
        method: NOTIF_THREAD_STREAM_SNAPSHOT,
        params: {
          ...stream, turn_id: "trn_2", updated_at_ms: now,
          items: [{ kind: "assistant_message", item_id: "b", started_at_ms: now, text: "restored" }],
        },
      });
    });
    expect(result.current.live?.items[0]).toMatchObject({ text: "restored" });

    // Disconnect, delete `wsDeleted` on the server while offline, then reconnect via `retryConnection()`.
    act(() => {
      transport.simulateDisconnect("socket closed");
    });
    expect(result.current.wb.connectionState).toBe("error");

    expect(result.current.live).toBeNull();
    transport.removeWorkspaceSilently(wsDeleted.id);

    act(() => {
      result.current.wb.retryConnection();
    });
    await waitFor(() => {
      expect(result.current.wb.booted).toBe(true);
      expect(result.current.wb.connectionState).toBe("connected");
    });

    // Reconnect `catalog.snapshot` must have pruned all deleted workspace/thread state & stale modal.
    expect(result.current.wb.workspaces.map((w) => w.id)).toEqual([wsKept.id]);
    expect(result.current.wb.threads.map((t) => t.id)).toEqual([thrKept.id]);
    expect(result.current.wb.activeWorkspaceId).toBe(wsKept.id);
    expect(result.current.wb.activeThreadId).toBe(thrKept.id);
    expect(result.current.wb.activeModal).toBeNull();
    expect(result.current.wb.prevJumpOrigin).toBeNull();
    expect(result.current.wb.diffReview).toBeNull();
    expect(result.current.wb.diffReviewOrigin).toBeNull();
    expect(result.current.deletedEvents).toEqual([]);

    // Re-upserting the same IDs confirms the pruned draft was cleared rather than lingering.
    act(() => {
      transport.pushCatalogChanged({ kind: "workspace_upserted", workspace: wsDeleted });
      transport.pushCatalogChanged({ kind: "thread_upserted", thread: thrDeleted });
      result.current.wb.selectThread(wsDeleted.id, thrDeleted.id);
    });
    expect(result.current.wb.composerDraft).toBe("");
  });

  it("batches the initial boot projection burst into a single atomic emit once booted flips to true", async () => {
    const { now, project, workspace, instance: inst1 } = makeBaseSeed();
    const inst2: ProviderInstance = {
      id: "prv_live_2",
      driver_kind: "agy",
      settings: { label: "Agy Live", worker_access: "enabled" },
      revision: 1, isolation: { mode: "host_default" },
      created_at_ms: now,
      updated_at_ms: now,
    };
    const makeThread = (id: string, title: string): Thread => ({
      id,
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: inst1.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title,
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now,
      updated_at_ms: now,
    });
    const thr1 = makeThread("thr_boot_1", "Boot Thread 1");
    const thr2 = makeThread("thr_boot_2", "Boot Thread 2");
    const thr3 = makeThread("thr_boot_3", "Boot Thread 3");
    const makeQuota = (usedPercent: number): QuotaSnapshot => ({
      model_groups: [],
      plan_type: "pro",
      ordinary_usage_allowed: true,
      buckets: [
        {
          limit_id: "main",
          limit_name: "Main",
          primary: { used_percent: usedPercent, window_duration_mins: 300, resets_at_ms: null },
        },
      ],
    });

    const bootProjectionNotifications: RpcNotificationEvent[] = [
      {
        method: NOTIF_THREAD_MODEL_CHANGED,
        params: {
          thread_id: thr1.id,
          workspace_id: workspace.id,
          model: { id: "gpt-5.4-mini", display_name: "GPT-5.4 Mini", is_default: false, reasoning_efforts: { state: "unsupported" } },
        },
      },
      {
        method: NOTIF_THREAD_QUEUE_CHANGED,
        params: {
          thread_id: thr2.id,
          workspace_id: workspace.id,
          queue: {
            revision: 1,
            paused: false,
            items: [{ text: "follow-up" }],
          },
        },
      },
      {
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: {
          thread_id: thr1.id,
          workspace_id: workspace.id,
          status: { state: "running", turn_id: "trn_1" },
        },
      },
      {
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: {
          thread_id: thr2.id,
          workspace_id: workspace.id,
          status: { state: "ready" },
        },
      },
      {
        method: NOTIF_THREAD_STATUS_CHANGED,
        params: {
          thread_id: thr3.id,
          workspace_id: workspace.id,
          status: { state: "needs_decision", turn_id: "trn_3", approval_id: "apr_3" },
        },
      },
      {
        method: NOTIF_FOCUS_COUNTS_CHANGED,
        params: { needs_decision: 1, ready: 1, error: 0 },
      },
      {
        method: NOTIF_QUOTA_UPDATED,
        params: {
          instance_id: inst1.id,
          state: { state: "available" },
          snapshot: makeQuota(35),
          snapshot_at_ms: now + 100,
        },
      },
      {
        method: NOTIF_QUOTA_UPDATED,
        params: {
          instance_id: inst2.id,
          state: { state: "available" },
          snapshot: makeQuota(72),
          snapshot_at_ms: now + 101,
        },
      },
    ];

    // 1. Direct controller emission check: 9 projection frames produce 0 intermediate emits
    //    before the single atomic `booted: true` snapshot.
    const controllerTransport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [inst1, inst2],
      threads: [thr1, thr2, thr3],
      bootProjectionNotifications,
    });
    const controller = new WorkbenchController(controllerTransport);
    const emitted: WorkbenchSnapshot[] = [];
    const unsubscribe = controller.subscribe(() => {
      emitted.push(controller.getSnapshot());
    });
    controller.connect(controllerTransport);
    await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
    unsubscribe();
    controller.disconnect();

    const bootEmitIdx = emitted.findIndex((snap) => snap.booted);
    expect(bootEmitIdx).toBe(1);
    const preBootSnap = emitted[0]!;
    const bootedSnap = emitted[bootEmitIdx]!;
    expect(preBootSnap.booted).toBe(false);
    expect(preBootSnap.connectionState).toBe("connecting");
    expect(preBootSnap.projects).toEqual([]);
    expect(preBootSnap.workspaces).toEqual([]);
    expect(preBootSnap.threads).toEqual([]);
    expect(preBootSnap.providerInstances).toEqual([]);
    expect(preBootSnap.activeWorkspaceId).toBeNull();

    expect(bootedSnap.booted).toBe(true);
    expect(bootedSnap.connectionState).toBe("connected");
    expect(bootedSnap.activeWorkspaceId).toBe(workspace.id);
    expect(bootedSnap.activeThreadId).toBe(thr3.id);
    expect(bootedSnap.threads.map((t) => [t.id, t.status.state])).toEqual([
      [thr1.id, "running"],
      [thr2.id, "ready"],
      [thr3.id, "needs_decision"],
    ]);
    expect(bootedSnap.sessionModels[thr1.id]?.id).toBe("gpt-5.4-mini");
    expect(bootedSnap.focusCounts).toEqual({ needs_decision: 1, ready: 1, error: 0 });
    expect(
      bootedSnap.providerInstances.map(
        (p) => bootedSnap.quotasById[p.id]?.snapshot?.buckets[0]?.primary?.used_percent ?? null,
      ),
    ).toEqual([35, 72]);

    // 2. React consumer check: WorkbenchProvider never flashes populated lists with
    //    `booted: false` or `activeWorkspaceId: null` across the burst.
    const reactTransport = new FakeGate1LiveTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [inst1, inst2],
      threads: [thr1, thr2, thr3],
      bootProjectionNotifications,
    });
    const observedRenders: Array<{
      booted: boolean;
      workspacesLen: number;
      threadsLen: number;
      providersLen: number;
      activeWorkspaceId: string | null;
    }> = [];
    function BootObserver() {
      const wb = useWorkbench();
      observedRenders.push({
        booted: wb.booted,
        workspacesLen: wb.workspaces.length,
        threadsLen: wb.threads.length,
        providersLen: wb.providerInstances.length,
        activeWorkspaceId: wb.activeWorkspaceId,
      });
      return null;
    }

    render(
      <WorkbenchProvider transport={reactTransport}>
        <BootObserver />
      </WorkbenchProvider>,
    );
    await waitFor(() => expect(observedRenders.some((r) => r.booted)).toBe(true));

    const preBootRenders = observedRenders.filter((r) => !r.booted);
    for (const r of preBootRenders) {
      expect(r.workspacesLen).toBe(0);
      expect(r.threadsLen).toBe(0);
      expect(r.providersLen).toBe(0);
      expect(r.activeWorkspaceId).toBeNull();
    }
    const firstBootedRender = observedRenders.find((r) => r.booted)!;
    expect(firstBootedRender).toEqual({
      booted: true,
      workspacesLen: 1,
      threadsLen: 3,
      providersLen: 2,
      activeWorkspaceId: workspace.id,
    });
  });
});

function deleteFixture() {
  const { project, workspace, instance, now } = makeBaseSeed();
  const first: Thread = {
    id: "thr_1", workspace_id: workspace.id, role: { kind: "user" }, hold_auto_wake: false,
    parent_thread_id: null, provider_instance_id: instance.id, title: "First conversation",
    status: { state: "idle" }, total_input_tokens: 0, total_output_tokens: 0,
    created_at_ms: now, updated_at_ms: now,
  };
  const second = { ...first, id: "thr_2", title: "Second conversation", created_at_ms: now + 1 };
  const seed = { projects: [project], workspaces: [workspace], instances: [instance], threads: [first, second] };
  const snapshot = { ...seed, provider_instances: [instance] };
  return { project, workspace, instance, first, second, seed, snapshot };
}

function removedThread(t: Thread): CatalogChangedNotification {
  return { kind: "thread_removed", thread_id: t.id, workspace_id: t.workspace_id, detached_child_ids: [] };
}

function deleteGate() {
  let release!: () => void;
  const wait = new Promise<void>((resolve) => { release = resolve; });
  return { wait, release };
}

// Pause after the fake daemon has constructed the response, before the controller sees it.
function pauseReply(transport: FakeGate1LiveTransport, target: RpcMethodName) {
  const entered = deleteGate();
  const gate = deleteGate();
  const call = transport.call.bind(transport);
  transport.call = async (method, params) => {
    const res = await call(method, params);
    if (method === target) {
      entered.release();
      await gate.wait;
    }
    return res;
  };
  return { entered: entered.wait, release: gate.release };
}

async function bootDeleteController(transport: FakeGate1LiveTransport) {
  const controller = new WorkbenchController(transport);
  controller.connect(transport);
  await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
  return controller;
}

describe("thread deletion", () => {
  it.each(["missed", "removed", "included", "upserted", "workspace gone"])(
    "checks the installed catalog before transferring a pending creation (%s)", async (scenario) => {
      const { seed, first, snapshot, workspace, instance } = deleteFixture();
      const transport = new FakeGate1LiveTransport({ ...seed, threads: [] });
      const controller = await bootDeleteController(transport);
      try {
        const pending = deleteGate();
        const spy = vi.spyOn(transport, "call").mockImplementationOnce(async () => {
          await pending.wait;
          return { thread: first };
        });
        controller.setComposerDraft("initial");
        controller.addComposerChip({ kind: "dom", label: "first", payload: "a" });
        const send = controller.startThreadAndSend({ workspaceId: workspace.id, providerInstanceId: instance.id });
        controller.setComposerDraft("follow-up");
        controller.addComposerChip({ kind: "dom", label: "second", payload: "b" });
        if (scenario === "removed") {
          transport.pushCatalogChanged({ kind: "thread_upserted", thread: first });
          transport.pushCatalogChanged(removedThread(first));
        }
        transport.pushCatalogSnapshot({
          ...snapshot, threads: scenario === "included" ? [first] : [],
          workspaces: scenario === "workspace gone" ? [] : [workspace],
        });
        if (scenario === "upserted") transport.pushCatalogChanged({ kind: "thread_upserted", thread: first });
        pending.release();
        const live = scenario === "included" || scenario === "upserted";
        expect(await send).toBe(live);
        expect(spy.mock.calls.filter(([m]) => m === METHOD_THREAD_SEND_MESSAGE)).toHaveLength(live ? 1 : 0);
        const stream = controller.threadStream;
        const state = stream.getState();
        expect(state.pendingNewSendByWs).toEqual({});
        expect(state.pendingSendsByThreadId).toEqual({});
        expect(stream.hasInFlightSendForThread(first.id)).toBe(false);
        expect(stream["inFlightSendKeys"].size).toBe(0);
        if (!live) {
          expect(state.loadedThreadIds.has(first.id)).toBe(false);
          expect(state.draftsByKey["thread:thr_1"]).toBeUndefined();
          if (scenario === "workspace gone") expect(state.draftsByKey).toEqual({});
          else {
            expect(state.draftsByKey["new:ws_1"]?.text).toBe("initial\n\nfollow-up");
            expect(state.draftsByKey["new:ws_1"]?.chips.map((chip) => chip.label)).toEqual(["first", "second"]);
          }
        }
      } finally {
        controller.disconnect();
      }
    },
  );

  it("installs a resync atomically, preserves early live events and rejects late traffic and history", async () => {
    const { seed, snapshot, first, second } = deleteFixture();
    const transport = new FakeGate1LiveTransport(seed);
    const controller = await bootDeleteController(transport);
    const stream = controller.threadStream;
    const route = { thread_id: second.id, workspace_id: second.workspace_id, turn_id: "turn" };
    const ev: ThreadEvent = {
      ...route, seq: 10, created_at_ms: 5, kind: "user_message", payload: { text: "late" },
    };
    try {
      const history = pauseReply(transport, METHOD_THREAD_EVENTS);
      transport.pushThreadEvent(ev);
      controller.selectThread(second.workspace_id, second.id);
      await history.entered;
      const changed = vi.fn();
      controller.subscribe(changed);
      transport.emit({ method: NOTIF_CATALOG_SNAPSHOT, params: snapshot });
      transport.pushCatalogChanged(removedThread(second));
      expect(stream.getThreadEventsSnapshot(second.id)).toHaveLength(1);
      expect(changed).not.toHaveBeenCalled();
      transport.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
      expect(changed).toHaveBeenCalledTimes(1);
      history.release();
      transport.emit({ method: NOTIF_EVENT_APPENDED, params: { ...ev, ...route } });
      transport.emit({ method: NOTIF_THREAD_STREAM_SNAPSHOT, params: {
        ...route, updated_at_ms: 11, items: [{ kind: "assistant_message", item_id: "a", text: "late", started_at_ms: 1 }],
      } });
      transport.emit({ method: NOTIF_THREAD_STREAM_DELTA, params: {
        ...route, created_at_ms: 12, delta: { kind: "assistant_message", item_id: "a", delta: "late" },
      } });
      await new Promise(requestAnimationFrame);
      expect(stream.getThreadLiveStreamSnapshot(second.id)).toBeNull();
      expect(stream.getThreadEventsSnapshot(second.id)).toEqual([]);
      expect(stream.getState().loadedThreadIds.has(second.id)).toBe(false);
      expect(controller.getSnapshot().activeThreadId).toBe(first.id);
      for (const thread_id of ["early", "ghost"]) {
        transport.emit({ method: NOTIF_EVENT_APPENDED, params: { ...ev, ...route, thread_id } });
        expect(stream.getThreadEventsSnapshot(thread_id)).toHaveLength(1);
      }
      transport.emit({ method: NOTIF_CATALOG_SNAPSHOT, params: {
        ...snapshot, threads: [first, { ...first, id: "early" }],
      } });
      expect(stream.getThreadEventsSnapshot("ghost")).toHaveLength(1);
      transport.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
      expect(stream.getThreadEventsSnapshot("ghost")).toEqual([]);
      expect(stream.getThreadEventsSnapshot("early")).toHaveLength(1);
      transport.emit({ method: NOTIF_CATALOG_SNAPSHOT, params: { ...snapshot, threads: [] } });
      transport.simulateDisconnect();
      transport.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
      expect(controller.getSnapshot().activeThreadId).toBe(first.id);
    } finally {
      controller.disconnect();
    }
  });

  it.each([false, true])("drops late failed-send verification (events=%s)", async (withEvents) => {
    const { seed, first } = deleteFixture();
    const transport = new FakeGate1LiveTransport(seed);
    const controller = await bootDeleteController(transport);
    try {
      const verify = deleteGate();
      transport.setFailNextSend(true);
      const original = transport.call.bind(transport);
      const started = deleteGate();
      transport.call = async <M extends RpcMethodName,>(method: M, params: RpcMethodMap[M]["params"]) => {
        if (method === METHOD_THREAD_EVENTS) {
          started.release();
          await verify.wait;
          return { events: withEvents ? [{
            thread_id: first.id, seq: 100, turn_id: "late", kind: "user_message", payload: { text: "other" }, created_at_ms: 1,
          }] : [] } as RpcMethodMap[M]["result"];
        }
        return original(method, params);
      };
      const sending = controller.sendMessage(first.id, "unsent");
      await started.wait;
      transport.pushCatalogChanged(removedThread(first));
      verify.release();
      expect(await sending).toBe(false);
      expect(controller.threadStream.getThreadEventsSnapshot(first.id)).toEqual([]);
      expect(controller.threadStream.getState().draftsByKey["thread:thr_1"]).toBeUndefined();
      expect(controller.threadStream.hasInFlightSendForThread(first.id)).toBe(false);
    } finally {
      controller.disconnect();
    }
  });

  it.each(["idle", "diff", "list", "send"])("clears annotation backlinks without restoring deleted targets (%s)", async (scenario) => {
    const { first, second, seed } = deleteFixture();
    const ann: DiffAnnotation = {
      id: "annotation", workspace_id: first.workspace_id, file_path: "src/lib.rs",
      revision: 1, side: "new", scope: "working_tree", start_line: 1, end_line: 1, hunk_fingerprint: "h",
      body_md: "note", created_at_ms: 1, updated_at_ms: 1,
      ...(scenario === "send" ? { status: "open" } : { status: "sent", sent_thread_id: second.id, sent_turn_id: "turn" }),
    };
    const transport = new FakeGate1LiveTransport({ ...seed, annotations: [ann] });
    const controller = await bootDeleteController(transport);
    try {
      await waitFor(() => expect(controller.getSnapshot().activeAnnotations).toHaveLength(1));
      const old = controller.getSnapshot().activeAnnotations[0]!;
      const gate = scenario === "idle" ? null : pauseReply(transport,
        scenario === "send" ? METHOD_ANNOTATION_SEND_BATCH :
        scenario === "list" ? METHOD_ANNOTATION_LIST : METHOD_WORKSPACE_DIFF);
      const pending = scenario === "send" ?
        controller.sendAnnotationsBatch({ annotationIds: [ann.id], targetThreadId: second.id }) :
        gate ? controller.refreshDiff() : null;
      if (gate) await gate.entered;
      transport.pushCatalogChanged(removedThread(second));
      const cleared = { status: "sent", sent_thread_id: null, sent_turn_id: null };
      if (scenario !== "send") {
        expect(controller.getSnapshot().activeAnnotations[0]).toMatchObject(cleared);
        expect(old.sent_thread_id).toBe(second.id);
      }
      gate?.release();
      await pending;
      expect(controller.getSnapshot().activeAnnotations[0]).toMatchObject(cleared);
      expect(controller.getSnapshot().diffReviewOrigin).toBeNull();
      expect(controller.getSnapshot().activeThreadId).toBe(first.id);
    } finally {
      controller.disconnect();
    }
  });
});

describe("thread deletion controls", () => {
  it("emits both edges of queued sends and all removal locks, stopping conflicts at thread_removed", async () => {
    const { seed, first, workspace, project } = deleteFixture();
    const transport = new FakeGate1LiveTransport(seed);
    const controller = await bootDeleteController(transport);
    try {
      const states: (string | null)[] = [];
      controller.subscribe(() => states.push(controller.getThreadDeleteState(first.id).blocker));
      const call = transport.call.bind(transport);
      const gate = deleteGate();
      transport.call = async <M extends RpcMethodName,>(method: M, params: RpcMethodMap[M]["params"]) => {
        if (method === METHOD_THREAD_QUEUE) {
          await gate.wait;
          return { items: [], revision: 1, paused: false } as RpcMethodMap[M]["result"];
        }
        return call(method, params);
      };
      const sending = controller.sendMessage(first.id, "later", undefined, "turn");
      expect(states.at(-1)).toMatch(/sending/);
      await expect(controller.deleteThread(first.id)).rejects.toThrow(/sending/);
      gate.release();
      await sending;
      expect(states.at(-1)).toBeNull();

      const removeWorkspace = () => controller.removeWorkspace(workspace.id, "safe", { kind: "keep_children" });
      const removeProject = () => controller.removeProject(project.id, "safe", [workspace.id]);
      for (const action of [removeWorkspace, removeProject, () => controller.deleteThread(first.id)]) {
        const gate = deleteGate();
        vi.spyOn(transport, "call").mockImplementationOnce(async () => {
          await gate.wait;
          throw new Error("rejected");
        });
        states.length = 0;
        const removing = action();
        expect(states).toEqual(["Removal is already in progress."]);
        await expect(controller.deleteThread(first.id)).rejects.toThrow(/in progress/);
        await expect(removeWorkspace()).rejects.toThrow(/in progress/);
        await expect(removeProject()).rejects.toThrow(/in progress/);
        gate.release();
        await expect(removing).rejects.toThrow("rejected");
        expect(states).toEqual(["Removal is already in progress.", null]);
      }

      const slow = pauseReply(transport, METHOD_THREAD_DELETE);
      const request = controller.deleteThread(first.id);
      await slow.entered;
      expect(controller.getSnapshot().activeThreadId).toBe(seed.threads[1]?.id);
      await removeProject();
      slow.release();
      await request;
    } finally {
      controller.disconnect();
    }
  });

  it("keeps deletion blocked after an echoed send until the actual RPC completes", async () => {
    const { seed, first } = deleteFixture();
    const transport = new FakeGate1LiveTransport(seed);
    const controller = await bootDeleteController(transport);
    try {
      const slow = pauseReply(transport, METHOD_THREAD_SEND_MESSAGE);
      const states: (string | null)[] = [];
      controller.subscribe(() => states.push(controller.getThreadDeleteState(first.id).blocker));
      const sending = controller.sendMessage(first.id, "message");
      await slow.entered;
      expect(controller.getSnapshot().pendingSend).toBeNull();
      expect(states.at(-1)).toMatch(/sending/);
      slow.release();
      await sending;
      expect(states.at(-1)).toBeNull();
    } finally {
      controller.disconnect();
    }
  });

  it("keeps late queue and worker lookup results from recreating removed state", async () => {
    const { seed, first } = deleteFixture();
    const transport = new FakeGate1LiveTransport(seed);
    const controller = await bootDeleteController(transport);
    try {
      const gate = deleteGate();
      vi.spyOn(transport, "call")
        .mockImplementationOnce(async () => {
          await gate.wait;
          return { revision: 1, items: [], paused: false };
        })
        .mockImplementationOnce(async () => {
          await gate.wait;
          throw new HarnRpcError({ code: RPC_CODE_NOT_FOUND, message: "gone" });
        });
      const enqueue = controller.sendMessage(first.id, "later", undefined, "turn");
      const batch = controller.loadWorkerBatch(first.id, "batch");
      transport.pushCatalogChanged(removedThread(first));
      gate.release();
      expect(await enqueue).toBe(false);
      expect(await batch).toBeNull();
      expect(controller.getSnapshot().toastMessage).toBeNull();
      expect(controller.threadStream.getState().draftsByKey["thread:thr_1"]).toBeUndefined();
    } finally {
      controller.disconnect();
    }
  });

  it("preserves an orphan worker, falls back to the workspace title and never reuses deleted IDs", async () => {
    const { seed, first, second, workspace, instance } = deleteFixture();
    const worker: Thread = {
      ...second, role: { kind: "worker", dispatch_depth: 1 }, parent_thread_id: first.id,
      status: { state: "ready" },
    };
    const transport = new FakeGate1LiveTransport({ ...seed, threads: [first, worker] });
    const controller = await bootDeleteController(transport);
    try {
      await controller.deleteThread(first.id);
      const { activeThread, threads } = controller.getSnapshot();
      expect(activeThread).toEqual({ ...worker, parent_thread_id: null });
      expect(getWorkspaceDisplayTitle(workspace)).toBe(workspace.name);
      expect(getWorkspaceAggregateStatus(threads)).toBe("ready");
      await controller.deleteThread(second.id);
      expect(controller.getSnapshot()).toMatchObject({
        activeThread: null, composingNewThread: false, activeWorkspaceId: workspace.id,
      });
      expect(getWorkspaceAggregateStatus(controller.getSnapshot().threads)).toBe("idle");
      const create = () => controller.createThread({ workspaceId: workspace.id, providerInstanceId: instance.id });
      const a = await create();
      const b = await create();
      await controller.deleteThread(a.id);
      const c = await create();
      controller.retryConnection();
      await waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
      expect(new Set([first.id, second.id, a.id, b.id, c.id]).size).toBe(5);
      expect(controller.getSnapshot().threads.map((t) => t.id)).toEqual([b.id, c.id]);
    } finally {
      controller.disconnect();
    }
  });

  it("opens the inactive tab menu, follows blockers and restores Cancel focus without submitting", async () => {
    const { second, seed } = deleteFixture();
    const transport = new FakeGate1LiveTransport(seed);
    render(<App transport={transport} />);
    fireEvent.contextMenu(await screen.findByTitle(/Second conversation .*right-click/));
    fireEvent.click(screen.getByRole("menuitem", { name: "Delete thread..." }));
    const modal = screen.getByRole("dialog", { name: "Delete thread" });
    expect(modal).toHaveTextContent(second.title);
    const cancel = within(modal).getByRole("button", { name: "Cancel" });
    const submit = within(modal).getByRole("button", { name: "Delete thread" });
    expect(cancel).toHaveFocus();
    fireEvent.keyDown(cancel, { key: "Enter" });
    expect(transport.calls).not.toContain(METHOD_THREAD_DELETE);
    submit.focus();
    act(() => transport.pushThreadStatus(second.id, { state: "running", turn_id: "running" }));
    expect(submit).toBeDisabled();
    expect(cancel).toHaveFocus();
    act(() => transport.pushThreadStatus(second.id, { state: "idle" }));
    expect(submit).toBeEnabled();
    for (const revision of [1, 2]) {
      act(() => transport.emit({
        method: NOTIF_THREAD_QUEUE_CHANGED,
        params: { workspace_id: second.workspace_id, thread_id: second.id,
          queue: { revision, paused: true, items: revision === 1 ? [{ text: "queued" }] : [] } },
      }));
      expect(submit.hasAttribute("disabled")).toBe(revision === 1);
    }
    const batch = workerBatch(second.id, {
      state: "settled", settled_at_ms: 9, delivery: { state: "pending" },
      outcome: { kind: "cancelled", reason: "worker_cancel" },
    });
    const run = batch.runs[0]!;
    if (run.status.state !== "settled") throw new Error("Expected settled fixture");
    batch.runs.push(
      { ...run, run_id: "retry", status: { ...run.status, delivery: { state: "uncertain_delivery", parent_turn_id: "wake" } } },
      { ...run, run_id: "done", status: { ...run.status, delivery: { state: "submitted", parent_turn_id: "wake" } } },
    );
    act(() => transport.emit({ method: NOTIF_WORKER_BATCH_CHANGED, params: {
      batch, parent_thread_id: second.id, workspace_id: second.workspace_id,
    } }));
    expect(submit).toBeDisabled();
    const manual = { ...batch, batch_id: "manual", wake_mode: "manual" as const, runs: [run] };
    act(() => transport.emit({ method: NOTIF_WORKER_BATCH_CHANGED, params: {
      batch: manual, parent_thread_id: second.id, workspace_id: second.workspace_id,
    } }));
    expect(modal).toHaveTextContent("3 undelivered worker results");
    act(() => transport.pushCatalogChanged({
      kind: "thread_hold_auto_wake_updated", thread_id: second.id, workspace_id: second.workspace_id, hold_auto_wake: true, updated_at_ms: 10,
    }));
    expect(submit).toBeEnabled();
    const claimed = {
      ...run, status: { ...run.status, delivery: { state: "claimed" as const, parent_turn_id: "wake" } },
    };
    act(() => transport.emit({ method: NOTIF_WORKER_BATCH_CHANGED, params: {
      batch: { ...manual, runs: [claimed] }, parent_thread_id: second.id, workspace_id: second.workspace_id,
    } }));
    expect(submit).toBeDisabled();
    expect(modal).toHaveTextContent("2 undelivered worker results");
    act(() => transport.emit({ method: NOTIF_WORKER_BATCH_CHANGED, params: {
      batch: manual, parent_thread_id: second.id, workspace_id: second.workspace_id,
    } }));
    expect(submit).toBeEnabled();
    act(() => transport.simulateDisconnect());
    expect(submit).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Delete thread" })).toBeEnabled());
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(transport.calls).not.toContain(METHOD_THREAD_DELETE);
  });

  it("disables blocked palette commands and deletes the last idle tab via thread actions", async () => {
    const { first, seed } = deleteFixture();
    const transport = new FakeGate1LiveTransport({ ...seed, threads: [first] });
    render(<App transport={transport} />);
    await screen.findByRole("button", { name: "Thread actions" });
    act(() => transport.pushThreadStatus(first.id, { state: "running", turn_id: "turn" }));
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    const command = screen.getByRole("button", { name: /Delete "First conversation"/ });
    expect(command).toBeDisabled();
    fireEvent.click(command);
    expect(screen.getByRole("dialog", { name: "Search & Jump" })).toBeVisible();
    act(() => transport.pushThreadStatus(first.id, { state: "idle" }));
    fireEvent.click(command);
    expect(screen.getByRole("dialog", { name: "Delete thread" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getByRole("button", { name: "Thread actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Delete thread..." }));
    fireEvent.click(screen.getByRole("button", { name: "Delete thread" }));
    expect(await screen.findByRole("region", { name: "Workspace brief" })).toBeVisible();
    expect(transport.calls.filter((m) => m === METHOD_THREAD_DELETE)).toHaveLength(1);
  });

  it.each(["menu", "delete", "handoff"])("closes only the remotely removed target's %s", async (mode) => {
    const { first, second, seed } = deleteFixture();
    const third = { ...first, id: "third", title: "Third" };
    const transport = new FakeGate1LiveTransport({ ...seed, threads: [first, second, third] });
    render(<App transport={transport} />);
    fireEvent.contextMenu(await screen.findByTitle(/Second conversation .*right-click/));
    if (mode !== "menu") {
      fireEvent.click(screen.getByRole("menuitem", { name: mode === "delete" ? /Delete thread/ : /Hand Off/ }));
    }
    const role = mode === "menu" ? "menu" : "dialog";
    act(() => transport.pushCatalogChanged(removedThread(third)));
    expect(screen.getByRole(role)).toBeVisible();
    act(() => transport.pushCatalogChanged(removedThread(second)));
    expect(screen.queryByRole(role)).toBeNull();
  });

  it("does not close a replacement modal when an old delete returns NotFound", async () => {
    const { seed } = deleteFixture();
    const transport = new FakeGate1LiveTransport(seed);
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Thread actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Delete thread..." }));
    const gate = deleteGate();
    vi.spyOn(transport, "call").mockImplementationOnce(async () => {
      await gate.wait;
      throw new HarnRpcError({ code: RPC_CODE_NOT_FOUND, message: "gone" });
    });
    fireEvent.click(screen.getByRole("button", { name: "Delete thread" }));
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    await act(async () => gate.release());
    expect(screen.getByRole("dialog", { name: "Search & Jump" })).toBeVisible();
  });
});
