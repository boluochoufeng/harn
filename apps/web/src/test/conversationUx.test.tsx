import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import * as contextRing from "@/components/stage/ContextRing";
import * as stageHeader from "@/components/stage/StageHeader";
import * as stageConfig from "@/components/stage/useStageComposerConfig";
import * as feedback from "@/hooks/useCopyFeedback";
import App from "@/App";
import { brief, dispatched, wake, workerBatch } from "./workerFixtures";
import { MarkdownContent } from "@/components/ui/MarkdownContent";
import {
  METHOD_ANNOTATION_LIST,
  METHOD_ANNOTATION_SEND_BATCH,
  METHOD_PROJECT_LIST,
  METHOD_PROVIDER_LIST_INSTANCES,
  METHOD_PROVIDER_PROBE_HEALTH,
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_STATUS,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  METHOD_THREAD_CANCEL_TURN,
  METHOD_THREAD_RECONCILE_REQUEST,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_LIST,
  METHOD_THREAD_MARK_READ,
  METHOD_THREAD_SEND_MESSAGE,
  METHOD_WORKER_CANCEL,
  METHOD_WORKER_STATUS,
  METHOD_WORKER_STOP_ALL,
  METHOD_WORKER_WAKE_NOW,
  METHOD_WORKSPACE_DIFF,
  METHOD_WORKSPACE_LIST,
  NOTIF_CATALOG_CHANGED,
  NOTIF_CATALOG_SNAPSHOT,
  NOTIF_EVENT_APPENDED,
  NOTIF_THREAD_QUEUE_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  NOTIF_WORKER_BATCH_CHANGED,
  NOTIF_THREAD_STREAM_DELTA,
  NOTIF_THREAD_STREAM_SNAPSHOT,
  RPC_CODE_INTERNAL_ERROR,
  type DiffAnnotation,
  type EventPayload,
  type PlanStep,
  type Project,
  type ProviderInstance,
  type Thread,
  type ThreadEvent,
  type ThreadId,
  type ToolCallInput,
  type ToolCallKind,
  type TurnId,
  type WorkerBatchSummary,
  type Workspace,
  type WorkspaceDiffResult,
} from "@/generated/protocol";
import {
  HarnRpcError,
  MockTransport,
  type RpcMethodMap,
  type RpcMethodName,
  type RpcNotificationEvent,
  type RpcTransport,
} from "@/rpc";

class Phase1TestTransport implements RpcTransport {
  readonly mode = "websocket" as const;
  readonly endpoint = "ws://localhost:5173/ws";
  readonly sentMessages: { thread_id: string; text: string }[] = [];
  readonly receipts: RpcMethodMap[typeof METHOD_THREAD_MARK_READ]["params"][] = [];

  historicalBatches: WorkerBatchSummary[] = [];
  private projects: Project[];
  private workspaces: Workspace[];
  private instances: ProviderInstance[];
  private threads: Thread[];
  private events: ThreadEvent[];
  private diffsByWs: Record<string, WorkspaceDiffResult>;
  private annotationsByWs: Record<string, DiffAnnotation[]>;
  private seq: number;
  private listeners = new Set<(event: RpcNotificationEvent) => void>();

  private deferredCreateGate: Promise<void> | null = null;
  private deferredSendGate: Promise<void> | null = null;
  private deferredEventsSecondPageGate: Promise<void> | null = null;
  private maxEventsPerPage = 200;
  lastSendId?: string;
  private closedSocket = false;
  private nextSendBehavior:
    | "ok"
    | "ok_without_broadcast"
    | "fail_before_persist"
    | "fail_after_persist"
    | "fail_after_persist_response_first"
    | "disconnect_after_persist"
    | "disconnect_before_persist"
    | "disconnect_during_cold_launch" = "ok";
  private closeListeners = new Set<(reason: string) => void>();
  private diffErrorsByWs: Record<string, HarnRpcError> = {};
  private deferredDiffByWs = new Map<string, Promise<void>>();

  constructor(opts: {
    projects: Project[];
    workspaces: Workspace[];
    instances: ProviderInstance[];
    threads: Thread[];
    events?: ThreadEvent[];
    diffsByWs?: Record<string, WorkspaceDiffResult>;
    annotationsByWs?: Record<string, DiffAnnotation[]>;
  }) {
    this.projects = [...opts.projects];
    this.workspaces = [...opts.workspaces];
    this.instances = [...opts.instances];
    this.threads = [...opts.threads];
    this.events = [...(opts.events ?? [])];
    this.diffsByWs = { ...(opts.diffsByWs ?? {}) };
    this.annotationsByWs = { ...(opts.annotationsByWs ?? {}) };
    this.seq = this.events.reduce((m, e) => Math.max(m, e.seq), 0);
  }

  deferNextCreate(gate: Promise<void>): void {
    this.deferredCreateGate = gate;
  }

  deferNextSend(gate: Promise<void>): void {
    this.deferredSendGate = gate;
  }

  setNextSendBehavior(
    mode:
      | "ok"
      | "ok_without_broadcast"
      | "fail_before_persist"
      | "fail_after_persist"
      | "fail_after_persist_response_first"
      | "disconnect_after_persist"
      | "disconnect_before_persist"
      | "disconnect_during_cold_launch",
  ): void {
    this.nextSendBehavior = mode;
  }

  reopenSocket(): void {
    this.closedSocket = false;
  }

  setMaxEventsPerPage(limit: number): void {
    this.maxEventsPerPage = limit;
  }

  deferSecondEventsPage(gate: Promise<void>): void {
    this.deferredEventsSecondPageGate = gate;
  }

  setDiffError(wsId: string, err: HarnRpcError | null): void {
    if (err) this.diffErrorsByWs[wsId] = err;
    else delete this.diffErrorsByWs[wsId];
  }

  deferNextDiff(wsId: string, gate: Promise<void>): void {
    this.deferredDiffByWs.set(wsId, gate);
  }

  simulateDisconnect(reason = "socket closed"): void {
    for (const l of this.closeListeners) l(reason);
  }

  pushThreadStatus(threadId: string, status: Thread["status"]): void {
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

  onClose(listener: (reason: string) => void): () => void {
    this.closeListeners.add(listener);
    return () => this.closeListeners.delete(listener);
  }

  emitEvent(
    ev: { thread_id: ThreadId; turn_id?: TurnId | null; created_at_ms: number } & EventPayload,
  ): ThreadEvent {
    const full: ThreadEvent = { ...ev, seq: ++this.seq };
    this.events.push(full);
    const thread = this.threads.find((t) => t.id === full.thread_id);
    this.emit({
      method: NOTIF_EVENT_APPENDED,
      params: {
        ...full,
        workspace_id: thread?.workspace_id ?? this.workspaces[0]?.id ?? "ws_1",
      },
    });
    return full;
  }

  onNotification(listener: (event: RpcNotificationEvent) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  close(): void {
    this.listeners.clear();
  }

  emit(ev: RpcNotificationEvent): void {
    for (const l of this.listeners) l(ev);
  }

  async call<M extends RpcMethodName>(
    method: M,
    params: RpcMethodMap[M]["params"],
  ): Promise<RpcMethodMap[M]["result"]> {
    const now = Date.now();
    switch (method) {
      case METHOD_SYSTEM_HELLO:
        this.closedSocket = false;
        return {
          harnd_version: "0.1.0",
          host_arch: "x86_64",
          host_os: "linux",
          latest_event_seq: this.seq,
        } as RpcMethodMap[M]["result"];
      case METHOD_SYSTEM_STATUS:
        return {
          focus_counts: {
            needs_decision: this.threads.filter((t) => t.status.state === "needs_decision").length,
            ready: this.threads.filter((t) => t.status.state === "ready").length,
            error: this.threads.filter((t) => t.status.state === "error").length,
          },
          active_turns: 0,
          memory_rss_bytes: 16 * 1024 * 1024,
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
        }
        return { subscribed: true, latest_event_seq: this.seq } as RpcMethodMap[M]["result"];
      }
      case METHOD_PROJECT_LIST:
        return { projects: [...this.projects] } as RpcMethodMap[M]["result"];
      case METHOD_WORKSPACE_LIST:
        return { workspaces: [...this.workspaces] } as RpcMethodMap[M]["result"];
      case METHOD_PROVIDER_LIST_INSTANCES:
        return { instances: [...this.instances] } as RpcMethodMap[M]["result"];
      case METHOD_PROVIDER_PROBE_HEALTH:
        return {
          instances: this.instances.map((inst) => ({
            instance_id: inst.id,
            driver_kind: inst.driver_kind,
            label: inst.label,
            health: {
              state: "healthy" as const,
              quota_support: "included_in_health_probe",
              cli_version: "0.173.0",
              auth: { state: "authenticated" as const, auth_mode: "chatgpt", plan_type: "pro" },
              models: [{ id: "gpt-5.4", display_name: "gpt-5.4", is_default: true, reasoning_efforts: { state: "unsupported" } }],
              allowed_permission_modes: [
                { id: "read-only", label: "Read-only", description: "Ask before shell" },
                { id: "workspace-write", label: "Workspace write" },
                { id: "auto", label: "Approve for me", description: "Auto-approve workspace edits" },
              ],
              default_permission_mode: "auto",
            },
          })),
        } as RpcMethodMap[M]["result"];
      case METHOD_WORKER_STATUS:
        return { batches: this.historicalBatches } as RpcMethodMap[M]["result"];
      case METHOD_WORKER_CANCEL:
      case METHOD_WORKER_STOP_ALL:
      case METHOD_WORKER_WAKE_NOW:
        return {} as RpcMethodMap[M]["result"];
      case METHOD_THREAD_LIST:
        return { threads: [...this.threads] } as RpcMethodMap[M]["result"];
      case METHOD_THREAD_RECONCILE_REQUEST: {
        if (this.closedSocket) throw new Error("Disconnected");
        const p = params as RpcMethodMap[typeof METHOD_THREAD_RECONCILE_REQUEST]["params"];
        const target = p.target;
        if (target.kind !== "send_message") throw new Error("Unexpected target");
        const status = this.threads.find(t => t.id === target.thread_id)?.status;
        return (status?.state === "running"
          ? { state: "launching", turn_id: status.turn_id }
          : { state: "not_committed" }) as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_EVENTS: {
        if (this.closedSocket) {
          throw new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: "WebSocket connection is closed",
          });
        }
        const p = params as RpcMethodMap[typeof METHOD_THREAD_EVENTS]["params"];
        const afterSeq = p.cursor.kind === "after" ? p.cursor.seq : 0;
        if (afterSeq > 0 && this.deferredEventsSecondPageGate) {
          const gate = this.deferredEventsSecondPageGate;
          this.deferredEventsSecondPageGate = null;
          await gate;
        }
        const limit = Math.min(p.limit ?? this.maxEventsPerPage, this.maxEventsPerPage);
        const list = this.events
          .filter((e) => e.thread_id === p.thread_id && e.seq > afterSeq)
          .slice(0, limit + 1);
        return { events: list.slice(0, limit), has_more: list.length > limit } as RpcMethodMap[M]["result"];
      }
      case METHOD_WORKSPACE_DIFF: {
        const p = params as RpcMethodMap[typeof METHOD_WORKSPACE_DIFF]["params"];
        const diffGate = this.deferredDiffByWs.get(p.workspace_id);
        if (diffGate) {
          this.deferredDiffByWs.delete(p.workspace_id);
          await diffGate;
        }
        if (this.diffErrorsByWs[p.workspace_id]) {
          throw this.diffErrorsByWs[p.workspace_id];
        }
        const configured = this.diffsByWs[p.workspace_id];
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
          workspace_id: p.workspace_id,
          scope: p.scope,
          detail: p.detail,
          base_ref: "main",
          files: [],
          total_additions: 0,
          total_deletions: 0,
          is_truncated: false,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_ANNOTATION_LIST: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_LIST]["params"];
        return { annotations: this.annotationsByWs[p.workspace_id] ?? [], pending_batches: [] } as RpcMethodMap[M]["result"];
      }
      case METHOD_ANNOTATION_SEND_BATCH: {
        const p = params as RpcMethodMap[typeof METHOD_ANNOTATION_SEND_BATCH]["params"];
        const list = this.annotationsByWs[p.workspace_id] ?? [];
        const updated = list
          .filter((a) => p.items.some((item) => item.id === a.id))
          .map((a) => ({ ...a, status: "sent" as const, sent_thread_id: p.target_thread_id }));
        return {
          turn_id: `trn_batch_${++this.seq}`,
          event_seq: this.seq,
          sent_count: updated.length,
          annotations: updated,
        } as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_CREATE: {
        if (this.deferredCreateGate) {
          const gate = this.deferredCreateGate;
          this.deferredCreateGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_THREAD_CREATE]["params"];
        const thread: Thread = {
          id: `thr_created_${this.threads.length + 1}`,
          workspace_id: p.workspace_id,
          role: { kind: "user" },
          hold_auto_wake: false,
          parent_thread_id: null,
          provider_instance_id: p.provider_instance_id,
          model_id: p.model_id ?? "gpt-5.4",
          permission_mode: p.permission_mode ?? "auto",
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
        return { thread } as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_SEND_MESSAGE: {
        if (this.deferredSendGate) {
          const gate = this.deferredSendGate;
          this.deferredSendGate = null;
          await gate;
        }
        const p = params as RpcMethodMap[typeof METHOD_THREAD_SEND_MESSAGE]["params"];
        this.lastSendId = p.client_request_id;
        const mode = this.nextSendBehavior;
        this.nextSendBehavior = "ok";

        if (mode === "fail_before_persist") {
          throw new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: "Cold launch failed before persistence",
          });
        }

        const turnId = `trn_${this.seq + 1}`;
        const thread = this.threads.find((t) => t.id === p.thread_id);
        if (
          mode === "disconnect_after_persist" ||
          mode === "disconnect_before_persist" ||
          mode === "disconnect_during_cold_launch"
        ) {
          if (mode === "disconnect_after_persist") {
            const userEv: ThreadEvent = {
              seq: ++this.seq,
              thread_id: p.thread_id,
              turn_id: turnId,
              kind: "user_message",
              payload: { text: p.text, client_request_id: p.client_request_id },
              created_at_ms: now,
            };
            this.events.push(userEv);
          } else if (mode === "disconnect_during_cold_launch" && thread) {
            thread.status = { state: "running", turn_id: turnId };
          }
          this.closedSocket = true;
          this.simulateDisconnect("Connection dropped before response");
          throw new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: "Connection dropped before response",
          });
        }

        if (mode === "fail_after_persist_response_first") {
          // Mirrors real `crates/harn-daemon/src/rpc.rs` ordering: event is persisted in Turso,
          // then the JSON-RPC error response is written BEFORE broadcast notifications drain.
          const userEv: ThreadEvent = {
            seq: ++this.seq,
            thread_id: p.thread_id,
            turn_id: turnId,
            kind: "user_message",
            payload: { text: p.text, client_request_id: p.client_request_id },
            created_at_ms: now,
          };
          const errEv: ThreadEvent = {
            seq: ++this.seq,
            thread_id: p.thread_id,
            turn_id: turnId,
            kind: "error",
            payload: { code: "driver_error", message: "Response-first crash after persist", transient: false },
            created_at_ms: now + 1,
          };
          this.events.push(userEv, errEv);
          if (thread) {
            thread.status = { state: "error", code: "driver_error", message: "Response-first crash" };
          }
          throw new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: "Response-first crash after persist",
          });
        }

        if (mode === "ok_without_broadcast") {
          // Persists user_message on server without delivering `event.appended` (simulating drop before broadcast).
          const userEv: ThreadEvent = {
            seq: ++this.seq,
            thread_id: p.thread_id,
            turn_id: turnId,
            kind: "user_message",
            payload: { text: p.text, client_request_id: p.client_request_id },
            created_at_ms: now,
          };
          this.events.push(userEv);
          return { turn_id: turnId, event_seq: userEv.seq } as RpcMethodMap[M]["result"];
        }

        const turnId2 = turnId;
        const thread2 = thread;
        if (thread2) {
          thread2.status = { state: "running", turn_id: turnId2 };
          this.emit({
            method: NOTIF_THREAD_STATUS_CHANGED,
            params: {
              thread_id: thread2.id,
              workspace_id: thread2.workspace_id,
              status: thread2.status,
            },
          });
        }

        this.sentMessages.push({ thread_id: p.thread_id, text: p.text });
        const userEv = this.emitEvent({
          thread_id: p.thread_id,
          turn_id: turnId,
          kind: "user_message",
          payload: { text: p.text, client_request_id: p.client_request_id },
          created_at_ms: now,
        });
        this.emitEvent({
          thread_id: p.thread_id,
          turn_id: turnId,
          kind: "turn_started",
          payload: { turn_id: turnId },
          created_at_ms: now + 1,
        });

        if (mode === "fail_after_persist") {
          if (thread) {
            thread.status = { state: "error", code: "driver_error", message: "Driver crashed" };
            this.emit({
              method: NOTIF_THREAD_STATUS_CHANGED,
              params: {
                thread_id: thread.id,
                workspace_id: thread.workspace_id,
                status: thread.status,
              },
            });
          }
          this.emitEvent({
            thread_id: p.thread_id,
            turn_id: turnId,
            kind: "error",
            payload: { code: "driver_error", message: "Driver crashed after persist", transient: false },
            created_at_ms: now + 2,
          });
          throw new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: "Driver crashed after persist",
          });
        }

        if (thread) {
          thread.status = { state: "idle" };
          this.emit({
            method: NOTIF_THREAD_STATUS_CHANGED,
            params: {
              thread_id: thread.id,
              workspace_id: thread.workspace_id,
              status: thread.status,
            },
          });
        }
        return { turn_id: turnId, event_seq: userEv.seq } as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_MARK_READ: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_MARK_READ]["params"];
        this.receipts.push(p);
        const thread = this.threads.find((t) => t.id === p.thread_id);
        if (thread) {
          thread.status = { state: "idle" };
          this.emit({
            method: NOTIF_THREAD_STATUS_CHANGED,
            params: {
              thread_id: thread.id,
              workspace_id: thread.workspace_id,
              status: thread.status,
            },
          });
        }
        return { outcome: "marked_read" } as RpcMethodMap[M]["result"];
      }
      case METHOD_THREAD_CANCEL_TURN: {
        const p = params as RpcMethodMap[typeof METHOD_THREAD_CANCEL_TURN]["params"];
        const thread = this.threads.find((t) => t.id === p.thread_id);
        if (thread) {
          thread.status = { state: "idle" };
          this.emit({
            method: NOTIF_THREAD_STATUS_CHANGED,
            params: {
              thread_id: thread.id,
              workspace_id: thread.workspace_id,
              status: thread.status,
            },
          });
        }
        return { ok: true } as RpcMethodMap[M]["result"];
      }
      default:
        throw new Error(`Unhandled mock RPC method in Phase1TestTransport: ${method}`);
    }
  }
}

