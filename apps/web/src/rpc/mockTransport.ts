import {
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
  NOTIF_THREAD_QUEUE_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  NOTIF_THREAD_STREAM_DELTA,
  PROTOCOL_VERSION,
  RPC_CODE_ANNOTATION_DETACHED,
  RPC_CODE_INTERNAL_ERROR,
  RPC_CODE_ANNOTATION_CONFLICT,
  RPC_CODE_ANCHOR_MISMATCH,
  type AnnotationBatchReceipt,
  type ExpectedAnchor,
  type PendingAnnotationBatch,
  RPC_CODE_BRANCH_IN_USE,
  RPC_CODE_DIRTY_WORKSPACE,
  RPC_CODE_WORKSPACES_CHANGED,
  RPC_CODE_INVALID_PARAMS,
  RPC_CODE_INVALID_STATE_TRANSITION,
  RPC_CODE_NOT_FOUND,
  RPC_CODE_SSH_BOOTSTRAP_FAILED,
  type ThreadRequestTarget,
  type ThreadReconcileRequestResult,
  type AnnotationId,
  type AnnotationStatus,
  type DiffAnnotation,
  type EnvironmentId,
  type EventPayload,
  type EventSeq,
  type FileDiff,
  type FocusCounts,
  type FsDirEntry,
  type FsListDirResult,
  type Project,
  type ProjectAddParams,
  type ProjectAddResult,
  type ProviderHealthStatus,
  type PromptContext,
  type ProviderInstance,
  type ProviderInstanceHealth,
  type ProviderInstanceId,
  type StreamDelta,
  type Thread,
  type ThreadEvent,
  type ThreadId,
  type ThreadQueue,
  type ThreadStatus,
  type TurnId,
  type WorkerBatchSummary,
  type WorkerRunWorkspace,
  type WorkerRunSummary,
  type WorkerWakeItem,
  type WorkerWriteAccess,
  type Workspace,
  type WorkspaceId,
  type WorkspaceCreatePreflightParams,
  type WorkspaceCreatePreflightResult,
} from "@/generated/protocol";
import { isDenial } from "@/lib/approval";
import {
  driverDisplayName,
  driverWorkerProtectionNotes,
  normalizeProviderLabel,
} from "@/lib/driver";
import { extractAnchorSnapshotFromDiff, formatDiffNoteLabel } from "@/lib/promptAttachments";
import { detachWorkers, threadDeletionRules, summarizeAutoWorkers, summarizeWorkers } from "@/lib/workerThreads";
import { collectDescendantWorkspaces, sameWorkspaceIds } from "@/lib/workspaceTree";
import {
  HarnRpcError,
  type EnvironmentInfo,
  type HandOffOutcome,
  type HandOffRequest,
  type RpcMethodMap,
  type RpcMethodName,
  type RpcNotificationEvent,
  type RpcTransport,
  type SshConfigCandidate,
  type WorkbenchExtensions,
} from "./types";
import { createInitialMockState } from "./mock/fixtures";
import {
  ACP_PERMISSION_MODES,
  buildMockWorkspaceDiff,
  CODEX_PERMISSION_MODES,
  type QueuedDecision,
} from "./mock/mockDiffs";

function isAbsolutePath(raw: string): boolean {
  const trimmed = raw.trim();
  return trimmed.startsWith("/") || /^[A-Za-z]:[\\/]/.test(trimmed);
}

function basenameOf(raw: string): string {
  const normalized = raw.replace(/[\\/]+$/, "");
  const idx = Math.max(normalized.lastIndexOf("/"), normalized.lastIndexOf("\\"));
  return idx >= 0 ? normalized.slice(idx + 1) : normalized;
}

const MOCK_HOME_DIR = "/home/demo";

const MOCK_VIRTUAL_DIRS: readonly { path: string; isGitRepo: boolean }[] = [
  { path: "/", isGitRepo: false },
  { path: "/home", isGitRepo: false },
  { path: "/home/demo", isGitRepo: false },
  { path: "/home/demo/.config", isGitRepo: false },
  { path: "/home/demo/.harn", isGitRepo: false },
  { path: "/home/demo/Code", isGitRepo: false },
  { path: "/home/demo/Code/Rust", isGitRepo: false },
  { path: "/home/demo/Code/Rust/harn", isGitRepo: true },
  { path: "/home/demo/Code/Rust/harn-tools", isGitRepo: true },
  { path: "/home/demo/Code/TypeScript", isGitRepo: false },
  { path: "/home/demo/Code/TypeScript/harn-docs", isGitRepo: true },
  { path: "/srv", isGitRepo: false },
  { path: "/srv/repos", isGitRepo: false },
  { path: "/srv/repos/billing-api", isGitRepo: true },
  { path: "/srv/repos/payments-worker", isGitRepo: true },
  { path: "/srv/repos/train-pipeline", isGitRepo: true },
  { path: "/srv/repos/remote-service", isGitRepo: true },
  { path: "/tmp", isGitRepo: false },
];

function normalizeMockPosixPath(raw: string): string {
  const collapsed = raw.trim().replace(/\/+/g, "/");
  if (collapsed === "/") return "/";
  return collapsed.replace(/\/+$/, "");
}

function parentMockPath(dir: string): string | null {
  if (dir === "/") return null;
  const idx = dir.lastIndexOf("/");
  return idx <= 0 ? "/" : dir.slice(0, idx);
}

const MAX_MOCK_BATCH_ANNOTATIONS = 200;

function validateMockRelativePath(raw: string): string {
  if (!raw || !raw.trim()) {
    throw new HarnRpcError({
      code: RPC_CODE_INVALID_PARAMS,
      message: "file_path must not be empty",
    });
  }
  if (/[\0\n\r\\]/.test(raw) || raw.startsWith("/") || raw.endsWith("/")) {
    throw new HarnRpcError({
      code: RPC_CODE_INVALID_PARAMS,
      message: "file_path must be a normalized POSIX repository-relative path",
    });
  }
  for (const seg of raw.split("/")) {
    if (!seg || seg === "." || seg === ".." || seg === ".git") {
      throw new HarnRpcError({
        code: RPC_CODE_INVALID_PARAMS,
        message: `file_path \`${raw}\` contains invalid segment`,
      });
    }
  }
  return raw;
}

function validateMockLineRange(startLine: number, endLine: number): void {
  if (!Number.isInteger(startLine) || startLine < 1) {
    throw new HarnRpcError({
      code: RPC_CODE_INVALID_PARAMS,
      message: "start_line must be >= 1 (1-based line numbers)",
    });
  }
  if (!Number.isInteger(endLine) || endLine < startLine) {
    throw new HarnRpcError({
      code: RPC_CODE_INVALID_PARAMS,
      message: `end_line (${endLine}) must be >= start_line (${startLine})`,
    });
  }
  if (endLine - startLine + 1 > 200) {
    throw new HarnRpcError({
      code: RPC_CODE_INVALID_PARAMS,
      message: "annotation line span exceeds maximum of 200 lines",
    });
  }
}

function validateMockAnnotationStatusUpdate(
  current: AnnotationStatus,
  next: AnnotationStatus,
  rangeChanged: boolean,
): void {
  if ((next === "sent" || next === "detached") && next !== current) {
    throw new HarnRpcError({
      code: RPC_CODE_INVALID_STATE_TRANSITION,
      message: `annotation status \`${next}\` is managed by the daemon and cannot be set via update`,
      data: { kind: "invalid_state_transition" },
    });
  }
  if (current === next) return;
  if (
    ((current === "open" || current === "sent" || current === "detached") && next === "resolved") ||
    (current === "resolved" && next === "open") ||
    (current === "detached" && next === "open" && rangeChanged)
  ) {
    return;
  }
  throw new HarnRpcError({
    code: RPC_CODE_INVALID_STATE_TRANSITION,
    message: `annotation status transition \`${current}\` -> \`${next}\` is not permitted`,
    data: { kind: "invalid_state_transition" },
  });
}

function captureAnchor(
  files: FileDiff[],
  target: Pick<DiffAnnotation, "file_path" | "side" | "start_line" | "end_line" | "hunk_fingerprint">,
  expected: ExpectedAnchor,
) {
  const anchor = extractAnchorSnapshotFromDiff(files, target);
  const before = anchor?.before_context ?? [];
  if (
    !anchor?.target_lines ||
    (target.side === "old" && !target.hunk_fingerprint.trim()) ||
    expected.target_lines.length !== anchor.target_lines.length ||
    expected.target_lines.some((line, i) => line !== anchor.target_lines?.[i]) ||
    expected.before_context.some((line, i, lines) => line !== before[before.length - lines.length + i]) ||
    expected.after_context.some((line, i) => line !== anchor.after_context?.[i])
  ) {
    throw new HarnRpcError({
      code: RPC_CODE_ANCHOR_MISMATCH,
      message: "Selection no longer matches the observed code",
      data: { kind: "anchor_mismatch" },
    });
  }
  return anchor;
}

function batchConflict(): never {
  throw new HarnRpcError({
    code: RPC_CODE_INVALID_STATE_TRANSITION,
    message: "Conflicting annotation delivery",
    data: { kind: "invalid_state_transition" },
  });
}

interface MockBatch {
  workspaceId: WorkspaceId;
  threadId: ThreadId;
  receipt: AnnotationBatchReceipt;
  pending?: PendingAnnotationBatch;
}

export interface MockTransportOptions {
  /** Stream delay per chunk in milliseconds (default 140ms; set 0 in fast unit tests). */
  streamDelayMs?: number;
  workerBatches?: WorkerBatchSummary[];
}

/**
 * Deterministic Gate 1 MockTransport + non-Gate-1 WorkbenchExtensions.
 * Enforces real `harnd` invariants: strict path validation, atomic status/event transitions,
 * FIFO decision queue, `mark_read` without `event.appended`, and `after_seq` replay + snapshot.
 */
export class MockTransport implements RpcTransport {
  readonly mode = "mock" as const;
  readonly extensions: WorkbenchExtensions;

  private readonly streamDelayMs: number;
  private readonly listeners = new Set<(event: RpcNotificationEvent) => void>();
  private readonly timers = new Set<ReturnType<typeof setTimeout>>();

  private nextSeq: EventSeq = 1;
  private nextIdCounter = 100;

  private readonly environments: EnvironmentInfo[];
  private readonly sshCandidates: SshConfigCandidate[];
  private readonly projects: Project[];
  private readonly workspaces: Workspace[];
  private readonly dirtyFilesByWs: Map<WorkspaceId, number>;
  private readonly providerInstances: ProviderInstance[];
  private readonly providerHealth: Map<ProviderInstanceId, ProviderHealthStatus>;
  private threads: Thread[];
  private events: ThreadEvent[];
  private readonly pendingDecisions: Map<ThreadId, QueuedDecision[]>;
  private workerBatches: WorkerBatchSummary[];
  private readonly receipts = new Map<string, { owner: string; result: ThreadReconcileRequestResult }>();

  private readonly batches = new Map<string, MockBatch>();
  private uncertainNextBatch = false;

  queueUncertainBatch(): void {
    this.uncertainNextBatch = true;
  }

  private checkAnnotation(note: DiffAnnotation, revision: number) {
    for (const batch of this.batches.values()) {
      if (batch.pending?.annotation_ids.includes(note.id)) batchConflict();
    }
    if (note.revision !== revision) {
      throw new HarnRpcError({
        code: RPC_CODE_ANNOTATION_CONFLICT,
        message: "Review note has changed",
        data: { kind: "annotation_conflict", annotation_ids: [note.id] },
      });
    }
  }

  private requestOwner(target: ThreadRequestTarget): string {
    if (target.kind === "create") return JSON.stringify([target.kind, target.workspace_id]);
    return JSON.stringify([target.kind, target.thread_id, target.kind === "enqueue" ? target.turn_id : null]);
  }

  private claim(id: string | undefined, target: ThreadRequestTarget, result: ThreadReconcileRequestResult) {
    if (id === undefined) return;
    if (this.receipts.has(id) || this.batches.has(id)) {
      throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Request already claimed" });
    }
    this.receipts.set(id, { owner: this.requestOwner(target), result });
  }

  private readonly queues = new Map<ThreadId, ThreadQueue>();
  private readonly activeTurnTimers = new Map<ThreadId, Set<ReturnType<typeof setTimeout>>>();
  private annotations: DiffAnnotation[];
  private readonly detachOnNextSendIds = new Set<AnnotationId>();

  constructor(options: MockTransportOptions = {}) {
    this.workerBatches = options.workerBatches?.slice() ?? [];
    this.streamDelayMs = options.streamDelayMs ?? 140;
    const seed = createInitialMockState();
    this.environments = seed.environments;
    this.sshCandidates = seed.sshCandidates;
    this.projects = seed.projects;
    this.workspaces = seed.workspaces;
    this.dirtyFilesByWs = seed.dirtyFilesByWs;
    this.providerInstances = seed.providerInstances;
    this.providerHealth = seed.providerHealth;
    this.threads = seed.threads;
    this.events = seed.events;
    this.pendingDecisions = seed.pendingDecisions;
    this.annotations = seed.annotations;
    this.nextSeq = seed.nextSeq;
    this.extensions = this.buildExtensions();
  }

  /** Test helper: marks the given open annotation IDs as detached during the next `annotation.send_batch`. */
  queueDetachOnNextSend(annotationIds: readonly AnnotationId[]): void {
    for (const id of annotationIds) {
      this.detachOnNextSendIds.add(id);
    }
  }

  onNotification(listener: (event: RpcNotificationEvent) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  close(): void {
    for (const timer of this.timers) {
      clearTimeout(timer);
    }
    this.timers.clear();
    this.activeTurnTimers.clear();
    this.listeners.clear();
  }

  async call<M extends RpcMethodName>(
    method: M,
    params: RpcMethodMap[M]["params"],
  ): Promise<RpcMethodMap[M]["result"]> {
    switch (method) {
      case METHOD_SYSTEM_HELLO: {
        const p = params as RpcMethodMap[typeof METHOD_SYSTEM_HELLO]["params"];
        if (p.protocol_version !== PROTOCOL_VERSION) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: `protocol_version mismatch: expected ${PROTOCOL_VERSION}, got ${p.protocol_version}`,
          });
        }
        return {
          daemon: {
            instance_id: "dmon_mock",
            pid: 123,
            version: "0.1.0",
            host_arch: "x86_64",
            host_os: "linux",
            data_dir: "/home/dev/.harn",
            socket_path: "/home/dev/.harn/run/harnd.sock",
            executable_path: "/usr/bin/harnd",
            ws_listen: null,
            launch_origin: "manual",
            logging: { kind: "stderr" },
          },
          latest_event_seq: this.latestSeq(),
        } as RpcMethodMap[M]["result"];
      }

      case METHOD_SYSTEM_STATUS: {
        const activeTurns = this.threads.filter(
          (t) => t.status.state === "running" || t.status.state === "needs_decision",
        ).length;
        return {
          focus_counts: this.computeFocusCounts(),
          active_turns: activeTurns,
          memory_rss_bytes: 29_360_128, // ~28 MiB
          cgroup_available: true,
        } as RpcMethodMap[M]["result"];
      }

      case METHOD_SYSTEM_SUBSCRIBE_EVENTS: {
        const p = params as RpcMethodMap[typeof METHOD_SYSTEM_SUBSCRIBE_EVENTS]["params"];
        const wsFilter = p.workspace_id ?? null;
        const replay = this.events.filter((ev) => {
          if (ev.seq <= p.after_seq) return false;
          if (!wsFilter) return true;
          const t = this.threads.find((th) => th.id === ev.thread_id);
          return t?.workspace_id === wsFilter;
        });

        for (const ev of replay) {
          const t = this.threads.find((th) => th.id === ev.thread_id);
          if (!t) continue;
          this.emit({
            method: NOTIF_EVENT_APPENDED,
            params: {
              ...ev,
              workspace_id: t.workspace_id,
              turn_id: ev.turn_id ?? null,
            },
          });
        }

        // Linearized projection snapshot right after replay
        if (!wsFilter) {
          this.emit({
            method: NOTIF_CATALOG_SNAPSHOT,
            params: {
              projects: this.projects.map((pr) => ({ ...pr })),
              workspaces: this.workspaces.map((w) => ({ ...w })),
              threads: this.threads.map((t) => ({ ...t })),
              provider_instances: this.providerInstances.map((i) => ({ ...i })),
            },
          });
        }
        for (const t of this.threads) {
          if (wsFilter && t.workspace_id !== wsFilter) continue;
          const queue = this.queues.get(t.id);
          if (queue) this.publishQueue(t, queue);
          this.emit({
            method: NOTIF_THREAD_STATUS_CHANGED,
            params: {
              thread_id: t.id,
              workspace_id: t.workspace_id,
              status: t.status,
            },
          });
        }
        this.emit({
          method: NOTIF_FOCUS_COUNTS_CHANGED,
          params: this.computeFocusCounts(),
        });
        for (const inst of this.providerInstances) {
          if (inst.quota_snapshot || inst.quota_availability.state !== "unknown") {
            this.emit({
              method: NOTIF_QUOTA_UPDATED,
              params: {
                provider_instance_id: inst.id,
                quota_availability: inst.quota_availability,
                quota_snapshot: inst.quota_snapshot,
                updated_at_ms: inst.quota_updated_at_ms ?? undefined,
              },
            });
          }
        }

        for (const batch of this.workerBatches) {
          if (!wsFilter || batch.workspace_id === wsFilter) this.publishWorkerBatch(batch);
        }
        this.emit({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });
        return {
          latest_event_seq: this.latestSeq(),
        } as RpcMethodMap[M]["result"];
      }

      case METHOD_FS_LIST_DIR: {
        const p = params as RpcMethodMap[typeof METHOD_FS_LIST_DIR]["params"];
        return this.listMockDir(p.path ?? null, Boolean(p.show_hidden)) as RpcMethodMap[M]["result"];
      }

      case METHOD_PROJECT_LIST: {
        const p = params as RpcMethodMap[typeof METHOD_PROJECT_LIST]["params"];
        const list = p.environment_id
          ? this.projects.filter((pr) => pr.environment_id === p.environment_id)
          : [...this.projects];
        return { projects: list } as RpcMethodMap[M]["result"];
      }

      case METHOD_PROJECT_ADD: {
        const p = params as RpcMethodMap[typeof METHOD_PROJECT_ADD]["params"];
        return this.addProjectInternal("local", p) as RpcMethodMap[M]["result"];
      }