function makeSeed() {
  const now = Date.now();
  const project: Project = {
    id: "prj_1",
    environment_id: "local",
    name: "harn",
    root_path: "/home/demo/Code/Rust/harn",
    root_workspace_id: "ws_root",
    default_base_ref: "main",
    created_at_ms: now,
    updated_at_ms: now,
  };
  const workspace: Workspace = {
    id: "ws_1",
    project_id: project.id,
    parent_workspace_id: null,
    name: "feat/ux",
    vcs_kind: "git_worktree",
    path: "/home/demo/Code/Rust/harn/.worktrees/feat-ux",
    branch_or_change: "feat/ux",
    base_ref: "main",
    preview_port: null,
    memory_limit_mb: 4096,
    sort_order: 0,
    created_at_ms: now,
    updated_at_ms: now,
  };
  const instance: ProviderInstance = {
    id: "prov_codex",
    driver_kind: "codex",
    label: "Codex · Work",
    allow_as_worker: true,
    isolated_home_dir: "~/.harn/homes/codex-work",
    quota_availability: { state: "unknown" },
    quota_snapshot: null,
    quota_updated_at_ms: null,
    created_at_ms: now,
    updated_at_ms: now,
  };
  return { now, project, workspace, instance };
}

describe("Phase 1 Conversation UX & Stage regressions", () => {
  afterEach(() => {
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      value: "visible",
    });
  });

  it("renders GFM Markdown, tables, read-only task lists, lazy highlighted code blocks with Copy/Wrap, and blocks raw HTML & external images", async () => {
    const md = [
      "## Summary",
      "",
      "- [x] Done item",
      "- [ ] Open item",
      "",
      "| File | Lines |",
      "| --- | --- |",
      "| `src/auth.rs` | +12 -4 |",
      "",
      "Safe [docs](https://example.com) and unsafe [xss](javascript:alert(1)).",
      "",
      "![tracker](https://evil.example/pixel.png)",
      "",
      "<script>window.__xss = 1;</script>",
      "",
      "```rust:src/auth.rs",
      "pub fn verify(token: &str) -> bool {",
      "    !token.is_empty()",
      "}",
      "```",
    ].join("\n");

    const { container } = render(<MarkdownContent content={md} />);

    expect(screen.getByRole("heading", { level: 2, name: "Summary" })).toBeInTheDocument();
    const checkboxes = screen.getAllByRole("checkbox");
    expect(checkboxes).toHaveLength(2);
    expect(checkboxes[0]).toBeDisabled();
    expect(checkboxes[0]).toBeChecked();

    expect(screen.getByRole("table")).toBeInTheDocument();
    expect(screen.getByText("+12 -4")).toBeInTheDocument();

    const safeLink = screen.getByRole("link", { name: "docs" });
    expect(safeLink).toHaveAttribute("href", "https://example.com");
    expect(safeLink).toHaveAttribute("rel", "noopener noreferrer");
    expect(screen.queryByRole("link", { name: "xss" })).not.toBeInTheDocument();

    // External image does NOT emit an <img> tag (prevents external media auto-fetch).
    expect(container.querySelector("img")).toBeNull();
    expect(screen.getByText("[Image: tracker]")).toBeInTheDocument();

    // Raw HTML is never executed or injected as <script>.
    expect(container.querySelector("script")).toBeNull();

    // Code block header shows language + filename, Wrap toggle, Copy feedback, and lazy lowlight tokens.
    expect(screen.getByText("rust · src/auth.rs")).toBeInTheDocument();
    const wrapBtn = screen.getByRole("button", { name: "Wrap lines" });
    fireEvent.click(wrapBtn);
    expect(screen.getByRole("button", { name: "Disable line wrap" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    const originalClipboard = navigator.clipboard;
    const writeText = vi.fn().mockRejectedValueOnce(new Error("denied")).mockResolvedValueOnce(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    try {
      // Failed clipboard write must NOT show a false "Copied" confirmation.
      fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
      await waitFor(() => {
        expect(writeText).toHaveBeenCalledTimes(1);
      });
      expect(screen.queryByRole("button", { name: "Copied code" })).toBeNull();

      // Successful clipboard write confirms copy feedback.
      fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
      await waitFor(() => {
        expect(screen.getByRole("button", { name: "Copied code" })).toBeInTheDocument();
      });
    } finally {
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: originalClipboard,
      });
    }

    await waitFor(() => {
      expect(container.querySelector(".hljs-keyword")).not.toBeNull();
    });
  });

  it("shows immediate optimistic prompt on slow new-thread send, reconciles without duplication, and distinguishes pre- vs post-persistence failures", async () => {
    const { project, workspace, instance } = makeSeed();
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [],
      diffsByWs: {
        [workspace.id]: {
          workspace_id: workspace.id,
          scope: "working_tree",
          detail: "full",
          base_ref: "main",
          files: [
            {
              old_path: "src/auth.rs",
              new_path: "src/auth.rs",
              status: "modified",
              additions: 12,
              deletions: 4,
              is_binary: false,
              is_truncated: false,
              hunks: [],
            },
          ],
          total_additions: 12,
          total_deletions: 4,
          is_truncated: false,
        },
      },
    });

    let releaseCreate!: () => void;
    transport.deferNextCreate(
      new Promise<void>((resolve) => {
        releaseCreate = resolve;
      }),
    );

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Workspace brief" })).toBeInTheDocument();
    });

    // Dirty workspace offers "Review these changes" once workspace.diff loads (fills draft only, does not auto-send).
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Review these changes" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Review these changes" }));
    const textarea = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    expect(textarea.value).toMatch(/Review uncommitted changes/i);
    expect(transport.sentMessages).toHaveLength(0);

    // Replace draft and press Enter (default send) while thread.create is delayed.
    fireEvent.change(textarea, { target: { value: "Cold start optimistic prompt" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    // Next paint: Workspace Brief gone, local pending prompt + "Creating thread…" visible, composer cleared.
    await waitFor(() => {
      expect(screen.queryByRole("region", { name: "Workspace brief" })).not.toBeInTheDocument();
      expect(screen.getByText("Cold start optimistic prompt")).toBeInTheDocument();
      expect(screen.getByText("Creating thread…")).toBeInTheDocument();
    });
    expect(textarea.value).toBe("");

    // Release thread.create -> canonical user_message reconciles in place with ZERO duplicate prompts.
    await act(async () => {
      releaseCreate();
    });
    await waitFor(() => {
      expect(screen.queryByText("Creating thread…")).not.toBeInTheDocument();
    });
    expect(screen.getAllByText("Cold start optimistic prompt")).toHaveLength(1);

    // Pre-persistence failure restores draft cleanly.
    transport.setNextSendBehavior("fail_before_persist");
    fireEvent.change(textarea, { target: { value: "Restore me on pre-persist error" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByText(/Cold launch failed before persistence/i)).toBeInTheDocument();
    });
    expect(textarea.value).toBe("Restore me on pre-persist error");

    // Post-persistence failure does NOT restore a duplicate draft (prompt already persisted in timeline).
    transport.setNextSendBehavior("fail_after_persist");
    fireEvent.change(textarea, { target: { value: "Persisted before crash" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByText("Persisted before crash")).toBeInTheDocument();
      expect(screen.getAllByText(/Driver crashed after persist/i).length).toBeGreaterThan(0);
    });
    expect(textarea.value).toBe("");
    expect(screen.getAllByText("Persisted before crash")).toHaveLength(1);
  });

  it("enforces IME-safe Enter/Shift+Enter, scoped @ file picker, >=50-line paste folding, ↑ recall, per-thread drafts, running Queue next+Stop, and no Shift+Tab mode cycling", async () => {
    const { now, project, workspace, instance } = makeSeed();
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
      created_at_ms: now - 5000,
      updated_at_ms: now - 5000,
    };
    const thrB: Thread = {
      id: "thr_b",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Thread B",
      status: { state: "running", turn_id: "trn_b1" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 4000,
      updated_at_ms: now - 4000,
    };

    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thrA, thrB],
      events: [
        {
          seq: 1,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "user_message",
          payload: { text: "Prior prompt for recall" },
          created_at_ms: now - 4500,
        },
        {
          seq: 2,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "question_asked",
          payload: {
            approval_id: "nbq_1",
            is_blocking: false,
            questions: [
              {
                id: "q1",
                question: "Should we also update the CLI flags?",
                allow_other: false,
                allow_multiple: false,
                is_secret: false,
              },
            ],
          },
          created_at_ms: now - 4400,
        },
        {
          seq: 3,
          thread_id: thrA.id,
          turn_id: "trn_a1",
          kind: "turn_completed",
          payload: { turn_id: "trn_a1", duration_ms: 1200 },
          created_at_ms: now - 4300,
        },
        {
          seq: 4,
          thread_id: thrB.id,
          turn_id: "trn_b1",
          kind: "user_message",
          payload: { text: "Running turn on B" },
          created_at_ms: now - 3000,
        },
      ],
      diffsByWs: {
        [workspace.id]: {
          workspace_id: workspace.id,
          scope: "working_tree",
          detail: "full",
          base_ref: "main",
          files: [
            {
              old_path: "crates/harn-daemon/src/rpc.rs",
              new_path: "crates/harn-daemon/src/rpc.rs",
              status: "modified",
              additions: 8,
              deletions: 2,
              is_binary: false,
              is_truncated: false,
              hunks: [],
            },
          ],
          total_additions: 8,
          total_deletions: 2,
          is_truncated: false,
        },
      },
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByText("Prior prompt for recall")).toBeInTheDocument();
    });

    // ContextRing renders empty dashed ring when context telemetry is unavailable.
    expect(screen.getByTestId("context-ring-dashed")).toBeInTheDocument();

    const textarea = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;

    // 1. Empty-editor ↑ recalls prior prompt in Thread A.
    fireEvent.keyDown(textarea, { key: "ArrowUp" });
    expect(textarea.value).toBe("Prior prompt for recall");

    // 2. IME composition Enter and Shift+Enter and repeat Enter must NOT send.
    fireEvent.change(textarea, { target: { value: "你好" } });
    fireEvent.compositionStart(textarea);
    fireEvent.keyDown(textarea, { key: "Enter", keyCode: 229 });
    expect(transport.sentMessages).toHaveLength(0);
    fireEvent.compositionEnd(textarea);

    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
    expect(transport.sentMessages).toHaveLength(0);

    fireEvent.keyDown(textarea, { key: "Enter", repeat: true });
    expect(transport.sentMessages).toHaveLength(0);

    // Shift+Tab must NEVER cycle permission mode.
    fireEvent.keyDown(textarea, { key: "Tab", shiftKey: true });
    expect(screen.getByRole("button", { name: "Read-only" })).toBeInTheDocument();

    // 3. Scoped `@` file picker shows changed workspace file with `Path only` and inserts structured chip.
    fireEvent.change(textarea, { target: { value: "Check @rpc", selectionStart: 10 } });
    fireEvent.select(textarea, { target: { selectionStart: 10, selectionEnd: 10 } });
    await waitFor(() => {
      expect(screen.getByRole("listbox", { name: "Mention workspace file" })).toBeInTheDocument();
    });
    expect(screen.getByText("Path only")).toBeInTheDocument();
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(screen.getByText("crates/harn-daemon/src/rpc.rs")).toBeInTheDocument();
    expect(transport.sentMessages).toHaveLength(0);

    // 4. >=50-line paste auto-folds into editable chip.
    const bigPaste = Array.from({ length: 55 }, (_, i) => `line ${i + 1}`).join("\n");
    fireEvent.paste(textarea, {
      clipboardData: {
        getData: () => bigPaste,
      },
    });
    expect(screen.getByText("Pasted 55 lines")).toBeInTheDocument();

    // 5. `Use in next reply` on non-blocking question attaches quote chip to active draft.
    fireEvent.click(screen.getByRole("button", { name: "Use in next reply" }));
    expect(
      screen.getByRole("button", { name: /Remove Should we also update the CLI flags/i }),
    ).toBeInTheDocument();

    // 6. Per-thread drafts: switch to Thread B (running) -> shows Queue next + Stop, separate draft.
    fireEvent.click(screen.getByTitle(/Thread B \(right-click/i));
    await waitFor(() => {
      expect(screen.getByText("Running turn on B")).toBeInTheDocument();
    });
    expect(screen.getByRole("button", { name: "Queue next" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Stop" })).toBeInTheDocument();

    const runningComposer = screen.getByPlaceholderText(/Add another instruction/i) as HTMLTextAreaElement;
    expect(runningComposer.value).toBe("");
    fireEvent.change(runningComposer, { target: { value: "Draft on B while running" } });
    fireEvent.keyDown(runningComposer, { key: "Enter", shiftKey: true });
    expect(screen.getByRole("button", { name: "Queue next" })).toBeEnabled();
    expect(transport.sentMessages).toHaveLength(0);

    // Switch back to Thread A -> Thread A draft & chips are completely preserved!
    fireEvent.click(screen.getByTitle(/Thread A \(right-click/i));
    await waitFor(() => {
      expect(screen.getByText("Pasted 55 lines")).toBeInTheDocument();
    });
    expect((screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement).value).toBe("Check ");
  });

  it("gates thread.mark_read on visible focused outcome and supports Turn X of Y index + ContextRing continuation", async () => {
    const { now, project, workspace, instance } = makeSeed();
    const readyThread: Thread = {
      id: "thr_ready",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Multi-turn ready",
      status: { state: "ready" },
      total_input_tokens: 500,
      total_output_tokens: 200,
      created_at_ms: now - 9000,
      updated_at_ms: now - 1000,
    };

    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [readyThread],
      events: [
        {
          seq: 1,
          thread_id: readyThread.id,
          turn_id: "t1",
          kind: "user_message",
          payload: { text: "First turn question" },
          created_at_ms: now - 8000,
        },
        {
          seq: 2,
          thread_id: readyThread.id,
          turn_id: "t1",
          kind: "assistant_message",
          payload: { item_id: "a1", text: "First answer", phase: "final_answer" },
          created_at_ms: now - 7000,
        },
        {
          seq: 3,
          thread_id: readyThread.id,
          turn_id: "t1",
          kind: "turn_completed",
          payload: { turn_id: "t1", duration_ms: 1000 },
          created_at_ms: now - 7000,
        },
        {
          seq: 4,
          thread_id: readyThread.id,
          turn_id: "t2",
          kind: "user_message",
          payload: { text: "Second turn question" },
          created_at_ms: now - 3000,
        },
        {
          seq: 5,
          thread_id: readyThread.id,
          turn_id: "t2",
          kind: "assistant_message",
          payload: { item_id: "a2", text: "Final delivery conclusion", phase: "final_answer" },
          created_at_ms: now - 2000,
        },
        {
          seq: 6,
          thread_id: readyThread.id,
          turn_id: "t2",
          kind: "turn_completed",
          payload: { turn_id: "t2", duration_ms: 1000 },
          created_at_ms: now - 2000,
        },
        {
          seq: 7,
          thread_id: readyThread.id,
          turn_id: "t2",
          kind: "usage_reported",
          payload: {
            delta_input_tokens: 1,
            delta_output_tokens: 2,
            usage: { scope: "incremental", input_tokens: 1, output_tokens: 2 },
          },
          created_at_ms: now - 1900,
        },
      ],
    });

    // Start hidden -> thread.mark_read MUST NOT fire while tab is hidden.
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      value: "hidden",
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByText("Final delivery conclusion")).toBeInTheDocument();
    });
    expect(transport.receipts).toHaveLength(0);

    // Side Turn Tick Rail appears for multi-turn thread and reveals Turn index on hover.
    const rail = screen.getByRole("navigation", { name: /Turn 2 of 2/i });
    expect(rail).toBeVisible();
    expect(screen.queryByRole("button", { name: /Turn 2 of 2/i })).toBeNull();
    fireEvent.mouseEnter(rail);
    expect(screen.getByRole("menu", { name: "Turn index" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: /First turn question/i })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("menu", { name: "Turn index" })).toBeNull();

    // Becoming visible marks the ready thread read once outcome is in view.
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      value: "visible",
    });
    fireEvent(document, new Event("visibilitychange"));
    await waitFor(() => {
      expect(transport.receipts).toEqual([{
        thread_id: "thr_ready", mode: { kind: "visible_completion", completed_seq: 6 },
      }]);
    });

    // ContextRing `New draft from selection` opens a new draft tab with quoted continuation chip.
    fireEvent.click(screen.getByRole("button", { name: /Context window/i }));
    fireEvent.click(screen.getByRole("button", { name: "New draft from selection" }));
    expect(screen.getByRole("region", { name: "Workspace brief" })).toBeInTheDocument();
    expect(screen.getByText("From Multi-turn ready")).toBeInTheDocument();
  });

  it("focuses neutral landmark on Mod+J and restores source thread on Mod+[ while preserving per-thread draft", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByText(/Allow command execution\?/i)).toBeInTheDocument();
    });

    // Switch to `CLI Spec sync` (ready), start a draft, then Mod+J jumps to needs_decision without focusing Allow once.
    fireEvent.click(screen.getByText(/CLI Spec sync/i));
    await waitFor(() => {
      expect(screen.getByText(/Updated the README CLI section/i)).toBeInTheDocument();
    });
    const composer = screen.getByPlaceholderText(/Ask Antigravity/i) as HTMLTextAreaElement;
    fireEvent.change(composer, { target: { value: "Keep this draft during jump" } });

    fireEvent.keyDown(window, { key: "j", ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByText(/Allow command execution\?/i)).toBeInTheDocument();
    });
    // Mod+J focuses neutral landmark, NOT the primary approval button.
    expect(document.activeElement).not.toBe(screen.getByRole("button", { name: "Allow once" }));

    // Mod+[ returns to CLI Spec sync with draft intact.
    fireEvent.keyDown(window, { key: "[", ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByText(/Updated the README CLI section/i)).toBeInTheDocument();
    });
    expect((screen.getByPlaceholderText(/Ask Antigravity/i) as HTMLTextAreaElement).value).toBe(
      "Keep this draft during jump",
    );

    transport.close();
  });

  it("folds sent prompts longer than 8 lines with Show all toggle and never consumes composer chips during annotation.send_batch", async () => {
    const { now, project, workspace, instance } = makeSeed();
    const longPrompt = Array.from({ length: 11 }, (_, i) => `Instruction line ${i + 1}`).join("\n");
    const thr: Thread = {
      id: "thr_long",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Long prompt & notes",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5000,
      updated_at_ms: now - 5000,
    };

    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
      events: [
        {
          seq: 1,
          thread_id: thr.id,
          turn_id: "trn_long_1",
          kind: "user_message",
          payload: { text: longPrompt },
          created_at_ms: now - 4000,
        },
        {
          seq: 2,
          thread_id: thr.id,
          turn_id: "trn_long_1",
          kind: "turn_completed",
          payload: { turn_id: "trn_long_1", duration_ms: 400 },
          created_at_ms: now - 3600,
        },
      ],
      diffsByWs: {
        [workspace.id]: {
          workspace_id: workspace.id,
          scope: "working_tree",
          detail: "full",
          base_ref: "main",
          files: [
            {
              old_path: "src/lib.rs",
              new_path: "src/lib.rs",
              status: "modified",
              additions: 2,
              deletions: 0,
              is_binary: false,
              is_truncated: false,
              hunks: [
                {
                  header: "@@ -1,1 +1,3 @@",
                  old_start: 1,
                  old_count: 1,
                  new_start: 1,
                  new_count: 3,
                  hunk_fingerprint: "v1:test",
                  lines: [
                    { kind: "context", old_line: 1, new_line: 1, content: "fn a() {}" },
                    { kind: "added", old_line: null, new_line: 2, content: "fn b() {}" },
                  ],
                },
              ],
            },
          ],
          total_additions: 2,
          total_deletions: 0,
          is_truncated: false,
        },
      },
      annotationsByWs: {
        [workspace.id]: [
          {
            id: "ann_open_1",
            workspace_id: workspace.id,
            file_path: "src/lib.rs",
            side: "new",
            scope: "working_tree",
            start_line: 2,
            end_line: 2,
            hunk_fingerprint: "v1:test",
            body_md: "Check return type",
            revision: 1,
            status: "open",
            sent_thread_id: null,
            created_at_ms: now - 1000,
            updated_at_ms: now - 1000,
          },
        ],
      },
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Show all 11 lines" })).toBeInTheDocument();
    });
    expect(screen.queryByText(/Instruction line 11/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Show all 11 lines" }));
    expect(screen.getByText(/Instruction line 11/)).toBeInTheDocument();

    // Attach a composer chip via `@` mention, then send diff annotation batch -> composer chip stays intact.
    const textarea = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "@lib", selectionStart: 4 } });
    fireEvent.select(textarea, { target: { selectionStart: 4, selectionEnd: 4 } });
    await waitFor(() => {
      expect(screen.getByRole("listbox", { name: "Mention workspace file" })).toBeInTheDocument();
    });
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(screen.getByText("src/lib.rs")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Toggle Changes" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /Send 1 note to/i })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: /Send 1 note to/i }));
    const menu = screen.getByRole("dialog", { name: "Send review notes batch" });
    fireEvent.click(menu.querySelector("button")!);
    await waitFor(() => {
      expect(screen.getByText(/Sent 1 review note to thread/i)).toBeInTheDocument();
    });
    // Composer's `@` file chip was NOT consumed by `annotation.send_batch`.
    expect(screen.getByRole("button", { name: "Remove src/lib.rs" })).toBeInTheDocument();
  });

  it("handles daemon response-first post-persistence failures without duplicating draft and reconciles pending sends across reconnect replay", async () => {
    const { now, project, workspace, instance } = makeSeed();
    const thr: Thread = {
      id: "thr_wire",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Wire order",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5000,
      updated_at_ms: now - 5000,
    };
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByPlaceholderText(/Ask Codex/i)).toBeInTheDocument();
    });
    const composer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;

    // 1. Response-first failure after persistence (real `harnd` rpc.rs ordering): must NOT restore duplicate draft.
    transport.setNextSendBehavior("fail_after_persist_response_first");
    fireEvent.change(composer, { target: { value: "Persisted before response-first error" } });
    fireEvent.keyDown(composer, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByText("Persisted before response-first error")).toBeInTheDocument();
    });
    expect(composer.value).toBe("");
    expect(screen.getAllByText("Persisted before response-first error")).toHaveLength(1);

    // 2. Dropped broadcast before disconnect + reconnect replay: pending send reconciles cleanly with zero duplicate & Send re-enabled.
    transport.setNextSendBehavior("ok_without_broadcast");
    fireEvent.change(composer, { target: { value: "Survived reconnect replay" } });
    fireEvent.keyDown(composer, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByText("Survived reconnect replay")).toBeInTheDocument();
    });
    // Still pending until reconnect replays historical thread.events.
    act(() => {
      transport.simulateDisconnect("network reset");
    });
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Send message" })).toBeInTheDocument();
      expect(screen.getByText("Survived reconnect replay")).toBeInTheDocument();
    });
    expect(screen.queryByText("Sending…")).not.toBeInTheDocument();
    expect(screen.getAllByText("Survived reconnect replay")).toHaveLength(1);
  });

  it("transfers follow-up draft typed during thread.create, never blocks sibling thread sends, preserves Mod+J new-draft origin, and distinguishes loading/error diff briefs", async () => {
    const { now, project, workspace, instance } = makeSeed();
    const thrA: Thread = {
      id: "thr_conc_a",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Alpha",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5000,
      updated_at_ms: now - 5000,
    };
    const thrB: Thread = {
      id: "thr_conc_b",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Beta",
      status: { state: "ready" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 4000,
      updated_at_ms: now - 4000,
    };
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thrA, thrB],
    });
    transport.setDiffError(
      workspace.id,
      new HarnRpcError({ code: RPC_CODE_INTERNAL_ERROR, message: "not a git repo" }),
    );

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByPlaceholderText(/Ask Codex/i)).toBeInTheDocument();
    });

    // 1. Deferred send on Alpha must NOT block sending on Beta.
    let releaseAlphaSend!: () => void;
    transport.deferNextSend(
      new Promise<void>((resolve) => {
        releaseAlphaSend = resolve;
      }),
    );
    const alphaComposer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    fireEvent.change(alphaComposer, { target: { value: "Alpha slow send" } });
    fireEvent.keyDown(alphaComposer, { key: "Enter" });

    fireEvent.click(screen.getByTitle(/Beta \(right-click/i));
    const betaComposer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    fireEvent.change(betaComposer, { target: { value: "Beta immediate send" } });
    fireEvent.keyDown(betaComposer, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByText("Beta immediate send")).toBeInTheDocument();
    });
    await act(async () => {
      releaseAlphaSend();
    });

    // 2. Open new thread brief: diff error reports "diff unavailable" (never falsely "clean").
    fireEvent.click(screen.getByRole("button", { name: "New thread tab" }));
    await waitFor(() => {
      expect(screen.getByText(/Working tree · diff unavailable/i)).toBeInTheDocument();
    });

    // 3. Mod+J from new thread draft -> Mod+[ returns back to the new thread draft with text intact.
    const newComposer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    fireEvent.change(newComposer, { target: { value: "Draft before focus jump" } });
    act(() => {
      transport.pushThreadStatus(thrB.id, { state: "ready" });
    });
    fireEvent.keyDown(window, { key: "j", ctrlKey: true });
    await waitFor(() => {
      expect(screen.queryByRole("region", { name: "Workspace brief" })).not.toBeInTheDocument();
    });
    fireEvent.keyDown(window, { key: "[", ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByRole("region", { name: "Workspace brief" })).toBeInTheDocument();
    });
    expect((screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement).value).toBe(
      "Draft before focus jump",
    );

    // 4. Follow-up edits typed while `thread.create` is in flight transfer cleanly to the created thread.
    let releaseCreate!: () => void;
    transport.deferNextCreate(
      new Promise<void>((resolve) => {
        releaseCreate = resolve;
      }),
    );
    fireEvent.keyDown(screen.getByPlaceholderText(/Ask Codex/i), { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByText("Creating thread…")).toBeInTheDocument();
    });
    fireEvent.change(screen.getByPlaceholderText(/Draft your next message/i), {
      target: { value: "Typed while creating thread" },
    });
    await act(async () => {
      releaseCreate();
    });
    await waitFor(() => {
      expect(screen.queryByText("Creating thread…")).not.toBeInTheDocument();
    });
    expect((screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement).value).toBe(
      "Typed while creating thread",
    );
  });

  it("preserves CodeBlock Wrap state across fence close and streaming settlement, and waits for full pagination + window focus before mark_read", async () => {
    // 1. CodeBlock never remounts when fence closes or streaming transitions to settled.
    const { rerender } = render(
      <MarkdownContent content={"Intro\n\n```rust\nfn main() {"} streaming={true} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Wrap lines" }));
    expect(screen.getByRole("button", { name: "Disable line wrap" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    rerender(<MarkdownContent content={"Intro\n\n```rust\nfn main() {}\n```"} streaming={true} />);
    expect(screen.getByRole("button", { name: "Disable line wrap" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    rerender(<MarkdownContent content={"Intro\n\n```rust\nfn main() {}\n```"} streaming={false} />);
    expect(screen.getByRole("button", { name: "Disable line wrap" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );

    // 2. Multi-page pagination + unfocused window gates thread.mark_read until full load AND focus.
    const { now, project, workspace, instance } = makeSeed();
    const readyThread: Thread = {
      id: "thr_paged",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Paged ready",
      status: { state: "ready" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5000,
      updated_at_ms: now - 1000,
    };
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [readyThread],
      events: [
        {
          seq: 1,
          thread_id: readyThread.id,
          turn_id: "t1",
          kind: "user_message",
          payload: { text: "Page 1 prompt" },
          created_at_ms: now - 4000,
        },
        {
          seq: 2,
          thread_id: readyThread.id,
          turn_id: "t1",
          kind: "assistant_message",
          payload: { item_id: "a1", text: "Page 2 final outcome", phase: "final_answer" },
          created_at_ms: now - 1000,
        },
        {
          seq: 3,
          thread_id: readyThread.id,
          turn_id: "t1",
          kind: "turn_completed",
          payload: { turn_id: "t1", duration_ms: 3000 },
          created_at_ms: now - 1000,
        },
      ],
    });
    transport.setMaxEventsPerPage(1);
    let releasePage2!: () => void;
    transport.deferSecondEventsPage(
      new Promise<void>((resolve) => {
        releasePage2 = resolve;
      }),
    );

    const origHasFocus = document.hasFocus;
    let focused = false;
    document.hasFocus = () => focused;

    try {
      render(<App transport={transport} />);
      await waitFor(() => {
        expect(screen.getByText("Page 1 prompt")).toBeInTheDocument();
      });
      // Only page 1 loaded -> MUST NOT mark read yet.
      expect(transport.receipts).toHaveLength(0);

      await act(async () => {
        releasePage2();
      });
      await waitFor(() => {
        expect(screen.getByText("Page 2 final outcome")).toBeInTheDocument();
      });
      // Loaded, but window lacks focus -> STILL MUST NOT mark read!
      expect(transport.receipts).toHaveLength(0);

      // Once window gains focus, mark_read fires.
      focused = true;
      fireEvent(window, new Event("focus"));
      await waitFor(() => {
        expect(transport.receipts).toEqual([{
          thread_id: "thr_paged", mode: { kind: "visible_completion", completed_seq: 3 },
        }]);
      });
    } finally {
      document.hasFocus = origHasFocus;
    }
  });

  it("defers draft recovery on disconnect-before-response until reconnect replay, avoids false-matching older identical prompts on page 2, and preserves CommonMark reference links & paren ordered lists", async () => {
    // 1. CommonMark reference links without space after colon and blank-separated `1)` / `2)` lists stay intact.
    const { container: mdContainer } = render(
      <MarkdownContent
        content={"See [docs][id].\n\n[id]:https://example.com/spec\n\n1) First\n\n2) Second"}
        streaming={false}
      />,
    );
    const refLink = screen.getByRole("link", { name: "docs" });
    expect(refLink).toHaveAttribute("href", "https://example.com/spec");
    expect(mdContainer.querySelectorAll("ol")).toHaveLength(1);
    expect(mdContainer.querySelectorAll("ol li")).toHaveLength(2);

    // 2. Partial history pagination with an older identical prompt ("continue") on page 2 must NOT swallow a failed new "continue" draft.
    const { now, project, workspace, instance } = makeSeed();
    const thr: Thread = {
      id: "thr_repro",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Repro",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 10_000,
      updated_at_ms: now - 1000,
    };
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
      events: [
        {
          seq: 1,
          thread_id: thr.id,
          turn_id: "t_old_1",
          kind: "user_message",
          payload: { text: "First question" },
          created_at_ms: now - 9000,
        },
        {
          seq: 2,
          thread_id: thr.id,
          turn_id: "t_old_2",
          kind: "user_message",
          payload: { text: "continue" },
          created_at_ms: now - 8000,
        },
      ],
    });
    transport.setMaxEventsPerPage(1);
    let releasePage2!: () => void;
    transport.deferSecondEventsPage(
      new Promise<void>((resolve) => {
        releasePage2 = resolve;
      }),
    );

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByText("First question")).toBeInTheDocument();
    });

    // While page 2 (containing older "continue" at seq 2) is still pending, send new "continue" that fails pre-persistence.
    const composer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    transport.setNextSendBehavior("fail_before_persist");
    let releaseSend!: () => void;
    transport.deferNextSend(
      new Promise<void>((resolve) => {
        releaseSend = resolve;
      }),
    );
    fireEvent.change(composer, { target: { value: "continue" } });
    fireEvent.keyDown(composer, { key: "Enter" });

    // Page 2 arrives with older "continue" (seq 2 <= baselineSeq 2) while send is still in flight.
    await act(async () => {
      releasePage2();
    });
    await waitFor(() => {
      expect(screen.getAllByText("continue").length).toBeGreaterThanOrEqual(2);
    });

    // New send fails before persistence -> draft MUST be restored (not false-matched against seq 2).
    await act(async () => {
      releaseSend();
    });
    await waitFor(() => {
      expect(composer.value).toBe("continue");
    });

    // 3. Socket closes AFTER persistence but before RPC response -> reconnect reconciles without duplicating draft.
    transport.setMaxEventsPerPage(200);
    transport.setNextSendBehavior("disconnect_after_persist");
    fireEvent.change(composer, { target: { value: "Persisted right before drop" } });
    fireEvent.keyDown(composer, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
    });
    expect(composer.value).toBe("");
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Send message" })).toBeInTheDocument();
      expect(screen.getByText("Persisted right before drop")).toBeInTheDocument();
    });
    expect(screen.getAllByText("Persisted right before drop")).toHaveLength(1);
    expect(composer.value).toBe("");

    // 4. Socket closes BEFORE persistence -> reconnect confirms absence and restores draft cleanly.
    transport.setNextSendBehavior("disconnect_before_persist");
    fireEvent.change(composer, { target: { value: "Lost before persist on drop" } });
    fireEvent.keyDown(composer, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Send message" })).toBeInTheDocument();
      expect((screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement).value).toBe(
        "Lost before persist on drop",
      );
    });
  });

  it("keeps unverified send pending during cold-launch reconnect until delayed user_message reconciles or terminal status confirms absence", async () => {
    const { now, project, workspace, instance } = makeSeed();
    const thr: Thread = {
      id: "thr_cold_launch",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Cold launch",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5000,
      updated_at_ms: now - 1000,
    };
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByPlaceholderText(/Ask Codex/i)).toBeInTheDocument();
    });

    // 1. Disconnect during slow cold launch (`running` already claimed, `user_message` not persisted yet).
    transport.setNextSendBehavior("disconnect_during_cold_launch");
    const composer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    fireEvent.change(composer, { target: { value: "Cold start delayed persist" } });
    fireEvent.keyDown(composer, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
    });

    // Reconnect while daemon is still running cold launch: replay finishes WITHOUT user_message,
    // so draft MUST NOT be prematurely restored into the textarea.
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
      expect(screen.getByText("Sending…")).toBeInTheDocument();
    });
    expect((screen.getByPlaceholderText(/Add another instruction/i) as HTMLTextAreaElement).value).toBe("");

    // Delayed `user_message` finally arrives after cold launch completes -> reconciles in place, zero duplicate.
    act(() => {
      transport.emitEvent({
        thread_id: thr.id,
        turn_id: "trn_delayed_1",
        kind: "user_message",
        payload: { text: "Cold start delayed persist", client_request_id: transport.lastSendId },
        created_at_ms: now + 50,
      });
    });
    await waitFor(() => {
      expect(screen.queryByText("Sending…")).not.toBeInTheDocument();
    });
    expect(screen.getAllByText("Cold start delayed persist")).toHaveLength(1);
    expect((screen.getByPlaceholderText(/Add another instruction/i) as HTMLTextAreaElement).value).toBe("");

    // Settle turn so we can test the terminal startup failure branch cleanly.
    act(() => {
      transport.emitEvent({
        thread_id: thr.id,
        turn_id: "trn_delayed_1",
        kind: "turn_completed",
        payload: { turn_id: "trn_delayed_1" },
        created_at_ms: now + 60,
      });
      transport.pushThreadStatus(thr.id, { state: "idle" });
    });
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Send message" })).toBeInTheDocument();
    });

    // 2. Disconnect during cold launch that later FAILS before persisting `user_message`.
    transport.setNextSendBehavior("disconnect_during_cold_launch");
    const readyComposer = screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement;
    fireEvent.change(readyComposer, { target: { value: "Cold start fails before persist" } });
    fireEvent.keyDown(readyComposer, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
      expect(screen.getByText("Sending…")).toBeInTheDocument();
    });
    expect((screen.getByPlaceholderText(/Add another instruction/i) as HTMLTextAreaElement).value).toBe("");

    // Daemon fails startup (`fail_turn_startup`): emits error event + transitions status to error -> restores draft!
    act(() => {
      transport.emitEvent({
        thread_id: thr.id,
        turn_id: "trn_failed_launch",
        kind: "error",
        payload: { code: "driver_error", message: "spawn failed", transient: false },
        created_at_ms: now + 100,
      });
      transport.pushThreadStatus(thr.id, {
        state: "error",
        code: "driver_error",
        message: "spawn failed",
      });
    });
    await waitFor(() => {
      expect(screen.queryByText("Sending…")).not.toBeInTheDocument();
      expect((screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement).value).toBe(
        "Cold start fails before persist",
      );
    });
  });

  it("renders tool calls from protocol metadata (Codex commandActions, ACP kinds/descriptions, file edits) without shell command heuristics", async () => {
    const { now, project, workspace, instance } = makeSeed();
    const thr: Thread = {
      id: "thr_tools_vis",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      provider_session_id: null,
      title: "Tool visibility",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5000,
      updated_at_ms: now - 1000,
    };

    const events: ThreadEvent[] = [
      {
        seq: 1,
        thread_id: thr.id,
        turn_id: "trn_tools",
        kind: "user_message",
        payload: { text: "Inspect workspace" },
        created_at_ms: now - 4000,
      },
    ];
    let seq = 2;
    const toolPayloads: Array<{ kind: ToolCallKind; input: ToolCallInput }> = [
      // 1. Codex structured `read` commandAction
      {
        kind: "command_execution",
        input: {
          kind: "command",
          command: "/usr/bin/zsh -lc 'cat Cargo.toml'",
          actions: [{ kind: "read", name: "Cargo.toml", path: "/repo/Cargo.toml", command: "cat Cargo.toml" }],
        },
      },
      // 2. Codex structured `search` commandAction
      {
        kind: "command_execution",
        input: {
          kind: "command",
          command: "/usr/bin/zsh -lc 'rg foo src/'",
          actions: [{ kind: "search", query: "foo", path: "src/", command: "rg foo src/" }],
        },
      },
      // 3. Codex structured `list_files` commandAction
      {
        kind: "command_execution",
        input: {
          kind: "command",
          command: "/usr/bin/zsh -lc 'ls crates/'",
          actions: [{ kind: "list_files", path: "crates/", command: "ls crates/" }],
        },
      },
      // 4. Plain shell command without actions -> honest `Shell` label (failed exit 101)
      {
        kind: "command_execution",
        input: { kind: "command", command: "/usr/bin/zsh -lc 'cargo test --workspace'" },
      },
      // 5. ACP command with agent-provided description
      {
        kind: "command_execution",
        input: { kind: "command", command: "python3 -c 'print(1)'", description: "Run quick smoke check" },
      },
      // 6. Native `file_change`
      {
        kind: "file_change",
        input: {
          kind: "file_change",
          changes: [{ path: "src/auth.rs", change: { kind: "update" }, diff: "+ok" }],
        },
      },
      // 7. Native ACP `read` kind (beyond default 6 visible rows -> behind "+1 more step")
      {
        kind: "read",
        input: { kind: "generic", title: "Read README.md" },
      },
    ];
    toolPayloads.forEach((tp, idx) => {
      const id = `tc_${idx + 1}`;
      events.push(
        {
          seq: seq++,
          thread_id: thr.id,
          turn_id: "trn_tools",
          kind: "tool_call",
          payload: { tool_call_id: id, ...tp },
          created_at_ms: now - 3500 + idx * 100,
        },
        {
          seq: seq++,
          thread_id: thr.id,
          turn_id: "trn_tools",
          kind: "tool_result",
          payload: {
            tool_call_id: id,
            kind: tp.kind,
            status: idx === 3 ? "failed" : "completed",
            exit_code: idx === 3 ? 101 : 0,
            output: `output for ${id}`,
            duration_ms: 400,
          },
          created_at_ms: now - 3450 + idx * 100,
        },
      );
    });
    events.push(
      {
        seq: seq++,
        thread_id: thr.id,
        turn_id: "trn_tools",
        kind: "assistant_message",
        payload: { item_id: "a_final", text: "Finished inspection.", phase: "final_answer" },
        created_at_ms: now - 2000,
      },
      {
        seq: seq++,
        thread_id: thr.id,
        turn_id: "trn_tools",
        kind: "turn_completed",
        payload: { turn_id: "trn_tools", duration_ms: 2000 },
        created_at_ms: now - 1900,
      },
    );

    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
      events,
    });

    render(<App transport={transport} />);
    await waitFor(() => {
      expect(screen.getByText("Finished inspection.")).toBeInTheDocument();
    });

    expect(screen.queryByText("cargo test --workspace")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /View work/i }));
    // Protocol-derived labels render cleanly without shell command heuristics.
    expect(screen.getAllByText("Read")).toHaveLength(2);
    expect(screen.getByText("Cargo.toml")).toBeInTheDocument();
    expect(screen.getByText("Search")).toBeInTheDocument();
    expect(screen.getByText("foo · src")).toBeInTheDocument();
    expect(screen.getByText("List")).toBeInTheDocument();
    expect(screen.getByText("crates")).toBeInTheDocument();
    expect(screen.getByText("cargo test --workspace")).toBeInTheDocument();
    expect(screen.getByText("exit 101")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Turn edits" })).toBeNull();
    expect(screen.getByText("Run quick smoke check")).toBeInTheDocument();
    expect(screen.getByText("Edit")).toBeInTheDocument();
    expect(screen.getByText("auth.rs")).toBeInTheDocument();
    expect(screen.getByText("README.md")).toBeInTheDocument();

    // Expanding a tool row displays full command and output.
    fireEvent.click(screen.getByText("cargo test --workspace"));
    expect(screen.getByText("output for tc_4")).toBeInTheDocument();

    // Individual command failures stay on their own rows, even after collapsing the turn.
    fireEvent.click(screen.getByRole("button", { name: /Hide work/i }));
    expect(screen.queryByText("cargo test --workspace")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /View work/i })).toBeInTheDocument();
    expect(screen.queryByText(/1 failed/)).toBeNull();

    // Footer omits the old `Timing & usage` popover and `delta` labels; duration sits in `Worked for 2s`.
    expect(screen.queryByRole("button", { name: "Timing & usage" })).toBeNull();
    expect(screen.queryByText(/delta/i)).toBeNull();

    const summary = screen.getByRole("button", { name: "Worked for 2s" });
    fireEvent.click(summary);
    expect(summary).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("cargo test --workspace")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Hide work/i })).toBeInTheDocument();
    fireEvent.click(summary);
    expect(summary).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("cargo test --workspace")).toBeNull();
    expect(screen.getByText("View work")).toBeInTheDocument();
  });

  it("does not hijack partial slash prefixes like `/h ...` on Enter and opens Diff notes from NewThreadCanvas", async () => {
    const { project, workspace, instance } = makeSeed();
    const now = Date.now();
    const thr: Thread = {
      role: { kind: "user" },
      hold_auto_wake: false,
      id: "thr_slash",
      workspace_id: workspace.id,
      provider_instance_id: instance.id,
      model_id: "gpt-5.3-codex",
      permission_mode: "read-only",
      title: "Slash Check",
      status: { state: "idle" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5000,
      updated_at_ms: now - 5000,
    };
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
      events: [],
      annotationsByWs: {
        [workspace.id]: [
          {
            id: "ann_open_1",
            workspace_id: workspace.id,
            file_path: "src/app.ts",
            side: "new",
            scope: "working_tree",
            start_line: 10,
            end_line: 12,
            hunk_fingerprint: "fp1",
            body_md: "Check null dereference",
            revision: 1,
            status: "open",
            created_at_ms: now - 1000,
            updated_at_ms: now - 1000,
          },
        ],
      },
    });

    render(<App transport={transport} />);
    const textarea = await screen.findByPlaceholderText(/Ask Codex/i);

    // Partial slash prefix with trailing words sends normally instead of opening Hand Off and dropping text.
    fireEvent.change(textarea, { target: { value: "/h explain the command" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() => {
      expect(transport.sentMessages.map((m) => m.text)).toEqual(["/h explain the command"]);
    });
    expect(screen.queryByRole("dialog", { name: /Hand Off/i })).toBeNull();

    // Exact `/handoff <instruction>` opens the Hand Off modal with prefilled instruction.
    fireEvent.change(textarea, { target: { value: "/handoff continue auth cleanup" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() => {
      expect(screen.getByRole("dialog", { name: /Hand Off/i })).toBeInTheDocument();
    });
    fireEvent.keyDown(window, { key: "Escape" });

    // On NewThreadCanvas, clicking "Review 1 note" opens the Diff pane instead of inserting empty prose.
    fireEvent.click(screen.getByRole("button", { name: "New thread tab" }));
    const reviewNotesBtn = await screen.findByRole("button", { name: "Review 1 note" });
    fireEvent.click(reviewNotesBtn);
    await waitFor(() => {
      expect(screen.getByText("Check null dereference")).toBeInTheDocument();
    });
    expect((screen.getByPlaceholderText(/Ask Codex/i) as HTMLTextAreaElement).value).toBe("");
  });
});

describe("Phase 2 conversation traces", () => {
  function traceSeed(status: Thread["status"]) {
    const seed = makeSeed();
    const thread: Thread = {
      role: { kind: "user" },
      hold_auto_wake: false,
      id: "trace",
      workspace_id: seed.workspace.id,
      provider_instance_id: seed.instance.id,
      title: "Test trace",
      model_id: "gpt-5.4",
      permission_mode: "read-only",
      status,
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: seed.now,
      updated_at_ms: seed.now,
    };
    return { ...seed, thread };
  }

  it.each([
    { kind: "user_message", payload: { text: "Next question" }, turn_id: null },
    { kind: "turn_started", payload: { turn_id: "next" }, turn_id: "next" },
    { kind: "assistant_message", payload: { item_id: "answer", text: "Next answer" }, turn_id: "next" },
  ] as const)("waits for completion when ready follows $kind from a newer turn", async (newer) => {
    const { project, workspace, instance, thread, now } = traceSeed({ state: "running", turn_id: "next" });
    const base = { thread_id: thread.id, created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [
        { ...base, seq: 1, turn_id: "old", kind: "user_message", payload: { text: "Previous question" } },
        { ...base, seq: 2, turn_id: "old", kind: "turn_completed", payload: { turn_id: "old" } },
        { ...base, seq: 3, ...newer },
      ],
    });
    render(<App transport={transport} />);
    await screen.findByText("Previous question");
    act(() => transport.pushThreadStatus(thread.id, { state: "ready" }));
    fireEvent(document, new Event("visibilitychange"));
    expect(transport.receipts).toEqual([]);

    act(() => {
      transport.emitEvent({ ...base, turn_id: "next", kind: "turn_completed", payload: { turn_id: "next" } });
    });
    await waitFor(() => expect(transport.receipts).toEqual([{
      thread_id: thread.id, mode: { kind: "visible_completion", completed_seq: 4 },
    }]));
  });

  it("keeps the worker batch visible after WorkRail collapse and jumps to the exact approval turn", async () => {
    const { project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const child: Thread = {
      ...thread, id: "child", title: "Review thread", parent_thread_id: thread.id,
      role: { kind: "worker", dispatch_depth: 1 }, status: { state: "running", turn_id: "child-turn" },
    };
    const base = { thread_id: thread.id, turn_id: "parent-turn", created_at_ms: 1 };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance],
      threads: [child, thread, { ...thread, id: "handoff", title: "Handoff", parent_thread_id: thread.id }],
      events: [
        { ...base, seq: 1, kind: "user_message", payload: { text: "Dispatch a review" } },
        { ...base, seq: 2, kind: "reasoning", payload: { item_id: "r", summary_parts: ["Hidden work"] } },
        dispatched,
        { ...base, seq: 4, kind: "turn_completed", payload: { turn_id: "parent-turn" } },
        brief,
      ],
    });
    transport.historicalBatches = [workerBatch(thread.id)];
    const call = vi.spyOn(transport, "call");
    render(<App transport={transport} />);
    const card = within(await screen.findByRole("region", { name: "Worker batch" }));
    expect(await card.findByText("Running")).toBeVisible();
    expect(call).toHaveBeenCalledWith(METHOD_WORKER_STATUS, { parent_thread_id: thread.id, batch_id: "batch" });
    expect(screen.getByRole("button", { name: /Work details/ })).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Hidden work")).toBeNull();
    expect(card.getByText("Reviewer")).toBeVisible();
    expect(card.getByText("Check the diff")).toBeVisible();
    fireEvent.click(card.getByRole("button", { name: "Cancel" }));
    expect(call).toHaveBeenCalledWith(METHOD_WORKER_CANCEL, { parent_thread_id: thread.id, run_id: "run" });
    act(() => transport.pushThreadStatus("child", {
      state: "needs_decision", turn_id: "child-turn", approval_id: "approval",
    }));
    fireEvent.click(await card.findByRole("button", { name: /Needs approval → Open worker/ }));
    const task = await screen.findByText("Review the diff carefully");
    const briefTurn = task.closest("article")!;
    await waitFor(() => expect(briefTurn).toHaveAttribute("data-turn-jump-highlight", "true"));
    expect(briefTurn).toHaveAttribute("data-turn-id", "child-turn");
    expect(within(briefTurn).getByText("src/lib.rs")).toBeVisible();
    expect(within(briefTurn).getByText("Read-only")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Back to parent" }));
    const batch = workerBatch(thread.id, {
      state: "settled", settled_at_ms: 9, delivery: { state: "pending" },
      outcome: { kind: "completed", changes: { kind: "unavailable", reason: "missing checkout" }, summary: { kind: "empty_after_denial", denied_tool_count: 1 }, usage: null },
    });
    act(() => transport.emit({ method: NOTIF_WORKER_BATCH_CHANGED, params: {
      workspace_id: workspace.id, parent_thread_id: thread.id, batch,
    } }));
    expect(await screen.findByText("No output · approval denied")).toBeVisible();
    expect(screen.getByText("Changes unavailable")).toBeVisible();
    expect(screen.getByTitle(/Review thread .*right-click/)).toHaveTextContent("2");
    fireEvent.keyDown(window, { key: "2", ctrlKey: true });
    expect(await screen.findByText("Review the diff carefully")).toBeVisible();
    fireEvent.keyDown(window, { key: "3", ctrlKey: true });
    expect(await screen.findByLabelText("Thread Handoff")).toBeInTheDocument();
  });

  it("retains isolated changes on empty results after removal", async () => {
    const { project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [dispatched],
    });
    const batch = workerBatch(thread.id, {
      state: "settled", settled_at_ms: 9, delivery: { state: "pending" },
      outcome: { kind: "completed", summary: { kind: "empty" }, usage: null,
        changes: { kind: "summary", total_files: 70, total_additions: 83, total_deletions: 4, is_truncated: true, files: [] } },
    });
    batch.runs[0]!.worker_thread_id = null;
    batch.runs[0]!.workspace = { mode: "isolated", workspace_id: null, branch_or_change: "fix/worker", base_ref: "abc" };
    transport.historicalBatches = [batch];
    render(<App transport={transport} />);
    expect(await screen.findByText("Completed (no output)")).toBeVisible();
    expect(screen.getByText("fix/worker")).toBeVisible();
    expect(screen.getByText("70 files (+83 / -4) · Truncated")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Open worker" })).toBeNull();
  });

  it("reloads an unavailable historical worker batch after reconnecting", async () => {
    const { project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [dispatched],
    });
    const call = vi.spyOn(transport, "call");
    render(<App transport={transport} />);
    expect(await screen.findByText("Status unavailable")).toBeVisible();
    act(() => transport.simulateDisconnect());
    transport.historicalBatches = [workerBatch(thread.id)];
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("0/1 settled")).toBeVisible();
    expect(call.mock.calls.filter(([method]) => method === METHOD_WORKER_STATUS)).toHaveLength(2);
  });

  it("wakes a partial manual review and prioritizes retry over newly pending siblings", async () => {
    const { project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const sibling = { run_id: "second", worker_thread_id: "other", child_turn_id: "other-turn" };
    const runs = [...dispatched.payload.runs, { ...dispatched.payload.runs[0]!, ...sibling }];
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [{ ...dispatched, turn_id: null, payload: { ...dispatched.payload, wake_mode: "manual", runs } }],
    });
    const settled = {
      state: "settled", settled_at_ms: 9,
      outcome: { kind: "completed", changes: { kind: "not_tracked" }, summary: { kind: "text", text: "Reviewed", truncated: false }, usage: null },
    } as const;
    const pending = workerBatch(thread.id, { ...settled, delivery: { state: "pending" } });
    transport.historicalBatches = [{
      ...pending, wake_mode: "manual",
      runs: [...pending.runs, { ...workerBatch(thread.id).runs[0]!, ...sibling }],
    }];
    const call = vi.spyOn(transport, "call");
    render(<App transport={transport} />);
    const wakeBatch = await screen.findByRole("button", { name: "Wake batch" });
    expect(screen.getByText("Manual workers")).toBeVisible();
    expect(screen.getByText("1/2 settled")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Wake now" })).toBeNull();
    const request = { parent_thread_id: thread.id, batch_id: "batch" };
    fireEvent.click(wakeBatch);
    expect(call).toHaveBeenCalledWith(METHOD_WORKER_WAKE_NOW, request);
    const uncertain = workerBatch(thread.id, {
      ...settled, delivery: { state: "uncertain_delivery", parent_turn_id: "manual-attempt" },
    });
    act(() => transport.emit({
      method: NOTIF_WORKER_BATCH_CHANGED, params: {
        workspace_id: workspace.id, parent_thread_id: thread.id,
        batch: { ...uncertain, wake_mode: "manual", runs: [...uncertain.runs, { ...pending.runs[0]!, ...sibling }] },
      },
    }));
    expect(screen.queryByRole("button", { name: "Wake batch" })).toBeNull();
    const retry = screen.getByRole("button", { name: "Retry wake" });
    await waitFor(() => expect(retry).toBeEnabled());
    fireEvent.click(retry);
    expect(call).toHaveBeenCalledWith(METHOD_WORKER_WAKE_NOW, { ...request, retry_parent_turn_id: "manual-attempt" });
    await waitFor(() => expect(retry).toBeEnabled());
  });

  it("expands delivered results, finds their summaries and follows the child link", async () => {
    const { project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], events: [brief, wake],
      threads: [thread, {
        ...thread, id: "child", title: "Review thread", parent_thread_id: thread.id,
        role: { kind: "worker", dispatch_depth: 1 },
      }],
    });
    render(<App transport={transport} />);
    const toggle = await screen.findByRole("button", { name: "1 worker result delivered" });
    expect(screen.queryByText("Verified the patch")).toBeNull();
    fireEvent.keyDown(window, { key: "f", ctrlKey: true });
    fireEvent.change(screen.getByLabelText("Find in thread"), { target: { value: "Verified" } });
    expect(screen.getByText("Verified the patch")).toBeVisible();
    fireEvent.keyDown(window, { key: "Escape" });
    fireEvent.click(toggle);
    expect(screen.getByText("Verified the patch")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: /Review thread completed/ }));
    expect(await screen.findByText("Review the diff carefully")).toBeVisible();
  });

  it("holds the queue for auto workers, sends stop and wake actions and retries only the uncertain attempt", async () => {
    const { project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [{ thread_id: thread.id, turn_id: "parent-turn", created_at_ms: 1, seq: 1,
        kind: "user_message", payload: { text: "Review this" } }],
    });
    const call = vi.spyOn(transport, "call");
    render(<App transport={transport} />);
    await screen.findByText("Review this");
    const parent = { parent_thread_id: thread.id };
    const push = (batch: WorkerBatchSummary) => act(() => transport.emit({
      method: NOTIF_WORKER_BATCH_CHANGED, params: { ...parent, workspace_id: workspace.id, batch },
    }));
    act(() => transport.emit({
      method: NOTIF_THREAD_QUEUE_CHANGED,
      params: { thread_id: thread.id, workspace_id: workspace.id,
        queue: { revision: 1, paused: false, items: [{ text: "Next" }] } },
    }));
    const running = workerBatch(thread.id);
    push({ ...running, wake_mode: "manual" });
    expect(screen.getByText("Next after this turn · 1")).toBeVisible();
    const settled = {
      state: "settled", settled_at_ms: 9,
      outcome: { kind: "completed", changes: { kind: "not_tracked" }, summary: { kind: "empty" }, usage: null },
    } as const;
    const pending = workerBatch(thread.id, { ...settled, delivery: { state: "pending" } });
    push({ ...pending, runs: [...pending.runs, { ...running.runs[0]!, run_id: "second" }] });
    expect(screen.getByText("Waiting for workers (1/2)")).toBeVisible();
    expect(screen.getByText("After workers · 1")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Stop all" }));
    expect(call).toHaveBeenCalledWith(METHOD_WORKER_STOP_ALL, parent);
    push(pending);
    expect(screen.getByText("Workers ready (1)")).toBeVisible();
    act(() => transport.emit({
      method: NOTIF_CATALOG_CHANGED,
      params: {
        kind: "thread_hold_auto_wake_updated", thread_id: thread.id, workspace_id: workspace.id,
        hold_auto_wake: true, updated_at_ms: Date.now(),
      },
    }));
    expect(screen.getByText("Workers ready (1 · held)")).toBeVisible();
    const wakeNow = screen.getByRole("button", { name: "Wake now" });
    await waitFor(() => expect(wakeNow).toBeEnabled());
    fireEvent.click(wakeNow);
    expect(call).toHaveBeenCalledWith(METHOD_WORKER_WAKE_NOW, parent);
    push(workerBatch(thread.id, {
      ...settled, delivery: { state: "uncertain_delivery", parent_turn_id: "attempt" },
    }));
    expect(screen.getByText("Worker wake needs retry")).toBeVisible();
    expect(screen.getByText("Delivery unconfirmed. Retrying may resend results.")).toBeVisible();
    const retry = screen.getByRole("button", { name: "Retry wake" });
    await waitFor(() => expect(retry).toBeEnabled());
    fireEvent.click(retry);
    expect(call).toHaveBeenCalledWith(METHOD_WORKER_WAKE_NOW, { ...parent, retry_parent_turn_id: "attempt" });
    await waitFor(() => expect(retry).toBeEnabled());
  });

  it("replays structured attachments and replaces or clears the turn plan without placeholder steps", async () => {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "running", turn_id: "t" });
    const base = { thread_id: thread.id, turn_id: "t", created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [{
        ...base, seq: 1, kind: "user_message",
        payload: {
          text: "[Context: Quote · raw]\n\nInspect",
          context: { body_text: "Inspect", attachments: [
            { id: "quote", kind: "quote", label: "Original quote", payload: "Quoted selection" },
          ] },
        },
      }],
    });
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByTitle("Inspect Original quote"));
    expect(screen.getByText("Quoted selection")).toBeVisible();
    expect(screen.queryByRole("button", { name: /^Plan/ })).toBeNull();

    const update = (steps: PlanStep[]) =>
      act(() => transport.emitEvent({ ...base, kind: "plan_updated", payload: { steps } }));
    update([{ step: "Inspect", status: "completed" }, { step: "Build", status: "in_progress" }]);
    const header = await screen.findByRole("button", { name: /Plan · 1\/2 done.*Build/ });
    fireEvent.click(header);
    expect(screen.getByLabelText("In progress")).toBeVisible();
    update([{ step: "Verify", status: "pending" }]);
    expect(await screen.findByText("Verify")).toBeVisible();
    expect(screen.queryByText("Build")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Plan · 0\/1 done/ }));
    expect(screen.queryByText("Verify")).toBeNull();
    fireEvent.keyDown(window, { key: "f", ctrlKey: true });
    fireEvent.change(screen.getByLabelText("Find in thread"), { target: { value: "Verify" } });
    expect(screen.getByText("Verify")).toBeVisible();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByText("Verify")).toBeNull();
    update([]);
    await waitFor(() => expect(screen.queryByRole("button", { name: /^Plan/ })).toBeNull());
  });

  function renderLiveTrace(turns: string[]) {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "running", turn_id: "t" });
    const base = { thread_id: thread.id, workspace_id: workspace.id, turn_id: "t", created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: turns.map((turn_id, index) => ({
        ...base, turn_id, seq: index + 1, kind: "user_message", payload: { text: `Question ${turn_id}` },
      })),
    });
    const { container } = render(<App transport={transport} />);
    const viewport = () => container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")!;
    return { transport, base, now, viewport };
  }

  it("paces the very first burst after creating an empty thread", async () => {
    const { project, workspace, instance, now } = makeSeed();
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [],
    });
    const { container } = render(<App transport={transport} />);
    const input = await screen.findByPlaceholderText(/Ask Codex/i);
    fireEvent.change(input, { target: { value: "My first prompt" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(transport.sentMessages).toHaveLength(1));
    const thread_id = transport.sentMessages[0]!.thread_id;
    const turn_id = "trn_1";
    act(() => transport.pushThreadStatus(thread_id, { state: "running", turn_id }));
    vi.useFakeTimers();
    try {
      const text = "字".repeat(88);
      act(() => transport.emit({
        method: NOTIF_THREAD_STREAM_DELTA,
        params: {
          thread_id, workspace_id: workspace.id, turn_id, created_at_ms: now,
          delta: { kind: "assistant_message", item_id: "first", delta: text },
        },
      }));
      act(() => vi.advanceTimersToNextFrame());
      const reply = container.querySelector(".harn-md[data-word-fade]")!;
      expect(reply.textContent).toBe("");
      act(() => vi.advanceTimersByTime(100));
      expect(reply.textContent!.length).toBeGreaterThan(0);
      expect(reply.textContent!.length).toBeLessThan(text.length);
      act(() => vi.advanceTimersByTime(700));
      expect(reply.textContent).toBe(text);
      expect(reply.querySelector("[data-word]")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows background replies immediately on switch and glides new commentary until a snapshot", async () => {
    const { project, workspace, instance, thread, now } = traceSeed({ state: "running", turn_id: "t" });
    const second = { ...thread, id: "other", title: "Other thread", updated_at_ms: now - 1 };
    const base = { workspace_id: workspace.id, turn_id: "t", created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread, second],
      events: [thread, second].map((entry, i) => ({
        ...base, thread_id: entry.id, seq: i + 1, kind: "user_message", payload: { text: "Prompt " + i },
      })),
    });
    const { container } = render(<App transport={transport} />);
    await screen.findByText("Prompt 0");
    const delta = (item_id: string, delta: string) => act(() => transport.emit({
      method: NOTIF_THREAD_STREAM_DELTA,
      params: { ...base, thread_id: second.id, delta: { kind: "assistant_message", item_id, phase: "commentary", delta } },
    }));
    delta("background", "Already running");
    await act(() => new Promise<void>(resolve => requestAnimationFrame(() => resolve())));
    fireEvent.click(screen.getByTitle(/Other thread \(right-click/i));
    await screen.findByText("Prompt 1");
    expect(screen.getByText("Already running").closest(".harn-md")).not.toHaveAttribute("data-word-fade");
    vi.useFakeTimers();
    try {
      const text = "中".repeat(80);
      delta("new-update", text);
      act(() => vi.advanceTimersToNextFrame());
      const reply = container.querySelector(".harn-md-commentary[data-word-fade]")!;
      expect(reply.textContent).toBe("");
      act(() => vi.advanceTimersByTime(90));
      expect(reply.querySelector("[data-word]")).toBeTruthy();
      act(() => transport.emit({
        method: NOTIF_THREAD_STREAM_SNAPSHOT,
        params: { ...base, thread_id: second.id, updated_at_ms: now, items: [
          { kind: "assistant_message", item_id: "new-update", phase: "commentary", text, started_at_ms: now },
          { kind: "assistant_message", item_id: "existing", text: "Existing answer", started_at_ms: now },
        ] },
      }));
      expect(screen.getByText("Existing answer").closest(".harn-md")).not.toHaveAttribute("data-word-fade");
      expect(container.querySelector("[data-word-group]")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("isolates pure deltas after a snapshot precedes history and quotes the full pending answer", async () => {
    const stage = vi.spyOn(stageConfig, "useStageComposerConfig");
    const header = vi.spyOn(stageHeader, "StageHeader");
    const composerRing = vi.spyOn(contextRing, "ContextRing");
    const copyHooks = vi.spyOn(feedback, "useCopyFeedback");
    const intervals = vi.spyOn(window, "setInterval");
    try {
      const { transport, base, now, viewport } = renderLiveTrace(["old"]);
      await screen.findByText("Question old");
      expect(screen.queryByLabelText("Turn 2 of 2")).toBeNull();
      act(() => transport.emit({
        method: NOTIF_THREAD_STREAM_SNAPSHOT,
        params: { ...base, updated_at_ms: now + 100, items: [
          { kind: "assistant_message", item_id: "a", text: "Partial", started_at_ms: now },
        ] },
      }));
      expect(screen.getByLabelText("Turn 2 of 2")).toBeVisible();
      expect(screen.getByText("Partial")).toBeVisible();
      for (const spy of [stage, header, composerRing]) expect(spy).toHaveBeenCalled();
      vi.clearAllMocks();
      vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"] });
      act(() => transport.emit({
        method: NOTIF_THREAD_STREAM_DELTA,
        params: { ...base, created_at_ms: now + 200, delta: {
          kind: "assistant_message", item_id: "a", delta: " answer still arriving",
        } },
      }));
      act(() => vi.advanceTimersToNextFrame());
      for (const spy of [stage, header, composerRing]) expect(spy).not.toHaveBeenCalled();
      // Only the active TurnArticle runs its copy hook. The settled article stays memoized.
      expect(copyHooks).toHaveBeenCalledTimes(1);
      expect(intervals).not.toHaveBeenCalledWith(expect.any(Function), 1000);
      const scroll = viewport();
      fireEvent.click(screen.getByLabelText(/Context window usage/));
      fireEvent.click(screen.getByText("New draft from selection"));
      expect(viewport()).toBe(scroll);
      fireEvent.click(screen.getByTitle("Inspect From Test trace"));
      expect(screen.getByText("Partial answer still arriving")).toBeVisible();
    } finally {
      vi.useRealTimers();
      vi.restoreAllMocks();
    }
  });

  it("finds hidden live commentary, opens reasoning and reveals an unpainted answer match", async () => {
    const { transport, base, now, viewport } = renderLiveTrace(["t"]);
    await screen.findByText("Question t");
    const snapshot = (answer: string) => act(() => transport.emit({
      method: NOTIF_THREAD_STREAM_SNAPSHOT,
      params: { ...base, updated_at_ms: now, items: [
        { kind: "assistant_message", item_id: "a", phase: "commentary", text: "Earlier progress", started_at_ms: now },
        { kind: "assistant_message", item_id: "b", phase: "commentary", text: "Later progress", started_at_ms: now },
        { kind: "reasoning", item_id: "c", summary_parts: ["Thinking\nSecret detail"], started_at_ms: now },
        { kind: "assistant_message", item_id: "d", text: answer, started_at_ms: now },
      ] },
    }));
    snapshot("Partial");
    expect(screen.queryByText("Earlier progress")).toBeNull();
    const scroll = viewport();
    fireEvent.keyDown(window, { key: "f", ctrlKey: true });
    const input = screen.getByLabelText("Find in thread");
    const search = (value: string) => fireEvent.change(input, { target: { value } });
    search("Earlier progress");
    expect(screen.getByText("Earlier progress").closest("[data-trace-seq]")).toHaveAttribute("data-thread-hit");
    search("Secret detail");
    expect(screen.getByRole("button", { name: "Thinking" })).toHaveAttribute("aria-expanded", "true");
    snapshot("Partial restored");
    expect(screen.getByText("Partial restored")).toBeVisible();
    vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"] });
    try {
      act(() => transport.emit({
        method: NOTIF_THREAD_STREAM_DELTA,
        params: { ...base, delta: { kind: "assistant_message", item_id: "d", delta: " unseen suffix" } },
      }));
      act(() => vi.advanceTimersToNextFrame());
      expect(screen.queryByText(/unseen suffix/)).toBeNull();
      search("unseen suffix");
    } finally {
      vi.useRealTimers();
    }
    expect(screen.getByText("Partial restored unseen suffix").closest("[data-trace-seq]")).toHaveAttribute("data-thread-hit");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(viewport()).toBe(scroll);
  });

  it("keeps following a bottom clamp on settle but detaches on a small upward scroll", async () => {
    const { viewport, transport, base } = renderLiveTrace(["t"]);
    await screen.findByText("Question t");
    const scroll = viewport();
    let height = 12068;
    Object.defineProperties(scroll, {
      clientHeight: { value: 765 },
      scrollHeight: { get: () => height },
    });
    scroll.scrollTop = height - scroll.clientHeight;
    fireEvent.scroll(scroll);
    await act(async () => {
      transport.emitEvent({ ...base, kind: "turn_completed", payload: { turn_id: "t" } });
      transport.pushThreadStatus(base.thread_id, { state: "ready" });
    });

    // Chromium clamps before ResizeObserver runs and may round to a fractional CSS pixel.
    height -= 58;
    scroll.scrollTop = height - scroll.clientHeight - 0.5;
    fireEvent.scroll(scroll);
    expect(screen.queryByText("Jump to latest")).toBeNull();

    scroll.scrollTop -= 5;
    fireEvent.scroll(scroll);
    expect(screen.getByText("Jump to latest")).toBeVisible();
    height -= 20;
    scroll.scrollTop = height - scroll.clientHeight;
    fireEvent.scroll(scroll);
    expect(screen.getByText("Jump to latest")).toBeVisible();

    fireEvent.click(screen.getByText("Jump to latest"));
    height -= 20;
    scroll.scrollTop = height - scroll.clientHeight - 5;
    fireEvent.scroll(scroll);
    expect(screen.getByText("Jump to latest")).toBeVisible();
  });

  it("measures the visible tail while following and ignores only clamped jump echoes", async () => {
    const { viewport } = renderLiveTrace(["1", "2", "3", "t"]);
    await screen.findByText("Question t");
    const scroll = viewport();
    const [first, second, tall, short] = scroll.querySelectorAll<HTMLElement>("[data-turn-key]");
    const oldRect = vi.spyOn(first!, "getBoundingClientRect");
    second!.getBoundingClientRect = () => new DOMRect(0, -200, 300, 100);
    tall!.getBoundingClientRect = () => new DOMRect(0, -400, 300, 700);
    tall!.querySelector("[data-turn-prompt]")!.getBoundingClientRect = () => new DOMRect(0, -400, 300, 50);
    short!.getBoundingClientRect = () => new DOMRect(0, 320, 300, 50);
    scroll.getBoundingClientRect = () => new DOMRect(0, 0, 300, 400);
    let top = 0;
    Object.defineProperties(scroll, {
      clientHeight: { value: 400 },
      scrollHeight: { value: 1000 },
      scrollTop: { get: () => top, set: (n) => { top = Math.min(n, 500); } },
    });
    fireEvent.wheel(scroll, { deltaY: -1 });
    expect(screen.getByLabelText("Turn 3 of 4")).toBeVisible();
    oldRect.mockClear();
    fireEvent.click(screen.getAllByText("Jump to latest")[0]!);
    expect(top).toBe(500);
    await Promise.resolve();
    fireEvent.scroll(scroll);
    await act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())));
    expect(screen.getByTitle("Jump back to start of this turn")).toHaveTextContent("Question 3");
    expect(screen.getByLabelText("Turn 4 of 4")).toBeVisible();
    expect(oldRect).not.toHaveBeenCalled();
    top = 490;
    fireEvent.scroll(scroll);
    expect(screen.getByLabelText("Turn 3 of 4")).toBeVisible();
    expect(oldRect).toHaveBeenCalled();
    top = 565;
    fireEvent.scroll(scroll);
    expect(screen.getByLabelText("Turn 3 of 4")).toBeVisible();
    top = 580;
    fireEvent.scroll(scroll);
    expect(screen.getByLabelText("Turn 4 of 4")).toBeVisible();
  });

  it("keeps the assistant bubble mounted when interrupted text is saved", async () => {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "running", turn_id: "t" });
    const base = { thread_id: thread.id, turn_id: "t", created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [{ ...base, seq: 1, kind: "user_message", payload: { text: "Draft a reply" } }],
    });
    render(<App transport={transport} />);
    await screen.findByText("Draft a reply");
    act(() => transport.emit({
      method: NOTIF_THREAD_STREAM_DELTA,
      params: {
        ...base, workspace_id: workspace.id,
        delta: { kind: "assistant_message", item_id: "a", delta: "Partial reply" },
      },
    }));
    const bubble = (await screen.findByText("Partial reply")).closest("[data-trace-seq]");
    expect(bubble).toBeInTheDocument();
    expect(screen.queryByText("Interrupted")).toBeNull();
    act(() => transport.emitEvent({
      ...base, kind: "assistant_message",
      payload: { item_id: "a", text: "Partial reply", incomplete: true },
    }));
    expect(await screen.findByText("Interrupted")).toBeVisible();
    expect(screen.getByText("Partial reply").closest("[data-trace-seq]")).toBe(bubble);
  });

  it("updates the primary tail on each store frame and drops its transition in the drawer", async () => {
    const { transport, base } = renderLiveTrace(["t"]);
    await screen.findByText("Question t");
    act(() => transport.emitEvent({ ...base, kind: "tool_call",
      payload: { tool_call_id: "c", kind: "command_execution", input: { kind: "command", command: "checks" } },
    }));
    vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
    try {
      const emit = (delta: string) => {
        act(() => transport.emit({
          method: NOTIF_THREAD_STREAM_DELTA,
          params: { ...base, delta: { kind: "tool_output", tool_call_id: "c", delta } },
        }));
        act(() => vi.advanceTimersToNextFrame());
      };
      emit("one");
      const tail = screen.getByText("one");
      expect(tail.style.getPropertyValue("--tail-lines")).toBe("1");
      emit("\ntwo\nthree");
      expect(tail.textContent).toBe("one\ntwo\nthree");
      expect(tail.style.getPropertyValue("--tail-lines")).toBe("3");
      fireEvent.click(screen.getByText("checks"));
      expect(screen.getByText(/one two three/)).not.toHaveClass("harn-live-tail");
    } finally {
      vi.useRealTimers();
    }
  });

  it("windows interleaved work, shows one live tail and retains an explicitly opened drawer on success", async () => {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "running", turn_id: "t" });
    const base = { thread_id: thread.id, turn_id: "t", created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [
        { ...base, seq: 1, kind: "user_message", payload: { text: "Run checks" } },
        { ...base, seq: 2, kind: "assistant_message", payload: { item_id: "a", phase: "commentary", text: "Starting checks" } },
      ],
    });
    render(<App transport={transport} />);
    await screen.findByText("Starting checks");
    const summary = "**Inspect files**\nCheck the layout";
    act(() => transport.emit({
      method: NOTIF_THREAD_STREAM_DELTA,
      params: {
        ...base, workspace_id: workspace.id,
        delta: { kind: "reasoning", item_id: "thought", summary_index: 0, delta: summary },
      },
    }));
    expect((await screen.findByText("Check the layout")).parentElement).toHaveClass("harn-reasoning-preview");
    act(() => {
      transport.emitEvent({ ...base, created_at_ms: now + 1500, kind: "reasoning",
        payload: { item_id: "thought", summary_parts: [summary], duration_ms: 1500 } });
      for (const id of ["alpha", "beta"]) {
        transport.emitEvent({ ...base, created_at_ms: now + 1500, kind: "tool_call",
          payload: { tool_call_id: id, kind: "command_execution", input: { kind: "command", command: id } } });
        transport.emit({
          method: NOTIF_THREAD_STREAM_DELTA,
          params: {
            ...base, workspace_id: workspace.id,
            delta: { kind: "tool_output", tool_call_id: id, delta: `${id} head\na\nb\nc\n0%\r\x1b[32m${id} 100%\x1b[0m\r\n` },
          },
        });
      }
    });
    await screen.findByText("1.5s");
    expect(screen.queryByText("Check the layout")).toBeNull();
    const tail = await screen.findByText(/beta 100%/);
    expect(tail.textContent).toBe("a\nb\nc\nbeta 100%");
    expect(tail).toHaveClass("harn-live-tail");
    expect(tail.style.getPropertyValue("--tail-lines")).toBe("4");
    expect(screen.queryByText(/alpha 100%/)).toBeNull();
    fireEvent.click(screen.getByText("alpha"));
    expect(screen.getByText(/alpha head/)).toBeInTheDocument();
    act(() => {
      transport.emitEvent({ ...base, kind: "assistant_message",
        payload: { item_id: "b", phase: "commentary", text: "Checking results" } });
      for (const id of ["alpha", "beta", "gamma", "delta", "epsilon"]) {
        transport.emitEvent({ ...base, kind: "tool_result",
          payload: { tool_call_id: id, kind: "command_execution", status: "completed", output: id + " done" } });
      }
    });
    const earlier = await screen.findByRole("button", { name: "Earlier work · 3" });
    fireEvent.click(earlier);
    expect(earlier).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("Starting checks")).toBeInTheDocument();
    fireEvent.click(earlier);
    expect(earlier).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Starting checks")).toBeNull();
    expect(screen.getByText("Checking results")).toBeInTheDocument();
    expect(screen.getByText("alpha done")).toBeInTheDocument();
    act(() => {
      transport.emitEvent({ ...base, kind: "turn_completed", payload: { turn_id: "t" } });
      transport.pushThreadStatus(thread.id, { state: "idle" });
    });
    await screen.findByText("Hide work");
    expect(screen.getByText("alpha done")).toBeInTheDocument();
    expect(screen.getByText("Starting checks")).toBeInTheDocument();
  });

  it("reveals only the matching folded output and restores the reader's position and drawers", async () => {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const events: ThreadEvent[] = [];
    const emit = (body: EventPayload) =>
      events.push({ seq: events.length + 1, thread_id: thread.id, turn_id: "t", created_at_ms: now, ...body });
    emit({
      kind: "user_message",
      payload: {
        text: "[Context: Paste · one]\n```\ntrace first\n```\n\n[Context: Paste · two]\n```\ntrace second\n```\n\nCheck files",
      },
    });
    for (const id of ["one", "two", "three"]) {
      emit({
        kind: "tool_call",
        payload: { tool_call_id: id, kind: "read", input: { kind: "generic", title: id } },
      });
      emit({
        kind: "tool_result",
        payload: {
          tool_call_id: id,
          kind: "read",
          status: "completed",
          output: id === "one" ? "x".repeat(17_000) + "Needle one" : "Needle " + id,
        },
      });
    }
    emit({ kind: "turn_completed", payload: { turn_id: "t" } });
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread], events,
    });
    const { container } = render(<App transport={transport} />);
    await screen.findByText("View work");
    const scroll = container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")!;
    scroll.scrollTop = 148;
    fireEvent.keyDown(window, { key: "f", ctrlKey: true });
    const input = screen.getByRole("textbox", { name: "Find in thread" });
    fireEvent.change(input, { target: { value: "trace" } });
    expect(screen.getByText("trace first")).toBeInTheDocument();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getByText("trace second")).toBeInTheDocument();
    expect(screen.queryByText("trace first")).toBeNull();
    fireEvent.change(input, { target: { value: "needle" } });
    expect(screen.getByText(/Needle one/)).toBeInTheDocument();
    expect(screen.queryByText("Needle two")).toBeNull();
    expect(screen.getByText("1 / 3")).toBeInTheDocument();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getByText("Needle two")).toBeInTheDocument();
    expect(screen.queryByText(/Needle one/)).toBeNull();
    scroll.scrollTop = 44;
    fireEvent.keyDown(input, { key: "Escape" });
    expect(scroll.scrollTop).toBe(148);
    expect(screen.queryByText("Needle two")).toBeNull();
    fireEvent.click(screen.getByText("View work"));
    expect(screen.getAllByText("Read")).toHaveLength(3);
    fireEvent.click(screen.getByRole("button", { name: /Read one/ }));
    fireEvent.click(screen.getByText("Show full output"));
    expect(screen.getByText(/Needle one/)).toBeInTheDocument();
    fireEvent.click(screen.getByText("Show less"));
    expect(screen.queryByText(/Needle one/)).toBeNull();
    fireEvent.click(screen.getByText("three"));
    fireEvent.keyDown(window, { key: "f", metaKey: true });
    fireEvent.change(screen.getByLabelText("Find in thread"), { target: { value: "needle two" } });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.getByText("Needle three")).toBeInTheDocument();
    expect(screen.queryByText("Needle two")).toBeNull();
  });

  it("keeps captured hunks independent from the filtered workspace diff and global totals", async () => {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const base = { thread_id: thread.id, turn_id: "t", created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project], workspaces: [workspace], instances: [instance], threads: [thread],
      events: [
        { ...base, seq: 1, kind: "user_message", payload: { text: "Change file" } },
        { ...base, seq: 2, kind: "tool_call", payload: { tool_call_id: "edit", kind: "file_change",
          input: { kind: "file_change", changes: [{ path: "proposal.rs", change: { kind: "create" }, diff: "+proposed" }] } } },
        { ...base, seq: 3, kind: "tool_result", payload: { tool_call_id: "edit", kind: "file_change", status: "completed",
          file_changes: [{ path: workspace.path + "/a.rs", change: { kind: "update" },
            diff: "--- a.rs\n+++ a.rs\n@@ -1 +1 @@\n-old\n+captured" }] } },
        { ...base, seq: 4, kind: "turn_completed", payload: { turn_id: "t" } },
      ],
      diffsByWs: { [workspace.id]: {
        workspace_id: workspace.id, scope: "working_tree", detail: "full", base_ref: "main",
        files: ["a.rs", "b.rs"].map(path => ({
          old_path: path, new_path: path, status: "modified", additions: 5, deletions: 2,
          is_binary: false, is_truncated: false, hunks: [],
        })),
        total_additions: 10, total_deletions: 4, is_truncated: false,
      } },
    });
    const { container } = render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: /M a\.rs/ }));
    expect(screen.getByText(/\+captured/)).toBeInTheDocument();
    expect(screen.queryByText(/proposal.rs/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open a.rs in Diff" }));
    await screen.findByText("Show all 2");
    expect(container.querySelectorAll("[data-file-status]")).toHaveLength(1);
    expect(container.querySelector("[data-file-status]")).toHaveTextContent("a.rs");
    expect(screen.getAllByText("+10").length).toBeGreaterThan(0);
    fireEvent.click(screen.getByText("Show all 2"));
    expect(container.querySelectorAll("[data-file-status]")).toHaveLength(2);
    expect(screen.getByText(/\+captured/)).toBeInTheDocument();
  });

  it("jumps accurately across multi-hunk multi-patch same-basename files, repeats on re-click, preserves scroll/focus, and degrades coordinate-less patches", async () => {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const base = { thread_id: thread.id, turn_id: "t_multi", created_at_ms: now };
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thread],
      events: [
        { ...base, seq: 1, kind: "user_message", payload: { text: "Edit duplicate basenames" } },
        {
          ...base,
          seq: 2,
          kind: "tool_call",
          payload: { tool_call_id: "e1", kind: "file_change", input: { kind: "file_change", changes: [] } },
        },
        {
          ...base,
          seq: 3,
          kind: "tool_result",
          payload: {
            tool_call_id: "e1",
            kind: "file_change",
            status: "completed",
            file_changes: [
              // Patch 1 on pkg/a/mod.rs with 2 hunks
              {
                path: workspace.path + "/pkg/a/mod.rs",
                change: { kind: "update" },
                diff: [
                  "--- a/pkg/a/mod.rs",
                  "+++ b/pkg/a/mod.rs",
                  "@@ -1,3 +1,3 @@ fn top",
                  " fn top() {",
                  "-    top_old();",
                  "+    top_new();",
                  " }",
                  "@@ -30,3 +30,3 @@ fn bottom",
                  " fn bottom() {",
                  "-    bottom_old_a();",
                  "+    bottom_new_a();",
                  " }",
                ].join("\n"),
              },
              // Patch 2 on pkg/a/mod.rs in the SAME turn
              {
                path: workspace.path + "/pkg/a/mod.rs",
                change: { kind: "update" },
                diff: [
                  "--- a/pkg/a/mod.rs",
                  "+++ b/pkg/a/mod.rs",
                  "@@ -60,2 +60,3 @@ fn tail",
                  " fn tail() {",
                  "+    second_patch_line();",
                  " }",
                ].join("\n"),
              },
              // Sibling file with identical basename (`mod.rs`) and coordinate-less fragment diff
              {
                path: workspace.path + "/pkg/b/mod.rs",
                change: { kind: "update" },
                diff: "+fragment without hunk header",
              },
            ],
          },
        },
        { ...base, seq: 4, kind: "turn_completed", payload: { turn_id: "t_multi" } },
      ],
      diffsByWs: {
        [workspace.id]: {
          workspace_id: workspace.id,
          scope: "working_tree",
          detail: "full",
          base_ref: "main",
          files: [
            {
              old_path: "pkg/a/mod.rs",
              new_path: "pkg/a/mod.rs",
              status: "modified",
              additions: 3,
              deletions: 2,
              is_binary: false,
              is_truncated: false,
              hunks: [
                {
                  header: "@@ -1,3 +1,3 @@ fn top",
                  old_start: 1,
                  old_count: 3,
                  new_start: 1,
                  new_count: 3,
                  hunk_fingerprint: "v1:a-top",
                  lines: [
                    { kind: "context", old_line: 1, new_line: 1, content: "fn top() {" },
                    { kind: "deleted", old_line: 2, new_line: null, content: "    top_old();" },
                    { kind: "added", old_line: null, new_line: 2, content: "    top_new();" },
                    { kind: "context", old_line: 3, new_line: 3, content: "}" },
                  ],
                },
                {
                  header: "@@ -30,3 +30,3 @@ fn bottom",
                  old_start: 30,
                  old_count: 3,
                  new_start: 30,
                  new_count: 3,
                  hunk_fingerprint: "v1:a-bottom",
                  lines: [
                    { kind: "context", old_line: 30, new_line: 30, content: "fn bottom() {" },
                    { kind: "deleted", old_line: 31, new_line: null, content: "    bottom_old_a();" },
                    { kind: "added", old_line: null, new_line: 31, content: "    bottom_new_a();" },
                    { kind: "context", old_line: 32, new_line: 32, content: "}" },
                  ],
                },
                {
                  header: "@@ -60,2 +60,3 @@ fn tail",
                  old_start: 60,
                  old_count: 2,
                  new_start: 60,
                  new_count: 3,
                  hunk_fingerprint: "v1:a-tail",
                  lines: [
                    { kind: "context", old_line: 60, new_line: 60, content: "fn tail() {" },
                    { kind: "added", old_line: null, new_line: 61, content: "    second_patch_line();" },
                    { kind: "context", old_line: 61, new_line: 62, content: "}" },
                  ],
                },
              ],
            },
            {
              old_path: "pkg/b/mod.rs",
              new_path: "pkg/b/mod.rs",
              status: "modified",
              additions: 1,
              deletions: 0,
              is_binary: false,
              is_truncated: false,
              hunks: [
                {
                  header: "@@ -30,3 +30,3 @@ fn bottom",
                  old_start: 30,
                  old_count: 3,
                  new_start: 30,
                  new_count: 3,
                  hunk_fingerprint: "v1:b-bottom",
                  lines: [
                    { kind: "context", old_line: 30, new_line: 30, content: "fn bottom() {" },
                    { kind: "added", old_line: null, new_line: 31, content: "    bottom_new_b();" },
                    { kind: "context", old_line: 31, new_line: 32, content: "}" },
                  ],
                },
              ],
            },
            {
              old_path: "unrelated.rs",
              new_path: "unrelated.rs",
              status: "modified",
              additions: 6,
              deletions: 2,
              is_binary: false,
              is_truncated: false,
              hunks: [],
            },
          ],
          total_additions: 10,
          total_deletions: 4,
          is_truncated: false,
        },
      },
    });

    const scrollSpy = vi.fn();
    const origScrollIntoView = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = scrollSpy;
    try {
      const { container } = render(<App transport={transport} />);
      fireEvent.click(await screen.findByTitle("pkg/b/mod.rs"));
      fireEvent.click(screen.getByTitle("pkg/a/mod.rs"));

      // Coordinate-less patch on pkg/b/mod.rs preserves raw text without fabricating line buttons.
      expect(screen.getByText("+fragment without hunk header")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /Jump to pkg\/b\/mod\.rs/i })).toBeNull();

      // Simulate user scrolled mid-conversation with button focused before clicking patch jump.
      const timelineScroll = container.querySelector<HTMLElement>(".harn-scroll.harn-stage-gutter")!;
      timelineScroll.scrollTop = 180;

      // Click the 2nd hunk's deleted line (old line 31) in pkg/a/mod.rs.
      const oldLineBtn = screen.getByRole("button", {
        name: "Jump to pkg/a/mod.rs old line 31",
      });
      oldLineBtn.focus();
      fireEvent.click(oldLineBtn);

      await waitFor(() => {
        const hits = container.querySelectorAll('[data-diff-target-line="true"]');
        expect(hits).toHaveLength(1);
        expect(hits[0]).toHaveAttribute("data-diff-target-side", "old");
        expect(hits[0]).toHaveTextContent("bottom_old_a();");
      });
      // Must NOT match pkg/b/mod.rs or alter workspace-wide totals (+10 -4).
      expect(screen.getByText("Show all 3")).toBeInTheDocument();
      expect(screen.getAllByText("+10").length).toBeGreaterThan(0);
      expect(document.activeElement).toBe(oldLineBtn);
      expect(timelineScroll.scrollTop).toBe(180);

      // Jump to the 2nd patch in the same turn (pkg/a/mod.rs new line 61).
      const secondPatchBtn = screen.getByRole("button", {
        name: "Jump to pkg/a/mod.rs new line 61",
      });
      fireEvent.click(secondPatchBtn);
      await waitFor(() => {
        const hits = container.querySelectorAll('[data-diff-target-line="true"]');
        expect(hits).toHaveLength(1);
        expect(hits[0]).toHaveAttribute("data-diff-target-side", "new");
        expect(hits[0]).toHaveTextContent("second_patch_line();");
      });

      // Collapse pkg/a/mod.rs, then re-click the SAME line button -> must re-expand and re-scroll!
      const callsBefore = scrollSpy.mock.calls.length;
      fireEvent.click(screen.getByRole("button", { name: /modified pkg\/a\/mod\.rs/i }));
      expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(0);
      fireEvent.click(secondPatchBtn);
      await waitFor(() => {
        expect(container.querySelectorAll('[data-diff-target-line="true"]')).toHaveLength(1);
        expect(scrollSpy.mock.calls.length).toBeGreaterThan(callsBefore);
      });
    } finally {
      Element.prototype.scrollIntoView = origScrollIntoView;
    }
  });

  it("renders Codex Tier-1 tools, expandable arguments, neutral agent_activity rows, and review rationale in WorkRail and LiveStatusBar", async () => {
    const { now, project, workspace, instance } = makeSeed();
    const thr: Thread = {
      id: "thr_codex_tier1_ui",
      workspace_id: workspace.id,
      role: { kind: "user" },
      hold_auto_wake: false,
      parent_thread_id: null,
      provider_instance_id: instance.id,
      model_id: "gpt-5.4",
      permission_mode: "auto",
      provider_session_id: "codex_s1",
      title: "Tier-1 Codex tools",
      status: { state: "running", turn_id: "trn_t1" },
      total_input_tokens: 0,
      total_output_tokens: 0,
      created_at_ms: now - 5_000,
      updated_at_ms: now,
    };
    const events: ThreadEvent[] = [
      {
        seq: 1,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "user_message",
        payload: { text: "Inspect screenshot and query docs" },
        created_at_ms: now - 4_000,
      },
      {
        seq: 2,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "turn_started",
        payload: { turn_id: "trn_t1" },
        created_at_ms: now - 3_900,
      },
      {
        seq: 3,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_call",
        payload: {
          tool_call_id: "iv_1",
          kind: "read",
          input: {
            kind: "generic",
            title: "/workspace/demo-repo/screenshots/login.png",
            arguments: { path: "/workspace/demo-repo/screenshots/login.png" },
          },
        },
        created_at_ms: now - 3_500,
      },
      {
        seq: 4,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_result",
        payload: { tool_call_id: "iv_1", kind: "read", status: "completed" },
        created_at_ms: now - 3_400,
      },
      {
        seq: 5,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "agent_activity",
        payload: {
          activity_id: "cmp_ui_1",
          activity: { kind: "context_compaction", phase: "completed" },
        },
        created_at_ms: now - 3_300,
      },
      {
        seq: 6,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "agent_activity",
        payload: {
          activity_id: "sa_ui_1",
          activity: {
            kind: "sub_agent",
            agent_path: "reviewer",
            agent_thread_id: "thr_sub_ui",
            activity: "started",
            model: "gpt-5.4",
            reasoning_effort: "high",
          },
        },
        created_at_ms: now - 3_250,
      },
      {
        seq: 7,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_call",
        payload: {
          tool_call_id: "col_ui_1",
          kind: "sub_agent",
          input: {
            kind: "generic",
            title: "spawn agent",
            arguments: { prompt: "Audit migration tests" },
          },
        },
        created_at_ms: now - 3_200,
      },
      {
        seq: 8,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_result",
        payload: { tool_call_id: "col_ui_1", kind: "sub_agent", status: "completed" },
        created_at_ms: now - 3_150,
      },
      {
        seq: 9,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_result",
        payload: {
          tool_call_id: "ig_ui_1",
          kind: "image_generation",
          input: {
            kind: "generic",
            title: "/workspace/demo-repo/diagram.png",
            arguments: { transparentBackground: true },
          },
          status: "completed",
          output: "Saved to: /workspace/demo-repo/diagram.png",
        },
        created_at_ms: now - 3_100,
      },
      {
        seq: 10,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_call",
        payload: {
          tool_call_id: "cmd_denied",
          kind: "command_execution",
          input: { kind: "command", command: "rm -rf /tmp/out" },
        },
        created_at_ms: now - 3_000,
      },
      {
        seq: 11,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_result",
        payload: {
          tool_call_id: "cmd_denied",
          kind: "command_execution",
          status: "declined",
          auto_review: {
            decision: "denied",
            mode: "auto",
            reason: "risk_critical",
            rationale: "Recursive deletion outside workspace is disallowed.",
          },
        },
        created_at_ms: now - 2_900,
      },
      {
        seq: 12,
        thread_id: thr.id,
        turn_id: "trn_t1",
        kind: "tool_call",
        payload: {
          tool_call_id: "mcp_live",
          kind: "generic",
          input: {
            kind: "generic",
            title: "context7/query-docs",
            arguments: { libraryId: "/tokio-rs/tokio", topic: "select" },
          },
        },
        created_at_ms: now - 2_000,
      },
    ];

    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thr],
      events,
    });
    render(<App transport={transport} />);

    // Expand `Earlier work` to verify all steps in the running turn (including collapsed earlier ones).
    fireEvent.click(await screen.findByRole("button", { name: /Earlier work · 3/i }));

    act(() => transport.emit({
      method: NOTIF_THREAD_STREAM_SNAPSHOT,
      params: {
        workspace_id: workspace.id,
        thread_id: thr.id,
        turn_id: "trn_t1",
        updated_at_ms: now - 1_000,
        items: [{
          kind: "tool_output",
          tool_call_id: "mcp_live",
          output: "Resolving docs index...\nLoading tokio snippets...\n",
          updated_at_ms: now - 1_000,
        }],
      },
    }));

    // Image view shows short filename with full path in tooltip and stays non-expandable (trivial `{path}`).
    const readBtn = screen.getByRole("button", { name: /Read\s+login\.png/i });
    expect(readBtn).toHaveAttribute(
      "title",
      "Read /workspace/demo-repo/screenshots/login.png",
    );
    expect(readBtn).toBeDisabled();

    // Neutral activity rows render without `Think` or `Tool` prefixes.
    expect(screen.getByText("Context compacted")).toBeInTheDocument();
    expect(screen.queryByText(/Think\s+Context compacted/i)).toBeNull();
    expect(screen.getByText("reviewer")).toBeInTheDocument();
    expect(screen.getByText("· started")).toBeInTheDocument();
    expect(screen.getByText("gpt-5.4 · high")).toBeInTheDocument();

    // Semantic Sub-agent and Generate image steps render cleanly without `Tool` prefix and expose Arguments on expand.
    const subAgentBtn = screen.getByRole("button", { name: /Sub-agent\s+spawn agent/i });
    expect(subAgentBtn).toBeEnabled();
    fireEvent.click(subAgentBtn);
    expect(screen.getAllByText("Arguments")).toHaveLength(1);
    expect(screen.getByText(/"Audit migration tests"/)).toBeInTheDocument();

    const imgGenBtn = screen.getByRole("button", { name: /Generate image\s+diagram\.png/i });
    expect(imgGenBtn).toBeEnabled();

    // Hard guardian denial renders `Auto-denied` and expandable `Reason` rationale.
    expect(screen.getByText("Auto-denied")).toBeInTheDocument();
    expect(screen.getByText(/risk critical/i)).toBeInTheDocument();
    expect(screen.queryByText(/Recursive deletion outside workspace/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Reason" }));
    expect(screen.getByText("Recursive deletion outside workspace is disallowed.")).toBeInTheDocument();

    // Streaming MCP progress renders inline in WorkRail and LiveStatusBar shows the active MCP tool.
    expect(screen.getByText(/Loading tokio snippets/)).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Tool context7/query-docs");

    // ThreadSearch shares WorkRail's argument formatting: hidden `{path}` on Read does not create
    // a duplicate hit for `login.png`, while pasted formatted JSON fields match cleanly.
    fireEvent.keyDown(window, { key: "f", ctrlKey: true });
    const searchInput = await screen.findByLabelText("Find in thread");
    fireEvent.change(searchInput, { target: { value: "login.png" } });
    expect(screen.getByText("1 / 1")).toBeInTheDocument();

    fireEvent.change(searchInput, { target: { value: '"prompt": "Audit migration tests"' } });
    expect(screen.getByText("1 / 1")).toBeInTheDocument();
  });

  it("renders flat turn footer telemetry, places WorkerBrief ahead of Earlier work, and closes Composer menus on Escape before cancelling draft", async () => {
    const { now, project, workspace, instance, thread } = traceSeed({ state: "idle" });
    const childThread: Thread = {
      ...thread,
      id: "thr_worker_layout",
      role: { kind: "worker", dispatch_depth: 1 },
      parent_thread_id: thread.id,
      title: "Review worker",
      status: { state: "running", turn_id: "wt1" },
    };
    const workerStepEvents: ThreadEvent[] = ["w1", "w2", "w3", "w4"].flatMap<ThreadEvent>((id, idx) => [
      {
        seq: 12 + idx * 2, thread_id: childThread.id, turn_id: "wt1", created_at_ms: now - 2_500 + idx * 100,
        kind: "tool_call",
        payload: { tool_call_id: id, kind: "command_execution", input: { kind: "command", command: `echo ${id}` } },
      },
      {
        seq: 13 + idx * 2, thread_id: childThread.id, turn_id: "wt1", created_at_ms: now - 2_450 + idx * 100,
        kind: "tool_result",
        payload: { tool_call_id: id, kind: "command_execution", status: "completed", output: "ok" },
      },
    ]);
    const events: ThreadEvent[] = [
      // Turn 1: no WorkRail -> direct duration + flat token usage in footer.
      {
        seq: 1, thread_id: thread.id, turn_id: "t1", created_at_ms: now - 10_000,
        kind: "user_message", payload: { text: "Direct answer turn" },
      },
      {
        seq: 2, thread_id: thread.id, turn_id: "t1", created_at_ms: now - 7_500,
        kind: "assistant_message", payload: { item_id: "a1", phase: "final_answer", text: "Done directly." },
      },
      {
        seq: 3, thread_id: thread.id, turn_id: "t1", created_at_ms: now - 7_400,
        kind: "usage_reported",
        payload: {
          delta_input_tokens: 1200,
          delta_output_tokens: 340,
          usage: { scope: "incremental", input_tokens: 1200, output_tokens: 340, total_tokens: 1540 },
        },
      },
      {
        seq: 4, thread_id: thread.id, turn_id: "t1", created_at_ms: now - 7_300,
        kind: "turn_completed", payload: { turn_id: "t1", duration_ms: 2_700 },
      },
      // Turn 2: with WorkRail -> `Worked for 4s` above, footer shows `View work` + flat usage without duplicating duration.
      {
        seq: 5, thread_id: thread.id, turn_id: "t2", created_at_ms: now - 5_000,
        kind: "user_message", payload: { text: "Tool-backed turn" },
      },
      {
        seq: 6, thread_id: thread.id, turn_id: "t2", created_at_ms: now - 4_500,
        kind: "tool_call",
        payload: { tool_call_id: "tc_1", kind: "command_execution", input: { kind: "command", command: "cargo check" } },
      },
      {
        seq: 7, thread_id: thread.id, turn_id: "t2", created_at_ms: now - 2_000,
        kind: "tool_result",
        payload: { tool_call_id: "tc_1", kind: "command_execution", status: "completed", output: "ok" },
      },
      {
        seq: 8, thread_id: thread.id, turn_id: "t2", created_at_ms: now - 1_200,
        kind: "assistant_message", payload: { item_id: "a2", phase: "final_answer", text: "Checks green." },
      },
      {
        seq: 9, thread_id: thread.id, turn_id: "t2", created_at_ms: now - 1_100,
        kind: "usage_reported",
        payload: {
          delta_input_tokens: 261_000,
          delta_output_tokens: 5_800,
          usage: { scope: "incremental", input_tokens: 261_000, output_tokens: 5_800, total_tokens: 266_800 },
        },
      },
      {
        seq: 10, thread_id: thread.id, turn_id: "t2", created_at_ms: now - 1_000,
        kind: "turn_completed", payload: { turn_id: "t2", duration_ms: 4_000 },
      },
      // Worker child thread without a user prompt: WorkerBrief must render before Earlier work.
      {
        seq: 11, thread_id: childThread.id, turn_id: "wt1", created_at_ms: now - 3_000,
        kind: "worker_brief",
        payload: {
          batch_id: "b1",
          run_id: "r1",
          parent_thread_id: thread.id,
          brief: "Audit auth middleware",
          paths: ["src/auth.rs"],
          workspace: { mode: "inherit" }, write_access: "read_only",
        },
      },
      ...workerStepEvents,
    ];
    const transport = new Phase1TestTransport({
      projects: [project],
      workspaces: [workspace],
      instances: [instance],
      threads: [thread, childThread],
      events,
    });

    render(<App transport={transport} />);
    await screen.findByText("Checks green.");

    // Turn 1 footer: direct duration + flat usage, no popover or delta labels.
    expect(screen.getByText("2.7s")).toBeVisible();
    expect(screen.getByText("1.2k in · 340 out")).toBeVisible();
    // Turn 2 footer: `View work` + flat usage, duration shown once above in `Worked for 4s`.
    expect(screen.getByRole("button", { name: "Worked for 4s" })).toBeVisible();
    expect(screen.getByRole("button", { name: "View work" })).toBeVisible();
    expect(screen.getByText("261k in · 5.8k out")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Timing & usage" })).toBeNull();
    expect(screen.queryByText(/delta/i)).toBeNull();

    // Opening a new-thread draft + permission menu: first Escape closes only the menu, second Escape cancels draft cleanly.
    fireEvent.click(screen.getByRole("button", { name: "New thread tab" }));
    const modeBtn = await screen.findByRole("button", { name: "Approve for me" });
    fireEvent.click(modeBtn);
    expect(screen.getByRole("menu", { name: "Permission mode" })).toBeVisible();
    expect(modeBtn).toHaveAttribute("aria-expanded", "true");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("menu", { name: "Permission mode" })).toBeNull();
    expect(screen.getByRole("region", { name: "Workspace brief" })).toBeVisible();
    expect(modeBtn).toHaveAttribute("aria-expanded", "false");

    fireEvent.keyDown(window, { key: "Escape" });
    await screen.findByText("Checks green.");
    expect(screen.queryByRole("region", { name: "Workspace brief" })).toBeNull();
    const lockedModeBtn = screen.getByRole("button", { name: "Read-only" });
    expect(lockedModeBtn).toBeDisabled();
    expect(lockedModeBtn).toHaveAttribute("aria-expanded", "false");

    // Switch to worker child thread: WorkerBrief must precede `Earlier work · 1` in DOM order.
    fireEvent.click(screen.getByTitle(/Review worker/i));
    const brief = await screen.findByText("Audit auth middleware");
    const earlier = await screen.findByRole("button", { name: "Earlier work · 1" });
    expect(brief.compareDocumentPosition(earlier) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("keeps clamped turn jumps anchored inside the inner scroller and resolves stacked Escape layers in strict order", async () => {
    const { formatTokensCompact } = await import("@/lib/format");
    expect(formatTokensCompact(99_949)).toBe("99.9k");
    expect(formatTokensCompact(99_950)).toBe("100k");
    expect(formatTokensCompact(99_999)).toBe("100k");
    expect(formatTokensCompact(999_499)).toBe("999k");
    expect(formatTokensCompact(999_500)).toBe("1.0M");
    expect(formatTokensCompact(999_999)).toBe("1.0M");

    const { viewport } = renderLiveTrace(["1", "2", "3", "4", "5", "6", "7"]);
    await screen.findByText("Question 7");
    const scroll = viewport();
    const articles = Array.from(scroll.querySelectorAll<HTMLElement>("[data-turn-key]"));
    expect(articles).toHaveLength(7);

    let scrollTop = 500;
    Object.defineProperties(scroll, {
      clientHeight: { value: 400 },
      scrollHeight: { value: 900 },
      scrollTop: { get: () => scrollTop, set: (n) => { scrollTop = Math.max(0, Math.min(500, n)); } },
    });
    scroll.getBoundingClientRect = () => new DOMRect(0, 44, 900, 400);
    articles.forEach((article, idx) => {
      article.getBoundingClientRect = () => new DOMRect(0, 44 + 24 + idx * 120 - scrollTop, 760, 100);
    });

    const scrollIntoViewSpy = vi.fn();
    const origScrollIntoView = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = scrollIntoViewSpy;
    try {
      // Jumping to Turn 7 (latest, clamped at bottom) stays following and never calls unconstrained scrollIntoView.
      fireEvent.click(screen.getByRole("button", { name: /Jump to turn 7/i }));
      expect(scrollIntoViewSpy).not.toHaveBeenCalled();
      expect(screen.getByRole("navigation", { name: "Turn 7 of 7" })).toBeVisible();
      expect(screen.queryByText("Jump to latest")).toBeNull();

      // Jumping to Turn 6 (clamped at bottom where Turn 4 is at top of viewport) keeps Turn 6 highlighted across scroll echo.
      fireEvent.click(screen.getByRole("button", { name: /Jump to turn 6/i }));
      expect(scrollIntoViewSpy).not.toHaveBeenCalled();
      expect(screen.getByRole("navigation", { name: "Turn 6 of 7" })).toBeVisible();
      fireEvent.scroll(scroll);
      await act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())));
      expect(screen.getByRole("navigation", { name: "Turn 6 of 7" })).toBeVisible();
    } finally {
      Element.prototype.scrollIntoView = origScrollIntoView;
    }

    // Stacked Escape #1: Ctrl+F search + hovered TurnTickRail -> first Esc closes only Turn index, second closes search.
    fireEvent.keyDown(window, { key: "f", ctrlKey: true });
    const searchInput = await screen.findByLabelText("Find in thread");
    fireEvent.change(searchInput, { target: { value: "Question" } });
    fireEvent.mouseEnter(screen.getByRole("navigation", { name: /Turn 6 of 7/i }));
    expect(screen.getByRole("menu", { name: "Turn index" })).toBeVisible();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("menu", { name: "Turn index" })).toBeNull();
    expect(screen.getByLabelText("Find in thread")).toHaveValue("Question");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByLabelText("Find in thread")).toBeNull();

    // Stacked Escape #2: Thread actions menu + Mod+K modal -> first Esc closes modal, second closes Thread actions.
    fireEvent.click(screen.getByRole("button", { name: "Thread actions" }));
    expect(screen.getByRole("menu", { name: "Active thread actions" })).toBeVisible();
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    expect(screen.getByRole("dialog", { name: "Search & Jump" })).toBeVisible();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Search & Jump" })).toBeNull();
    expect(screen.getByRole("menu", { name: "Active thread actions" })).toBeVisible();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("menu", { name: "Active thread actions" })).toBeNull();
  });
});