      case METHOD_PROJECT_REMOVE: {
        const p = params as RpcMethodMap[typeof METHOD_PROJECT_REMOVE]["params"];
        const project = this.projects.find((pr) => pr.id === p.project_id);
        if (!project) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `project not found: ${p.project_id}`,
            data: { kind: "not_found" },
          });
        }

        const projectWorkspaces = this.workspaces.filter((ws) => ws.project_id === project.id);
        checkSnapshot(
          p.expected_workspace_ids,
          projectWorkspaces.map((ws) => ws.id),
        );

        if (p.remove_mode === "safe") {
          this.checkCleanWorktrees(projectWorkspaces);
        }

        const removedWorkspaceIds = projectWorkspaces.map((ws) => ws.id);
        this.purgeRemovedWorkspaces(removedWorkspaceIds);

        const projIdx = this.projects.findIndex((pr) => pr.id === project.id);
        if (projIdx >= 0) this.projects.splice(projIdx, 1);

        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: {
            kind: "project_removed",
            project_id: project.id,
            removed_workspace_ids: removedWorkspaceIds,
          },
        });
        this.emit({
          method: NOTIF_FOCUS_COUNTS_CHANGED,
          params: this.computeFocusCounts(),
        });

        return {
          project_id: project.id,
          removed_workspace_ids: removedWorkspaceIds,
        } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKSPACE_LIST: {
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_LIST]["params"];
        const list = p.project_id
          ? this.workspaces.filter((ws) => ws.project_id === p.project_id)
          : [...this.workspaces];
        return { workspaces: list } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKSPACE_PREFLIGHT_CREATE:
        return this.checkWorktree(params as WorkspaceCreatePreflightParams)
          .outcome as RpcMethodMap[M]["result"];

      case METHOD_WORKSPACE_CREATE: {
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_CREATE]["params"];
        const ws = this.prepareWorktree(p);
        this.registerWorktree(ws);
        return { workspace: ws } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKSPACE_REMOVE: {
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_REMOVE]["params"];
        const target = this.workspaces.find((w) => w.id === p.workspace_id);
        if (!target) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `workspace not found: ${p.workspace_id}`,
            data: { kind: "not_found" },
          });
        }

        if (target.vcs_kind === "project_folder") {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "Remove the project to remove its project folder",
          });
        }
        const descendants = collectDescendantWorkspaces(target.id, this.workspaces);
        const descendantIds = descendants.map((ws) => ws.id);
        const directChildIds = descendants
          .filter((ws) => ws.parent_workspace_id === target.id)
          .map((ws) => ws.id);

        let toRemoveLeavesFirst: Workspace[];
        let removedWorkspaceIds: WorkspaceId[];
        let detachedChildIds: WorkspaceId[];

        if (p.child_policy.kind === "keep_children") {
          toRemoveLeavesFirst = [target];
          removedWorkspaceIds = [target.id];
          detachedChildIds = directChildIds;
        } else if (p.child_policy.kind === "remove_children") {
          checkSnapshot(p.child_policy.expected_descendant_ids, descendantIds);
          toRemoveLeavesFirst = [...descendants.slice().reverse(), target];
          removedWorkspaceIds = [target.id, ...descendantIds];
          detachedChildIds = [];
        } else {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "unsupported workspace child policy",
          });
        }

        if (p.remove_mode === "safe") {
          this.checkCleanWorktrees(toRemoveLeavesFirst);
        }

        if (p.child_policy.kind === "keep_children") {
          if (this.workerBatches.some((batch) => batch.workspace_id === target.id &&
            batch.runs.some((r) => r.status.state === "running" && this.threads.some((t) =>
              t.id === r.worker_thread_id && t.workspace_id !== target.id)))) {
            throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Stop running workers first" });
          }
          for (const ws of this.workspaces) {
            if (ws.parent_workspace_id === target.id) {
              ws.parent_workspace_id = null;
            }
          }
        }

        this.purgeRemovedWorkspaces(removedWorkspaceIds);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: {
            kind: "workspaces_removed",
            removed_workspace_ids: removedWorkspaceIds,
            detached_child_ids: detachedChildIds,
          },
        });
        this.emit({
          method: NOTIF_FOCUS_COUNTS_CHANGED,
          params: this.computeFocusCounts(),
        });

        return {
          removed_workspace_ids: removedWorkspaceIds,
          detached_child_ids: detachedChildIds,
        } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKSPACE_DIFF: {
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_DIFF]["params"];
        const ws = this.requireWorkspace(p.workspace_id);
        return buildMockWorkspaceDiff(ws, p.scope, p.detail) as RpcMethodMap[M]["result"];
      }

      case METHOD_ANNOTATION_LIST: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_LIST]["params"];
        const ws = this.requireWorkspace(p.workspace_id);
        const fileFilter = p.file_path ? validateMockRelativePath(p.file_path) : null;
        const list = this.annotations
          .filter((ann) => {
            if (ann.workspace_id !== ws.id) return false;
            if (p.status && ann.status !== p.status) return false;
            if (fileFilter && ann.file_path !== fileFilter) return false;
            return true;
          })
          .sort(
            (a, b) =>
              a.file_path.localeCompare(b.file_path) ||
              a.start_line - b.start_line ||
              a.created_at_ms - b.created_at_ms ||
              a.id.localeCompare(b.id),
          )
          .map((ann) => ({ ...ann }));
        const pending_batches = [...this.batches.values()].flatMap((batch) =>
          batch.workspaceId === ws.id && batch.pending ? [structuredClone(batch.pending)] : [],
        );
        return { annotations: list, pending_batches } as RpcMethodMap[M]["result"];
      }

      case METHOD_ANNOTATION_CREATE: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_CREATE]["params"];
        const ws = this.requireWorkspace(p.workspace_id);
        const rawPath = validateMockRelativePath(p.file_path);
        validateMockLineRange(p.start_line, p.end_line);
        if (!p.body_md.trim()) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "annotation body_md must not be empty",
          });
        }

        const diff = buildMockWorkspaceDiff(ws, p.scope);
        const hunkFingerprint = p.hunk_fingerprint ?? "";
        const anchorSnapshot = captureAnchor(diff.files, {
          file_path: rawPath,
          side: p.side,
          start_line: p.start_line,
          end_line: p.end_line,
          hunk_fingerprint: hunkFingerprint,
        }, p.expected_anchor);

        const now = Date.now();
        const annotation: DiffAnnotation = {
          id: this.genId("ann"),
          workspace_id: ws.id,
          revision: 1,
          file_path: rawPath,
          side: p.side,
          scope: p.scope,
          start_line: p.start_line,
          end_line: p.end_line,
          hunk_fingerprint: hunkFingerprint || `v1:mock-${p.side}-${p.start_line}-${p.end_line}`,
          body_md: p.body_md,
          status: "open",
          sent_thread_id: null,
          sent_turn_id: null,
          anchor: anchorSnapshot ?? null,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.annotations.push(annotation);
        return { annotation: { ...annotation } } as RpcMethodMap[M]["result"];
      }

      case METHOD_ANNOTATION_UPDATE: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_UPDATE]["params"];
        if (p.body_md != null && !p.body_md.trim()) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "annotation body_md must not be empty",
          });
        }
        const existing = this.annotations.find((ann) => ann.id === p.annotation_id);
        if (!existing) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `annotation not found: ${p.annotation_id}`,
            data: { kind: "not_found" },
          });
        }
        this.checkAnnotation(existing, p.expected_revision);
        const rangeChanged = p.reanchor != null;
        const contentOrAnchorChanged = p.body_md != null || rangeChanged;
        if (existing.status === "sent" && contentOrAnchorChanged) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `annotation \`${existing.id}\` has already been sent and its content or range cannot be edited`,
            data: { kind: "invalid_state_transition" },
          });
        }
        if (p.status != null) {
          validateMockAnnotationStatusUpdate(existing.status, p.status, rangeChanged);
        }
        if (p.reanchor) {
          const { start_line, end_line, hunk_fingerprint, expected_anchor } = p.reanchor;
          validateMockLineRange(start_line, end_line);
          const diff = buildMockWorkspaceDiff(this.requireWorkspace(existing.workspace_id), existing.scope);
          existing.anchor = captureAnchor(diff.files, {
            ...existing, start_line, end_line, hunk_fingerprint: hunk_fingerprint ?? "",
          }, expected_anchor);
          existing.hunk_fingerprint = hunk_fingerprint || `v1:mock-${existing.side}-${start_line}-${end_line}`;
          existing.start_line = start_line;
          existing.end_line = end_line;
        }
        existing.revision += 1;
        if (p.body_md != null) {
          existing.body_md = p.body_md;
        }
        if (p.status != null) {
          existing.status = p.status;
          if (p.status === "open") {
            existing.sent_thread_id = null;
            existing.sent_turn_id = null;
          }
        }
        existing.updated_at_ms = Date.now();
        return { annotation: { ...existing } } as RpcMethodMap[M]["result"];
      }

      case METHOD_ANNOTATION_DELETE: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_DELETE]["params"];
        const idx = this.annotations.findIndex((ann) => ann.id === p.annotation_id);
        if (idx < 0) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `annotation not found: ${p.annotation_id}`,
            data: { kind: "not_found" },
          });
        }
        this.checkAnnotation(this.annotations[idx]!, p.expected_revision);
        this.annotations.splice(idx, 1);
        this.detachOnNextSendIds.delete(p.annotation_id);
        return { ok: true } as RpcMethodMap[M]["result"];
      }

      case METHOD_ANNOTATION_RECONCILE_BATCH: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_RECONCILE_BATCH]["params"];
        const batch = this.batches.get(p.client_request_id);
        if (batch) {
          if (batch.workspaceId !== p.workspace_id || batch.threadId !== p.target_thread_id) batchConflict();
          return structuredClone(batch.receipt) as RpcMethodMap[M]["result"];
        }
        if (this.receipts.has(p.client_request_id)) batchConflict();
        const receipt = { state: "not_committed" } as const;
        this.batches.set(p.client_request_id, { workspaceId: p.workspace_id, threadId: p.target_thread_id, receipt });
        return receipt as RpcMethodMap[M]["result"];
      }

      case METHOD_ANNOTATION_SETTLE_BATCH: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_SETTLE_BATCH]["params"];
        const batch = this.batches.get(p.client_request_id);
        if (!batch || batch.workspaceId !== p.workspace_id || batch.receipt.state !== "uncertain") batchConflict();
        const annotations = batch.receipt.annotation_ids.map((id) =>
          this.annotations.find((note) => note.id === id && note.status === "open") ?? batchConflict(),
        );
        const sent = p.resolution === "mark_sent";
        if (sent) {
          const linked = this.threads.some((t) => t.id === batch.threadId);
          for (const note of annotations) {
            note.status = "sent";
            note.revision += 1;
            note.sent_thread_id = linked ? batch.threadId : null;
            note.sent_turn_id = linked ? batch.receipt.turn_id : null;
            note.updated_at_ms = Date.now();
          }
        }
        batch.pending = undefined;
        batch.receipt = { ...batch.receipt, state: sent ? "sent" : "released" };
        return structuredClone({ receipt: batch.receipt, annotations }) as RpcMethodMap[M]["result"];
      }

      case METHOD_ANNOTATION_SEND_BATCH: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_SEND_BATCH]["params"];
        if (p.items.length === 0) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "annotation_ids must not be empty",
          });
        }
        if (p.items.length > MAX_MOCK_BATCH_ANNOTATIONS) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: `annotation_ids length (${p.items.length}) exceeds maximum batch size of ${MAX_MOCK_BATCH_ANNOTATIONS}`,
          });
        }
        const seen = new Set<AnnotationId>();
        for (const { id } of p.items) {
          if (seen.has(id)) {
            throw new HarnRpcError({
              code: RPC_CODE_INVALID_PARAMS,
              message: `duplicate annotation id in batch: ${id}`,
            });
          }
          seen.add(id);
        }
        const ws = this.requireWorkspace(p.workspace_id);
        const targetThread = this.requireThread(p.target_thread_id);
        if (targetThread.workspace_id !== ws.id) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: `target thread \`${targetThread.id}\` belongs to workspace \`${targetThread.workspace_id}\`, expected \`${ws.id}\``,
          });
        }
        if (
          targetThread.status.state !== "idle" &&
          targetThread.status.state !== "ready" &&
          targetThread.status.state !== "error"
        ) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `cannot send annotations while thread ${targetThread.id} is in state ${targetThread.status.state}`,
            data: { kind: "invalid_state_transition" },
          });
        }

        const records: DiffAnnotation[] = [];
        for (const { id, expected_revision } of p.items) {
          const ann = this.annotations.find((item) => item.id === id);
          if (!ann || ann.workspace_id !== ws.id) {
            throw new HarnRpcError({
              code: RPC_CODE_NOT_FOUND,
              message: `annotation not found in workspace ${ws.id}: ${id}`,
              data: { kind: "not_found" },
            });
          }
          this.checkAnnotation(ann, expected_revision);
          records.push(ann);
        }

        const now = Date.now();
        for (const rec of records) {
          if (rec.status === "open" && this.detachOnNextSendIds.delete(rec.id)) {
            rec.status = "detached";
            rec.revision += 1;
            rec.updated_at_ms = now;
          }
        }

        const detachedIds = records.filter((r) => r.status === "detached").map((r) => r.id);
        if (detachedIds.length > 0) {
          throw new HarnRpcError({
            code: RPC_CODE_ANNOTATION_DETACHED,
            message: `cannot send batch: ${detachedIds.length} annotation(s) are detached because their target code changed or disappeared`,
            data: { kind: "annotation_detached", annotation_ids: detachedIds },
          });
        }

        const nonOpen = records.filter((r) => r.status !== "open");
        if (nonOpen.length > 0) {
          const summary = nonOpen.map((r) => `${r.id} (${r.status})`).join(", ");
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `only open annotations can be sent; ineligible: ${summary}`,
            data: { kind: "invalid_state_transition" },
          });
        }

        const sortedRecords = [...records].sort((a, b) => {
          const sideRank = (side: DiffAnnotation["side"]) => (side === "old" ? 0 : 1);
          return (
            a.file_path.localeCompare(b.file_path) ||
            sideRank(a.side) - sideRank(b.side) ||
            a.start_line - b.start_line ||
            a.id.localeCompare(b.id)
          );
        });
        const extraTrimmed = p.extra_note?.trim() ?? "";
        const header = extraTrimmed
          ? `${extraTrimmed}\n\nPlease address the following diff review notes:`
          : "Please address the following diff review notes:";
        const promptText = [
          header,
          ...sortedRecords.map(
            (r) =>
              `- \`${r.file_path}:${r.start_line}${r.end_line !== r.start_line ? `-${r.end_line}` : ""}\` (${r.side}): ${r.body_md}`,
          ),
        ].join("\n");
        const batchContext: PromptContext = {
          body_text: extraTrimmed,
          attachments: sortedRecords.map((r) => ({
            id: `ann:${r.id}`,
            kind: "diff_note",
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
              origin: "batch",
              ...(r.anchor ? { anchor: r.anchor } : {}),
            },
          })),
        };

        const id = p.client_request_id;
        if (this.batches.has(id) || this.receipts.has(id)) batchConflict();
        const turn_id = this.genId("turn");
        const annotation_ids = records.map((note) => note.id);
        const pending: PendingAnnotationBatch = {
          client_request_id: id, target_thread_id: targetThread.id, turn_id,
          annotation_ids, created_at_ms: now, state: "launching",
        };
        const batch: MockBatch = {
          workspaceId: ws.id, threadId: targetThread.id, pending,
          receipt: { state: "launching", turn_id },
        };
        this.batches.set(id, batch);
        const sendRes = this.startTurn(targetThread, promptText, batchContext, id, batch);
        if (this.uncertainNextBatch) {
          this.uncertainNextBatch = false;
          pending.state = "uncertain";
          batch.receipt = { state: "uncertain", ...sendRes, annotation_ids };
          throw new HarnRpcError({ code: RPC_CODE_INTERNAL_ERROR, message: "Delivery uncertain" });
        }
        batch.pending = undefined;
        batch.receipt = { state: "sent", ...sendRes, annotation_ids };
        const sentAt = Date.now();
        for (const rec of records) {
          rec.status = "sent";
          rec.revision += 1;
          rec.sent_thread_id = targetThread.id;
          rec.sent_turn_id = sendRes.turn_id;
          rec.updated_at_ms = sentAt;
        }

        return {
          turn_id: sendRes.turn_id,
          event_seq: sendRes.event_seq,
          sent_count: records.length,
          annotations: records.map((r) => ({ ...r })),
        } as RpcMethodMap[M]["result"];
      }

      case METHOD_PROVIDER_LIST_INSTANCES: {
        return { instances: [...this.providerInstances] } as RpcMethodMap[M]["result"];
      }

      case METHOD_PROVIDER_ADD_INSTANCE: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_ADD_INSTANCE]["params"];
        const trimmedLabel = p.label.trim();
        if (!trimmedLabel) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "provider account label must not be empty",
          });
        }
        if (
          p.isolation.mode === "host_default" &&
          this.providerInstances.some(
            (i) => i.driver_kind === p.driver_kind && !i.isolated_home_dir,
          )
        ) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: `a host default login for \`${p.driver_kind}\` already exists`,
          });
        }
        const normalized = normalizeProviderLabel(trimmedLabel);
        if (
          this.providerInstances.some(
            (i) => i.driver_kind === p.driver_kind && normalizeProviderLabel(i.label) === normalized,
          )
        ) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: `a \`${p.driver_kind}\` provider instance labeled \`${trimmedLabel}\` already exists`,
          });
        }
        const now = Date.now();
        const id = this.genId("prov");
        const slug = p.label
          .trim()
          .toLowerCase()
          .replace(/[^a-z0-9]+/g, "-");
        const isolatedHome =
          p.isolation.mode === "managed" ? `~/.harn/homes/${p.driver_kind}-${slug}` : null;

        const inst: ProviderInstance = {
          id,
          driver_kind: p.driver_kind,
          label: p.label.trim(),
          allow_as_worker: true,
          isolated_home_dir: isolatedHome,
          quota_availability: { state: p.driver_kind === "codex" ? "available" : "unknown" },
          quota_snapshot:
            p.driver_kind === "codex"
              ? {
                  plan_type: "pro",
                  ordinary_usage_allowed: true,
                  buckets: [
                    {
                      limit_id: "codex",
                      limit_name: "Codex",
                      primary: {
                        used_percent: 0,
                        window_duration_mins: 300,
                        resets_at_ms: now + 5 * 3600_000,
                      },
                    },
                  ],
                }
              : null,
          quota_updated_at_ms: p.driver_kind === "codex" ? now : null,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.providerInstances.push(inst);
        const agy = p.driver_kind === "agy";
        this.providerHealth.set(id, {
          state: "healthy",
          quota_support: p.driver_kind === "codex" ? "included_in_health_probe" : agy ? "independent" : "none",
          supports_system_prompt_append: agy ? true : undefined,
          cli_version: p.driver_kind === "codex" ? "codex-cli 0.173.0" : `${p.driver_kind} 1.4.0`,
          auth: {
            state: "unauthenticated",
            login_hint:
              p.driver_kind === "codex"
                ? `Run CODEX_HOME=${isolatedHome ?? "~/.codex"} codex login in Terminal`
                : `Sign in using the ${driverDisplayName(p.driver_kind)} CLI in Terminal`,
          },
          models:
            p.driver_kind === "codex"
              ? [
                  {
                    id: "gpt-5.4",
                    display_name: "GPT-5.4",
                    is_default: true,
                    reasoning_efforts: {
                      state: "supported",
                      options: [{ id: "low" }, { id: "medium" }, { id: "high" }],
                      default: "high",
                    },
                  },
                ]
              : [
                  {
                    id: "default",
                    display_name: `${driverDisplayName(p.driver_kind)} Default`,
                    is_default: true,
                    reasoning_efforts: { state: "unsupported" },
                  },
                ],
          allowed_permission_modes:
            p.driver_kind === "codex" ? CODEX_PERMISSION_MODES : ACP_PERMISSION_MODES,
          default_permission_mode: "auto",
        });
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "provider_instance_upserted", instance: { ...inst } },
        });
        return { instance: inst } as RpcMethodMap[M]["result"];
      }

      case METHOD_PROVIDER_REMOVE_INSTANCE: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_REMOVE_INSTANCE]["params"];
        const idx = this.providerInstances.findIndex((i) => i.id === p.instance_id);
        if (idx < 0) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `provider_instance not found: ${p.instance_id}`,
          });
        }
        if (this.threads.some((t) => t.provider_instance_id === p.instance_id)) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message:
              "cannot remove provider instance while threads still reference it; delete those threads first",
          });
        }
        this.providerInstances.splice(idx, 1);
        this.providerHealth.delete(p.instance_id);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "provider_instance_removed", instance_id: p.instance_id },
        });
        return { instance_id: p.instance_id } as RpcMethodMap[M]["result"];
      }

      case METHOD_PROVIDER_SET_WORKER_ACCESS: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_SET_WORKER_ACCESS]["params"];
        const inst = this.providerInstances.find((i) => i.id === p.provider_instance_id);
        if (!inst) throw new HarnRpcError({ code: RPC_CODE_NOT_FOUND, message: "Provider not found" });
        inst.allow_as_worker = p.access === "enabled";
        inst.updated_at_ms = Date.now();
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: {
            kind: "provider_worker_access_updated",
            instance_id: inst.id,
            allow_as_worker: inst.allow_as_worker,
            updated_at_ms: inst.updated_at_ms,
          },
        });
        return { updated_at_ms: inst.updated_at_ms } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKER_LIST_TARGETS: {
        const targets = this.providerInstances.flatMap((inst) => {
          const health = this.providerHealth.get(inst.id);
          if (!inst.allow_as_worker || health?.state !== "healthy" || health.auth.state === "unauthenticated") return [];
          return [{
            provider_instance_id: inst.id,
            label: inst.label,
            driver_kind: inst.driver_kind,
            protection: driverWorkerProtectionNotes(inst.driver_kind),
            models: health.models,
            quota_availability: inst.quota_availability,
          }];
        });
        return { targets } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKER_DISPATCH: {
        const p = params as RpcMethodMap[typeof METHOD_WORKER_DISPATCH]["params"];
        const parent = this.requireThread(p.parent_thread_id);
        const root = this.requireWorkspace(parent.workspace_id);
        if (parent.role.kind === "worker") {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Worker dispatch depth exceeded" });
        }
        const batch: WorkerBatchSummary = {
          batch_id: this.genId("wbt"), parent_thread_id: parent.id, workspace_id: root.id,
          origin: { kind: "explicit" }, wake_mode: p.wake_mode, runs: [], created_at_ms: Date.now(),
        };
        const pending: Workspace[] = [];
        const children = p.tasks.map(({ target, brief }) => {
          let workspace: WorkerRunWorkspace = { mode: "inherit" };
          let writeAccess: WorkerWriteAccess = "read_only";
          let child: Thread;
          if (target.target === "existing_worker") {
            child = this.requireThread(target.worker_thread_id);
            const prior = this.workerBatches.filter((b) => b.parent_thread_id === parent.id)
              .flatMap((b) => b.runs).find((r) => r.worker_thread_id === child.id);
            if (!prior || "turn_id" in child.status || batch.runs.some((r) => r.worker_thread_id === child.id)) {
              throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Worker unavailable" });
            }
            workspace = prior.workspace;
            writeAccess = prior.write_access;
          } else {
            let ws = root;
            if (target.workspace.mode === "new_child") {
              ws = this.prepareWorktree({
                project_id: root.project_id,
                mode: { kind: "new_worktree", parent_workspace_id: root.id,
                  branch_name: target.workspace.branch_name?.trim(), base_ref: MOCK_HEAD_OID },
              }, pending);
              pending.push(ws);
              workspace = { mode: "isolated", workspace_id: ws.id, branch_or_change: ws.branch_or_change, base_ref: ws.base_ref };
              writeAccess = "read_write";
            }
            child = {
              id: this.genId("thr"), workspace_id: ws.id, parent_thread_id: parent.id,
              role: { kind: "worker", dispatch_depth: 1 }, hold_auto_wake: false,
              provider_instance_id: target.provider_instance_id, model_id: target.model_id,
              permission_mode: ws === root ? "read-only" : this.defaultPermissionMode(target.provider_instance_id),
              provider_session_id: null, title: brief, status: { state: "idle" },
              total_input_tokens: 0, total_output_tokens: 0, created_at_ms: batch.created_at_ms, updated_at_ms: batch.created_at_ms,
            };
          }
          const inst = this.providerInstances.find((i) => i.id === child.provider_instance_id);
          if (!inst?.allow_as_worker) throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Worker unavailable" });
          batch.runs.push({
            run_id: this.genId("wrun"), worker_thread_id: child.id, child_turn_id: this.genId("turn"),
            workspace, write_access: writeAccess,
            provider: { instance_id: inst.id, label: inst.label, driver_kind: inst.driver_kind },
            brief, status: { state: "running" }, created_at_ms: batch.created_at_ms,
          });
          return child;
        });
        this.workerBatches.unshift(batch);
        pending.forEach((ws) => this.registerWorktree(ws));
        children.forEach((child, i) => {
          const run = batch.runs[i]!;
          if (p.tasks[i]!.target.target === "new_thread") {
            this.threads.push(child);
            this.emit({ method: NOTIF_CATALOG_CHANGED, params: { kind: "thread_upserted", thread: { ...child } } });
          }
          this.setThreadStatus(child, { state: "running", turn_id: run.child_turn_id });
          this.appendEvent(child, run.child_turn_id, { kind: "worker_brief", payload: {
            batch_id: batch.batch_id, run_id: run.run_id, parent_thread_id: parent.id, brief: run.brief,
            paths: p.tasks[i]!.paths, workspace: run.workspace, write_access: run.write_access,
          } });
        });
        this.appendEvent(parent, null, { kind: "worker_dispatched", payload: {
          batch_id: batch.batch_id, wake_mode: batch.wake_mode,
          runs: batch.runs.map((r, i) => ({
            run_id: r.run_id, child_turn_id: r.child_turn_id, worker_thread_id: children[i]!.id,
            provider: r.provider, workspace: r.workspace, write_access: r.write_access, brief_preview: r.brief,
          })),
        } });
        this.publishWorkerBatch(batch);
        return { batch } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKER_STATUS: {
        const p = params as RpcMethodMap[typeof METHOD_WORKER_STATUS]["params"];
        this.requireThread(p.parent_thread_id);
        const batches = this.workerBatches.filter((b) =>
          b.parent_thread_id === p.parent_thread_id && (!p.batch_id || b.batch_id === p.batch_id),
        );
        if (p.batch_id && !batches.length) {
          throw new HarnRpcError({ code: RPC_CODE_NOT_FOUND, message: "Worker batch not found" });
        }
        return { batches } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKER_CANCEL:
      case METHOD_WORKER_STOP_ALL: {
        const { parent_thread_id } = params as RpcMethodMap[typeof METHOD_WORKER_STOP_ALL]["params"];
        const runId = method === METHOD_WORKER_CANCEL
          ? (params as RpcMethodMap[typeof METHOD_WORKER_CANCEL]["params"]).run_id
          : null;
        const parent = this.requireThread(parent_thread_id);
        if (!runId) {
          const batches = this.workerBatches.filter((b) => b.parent_thread_id === parent_thread_id);
          if (summarizeAutoWorkers(batches).hasWaitingAutoWorkers) this.setWorkerHold(parent, true);
          const queue = this.queues.get(parent.id);
          if (queue?.items.length && !queue.paused) {
            this.publishQueue(parent, { ...queue, revision: queue.revision + 1, paused: true });
          }
          if ("turn_id" in parent.status) this.cancelMockTurn(parent, parent.status.turn_id);
        }
        const results: WorkerRunSummary[] = [];
        this.updateWorkerRuns(parent_thread_id, (run) => {
          if (runId && run.run_id !== runId) return run;
          if (run.status.state !== "running") {
            if (runId) results.push(run);
            return run;
          }
          const updated: WorkerRunSummary = {
            ...run,
            status: {
              state: "settled",
              settled_at_ms: Date.now(),
              outcome: { kind: "cancelled", reason: runId ? "worker_cancel" : "user_stop_all" },
              delivery: { state: "pending" },
            },
          };
          results.push(updated);
          const child = this.threads.find((t) => t.id === run.worker_thread_id);
          if (child && "turn_id" in child.status && child.status.turn_id === run.child_turn_id) {
            this.cancelMockTurn(child, run.child_turn_id);
          }
          return updated;
        });
        if (runId) {
          const [run] = results;
          if (!run) throw new HarnRpcError({ code: RPC_CODE_NOT_FOUND, message: "Worker not found" });
          return { run } as RpcMethodMap[M]["result"];
        }
        return { run_ids: results.map((run) => run.run_id) } as RpcMethodMap[M]["result"];
      }

      case METHOD_WORKER_WAKE_NOW: {
        const p = params as RpcMethodMap[typeof METHOD_WORKER_WAKE_NOW]["params"];
        const parent = this.requireThread(p.parent_thread_id);
        if ("turn_id" in parent.status) {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Parent is busy" });
        }
        const batches = this.workerBatches.filter((b) => b.parent_thread_id === parent.id &&
          (p.batch_id ? b.batch_id === p.batch_id : b.wake_mode === "auto"));
        if (p.retry_parent_turn_id && !summarizeWorkers(batches).uncertainTurnIds.includes(p.retry_parent_turn_id)) {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "No matching wake attempt" });
        }
        const turnId = this.genId("turn");
        const runs: WorkerWakeItem[] = [];
        this.updateWorkerRuns(parent.id, (run, batch) => {
          if (!batches.includes(batch)) return run;
          if (run.status.state !== "settled") return run;
          const { delivery, outcome } = run.status;
          if (delivery.state !== "pending" && !(delivery.state === "uncertain_delivery" &&
            delivery.parent_turn_id === p.retry_parent_turn_id)) return run;
          runs.push({
            batch_id: batch.batch_id,
            run_id: run.run_id,
            worker_thread_id: run.worker_thread_id,
            child_turn_id: run.child_turn_id,
            workspace: run.workspace,
            changes: outcome.kind === "completed" ? outcome.changes : { kind: "not_tracked" },
            outcome_kind: outcome.kind,
            summary: outcome.kind === "failed" ? outcome.message : outcome.kind === "cancelled"
              ? outcome.reason : outcome.summary.kind === "text" ? outcome.summary.text : outcome.summary.kind,
          });
          return { ...run, status: { ...run.status, delivery: { state: "submitted", parent_turn_id: turnId } } };
        });
        if (!runs.length) {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "No worker results to deliver" });
        }
        if (parent.hold_auto_wake && batches.some((b) => b.wake_mode === "auto")) {
          const summary = summarizeAutoWorkers(this.workerBatches.filter((b) => b.parent_thread_id === parent.id));
          if (!summary.pendingCount && !summary.uncertainTurnIds.length) this.setWorkerHold(parent, false);
        }
        this.appendEvent(parent, turnId, { kind: "worker_wake", payload: { runs } });
        this.appendEvent(parent, turnId, { kind: "turn_completed", payload: { turn_id: turnId } });
        this.setThreadStatus(parent, { state: "ready" });
        return { parent_turn_id: turnId } as RpcMethodMap[M]["result"];
      }

      case METHOD_PROVIDER_SET_SYSTEM_PROMPT: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_SET_SYSTEM_PROMPT]["params"];
        const index = this.providerInstances.findIndex((item) => item.id === p.instance_id);
        const inst = this.providerInstances[index];
        const health = this.providerHealth.get(p.instance_id);
        if (!inst || health?.state !== "healthy" || health.supports_system_prompt_append == null) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "provider instance does not support additional system instructions",
          });
        }
        const updated = {
          ...inst,
          system_prompt_append: p.system_prompt_append.trim() ? p.system_prompt_append : null,
          updated_at_ms: Date.now(),
        };
        this.providerInstances[index] = updated;
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: {
            kind: "provider_system_prompt_updated",
            instance_id: updated.id,
            system_prompt_append: updated.system_prompt_append ?? null,
            updated_at_ms: updated.updated_at_ms,
          },
        });
        return updated as RpcMethodMap[M]["result"];
      }
      case METHOD_PROVIDER_PROBE_HEALTH: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_PROBE_HEALTH]["params"];
        const target = p.instance_id
          ? this.providerInstances.filter((i) => i.id === p.instance_id)
          : this.providerInstances;
        const reports: ProviderInstanceHealth[] = target.map((inst) => ({
          instance_id: inst.id,
          driver_kind: inst.driver_kind,
          label: inst.label,
          health: this.providerHealth.get(inst.id) ?? {
            state: "unavailable",
            error: { code: -32020, message: "driver probe unavailable" },
          },
        }));
        return { instances: reports } as RpcMethodMap[M]["result"];
      }

      case METHOD_PROVIDER_REFRESH_QUOTA: {
        const p = params as RpcMethodMap[typeof METHOD_PROVIDER_REFRESH_QUOTA]["params"];
        const now = Date.now();
        const target = p.instance_id
          ? this.providerInstances.filter((i) => i.id === p.instance_id)
          : this.providerInstances;
        const quotas = target.map((inst) => {
          if (inst.quota_snapshot) {
            inst.quota_updated_at_ms = now;
            this.emit({
              method: NOTIF_QUOTA_UPDATED,
              params: {
                provider_instance_id: inst.id,
                quota_availability: inst.quota_availability,
                quota_snapshot: inst.quota_snapshot,
                updated_at_ms: now,
              },
            });
          }
          return {
            instance_id: inst.id,
            driver_kind: inst.driver_kind,
            quota_availability: inst.quota_availability,
            quota_snapshot: inst.quota_snapshot ?? null,
            updated_at_ms: inst.quota_updated_at_ms ?? null,
          };
        });
        return { quotas } as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_LIST: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_LIST]["params"];
        const list = p.workspace_id
          ? this.threads.filter((t) => t.workspace_id === p.workspace_id)
          : [...this.threads];
        return { threads: list } as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_RECONCILE_REQUEST: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_RECONCILE_REQUEST]["params"];
        const saved = this.receipts.get(p.client_request_id);
        if (!saved) {
          this.claim(p.client_request_id, p.target, { state: "not_committed" });
          return { state: "not_committed" } as RpcMethodMap[M]["result"];
        }
        if (saved.owner !== this.requestOwner(p.target)) {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Request target mismatch" });
        }
        return saved.result as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_CREATE: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_CREATE]["params"];
        const ws = this.workspaces.find((w) => w.id === p.workspace_id);
        const inst = this.providerInstances.find((i) => i.id === p.provider_instance_id);
        if (!ws || !inst) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: "workspace or provider instance not found",
            data: { kind: "not_found" },
          });
        }
        const now = Date.now();
        const thread: Thread = {
          id: this.genId("thr"),
          workspace_id: ws.id,
          role: { kind: "user" },
          hold_auto_wake: false,
          parent_thread_id: null,
          provider_instance_id: inst.id,
          model_id: p.model_id?.trim() || undefined,
          permission_mode: p.permission_mode?.trim() || this.defaultPermissionMode(inst.id),
          provider_session_id: null,
          title: p.title?.trim() || `${driverDisplayName(inst.driver_kind)} session`,
          status: { state: "idle" },
          total_input_tokens: 0,
          total_output_tokens: 0,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.claim(p.client_request_id, { kind: "create", workspace_id: ws.id }, { state: "created", thread_id: thread.id });
        this.threads.push(thread);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "thread_upserted", thread: { ...thread } },
        });
        this.emit({
          method: NOTIF_THREAD_STATUS_CHANGED,
          params: {
            thread_id: thread.id,
            workspace_id: thread.workspace_id,
            status: thread.status,
          },
        });
        return { thread } as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_QUEUE: {
        const { thread_id, revision, action } = params as RpcMethodMap[typeof METHOD_THREAD_QUEUE]["params"];
        const thread = this.requireThread(thread_id);
        const current = this.queues.get(thread_id) ?? { revision: 0, paused: false, items: [] };
        if (action.kind === "get") return current as RpcMethodMap[M]["result"];
        if (current.revision !== revision || (action.kind === "enqueue" &&
            (thread.status.state !== "running" || thread.status.turn_id !== action.turn_id))) {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Queue or turn changed" });
        }
        const items = [...current.items];
        let paused = current.paused;
        switch (action.kind) {
          case "enqueue": items.push(action.message); break;
          case "edit": items[action.index] = { ...items[action.index]!, text: action.text, context: action.context }; break;
          case "move": items.splice(action.to, 0, items.splice(action.index, 1)[0]!); break;
          case "remove": items.splice(action.index, 1); break;
          case "pause": paused = true; break;
          case "resume": paused = false; break;
        }
        const queue = { revision: revision + 1, paused: paused && items.length > 0, items };
        if (action.kind === "enqueue") {
          this.claim(action.client_request_id, { kind: "enqueue", thread_id, turn_id: action.turn_id },
            { state: "enqueued", revision: queue.revision });
        }
        this.publishQueue(thread, queue);
        if (action.kind === "resume" && thread.status.state !== "running" && thread.status.state !== "needs_decision") {
          this.runQueueHead(thread, queue);
        }
        return queue as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_SEND_MESSAGE: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_SEND_MESSAGE]["params"];
        const thread = this.requireThread(p.thread_id);
        const trimmed = p.text.trim();
        if (!trimmed) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_PARAMS,
            message: "message text must not be empty",
          });
        }
        if (thread.status.state === "running" || thread.status.state === "needs_decision") {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `cannot send message while thread is in ${thread.status.state} state`,
            data: { kind: "invalid_state_transition" },
          });
        }

        return this.startTurn(thread, trimmed, p.context, p.client_request_id) as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_CANCEL_TURN: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_CANCEL_TURN]["params"];
        const thread = this.requireThread(p.thread_id);
        if (thread.status.state !== "running" && thread.status.state !== "needs_decision") {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: "thread has no active turn to cancel",
            data: { kind: "invalid_state_transition" },
          });
        }
        if (p.target.kind === "turn" && thread.status.turn_id !== p.target.turn_id) {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_STATE_TRANSITION, message: "Turn changed" });
        }
        this.cancelMockTurn(thread, thread.status.turn_id);
        return { ok: true } as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_DELETE: {
        const { thread_id } = params as RpcMethodMap[typeof METHOD_THREAD_DELETE]["params"];
        const thread = this.requireThread(thread_id);
        const { blocker } = threadDeletionRules(
          thread, this.queues.get(thread_id)?.items.length ?? 0, this.workerBatches,
        );
        if (blocker) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: blocker,
            data: { kind: "invalid_state_transition" },
          });
        }
        const detached_child_ids = this.threads
          .filter((t) => t.id !== thread_id && t.parent_thread_id === thread_id)
          .sort((a, b) => a.created_at_ms - b.created_at_ms || (a.id < b.id ? -1 : 1))
          .map((t) => t.id);
        this.threads = this.threads.filter((t) => t.id !== thread_id).map((t) =>
          t.parent_thread_id === thread_id ? { ...t, parent_thread_id: null } : t,
        );
        this.events = this.events.filter((event) => event.thread_id !== thread_id);
        this.queues.delete(thread_id);
        this.pendingDecisions.delete(thread_id);
        this.clearThreadTimers(thread_id);
        this.activeTurnTimers.delete(thread_id);
        const affected: WorkerBatchSummary[] = [];
        this.workerBatches = this.workerBatches
          .filter((batch) => batch.parent_thread_id !== thread_id)
          .map((batch) => {
            const next = detachWorkers(batch, new Set([thread_id]));
            if (next !== batch) affected.push(next);
            return next;
          });
        this.annotations = this.annotations.map((ann) =>
          ann.sent_thread_id === thread_id ? { ...ann, sent_thread_id: null, sent_turn_id: null } : ann,
        );
        const result = { thread_id, workspace_id: thread.workspace_id, detached_child_ids };
        this.emit({ method: NOTIF_CATALOG_CHANGED, params: { kind: "thread_removed", ...result } });
        affected.sort((a, b) => a.batch_id < b.batch_id ? -1 : 1);
        for (const batch of affected) this.publishWorkerBatch(batch);
        this.emit({ method: NOTIF_FOCUS_COUNTS_CHANGED, params: this.computeFocusCounts() });
        return result as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_MARK_READ: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_MARK_READ]["params"];
        const thread = this.requireThread(p.thread_id);
        const state = thread.status.state;
        if (state === "idle") return { outcome: "already_idle" } as RpcMethodMap[M]["result"];
        if (p.mode.kind === "visible_completion") {
          const latest = this.events.filter((e) =>
            e.thread_id === p.thread_id && e.kind === "turn_completed"
          ).at(-1);
          if (state !== "ready" || latest?.seq !== p.mode.completed_seq) {
            return { outcome: "superseded" } as RpcMethodMap[M]["result"];
          }
        }
        if (state !== "ready" && state !== "error") {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: "Cannot mark an active thread read",
            data: { kind: "invalid_state_transition" },
          });
        }
        this.setThreadStatus(thread, { state: "idle" });
        return { outcome: "marked_read" } as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_RESOLVE_APPROVAL: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_RESOLVE_APPROVAL]["params"];
        const thread = this.requireThread(p.thread_id);
        if (
          thread.status.state !== "needs_decision" ||
          thread.status.approval_id !== p.approval_id
        ) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `approval ${p.approval_id} is not the active decision for thread ${thread.id}`,
            data: { kind: "invalid_state_transition" },
          });
        }
        const turnId = thread.status.turn_id;
        const queue = this.pendingDecisions.get(thread.id) ?? [];
        const request = queue.shift();
        const decision = p.decision;
        const selected = request?.kind === "approval" && decision.decision === "select_option"
          ? request.options.find((option) => option.option_id === decision.option_id)
          : undefined;
        this.appendEvent(thread, turnId, {
          kind: "approval_resolved",
          payload: {
            approval_id: p.approval_id,
            resolution: { by: "user", decision: p.decision },
          },
        });
        const denied = selected ? isDenial(selected.kind) : decision.decision === "deny";
        this.advanceAfterDecision(thread, turnId, queue, denied);
        return { ok: true } as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_ANSWER_QUESTION: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_ANSWER_QUESTION]["params"];
        const thread = this.requireThread(p.thread_id);
        if (
          thread.status.state !== "needs_decision" ||
          thread.status.approval_id !== p.approval_id
        ) {
          throw new HarnRpcError({
            code: RPC_CODE_INVALID_STATE_TRANSITION,
            message: `question ${p.approval_id} is not the active decision for thread ${thread.id}`,
            data: { kind: "invalid_state_transition" },
          });
        }
        const turnId = thread.status.turn_id;
        const queue = this.pendingDecisions.get(thread.id) ?? [];
        const decision = queue.shift();
        const answers = { ...p.answers };
        if (decision?.kind === "question") {
          for (const question of decision.questions) {
            if (question.is_secret && question.id in answers) answers[question.id] = ["[REDACTED]"];
          }
        }
        this.appendEvent(thread, turnId, {
          kind: "question_answered",
          payload: {
            approval_id: p.approval_id,
            answers,
          },
        });
        this.advanceAfterDecision(thread, turnId, queue, false);
        return { ok: true } as RpcMethodMap[M]["result"];
      }

      case METHOD_THREAD_EVENTS: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_EVENTS]["params"];
        this.requireThread(p.thread_id);
        const { cursor } = p;
        const limit = Math.min(p.limit ?? 100, 1000);
        if (limit <= 0) {
          throw new HarnRpcError({ code: RPC_CODE_INVALID_PARAMS, message: "limit must be positive" });
        }
        const list = this.events.filter((e) => e.thread_id === p.thread_id && (
          cursor.kind === "latest" ||
          (cursor.kind === "after" ? e.seq > cursor.seq : e.seq < cursor.seq)
        ));
        const events = cursor.kind === "after" ? list.slice(0, limit) : list.slice(-limit);
        return { events, has_more: list.length > limit } as RpcMethodMap[M]["result"];
      }

      default:
        throw new HarnRpcError({
          code: RPC_CODE_INVALID_PARAMS,
          message: `unsupported method: ${String(method)}`,
        });
    }
  }

  private checkCleanWorktrees(workspaces: Workspace[]) {
    const dirty = workspaces.filter(
      (ws) => ws.vcs_kind === "git_worktree" && this.dirtyFilesByWs.get(ws.id),
    );
    if (!dirty.length) return;
    const total = dirty.reduce((sum, ws) => sum + (this.dirtyFilesByWs.get(ws.id) ?? 0), 0);
    throw new HarnRpcError({
      code: RPC_CODE_DIRTY_WORKSPACE,
      message: `${total} uncommitted or untracked file(s) across managed worktrees`,
      data: {
        kind: "dirty_workspace",
        dirty_files: total,
        dirty_workspace_ids: dirty.map((ws) => ws.id),
      },
    });
  }

  private prepareWorktree(
    p: RpcMethodMap[typeof METHOD_WORKSPACE_CREATE]["params"],
    pending: Workspace[] = [],
  ): Workspace {
    if (p.mode.kind === "existing_branch_worktree" && "parent_workspace_id" in p.mode) {
      throw new HarnRpcError({
        code: RPC_CODE_INVALID_PARAMS,
        message: "Existing branches require a top-level worktree",
      });
    }
    const parentId = p.mode.kind === "new_worktree" ? p.mode.parent_workspace_id : null;
    const { project, outcome } = this.checkWorktree({
      project_id: p.project_id,
      parent_workspace_id: parentId,
      base_ref: p.mode.base_ref,
    });
    if (outcome.kind !== "ready") {
      throw new HarnRpcError({ code: RPC_CODE_INVALID_PARAMS, message: outcome.kind });
    }
    const projectWorkspaces = [...this.workspaces, ...pending].filter((w) => w.project_id === project.id);
    const auto = p.mode.kind === "new_worktree" && p.mode.branch_name == null;
    let wsId: WorkspaceId;
    let branch: string;
    let conflict: Workspace | undefined;
    for (let attempt = 0; ; attempt++) {
      wsId = this.genId("ws");
      branch = auto
        ? `harn-${wsId.replace(/^ws_/, "").padStart(10, "0")}`
        : (p.mode.branch_name ?? "");
      if (!branch || branch.trim() !== branch) {
        throw new HarnRpcError({
          code: RPC_CODE_INVALID_PARAMS,
          message: "Invalid branch name",
        });
      }
      conflict = projectWorkspaces.find((w) => w.branch_or_change === branch);
      if (!auto || !conflict || attempt >= MAX_AUTO_BRANCH_RETRIES) break;
    }
    if (conflict) {
      throw new HarnRpcError({
        code: RPC_CODE_BRANCH_IN_USE,
        message: `Branch "${branch}" is already checked out at ${conflict.path}`,
        data: { kind: "branch_in_use", conflict_path: conflict.path },
      });
    }

    const now = Date.now();
    const slug = branch.replace(/[^a-zA-Z0-9._-]+/g, "-");
    const nextSortOrder =
      projectWorkspaces.reduce((max, w) => Math.max(max, w.sort_order), -1) + 1;
    return {
      id: wsId,
      project_id: project.id,
      parent_workspace_id: parentId ?? null,
      name: p.name?.trim() || branch,
      vcs_kind: "git_worktree",
      path: `${project.root_path}/.worktrees/${slug}-${wsId}`,
      branch_or_change: branch,
      base_ref: outcome.resolved_base_ref,
      preview_port: null,
      memory_limit_mb: 4096,
      sort_order: nextSortOrder,
      created_at_ms: now,
      updated_at_ms: now,
    };
  }

  private registerWorktree(ws: Workspace) {
    this.workspaces.push(ws);
    this.dirtyFilesByWs.set(ws.id, 0);
    this.emit({
      method: NOTIF_CATALOG_CHANGED,
      params: { kind: "workspace_upserted", workspace: { ...ws } },
    });
  }

  private checkWorktree(p: WorkspaceCreatePreflightParams): {
    project: Project;
    outcome: WorkspaceCreatePreflightResult;
  } {
    const project = this.projects.find((pr) => pr.id === p.project_id);
    const parent = this.workspaces.find((ws) => ws.id === p.parent_workspace_id);
    if (!project || (p.parent_workspace_id != null && !parent)) {
      throw new HarnRpcError({
        code: RPC_CODE_NOT_FOUND,
        message: "Project or parent workspace not found",
        data: { kind: "not_found" },
      });
    }
    if (parent && parent.project_id !== project.id) {
      throw new HarnRpcError({
        code: RPC_CODE_INVALID_PARAMS,
        message: "Parent workspace belongs to another project",
      });
    }
    if (!mockGitRepo(project.root_path))
      return { project, outcome: { kind: "not_git_repository" } };
    if (parent && parent.vcs_kind !== "git_worktree" && !mockGitRepo(parent.path)) {
      return { project, outcome: { kind: "parent_not_in_repository" } };
    }
    const base = p.base_ref ?? parent?.branch_or_change ?? project.default_base_ref;
    if (!base || base !== base.trim() || base.startsWith("-")) {
      return {
        project,
        outcome: { kind: "invalid_base_ref", base_ref: base, reason: "Invalid reference syntax" },
      };
    }
    return { project, outcome: { kind: "ready", resolved_base_ref: base } };
  }

  private listMockDir(rawPath: string | null, showHidden: boolean): FsListDirResult {
    const known = new Map<string, boolean>();
    const addDirWithAncestors = (dirPath: string, isGitRepo: boolean) => {
      const norm = normalizeMockPosixPath(dirPath);
      if (!norm.startsWith("/")) return;
      known.set(norm, Boolean(known.get(norm) || isGitRepo));
      let cur = parentMockPath(norm);
      while (cur !== null) {
        if (!known.has(cur)) known.set(cur, false);
        cur = parentMockPath(cur);
      }
    };

    for (const item of MOCK_VIRTUAL_DIRS) {
      addDirWithAncestors(item.path, item.isGitRepo);
    }
    for (const proj of this.projects) {
      addDirWithAncestors(proj.root_path, mockGitRepo(proj.root_path));
    }
    for (const ws of this.workspaces) {
      addDirWithAncestors(ws.path, ws.vcs_kind === "git_worktree" || mockGitRepo(ws.path));
    }

    const trimmed = rawPath?.trim() ?? "";
    let resolved: string;
    if (!trimmed || trimmed === "~") {
      resolved = MOCK_HOME_DIR;
    } else if (trimmed.startsWith("~/")) {
      const suffix = trimmed.slice(2).replace(/^\/+/, "");
      resolved = normalizeMockPosixPath(suffix ? `${MOCK_HOME_DIR}/${suffix}` : MOCK_HOME_DIR);
    } else if (trimmed.startsWith("/")) {
      resolved = normalizeMockPosixPath(trimmed);
    } else {
      throw new HarnRpcError({
        code: RPC_CODE_INVALID_PARAMS,
        message: `path must be an absolute path: ${trimmed}`,
      });
    }

    if (!known.has(resolved)) {
      throw new HarnRpcError({
        code: RPC_CODE_INVALID_PARAMS,
        message: `path is not accessible (${resolved}): directory not found`,
      });
    }

    const entries: FsDirEntry[] = [];
    for (const [candidate, isGit] of known.entries()) {
      if (candidate === resolved) continue;
      if (parentMockPath(candidate) !== resolved) continue;
      const name = basenameOf(candidate);
      if (!showHidden && name.startsWith(".")) continue;
      entries.push({ name, path: candidate, is_git_repo: isGit });
    }

    entries.sort((a, b) =>
      a.name.toLowerCase().localeCompare(b.name.toLowerCase()) || a.name.localeCompare(b.name),
    );

    return {
      current_path: resolved,
      parent_path: parentMockPath(resolved),
      is_git_repo: Boolean(known.get(resolved)),
      entries,
      truncated: false,
    };
  }

  private addProjectInternal(envId: EnvironmentId, p: ProjectAddParams): ProjectAddResult {
    if (!isAbsolutePath(p.root_path)) {
      throw new HarnRpcError({
        code: RPC_CODE_INVALID_PARAMS,
        message: "root_path must be a non-empty absolute filesystem path",
      });
    }
    const now = Date.now();
    const project: Project = {
      id: this.genId("proj"),
      root_workspace_id: this.genId("ws"),
      environment_id: envId,
      name: p.name?.trim() || basenameOf(p.root_path),
      root_path: p.root_path.trim(),
      default_base_ref: p.default_base_ref?.trim() || "main",
      created_at_ms: now,
      updated_at_ms: now,
    };
    this.projects.push(project);

    const ws: Workspace = {
      id: project.root_workspace_id,
      project_id: project.id,
      parent_workspace_id: null,
      name: project.name,
      vcs_kind: "project_folder",
      path: project.root_path,
      branch_or_change: mockGitRepo(project.root_path) ? "main" : "local",
      base_ref: project.default_base_ref,
      preview_port: null,
      memory_limit_mb: 4096,
      sort_order: 0,
      created_at_ms: now,
      updated_at_ms: now,
    };
    this.workspaces.push(ws);
    this.dirtyFilesByWs.set(ws.id, 0);

    let defaultThread: Thread | null = null;
    const defaultProvider = this.providerInstances[0];
    if (defaultProvider) {
      defaultThread = {
        id: this.genId("thr"),
        workspace_id: ws.id,
        role: { kind: "user" },
        hold_auto_wake: false,
        parent_thread_id: null,
        provider_instance_id: defaultProvider.id,
        model_id: "gpt-5.4",
        permission_mode: this.defaultPermissionMode(defaultProvider.id),
        provider_session_id: null,
        title: "Session 1",
        status: { state: "idle" },
        total_input_tokens: 0,
        total_output_tokens: 0,
        created_at_ms: now,
        updated_at_ms: now,
      };
      this.threads.push(defaultThread);
    }
    this.emit({
      method: NOTIF_CATALOG_CHANGED,
      params: { kind: "project_upserted", project: { ...project } },
    });
    this.emit({
      method: NOTIF_CATALOG_CHANGED,
      params: { kind: "workspace_upserted", workspace: { ...ws } },
    });
    if (defaultThread) {
      this.emit({
        method: NOTIF_CATALOG_CHANGED,
        params: { kind: "thread_upserted", thread: { ...defaultThread } },
      });
    }
    return { project, workspace: ws };
  }

  private advanceAfterDecision(
    thread: Thread,
    turnId: TurnId,
    queue: QueuedDecision[],
    wasDenied: boolean,
  ): void {
    const nextItem = queue[0];
    if (nextItem) {
      this.exposeDecisionItem(thread, turnId, nextItem);
      return;
    }

    this.pendingDecisions.delete(thread.id);
    this.setThreadStatus(thread, { state: "running", turn_id: turnId });

    const step = (delay: number, fn: () => void) => this.scheduleForThread(thread.id, delay, fn);
    const d = this.streamDelayMs;

    if (wasDenied) {
      const msgId = this.genId("msg");
      step(d, () => {
        this.appendEvent(thread, turnId, {
          kind: "assistant_message",
          payload: {
            item_id: msgId,
            text: "Understood. I skipped that command after your denial and kept the workspace untouched. Let me know if you want a read-only check instead.",
            phase: "final_answer",
          },
        });
        this.appendEvent(thread, turnId, {
          kind: "turn_completed",
          payload: { turn_id: turnId, duration_ms: 920 },
        });
        this.setThreadStatus(thread, { state: "ready" });
      });
      return;
    }

    const toolId = this.genId("tc");
    const msgId = this.genId("msg");
    step(d, () => {
      this.appendEvent(thread, turnId, {
        kind: "tool_call",
        payload: {
          tool_call_id: toolId,
          kind: "command_execution",
          input: {
            kind: "command",
            command: "cargo test -p harn-daemon auth_pkce -- --nocapture",
          },
        },
      });
    });
    step(d * 2, () => {
      this.appendEvent(thread, turnId, {
        kind: "tool_result",
        payload: {
          tool_call_id: toolId,
          kind: "command_execution",
          status: "completed",
          output: "running 4 tests\ntest auth::pkce_verifier_roundtrip ... ok\ntest auth::missing_bearer_maps_invalid_params ... ok\ntest result: ok. 4 passed; 0 failed",
          exit_code: 0,
          duration_ms: 1180,
        },
      });
    });
    step(d * 3, () => {
      this.appendEvent(thread, turnId, {
        kind: "assistant_message",
        payload: {
          item_id: msgId,
          text: "All 4 `auth_pkce` tests passed with zero warnings. `AuthError::MissingBearer` now maps deterministically to `RPC_CODE_INVALID_PARAMS` while keeping internal typed context.",
          phase: "final_answer",
        },
      });
      this.recordMockUsage(thread, turnId, 1840, 412, 16_450, 128_000);
      this.appendEvent(thread, turnId, {
        kind: "turn_completed",
        payload: { turn_id: turnId, duration_ms: 2140 },
      });
      this.setThreadStatus(thread, { state: "ready" });
    });
  }

  private simulateTurnStream(thread: Thread, turnId: TurnId, promptText: string): void {
    const d = this.streamDelayMs;
    const step = (delay: number, fn: () => void) => this.scheduleForThread(thread.id, delay, fn);
    const reasonId = this.genId("rsn");
    const msgId = this.genId("msg");
    const lower = promptText.toLowerCase();
    const emitDelta = (delta: StreamDelta) => {
      this.emit({
        method: NOTIF_THREAD_STREAM_DELTA,
        params: {
          thread_id: thread.id,
          workspace_id: thread.workspace_id,
          turn_id: turnId,
          created_at_ms: Date.now(),
          delta,
        },
      });
    };

    step(d, () => {
      emitDelta({
        kind: "reasoning",
        item_id: reasonId,
        summary_index: 0,
        delta: "Inspecting workspace diff and checking Gate 1 protocol contracts...",
      });
    });

    step(d * 2, () => {
      this.appendEvent(thread, turnId, {
        kind: "reasoning",
        payload: {
          item_id: reasonId,
          summary_parts: [
            "Inspected workspace files and Gate 1 protocol types. Verified zero hand-written protocol drift.",
          ],
          duration_ms: d > 0 ? d : undefined,
        },
      });
    });

    // Trigger a mixed required/optional constrained ACP-style form
    if (lower.includes("form") || lower.includes("表单")) {
      const approvalId = this.genId("q_form");
      const item: QueuedDecision = {
        kind: "question",
        approvalId,
        toolCallId: null,
        message: "Configure staging migration parameters before running checks.",
        questions: [
          {
            id: "password",
            header: "Password",
            question: "Enter the staging migration password",
            options: [],
            allow_other: true,
            allow_multiple: false,
            is_secret: true,
            required: true,
            constraint: { kind: "text", min_length: 2, max_length: 8 },
          },
          {
            id: "count",
            header: "Retry count",
            question: "How many times should transient failures retry?",
            options: [],
            allow_other: true,
            allow_multiple: false,
            is_secret: false,
            required: true,
            constraint: { kind: "integer", min: 1, max: 3 },
          },
          {
            id: "ratio",
            header: "Sample ratio",
            question: "Fraction of traffic to mirror during dry run",
            options: [],
            allow_other: true,
            allow_multiple: false,
            is_secret: false,
            required: false,
            constraint: { kind: "number", min: 0.5, max: 1.5 },
          },
          {
            id: "tags",
            header: "Tags",
            question: "Select labels to attach to this migration run",
            options: [
              { label: "red" },
              { label: "blue" },
              { label: "green" },
            ],
            allow_other: false,
            allow_multiple: true,
            is_secret: false,
            required: false,
            constraint: { kind: "selection", min_items: 2, max_items: 2 },
          },
        ],
      };
      step(d * 3, () => {
        this.pendingDecisions.set(thread.id, [item]);
        this.exposeDecisionItem(thread, turnId, item);
      });
      return;
    }

    // Trigger a multi-question clarification flow when user asks to clarify
    if (lower.includes("clarify") || lower.includes("多题")) {
      const approvalId = this.genId("q_multi");
      const item: QueuedDecision = {
        kind: "question",
        approvalId,
        toolCallId: null,
        questions: [
          {
            id: "deploy_mode",
            header: "Deploy mode",
            question: "How should we roll out the updated `question_dock` handler?",
            options: [
              {
                label: "Canary rollout",
                description: "Deploy to 10% traffic first and monitor error rates.",
              },
              {
                label: "Full rollout",
                description: "Switch all instances immediately after checks pass.",
              },
            ],
            allow_other: true,
            allow_multiple: false,
            is_secret: false,
          },
          {
            id: "checks",
            header: "Verification",
            question: "Which checks should run before switching traffic?",
            options: [
              {
                label: "Typecheck",
                description: "Verify strict TypeScript bindings across `apps/web`.",
              },
              {
                label: "Unit tests",
                description: "Run Vitest suites for stage projection and controls.",
              },
              {
                label: "Smoke E2E",
                description: "Exercise approval and multi-question paths in a browser.",
              },
            ],
            allow_other: true,
            allow_multiple: true,
            is_secret: false,
          },
          {
            id: "token",
            header: "API token",
            question: "Enter the optional staging verification token",
            options: [],
            allow_other: true,
            allow_multiple: false,
            is_secret: true,
          },
        ],
      };
      step(d * 3, () => {
        this.pendingDecisions.set(thread.id, [item]);
        this.exposeDecisionItem(thread, turnId, item);
      });
      return;
    }

    // Trigger an approval flow if user asks to run/test/migrate
    if (lower.includes("test") || lower.includes("run") || lower.includes("审批")) {
      const approvalId = this.genId("apr");
      const item: QueuedDecision = {
        kind: "approval",
        approvalId,
        toolCallId: this.genId("tc"),
        action: {
          kind: "command_execution",
          command: "cargo test --workspace -- --nocapture",
          cwd: this.workspaces.find((w) => w.id === thread.workspace_id)?.path ?? null,
          reason: "Run workspace test suite to validate changes",
        },
        options: [
          { option_id: "accept", label: "Allow once", kind: "allow_once" },
          { option_id: "acceptForSession", label: "Allow for session", kind: "allow_session" },
          { option_id: "decline", label: "Deny", kind: "deny_once" },
        ],
      };
      step(d * 3, () => {
        this.pendingDecisions.set(thread.id, [item]);
        this.exposeDecisionItem(thread, turnId, item);
      });
      return;
    }

    // Stream delta chunks then complete cleanly
    const chunk1 = "I reviewed your request against the current worktree state. ";
    const chunk2 = "The relevant types in `apps/web/src/generated/protocol.ts` and daemon handlers are aligned; ";
    const chunk3 = "no breaking drift was detected.";

    step(d * 3, () => {
      emitDelta({
        kind: "assistant_message",
        item_id: msgId,
        delta: chunk1,
        phase: "final_answer",
      });
    });
    step(d * 4, () => {
      emitDelta({
        kind: "assistant_message",
        item_id: msgId,
        delta: chunk2,
        phase: "final_answer",
      });
    });
    step(d * 5, () => {
      this.appendEvent(thread, turnId, {
        kind: "assistant_message",
        payload: {
          item_id: msgId,
          text: chunk1 + chunk2 + chunk3,
          phase: "final_answer",
        },
      });
      this.recordMockUsage(thread, turnId, 980, 260, 15_200, 128_000);
      this.appendEvent(thread, turnId, {
        kind: "turn_completed",
        payload: { turn_id: turnId, duration_ms: 1340 },
      });
      this.setThreadStatus(thread, { state: "ready" });
    });
  }

  private exposeDecisionItem(thread: Thread, turnId: TurnId, item: QueuedDecision): void {
    if (item.kind === "approval") {
      this.appendEvent(thread, turnId, {
        kind: "approval_requested",
        payload: {
          approval_id: item.approvalId,
          tool_call_id: item.toolCallId ?? undefined,
          action: item.action,
          options: item.options,
        },
      });
    } else {
      this.appendEvent(thread, turnId, {
        kind: "question_asked",
        payload: {
          approval_id: item.approvalId,
          tool_call_id: item.toolCallId ?? undefined,
          message: item.message,
          is_blocking: true,
          questions: item.questions,
        },
      });
    }
    this.setThreadStatus(thread, {
      state: "needs_decision",
      turn_id: turnId,
      approval_id: item.approvalId,
    });
  }

  private recordMockUsage(
    thread: Thread,
    turnId: TurnId,
    inDelta: number,
    outDelta: number,
    ctxUsed: number,
    ctxWindow: number,
  ): void {
    const current = this.requireThread(thread.id);
    current.total_input_tokens += inDelta;
    current.total_output_tokens += outDelta;
    this.appendEvent(current, turnId, {
      kind: "usage_reported",
      payload: {
        usage: {
          scope: "incremental",
          input_tokens: inDelta,
          output_tokens: outDelta,
          context_used_tokens: ctxUsed,
          context_window_tokens: ctxWindow,
        },
        delta_input_tokens: inDelta,
        delta_output_tokens: outDelta,
      },
    });
  }

  private startTurn(thread: Thread, text: string, context?: PromptContext, requestId?: string, batch?: MockBatch) {
    const turnId = batch?.pending?.turn_id ?? this.genId("turn");
    if (!batch) this.claim(requestId, { kind: "send_message", thread_id: thread.id }, { state: "launching", turn_id: turnId });
    const seq = this.appendEvent(thread, turnId, {
      kind: "user_message",
      payload: { text, context, client_request_id: requestId },
    });
    if (batch?.pending) {
      batch.receipt = { state: "persisted", turn_id: turnId, event_seq: seq };
      batch.pending.state = "persisted";
      batch.pending.event_seq = seq;
    }
    const receipt = requestId && this.receipts.get(requestId);
    if (receipt) receipt.result = { state: "persisted", turn_id: turnId, event_seq: seq };
    this.appendEvent(thread, turnId, {
      kind: "turn_started",
      payload: { turn_id: turnId },
    });
    this.setThreadStatus(thread, { state: "running", turn_id: turnId });
    this.simulateTurnStream(thread, turnId, text);
    return { turn_id: turnId, event_seq: seq };
  }

  private publishQueue(thread: Thread, queue: ThreadQueue) {
    this.queues.set(thread.id, queue);
    this.emit({
      method: NOTIF_THREAD_QUEUE_CHANGED,
      params: { thread_id: thread.id, workspace_id: thread.workspace_id, queue },
    });
  }

  private cancelMockTurn(thread: Thread, turnId: TurnId) {
    this.clearThreadTimers(thread.id);
    this.pendingDecisions.delete(thread.id);
    this.appendEvent(thread, turnId, {
      kind: "turn_cancelled",
      payload: { turn_id: turnId, duration_ms: 420 },
    });
    this.setThreadStatus(thread, { state: "idle" });
  }

  private setWorkerHold(parent: Thread, hold: boolean) {
    parent.hold_auto_wake = hold;
    parent.updated_at_ms = Date.now();
    this.emit({
      method: NOTIF_CATALOG_CHANGED,
      params: {
        kind: "thread_hold_auto_wake_updated", thread_id: parent.id, workspace_id: parent.workspace_id,
        hold_auto_wake: hold, updated_at_ms: parent.updated_at_ms,
      },
    });
  }

  private updateWorkerRuns(
    parentId: ThreadId,
    update: (run: WorkerRunSummary, batch: WorkerBatchSummary) => WorkerRunSummary,
  ) {
    this.workerBatches.forEach((batch, index) => {
      if (batch.parent_thread_id !== parentId) return;
      const runs = batch.runs.map((run) => update(run, batch));
      if (runs.every((run, i) => run === batch.runs[i])) return;
      const updated = { ...batch, runs };
      this.workerBatches[index] = updated;
      this.publishWorkerBatch(updated);
    });
  }

  private publishWorkerBatch(batch: WorkerBatchSummary) {
    this.emit({
      method: NOTIF_WORKER_BATCH_CHANGED,
      params: { parent_thread_id: batch.parent_thread_id, workspace_id: batch.workspace_id, batch },
    });
  }

  private runQueueHead(thread: Thread, queue: ThreadQueue) {
    const [head, ...items] = queue.items;
    if (!head || queue.paused) return;
    this.publishQueue(thread, { revision: queue.revision + 1, items, paused: false });
    this.startTurn(thread, head.text, head.context);
  }

  private setThreadStatus(thread: Thread, next: ThreadStatus): void {
    const current = this.requireThread(thread.id);
    current.status = next;
    current.updated_at_ms = Date.now();
    this.emit({
      method: NOTIF_THREAD_STATUS_CHANGED,
      params: {
        thread_id: current.id,
        workspace_id: current.workspace_id,
        status: next,
      },
    });
    this.emit({
      method: NOTIF_FOCUS_COUNTS_CHANGED,
      params: this.computeFocusCounts(),
    });
    const queue = this.queues.get(current.id);
    if (queue?.items.length && !queue.paused) {
      if (next.state === "ready") this.runQueueHead(current, queue);
      if (next.state === "error" || next.state === "idle") {
        this.publishQueue(current, { ...queue, revision: queue.revision + 1, paused: true });
      }
    }
  }

  private appendEvent(
    thread: Thread,
    turnId: TurnId | null,
    body: EventPayload,
    createdAtMs = Date.now(),
  ): EventSeq {
    const seq = this.nextSeq++;
    const ev: ThreadEvent = {
      seq,
      thread_id: thread.id,
      turn_id: turnId,
      created_at_ms: createdAtMs,
      ...body,
    };
    this.events.push(ev);
    this.emit({
      method: NOTIF_EVENT_APPENDED,
      params: {
        ...ev,
        workspace_id: thread.workspace_id,
      },
    });
    return seq;
  }

  private computeFocusCounts(): FocusCounts {
    let needs_decision = 0;
    let ready = 0;
    let error = 0;
    for (const t of this.threads) {
      if (t.status.state === "needs_decision") needs_decision++;
      else if (t.status.state === "ready") ready++;
      else if (t.status.state === "error") error++;
    }
    return { needs_decision, ready, error };
  }

  private emit(event: RpcNotificationEvent): void {
    for (const listener of this.listeners) {
      listener(event);
    }
  }

  private requireWorkspace(workspaceId: WorkspaceId): Workspace {
    const ws = this.workspaces.find((w) => w.id === workspaceId);
    if (!ws) {
      throw new HarnRpcError({
        code: RPC_CODE_NOT_FOUND,
        message: `workspace not found: ${workspaceId}`,
        data: { kind: "not_found" },
      });
    }
    return ws;
  }

  private defaultPermissionMode(id: ProviderInstanceId): string | undefined {
    const health = this.providerHealth.get(id);
    return health?.state === "healthy" ? health.default_permission_mode ?? undefined : undefined;
  }

  private handoffPermissionMode(provider: ProviderInstance): string | undefined {
    const health = this.providerHealth.get(provider.id);
    if (health?.state === "healthy") {
      const preferred = provider.driver_kind === "codex" ? "read-only" : "default";
      if (health.allowed_permission_modes.some((mode) => mode.id === preferred)) {
        return preferred;
      }
    }
    return this.defaultPermissionMode(provider.id);
  }

  private requireThread(threadId: ThreadId): Thread {
    const t = this.threads.find((th) => th.id === threadId);
    if (!t) {
      throw new HarnRpcError({
        code: RPC_CODE_NOT_FOUND,
        message: `thread not found: ${threadId}`,
        data: { kind: "not_found" },
      });
    }
    return t;
  }

  private scheduleForThread(threadId: ThreadId, delayMs: number, fn: () => void): void {
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      this.activeTurnTimers.get(threadId)?.delete(timer);
      fn();
    }, delayMs);
    this.timers.add(timer);
    let bucket = this.activeTurnTimers.get(threadId);
    if (!bucket) {
      bucket = new Set();
      this.activeTurnTimers.set(threadId, bucket);
    }
    bucket.add(timer);
  }

  private purgeRemovedWorkspaces(workspaceIds: readonly WorkspaceId[]): void {
    const removedSet = new Set(workspaceIds);
    for (let i = this.workspaces.length - 1; i >= 0; i--) {
      const ws = this.workspaces[i];
      if (ws && removedSet.has(ws.id)) {
        this.workspaces.splice(i, 1);
      }
    }
    for (const id of removedSet) {
      this.dirtyFilesByWs.delete(id);
    }
    const removedThreadIds = new Set<ThreadId>();
    for (let i = this.threads.length - 1; i >= 0; i--) {
      const thr = this.threads[i];
      if (thr && removedSet.has(thr.workspace_id)) {
        removedThreadIds.add(thr.id);
        this.clearThreadTimers(thr.id);
        this.pendingDecisions.delete(thr.id);
        this.threads.splice(i, 1);
      }
    }
    this.threads = this.threads.map((t) => t.parent_thread_id != null && removedThreadIds.has(t.parent_thread_id)
      ? { ...t, parent_thread_id: null } : t);
    this.workerBatches = this.workerBatches.filter((b) => !removedThreadIds.has(b.parent_thread_id))
      .map((batch) => {
        const detached = detachWorkers(batch, removedThreadIds, removedSet);
        if (detached === batch) return batch;
        const runs = detached.runs.map((run): WorkerRunSummary =>
          run.worker_thread_id == null && run.status.state === "running" ? {
            ...run, status: {
              state: "settled", settled_at_ms: Date.now(), delivery: { state: "pending" },
              outcome: { kind: "cancelled", reason: "workspace_removed" },
            },
          } : run);
        const updated = { ...detached, runs };
        this.publishWorkerBatch(updated);
        return updated;
      });
    for (let i = this.events.length - 1; i >= 0; i--) {
      const ev = this.events[i];
      if (ev && removedThreadIds.has(ev.thread_id)) {
        this.events.splice(i, 1);
      }
    }
    for (let i = this.annotations.length - 1; i >= 0; i--) {
      const ann = this.annotations[i];
      if (ann && removedSet.has(ann.workspace_id)) {
        this.detachOnNextSendIds.delete(ann.id);
        this.annotations.splice(i, 1);
      }
    }
  }

  private clearThreadTimers(threadId: ThreadId): void {
    const bucket = this.activeTurnTimers.get(threadId);
    if (!bucket) return;
    for (const timer of bucket) {
      clearTimeout(timer);
      this.timers.delete(timer);
    }
    bucket.clear();
  }

  private latestSeq(): EventSeq {
    return Math.max(0, this.nextSeq - 1);
  }

  private genId(prefix: string): string {
    return `${prefix}_${++this.nextIdCounter}`;
  }

  private buildExtensions(): WorkbenchExtensions {
    return {
      listEnvironments: async () => [...this.environments],
      listSshCandidates: async () => [...this.sshCandidates],
      connectSshHost: async (aliasOrSpec, onStage) => {
        const cleanAlias = aliasOrSpec.replace(/^.*@/, "").replace(/:.*$/, "").split(".")[0] || aliasOrSpec;
        const candidate = this.sshCandidates.find((c) => c.alias === cleanAlias);
        const stages = [
          "SSH handshake & ControlMaster multiplex",
          "Probe uname -m & ~/.harn/bin/harnd SHA-256",
          "Stream static harnd binary (glibc 2.28+) & chmod +x",
          "Start remote harnd & forward Unix socket (-L)",
        ];

        for (let i = 0; i < stages.length; i++) {
          onStage?.(i, stages[i] ?? "");
          await this.sleep(this.streamDelayMs > 0 ? 280 : 0);
          if (candidate?.simulateFailure && i === 2) {
            throw new HarnRpcError({
              code: RPC_CODE_SSH_BOOTSTRAP_FAILED,
              message: `SSH bootstrap failed at stage upload_harnd on ${cleanAlias}`,
              data: {
                kind: "ssh_bootstrap_failed",
                stage: "upload_harnd",
                stderr:
                  "write ~/.harn/bin/harnd-0.1.0-x86_64: No space left on device (run `ssh legacy-box df -h ~`)",
              },
            });
          }
        }

        const envId = `ssh:${cleanAlias}`;
        const existing = this.environments.find((e) => e.id === envId);
        if (existing) {
          existing.status = "online";
          return existing;
        }

        const env: EnvironmentInfo = {
          id: envId,
          kind: "ssh",
          label: `ssh:${cleanAlias}`,
          sshAlias: cleanAlias,
          hostSummary: candidate?.hostSpec ?? aliasOrSpec,
          arch: candidate?.archHint ?? "aarch64",
          harndVersion: "0.1.0",
          status: "online",
        };
        this.environments.push(env);
        if (candidate) {
          candidate.connected = true;
        }

        const now = Date.now();
        const proj: Project = {
          id: this.genId("proj"),
          root_workspace_id: this.genId("ws"),
          environment_id: env.id,
          name: cleanAlias === "gpu-train-01" ? "train-pipeline" : "remote-service",
          root_path: `/srv/repos/${cleanAlias === "gpu-train-01" ? "train-pipeline" : "remote-service"}`,
          default_base_ref: "main",
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.projects.push(proj);

        const ws: Workspace = {
          id: proj.root_workspace_id,
          project_id: proj.id,
          parent_workspace_id: null,
          name: proj.name,
          vcs_kind: "project_folder",
          path: proj.root_path,
          branch_or_change: "main",
          base_ref: "main",
          preview_port: null,
          memory_limit_mb: 8192,
          sort_order: 0,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.workspaces.push(ws);
        this.dirtyFilesByWs.set(ws.id, 0);

        const thr: Thread = {
          id: this.genId("thr"),
          workspace_id: ws.id,
          role: { kind: "user" },
          hold_auto_wake: false,
          parent_thread_id: null,
          provider_instance_id: "prov_codex_work",
          model_id: "gpt-5.4",
          permission_mode: this.defaultPermissionMode("prov_codex_work"),
          provider_session_id: null,
          title: "Remote setup",
          status: { state: "idle" },
          total_input_tokens: 0,
          total_output_tokens: 0,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.threads.push(thr);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "project_upserted", project: { ...proj } },
        });
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "workspace_upserted", workspace: { ...ws } },
        });
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "thread_upserted", thread: { ...thr } },
        });
        return env;
      },

      setEnvironmentStatus: async (envId, status) => {
        const env = this.environments.find((e) => e.id === envId);
        if (!env) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `environment not found: ${envId}`,
            data: { kind: "not_found" },
          });
        }
        env.status = status;
        return { ...env };
      },

      addProjectToEnvironment: async (envId, params) => this.addProjectInternal(envId, params),

      handOffThread: async (req: HandOffRequest): Promise<HandOffOutcome> => {
        const src = this.requireThread(req.sourceThreadId);
        const srcWs = this.workspaces.find((w) => w.id === src.workspace_id);
        const targetProvider = this.providerInstances.find(
          (p) => p.id === req.targetProviderInstanceId,
        );
        if (!srcWs || !targetProvider) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: "source workspace or target provider not found",
            data: { kind: "not_found" },
          });
        }

        let targetWs = srcWs;
        if (req.destination === "new_child_worktree") {
          const branch = req.childBranchName?.trim() || `${srcWs.branch_or_change}-handoff`;
          const created = await this.call(METHOD_WORKSPACE_CREATE, {
            project_id: srcWs.project_id,
            name: null,
            mode: {
              kind: "new_worktree",
              branch_name: branch,
              base_ref: srcWs.branch_or_change,
              parent_workspace_id: srcWs.id,
            },
          });
          targetWs = created.workspace;
        }

        // Strict permission safety invariant: NEVER inherit elevated/auto modes on handoff
        const effectivePermissionMode = this.handoffPermissionMode(targetProvider);
        const health = this.providerHealth.get(targetProvider.id);
        const defaultModel = health?.state === "healthy" ? health.models.find((m) => m.is_default) : undefined;
        const downgradedFrom =
          src.permission_mode !== effectivePermissionMode ? src.permission_mode ?? undefined : undefined;

        const now = Date.now();
        const handoffId = this.genId("ho");
        const snapshotPath = `~/.harn/snapshots/${handoffId}.md`;
        const newThread: Thread = {
          id: this.genId("thr"),
          workspace_id: targetWs.id,
          role: { kind: "user" },
          hold_auto_wake: false,
          parent_thread_id: this.threads.some((t) => t.id === src.id) ? src.id : null,
          provider_instance_id: targetProvider.id,
          model_id: req.targetModelId ?? defaultModel?.id,
          permission_mode: effectivePermissionMode,
          provider_session_id: null,
          title: `Hand Off · ${src.title}`,
          status: { state: "idle" },
          total_input_tokens: 0,
          total_output_tokens: 0,
          created_at_ms: now,
          updated_at_ms: now,
        };
        this.threads.push(newThread);
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "thread_upserted", thread: { ...newThread } },
        });
        this.appendEvent(newThread, null, {
          kind: "handoff_in",
          payload: {
            source_thread_title: src.title,
            snapshot_path: snapshotPath,
            downgraded_permission_mode: effectivePermissionMode,
            summary:
              req.instruction.trim() ||
              `Continued from "${src.title}" on branch ${srcWs.branch_or_change}. Read-only transcript saved to ${snapshotPath}.`,
          },
        });
        this.setThreadStatus(newThread, { state: "idle" });

        return {
          thread: newThread,
          workspace: targetWs,
          snapshotPath,
          effectivePermissionMode,
          downgradedFrom,
        };
      },

      setWorkspaceMemoryLimit: async (workspaceId: WorkspaceId, limitMb: number) => {
        const ws = this.workspaces.find((w) => w.id === workspaceId);
        if (!ws) {
          throw new HarnRpcError({
            code: RPC_CODE_NOT_FOUND,
            message: `workspace not found: ${workspaceId}`,
            data: { kind: "not_found" },
          });
        }
        ws.memory_limit_mb = limitMb;
        this.emit({
          method: NOTIF_CATALOG_CHANGED,
          params: { kind: "workspace_upserted", workspace: { ...ws } },
        });
        return { ...ws };
      },

      runAuxShellCommand: async (workspaceId: WorkspaceId, command: string) => {
        const ws = this.workspaces.find((w) => w.id === workspaceId);
        const trimmed = command.trim();
        if (trimmed === "git status" || trimmed === "git status -sb") {
          return `## ${ws?.branch_or_change ?? "main"}...origin/${ws?.base_ref ?? "main"}\n M crates/harn-daemon/src/rpc.rs\n M apps/web/src/rpc/wsTransport.ts`;
        }
        if (trimmed === "pwd") {
          return ws?.path ?? "/home/demo/Code/Rust/harn";
        }
        if (trimmed.startsWith("codex login")) {
          return "Browser OAuth flow started for isolated CODEX_HOME. Authentication persisted.";
        }
        return `[aux-shell] executed \`${trimmed}\` in ${ws?.path ?? "."} (exit 0)`;
      },
    };
  }

  private sleep(ms: number): Promise<void> {
    if (ms <= 0) return Promise.resolve();
    return new Promise((resolve) => {
      const t = setTimeout(() => {
        this.timers.delete(t);
        resolve();
      }, ms);
      this.timers.add(t);
    });
  }

}

const MAX_AUTO_BRANCH_RETRIES = 8;
/** Models a stable committed parent HEAD for isolated mock dispatch. */
const MOCK_HEAD_OID = "a".repeat(40);

function mockGitRepo(path: string): boolean {
  const normalized = normalizeMockPosixPath(path);
  return MOCK_VIRTUAL_DIRS.some((dir) => dir.path === normalized && dir.isGitRepo);
}

function checkSnapshot(expected: WorkspaceId[], actual: WorkspaceId[]) {
  if (!Array.isArray(expected)) {
    throw new HarnRpcError({
      code: RPC_CODE_INVALID_PARAMS,
      message: "Workspace snapshot required",
    });
  }
  if (!sameWorkspaceIds(expected, actual)) {
    throw new HarnRpcError({
      code: RPC_CODE_WORKSPACES_CHANGED,
      message: "Workspaces changed. Review the updated list and try again.",
      data: { kind: "workspaces_changed", actual_workspace_ids: actual },
    });
  }
}
