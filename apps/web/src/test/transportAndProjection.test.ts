import { describe, expect, it, vi } from "vitest";
import {
  METHOD_ANNOTATION_CREATE,
  RPC_CODE_ANCHOR_MISMATCH,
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
  METHOD_PROVIDER_UPDATE_INSTANCE,
  METHOD_PROVIDER_LIST_INSTANCES,
  METHOD_WORKER_CANCEL,
  METHOD_WORKER_LIST_TARGETS,
  METHOD_WORKER_DISPATCH,
  METHOD_WORKER_STATUS,
  METHOD_WORKER_STOP_ALL,
  METHOD_WORKER_WAKE_NOW,
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  METHOD_THREAD_ANSWER_QUESTION,
  METHOD_THREAD_CREATE,
  METHOD_THREAD_CANCEL_TURN,
  METHOD_THREAD_QUEUE,
  METHOD_THREAD_DELETE,
  NOTIF_WORKER_BATCH_CHANGED,
  METHOD_THREAD_EVENTS,
  METHOD_THREAD_LIST,
  METHOD_THREAD_MARK_READ,
  METHOD_THREAD_RESOLVE_APPROVAL,
  METHOD_THREAD_SEND_MESSAGE,
  METHOD_WORKSPACE_CREATE,
  METHOD_WORKSPACE_DIFF,
  METHOD_WORKSPACE_LIST,
  METHOD_WORKSPACE_PREFLIGHT_CREATE,
  METHOD_WORKSPACE_REMOVE,
  NOTIF_PROJECTION_SNAPSHOT_END,
  NOTIF_CATALOG_CHANGED,
  NOTIF_CATALOG_SNAPSHOT,
  NOTIF_EVENT_APPENDED,
  NOTIF_FOCUS_COUNTS_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  NOTIF_THREAD_STREAM_DELTA,
  PROTOCOL_VERSION,
  RPC_CODE_ANNOTATION_DETACHED,
  RPC_CODE_BRANCH_IN_USE,
  RPC_CODE_DIRTY_WORKSPACE,
  RPC_CODE_INVALID_PARAMS,
  RPC_CODE_INVALID_STATE_TRANSITION,
  RPC_CODE_NOT_FOUND,
  type StreamDelta,
  type Thread,
  type ThreadEvent,
  type ThreadStreamSnapshotNotification,
  type Workspace,
} from "@/generated/protocol";
import { brief, dispatched, wake, workerBatch } from "./workerFixtures";
import { orderWorkspaceThreads, summarizeAutoWorkers } from "@/lib/workerThreads";
import { orderProjectWorkspaces } from "@/lib/workspaceTree";
import { driverWorkerProtectionNotes, isRateLimited } from "@/lib/driver";
import { applyQuotaUpdated, createInitialCatalogState } from "@/state/catalogReducer";
import { HarnRpcError, MockTransport, type RpcNotificationEvent } from "@/rpc";
import { truncateCodePoints } from "@/lib/format";
import {
  parsePromptAttachments,
  serializeComposerPrompt,
  summarizePromptFirstLine,
} from "@/lib/promptAttachments";
import {
  sanitizeMarkdownUrl,
  splitStreamingMarkdownBlocks,
} from "@/components/ui/MarkdownContent";
import { formatToolArguments, stripShellWrapper, summarizeToolStep } from "@/lib/toolSummary";
import { workWindow } from "@/components/stage/workTrace";
import {
  overlayLiveTurn,
  projectThreadTimeline,
  projectThreadTimelineIncremental,
  TimelineProjectionCache,
} from "@/state/timelineProjection";
import { WorkbenchController } from "@/state/workbenchController";
import { mergeEventsBatch } from "@/state/workbenchStore";

describe("MockTransport Gate 1 state machine invariants", () => {
  it("validates protocol version handshake and replays events after_seq followed by projection snapshot", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const hello = await transport.call(METHOD_SYSTEM_HELLO, {
      protocol_version: PROTOCOL_VERSION,
      client_kind: "web",
    });
    expect(hello.daemon.version).toBe("0.1.0");
    expect(hello.latest_event_seq).toBeGreaterThan(0);

    const pushed: RpcNotificationEvent[] = [];
    transport.onNotification((n) => pushed.push(n));

    const sub = await transport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, { after_seq: 0 });
    expect(sub).toEqual({ latest_event_seq: hello.latest_event_seq });
    expect(pushed.some((e) => e.method === NOTIF_EVENT_APPENDED)).toBe(true);
    const snapshotIdx = pushed.findIndex((e) => e.method === NOTIF_CATALOG_SNAPSHOT);
    const firstStatusIdx = pushed.findIndex((e) => e.method === NOTIF_THREAD_STATUS_CHANGED);
    const focusIdx = pushed.findIndex((e) => e.method === NOTIF_FOCUS_COUNTS_CHANGED);
    expect(snapshotIdx).toBeGreaterThanOrEqual(0);
    expect(firstStatusIdx).toBeGreaterThan(snapshotIdx);
    expect(focusIdx).toBeGreaterThan(snapshotIdx);
    expect(pushed.at(-1)).toEqual({ method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} });

    transport.close();
  });

  it("blocks all review note writes after disconnect and resumes listing on reconnect", async () => {
    const transport = new MockTransport();
    const controller = new WorkbenchController(transport);
    const call = vi.spyOn(transport, "call");
    controller.connect(transport);
    try {
      await vi.waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
      controller.disconnect();
      call.mockClear();
      const workspaceId = "ws_feat_auth";
      for (const attempt of [
        controller.createDiffAnnotation({
          workspaceId, filePath: "file", side: "new", scope: "working_tree",
          startLine: 1, endLine: 1, bodyMd: "review",
          expectedAnchor: { target_lines: ["a"], before_context: [], after_context: [] },
        }),
        controller.updateDiffAnnotation({ annotationId: "ann_1", expectedRevision: 1, bodyMd: "change" }),
        controller.deleteDiffAnnotation("ann_1"),
        controller.sendAnnotationsBatch({ workspaceId, targetThreadId: "thr_main", annotationIds: ["ann_1"] }),
      ]) {
        await expect(attempt).rejects.toThrow("Reconnect to harnd");
      }
      expect(call.mock.calls.filter(([method]) => method.startsWith("annotation."))).toEqual([]);

      controller.connect(transport);
      await vi.waitFor(() => expect(controller.getSnapshot().connectionState).toBe("connected"));
      controller.setDiffPaneVisible(true);
      await controller.refreshDiff();
      expect(call.mock.calls.some(([method]) => method === METHOD_ANNOTATION_LIST)).toBe(true);
    } finally {
      controller.disconnect();
      transport.close();
    }
  });

  it("discovers and settles a protected mock delivery exactly once", async () => {
    const transport = new MockTransport();
    const workspace_id = "ws_feat_auth";
    try {
      const { thread } = await transport.call(METHOD_THREAD_CREATE, { workspace_id, provider_instance_id: "prov_agy" });
      const query = { workspace_id, target_thread_id: thread.id, client_request_id: "uncertain" };
      transport.queueUncertainBatch();
      await expect(transport.call(METHOD_ANNOTATION_SEND_BATCH, {
        ...query, items: [{ id: "ann_1", expected_revision: 1 }],
      })).rejects.toThrow("Delivery uncertain");
      const snapshot = await transport.call(METHOD_ANNOTATION_LIST, { workspace_id, reconcile: "skip" });
      expect(snapshot.pending_batches).toMatchObject([{
        client_request_id: query.client_request_id, target_thread_id: thread.id,
        state: "uncertain", annotation_ids: ["ann_1"],
      }]);
      await expect(transport.call(METHOD_ANNOTATION_DELETE, {
        annotation_id: "ann_1", expected_revision: 1,
      })).rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });
      const params = { workspace_id, client_request_id: query.client_request_id };
      const result = await transport.call(METHOD_ANNOTATION_SETTLE_BATCH, { ...params, resolution: "mark_sent" });
      expect(result.annotations).toMatchObject([{ id: "ann_1", revision: 2, status: "sent" }]);
      expect(await transport.call(METHOD_ANNOTATION_RECONCILE_BATCH, query)).toEqual(result.receipt);
      await expect(transport.call(METHOD_ANNOTATION_SETTLE_BATCH, {
        ...params, resolution: "release_to_open",
      })).rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });
    } finally {
      transport.close();
    }
  });

  it("isolates mock workers and keeps historical placement when the checkout is removed", async () => {
    const transport = new MockTransport();
    const parent = { parent_thread_id: "thr_main" };
    const { targets } = await transport.call(METHOD_WORKER_LIST_TARGETS, {});
    const { provider_instance_id, driver_kind } = targets[0]!;
    expect(driverWorkerProtectionNotes(driver_kind).read_write).toBeTruthy();
    const { batch } = await transport.call(METHOD_WORKER_DISPATCH, {
      ...parent, wake_mode: "manual",
      tasks: [{
        target: { target: "new_thread", provider_instance_id, workspace: { mode: "new_child", branch_name: "worker/topic" } },
        brief: "edit", paths: [],
      }],
    });
    const run = batch.runs[0]!;
    expect(run.write_access).toBe("read_write");
    const { workspace } = run;
    if (workspace.mode !== "isolated" || !workspace.workspace_id) throw new Error("Missing child workspace");
    expect(workspace.branch_or_change).toBe("worker/topic");
    expect(workspace.workspace_id).not.toBe(batch.workspace_id);
    await transport.call(METHOD_WORKER_CANCEL, { ...parent, run_id: run.run_id });
    const { batch: reused } = await transport.call(METHOD_WORKER_DISPATCH, {
      ...parent, wake_mode: "manual", tasks: [{
        target: { target: "existing_worker", worker_thread_id: run.worker_thread_id! }, brief: "continue", paths: [],
      }],
    });
    expect(reused.runs[0]?.workspace).toEqual(workspace);
    await transport.call(METHOD_WORKSPACE_REMOVE, {
      workspace_id: workspace.workspace_id, child_policy: { kind: "keep_children" }, remove_mode: "force",
    });
    const { batches } = await transport.call(METHOD_WORKER_STATUS, parent);
    expect(batches).toHaveLength(2);
    for (const b of batches) expect(b.runs[0]).toMatchObject({
      worker_thread_id: null, workspace: { ...workspace, workspace_id: null }, status: { state: "settled" },
    });
    transport.close();
  });

  it("lists only enabled worker targets and publishes cancellation, stop and wake results", async () => {
    const parent = { parent_thread_id: "thr_main" };
    const batch = { ...workerBatch(parent.parent_thread_id), workspace_id: "ws_main" };
    const transport = new MockTransport({
      workerBatches: [{ ...batch, runs: [...batch.runs, { ...batch.runs[0]!, run_id: "second" }] }],
    });
    const pushed: RpcNotificationEvent[] = [];
    transport.onNotification((event) => pushed.push(event));
    const { targets } = await transport.call(METHOD_WORKER_LIST_TARGETS, {});
    const { provider_instance_id } = targets[0]!;
    const provider = (await transport.call(METHOD_PROVIDER_LIST_INSTANCES, {})).find((p) => p.id === provider_instance_id)!;
    await transport.call(METHOD_PROVIDER_UPDATE_INSTANCE, {
      instance_id: provider.id, expected_revision: provider.revision,
      settings: { ...provider.settings, worker_access: "disabled" },
    });
    expect(pushed.at(-1)).toMatchObject({
      method: NOTIF_CATALOG_CHANGED,
      params: { kind: "provider_instance_upserted", instance: { id: provider.id, settings: { worker_access: "disabled" } } },
    });
    expect((await transport.call(METHOD_WORKER_LIST_TARGETS, {})).targets)
      .toEqual(targets.filter((t) => t.provider_instance_id !== provider_instance_id));
    const { run } = await transport.call(METHOD_WORKER_CANCEL, { ...parent, run_id: "run" });
    expect(run.status).toMatchObject({ outcome: { kind: "cancelled", reason: "worker_cancel" } });
    expect(await transport.call(METHOD_WORKER_STOP_ALL, parent)).toEqual({ run_ids: ["second"] });
    const { parent_turn_id } = await transport.call(METHOD_WORKER_WAKE_NOW, parent);
    const { batches } = await transport.call(METHOD_WORKER_STATUS, { ...parent, batch_id: batch.batch_id });
    expect(batches[0]?.runs).toHaveLength(2);
    for (const result of batches[0]!.runs) {
      expect(result.status).toMatchObject({ delivery: { state: "submitted", parent_turn_id } });
    }
    expect(pushed).toContainEqual(expect.objectContaining({
      method: NOTIF_EVENT_APPENDED, params: expect.objectContaining({ kind: "worker_wake", turn_id: parent_turn_id }),
    }));
    transport.close();
  });

  it("deduplicates concurrent history requests for one worker batch", async () => {
    const batch = { ...workerBatch("thr_main"), workspace_id: "ws_main" };
    const transport = new MockTransport({ workerBatches: [batch] });
    const controller = new WorkbenchController(transport);
    controller.connect(transport);
    try {
      await vi.waitFor(() => expect(controller.getSnapshot().booted).toBe(true));
      const call = vi.spyOn(transport, "call");
      const first = controller.loadWorkerBatch("thr_main", "batch");
      const second = controller.loadWorkerBatch("thr_main", "batch");
      expect(first).toBe(second);
      expect(await first).toEqual(batch);
      expect(call.mock.calls.filter(([method]) => method === METHOD_WORKER_STATUS)).toHaveLength(1);
    } finally {
      controller.disconnect();
      transport.close();
    }
  });

  it("limits manual delivery to the specified batch and requires the exact uncertain attempt", async () => {
    const parent = { parent_thread_id: "thr_main" };
    const batch = workerBatch(parent.parent_thread_id, {
      state: "settled", settled_at_ms: 9, delivery: { state: "uncertain_delivery", parent_turn_id: "attempt" },
      outcome: { kind: "completed", changes: { kind: "not_tracked" }, summary: { kind: "text", text: "Done", truncated: false }, usage: null },
    });
    const transport = new MockTransport({
      workerBatches: [{ ...batch, workspace_id: "ws_main", wake_mode: "manual" }],
    });
    const retry = { ...parent, retry_parent_turn_id: "attempt" };
    await expect(transport.call(METHOD_WORKER_WAKE_NOW, retry)).rejects.toThrow();
    await expect(transport.call(METHOD_WORKER_WAKE_NOW, { ...parent, batch_id: batch.batch_id })).rejects.toThrow();
    await expect(transport.call(METHOD_WORKER_WAKE_NOW, { ...retry, batch_id: batch.batch_id }))
      .resolves.toHaveProperty("parent_turn_id");
    transport.close();
  });

  it("enforces FIFO blocking decision queue (approval -> queued question -> running -> ready)", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const notifications: RpcNotificationEvent[] = [];
    transport.onNotification((n) => notifications.push(n));

    // Initial seeded state: thr_auth_codex is blocked on apr_auth_cmd_1, with q_auth_ttl_2 queued behind it
    await transport.call(METHOD_THREAD_RESOLVE_APPROVAL, {
      thread_id: "thr_auth_codex",
      approval_id: "apr_auth_cmd_1",
      decision: { decision: "allow_once" },
    });

    const threadsMid = await transport.call(METHOD_THREAD_LIST, { workspace_id: "ws_feat_auth" });
    const authThread = threadsMid.threads.find((t) => t.id === "thr_auth_codex");
    expect(authThread?.status).toEqual({
      state: "needs_decision",
      turn_id: "turn_auth_1",
      approval_id: "q_auth_ttl_2",
    });

    // Answering the queued question resumes the turn and converges to ready
    await transport.call(METHOD_THREAD_ANSWER_QUESTION, {
      thread_id: "thr_auth_codex",
      approval_id: "q_auth_ttl_2",
      answers: { pkce_ttl: ["Lazy on lookup"] },
    });

    await new Promise((r) => setTimeout(r, 30));
    const threadsAfter = await transport.call(METHOD_THREAD_LIST, { workspace_id: "ws_feat_auth" });
    const doneThread = threadsAfter.threads.find((t) => t.id === "thr_auth_codex");
    expect(doneThread?.status.state).toBe("ready");

    transport.close();
  });

  it("streams mock chunks separately from replayable milestones", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const chunks: StreamDelta[] = [];
    const done = new Promise<void>((resolve) => {
      transport.onNotification((event) => {
        if (event.method === NOTIF_THREAD_STREAM_DELTA) chunks.push(event.params.delta);
        if (event.method === NOTIF_EVENT_APPENDED && event.params.kind === "turn_completed") resolve();
      });
    });
    const thread_id = "thr_chore_docs";
    const { turn_id } = await transport.call(METHOD_THREAD_SEND_MESSAGE, { thread_id, text: "Review docs" });
    await done;
    expect(chunks.map((chunk) => chunk.kind)).toEqual(["reasoning", "assistant_message", "assistant_message"]);
    const history = await transport.call(METHOD_THREAD_EVENTS, { thread_id, cursor: { kind: "after", seq: 0 } });
    const latest = await transport.call(METHOD_THREAD_EVENTS, {
      thread_id, cursor: { kind: "latest" }, limit: 2,
    });
    expect(latest).toEqual({ events: history.events.slice(-2), has_more: true });
    const earlier = await transport.call(METHOD_THREAD_EVENTS, {
      thread_id, cursor: { kind: "before", seq: latest.events[0]!.seq },
    });
    expect(earlier).toEqual({ events: history.events.slice(0, -2), has_more: false });
    await expect(transport.call(METHOD_THREAD_EVENTS, {
      thread_id, cursor: { kind: "latest" }, limit: 0,
    })).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });
    const items = history.events.filter((ev) =>
      ev.turn_id === turn_id && (ev.kind === "reasoning" || ev.kind === "assistant_message"),
    );
    expect(items).toMatchObject([
      { kind: "reasoning", payload: { summary_parts: expect.any(Array) } },
      { kind: "assistant_message", payload: { text: expect.any(String) } },
    ]);
    transport.close();
  });

  it("fades ready -> idle on thread.mark_read WITHOUT appending event.appended", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const pushed: RpcNotificationEvent[] = [];
    transport.onNotification((n) => pushed.push(n));

    expect(await transport.call(METHOD_THREAD_MARK_READ, {
      thread_id: "thr_chore_docs", mode: { kind: "visible_completion", completed_seq: 0 },
    })).toEqual({ outcome: "superseded" });
    expect(await transport.call(METHOD_THREAD_MARK_READ, {
      thread_id: "thr_chore_docs", mode: { kind: "explicit" },
    })).toEqual({ outcome: "marked_read" });

    expect(pushed.some((e) => e.method === NOTIF_EVENT_APPENDED)).toBe(false);
    expect(
      pushed.some(
        (e) =>
          e.method === NOTIF_THREAD_STATUS_CHANGED &&
          e.params.thread_id === "thr_chore_docs" &&
          e.params.status.state === "idle",
      ),
    ).toBe(true);
    expect(pushed.some((e) => e.method === NOTIF_FOCUS_COUNTS_CHANGED)).toBe(true);
    transport.close();
  });

  it("rejects relative project.add paths, concurrent send on running thread, dirty safe delete, and branch conflict", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });

    await expect(
      transport.call(METHOD_PROJECT_ADD, { root_path: "relative/repo" }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });

    await expect(
      transport.call(METHOD_THREAD_SEND_MESSAGE, {
        thread_id: "thr_auth_codex",
        text: "Should fail while blocked",
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });

    await expect(
      transport.call(METHOD_WORKSPACE_CREATE, {
        project_id: "proj_harn",
        name: null,
        mode: {
          kind: "new_worktree",
          branch_name: "feat/auth",
          base_ref: "main",
          parent_workspace_id: null,
        },
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_BRANCH_IN_USE });

    const plain = await transport.call(METHOD_PROJECT_ADD, { root_path: "/tmp" });
    expect(plain.project.root_workspace_id).toBe(plain.workspace.id);
    expect(
      await transport.call(METHOD_WORKSPACE_PREFLIGHT_CREATE, { project_id: plain.project.id }),
    ).toEqual({ kind: "not_git_repository" });
    await expect(
      transport.call(METHOD_WORKSPACE_CREATE, {
        project_id: plain.project.id,
        mode: { kind: "new_worktree" },
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });
    const invalidMode = {
      kind: "existing_branch_worktree",
      branch_name: "release",
      parent_workspace_id: "ws_main",
    } as const;
    await expect(
      transport.call(METHOD_WORKSPACE_CREATE, { project_id: "proj_harn", mode: invalidMode }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });
    const auto = await transport.call(METHOD_WORKSPACE_CREATE, {
      project_id: "proj_harn",
      mode: { kind: "new_worktree" },
    });
    expect(auto.workspace.branch_or_change).toMatch(/^harn-\d{10}$/);
    for (const value of ["", "   "]) {
      for (const fields of [{ branch_name: value }, { base_ref: value }]) {
        await expect(
          transport.call(METHOD_WORKSPACE_CREATE, {
            project_id: "proj_harn",
            mode: { kind: "new_worktree", ...fields },
          }),
        ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });
      }
    }
    const bound = await transport.call(METHOD_WORKSPACE_CREATE, {
      project_id: "proj_billing",
      name: "Billing Main",
      mode: {
        kind: "existing_branch_worktree",
        branch_name: "release",
        base_ref: null,
      },
    });
    expect(bound.workspace.vcs_kind).toBe("git_worktree");
    expect(bound.workspace.name).toBe("Billing Main");
    expect(bound.workspace.path).not.toBe("/srv/repos/billing-api");

    // new_worktree child inherits parent branch when base_ref is omitted and creates zero threads
    const childRes = await transport.call(METHOD_WORKSPACE_CREATE, {
      project_id: "proj_harn",
      name: "Auth Subtask",
      mode: {
        kind: "new_worktree",
        branch_name: "feat/auth-sub",
        base_ref: null,
        parent_workspace_id: "ws_feat_auth",
      },
    });
    expect(childRes.workspace.vcs_kind).toBe("git_worktree");
    expect(childRes.workspace.parent_workspace_id).toBe("ws_feat_auth");
    expect(childRes.workspace.base_ref).toBe("feat/auth");
    expect(childRes.workspace.name).toBe("Auth Subtask");
    const childThreads = await transport.call(METHOD_THREAD_LIST, {
      workspace_id: childRes.workspace.id,
    });
    expect(childThreads.threads).toHaveLength(0);

    // Distinct branch sharing slug with seeded `feat/auth` gets a unique workspace-ID-suffixed path
    const sameSlugRes = await transport.call(METHOD_WORKSPACE_CREATE, {
      project_id: "proj_harn",
      name: null,
      mode: {
        kind: "new_worktree",
        branch_name: "feat-auth",
        base_ref: "main",
        parent_workspace_id: null,
      },
    });
    expect(sameSlugRes.workspace.path).not.toBe("/home/demo/Code/Rust/harn/.worktrees/feat-auth");
    expect(sameSlugRes.workspace.path).toContain(sameSlugRes.workspace.id);
    await expect(
      transport.call(METHOD_WORKSPACE_CREATE, {
        project_id: "proj_harn",
        name: null,
        mode: {
          kind: "new_worktree",
          branch_name: "feat-auth",
          base_ref: "main",
          parent_workspace_id: null,
        },
      }),
    ).rejects.toMatchObject({
      code: RPC_CODE_BRANCH_IN_USE,
      rpcData: { kind: "branch_in_use", conflict_path: sameSlugRes.workspace.path },
    });

    // fs.list_dir lists home directories, supports show_hidden, detects git repos, and rejects relative paths
    const homeDir = await transport.call(METHOD_FS_LIST_DIR, { path: null, show_hidden: false });
    expect(homeDir.current_path).toBe("/home/demo");
    expect(homeDir.entries.some((e) => e.name === "Code")).toBe(true);
    expect(homeDir.entries.some((e) => e.name === ".config")).toBe(false);

    const homeHidden = await transport.call(METHOD_FS_LIST_DIR, { path: "~", show_hidden: true });
    expect(homeHidden.entries.some((e) => e.name === ".config")).toBe(true);

    const rustDir = await transport.call(METHOD_FS_LIST_DIR, {
      path: "~/Code/Rust",
      show_hidden: false,
    });
    expect(rustDir.entries.find((e) => e.name === "harn")?.is_git_repo).toBe(true);

    await expect(
      transport.call(METHOD_FS_LIST_DIR, { path: "relative/dir", show_hidden: false }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });

    let caughtDirty: unknown = null;
    try {
      await transport.call(METHOD_WORKSPACE_REMOVE, {
        workspace_id: "ws_feat_auth",
        remove_mode: "safe",
        child_policy: { kind: "keep_children" },
      });
    } catch (err) {
      caughtDirty = err;
    }
    expect(caughtDirty).toBeInstanceOf(HarnRpcError);
    expect((caughtDirty as HarnRpcError).code).toBe(RPC_CODE_DIRTY_WORKSPACE);
    expect((caughtDirty as HarnRpcError).structuredKind?.kind).toBe("dirty_workspace");

    transport.close();
  });

  it("enforces workspace.remove keep_children vs remove_children and project.remove preflight semantics", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const notifications: RpcNotificationEvent[] = [];
    transport.onNotification((n) => notifications.push(n));

    // Create a grandchild under ws_fix_token (child of ws_feat_auth) so descendant recursion is 2 levels deep.
    const grandchildRes = await transport.call(METHOD_WORKSPACE_CREATE, {
      project_id: "proj_harn",
      name: "fix/token-sub",
      mode: {
        kind: "new_worktree",
        branch_name: "fix/token-sub",
        base_ref: null,
        parent_workspace_id: "ws_fix_token",
      },
    });
    const grandchildId = grandchildRes.workspace.id;

    for (const remove_mode of ["safe", "force"] as const) {
      await expect(
        transport.call(METHOD_WORKSPACE_REMOVE, {
          workspace_id: "ws_feat_auth",
          remove_mode,
          child_policy: { kind: "remove_children", expected_descendant_ids: ["ws_fix_token"] },
        }),
      ).rejects.toMatchObject({
        rpcData: {
          kind: "workspaces_changed",
          actual_workspace_ids: ["ws_fix_token", grandchildId],
        },
      });
    }

    // 1. Safe keep_children reports target's dirty_files (2) only.
    let keepErr: unknown = null;
    try {
      await transport.call(METHOD_WORKSPACE_REMOVE, {
        workspace_id: "ws_feat_auth",
        remove_mode: "safe",
        child_policy: { kind: "keep_children" },
      });
    } catch (err) {
      keepErr = err;
    }
    expect(keepErr).toBeInstanceOf(HarnRpcError);
    expect((keepErr as HarnRpcError).code).toBe(RPC_CODE_DIRTY_WORKSPACE);
    expect((keepErr as HarnRpcError).structuredKind).toEqual({
      kind: "dirty_workspace",
      dirty_files: 2,
      dirty_workspace_ids: ["ws_feat_auth"],
    });

    // 2. Safe remove_children sums dirty files across target (2) + dirty descendant ws_fix_token (1) = 3.
    let cascadeErr: unknown = null;
    try {
      await transport.call(METHOD_WORKSPACE_REMOVE, {
        workspace_id: "ws_feat_auth",
        remove_mode: "safe",
        child_policy: {
          kind: "remove_children",
          expected_descendant_ids: ["ws_fix_token", grandchildId],
        },
      });
    } catch (err) {
      cascadeErr = err;
    }
    expect(cascadeErr).toBeInstanceOf(HarnRpcError);
    expect((cascadeErr as HarnRpcError).structuredKind).toEqual({
      kind: "dirty_workspace",
      dirty_files: 3,
      dirty_workspace_ids: ["ws_fix_token", "ws_feat_auth"],
    });

    // 3. Force keep_children deletes only ws_feat_auth, detaches direct child ws_fix_token, keeps grandchild link intact.
    const keepResult = await transport.call(METHOD_WORKSPACE_REMOVE, {
      workspace_id: "ws_feat_auth",
      remove_mode: "force",
      child_policy: { kind: "keep_children" },
    });
    expect(keepResult).toEqual({
      removed_workspace_ids: ["ws_feat_auth"],
      detached_child_ids: ["ws_fix_token"],
    });
    const afterKeepWs = await transport.call(METHOD_WORKSPACE_LIST, { project_id: "proj_harn" });
    expect(afterKeepWs.workspaces.find((w) => w.id === "ws_feat_auth")).toBeUndefined();
    expect(afterKeepWs.workspaces.find((w) => w.id === "ws_fix_token")?.parent_workspace_id).toBeNull();
    expect(afterKeepWs.workspaces.find((w) => w.id === grandchildId)?.parent_workspace_id).toBe(
      "ws_fix_token",
    );
    expect(notifications.some((n) => n.method === NOTIF_FOCUS_COUNTS_CHANGED)).toBe(true);
    expect(
      notifications.some(
        (n) =>
          n.method === NOTIF_CATALOG_CHANGED &&
          n.params.kind === "workspaces_removed" &&
          n.params.removed_workspace_ids.includes("ws_feat_auth"),
      ),
    ).toBe(true);

    // 4. Force remove_children cascades across ws_fix_token and its grandchild.
    const cascadeResult = await transport.call(METHOD_WORKSPACE_REMOVE, {
      workspace_id: "ws_fix_token",
      remove_mode: "force",
      child_policy: { kind: "remove_children", expected_descendant_ids: [grandchildId] },
    });
    expect(cascadeResult).toEqual({
      removed_workspace_ids: ["ws_fix_token", grandchildId],
      detached_child_ids: [],
    });

    for (const remove_mode of ["safe", "force"] as const) {
      await expect(
        transport.call(METHOD_WORKSPACE_REMOVE, {
          workspace_id: "ws_main",
          remove_mode,
          child_policy: { kind: "keep_children" },
        }),
      ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });
      await expect(
        transport.call(METHOD_PROJECT_REMOVE, {
          project_id: "proj_billing",
          remove_mode,
          expected_workspace_ids: [],
        }),
      ).rejects.toMatchObject({
        rpcData: {
          kind: "workspaces_changed",
          actual_workspace_ids: ["ws_billing_main", "ws_feat_billing"],
        },
      });
    }

    // 6. project.remove safe fails on proj_billing (dirty worktree ws_feat_billing: 3 dirty files), force succeeds.
    let projDirtyErr: unknown = null;
    try {
      await transport.call(METHOD_PROJECT_REMOVE, {
        project_id: "proj_billing",
        expected_workspace_ids: ["ws_billing_main", "ws_feat_billing"],
        remove_mode: "safe",
      });
    } catch (err) {
      projDirtyErr = err;
    }
    expect(projDirtyErr).toBeInstanceOf(HarnRpcError);
    expect((projDirtyErr as HarnRpcError).code).toBe(RPC_CODE_DIRTY_WORKSPACE);
    expect((projDirtyErr as HarnRpcError).structuredKind).toEqual({
      kind: "dirty_workspace",
      dirty_files: 3,
      dirty_workspace_ids: ["ws_feat_billing"],
    });

    const projForceRes = await transport.call(METHOD_PROJECT_REMOVE, {
      project_id: "proj_billing",
      expected_workspace_ids: ["ws_billing_main", "ws_feat_billing"],
      remove_mode: "force",
    });
    expect(projForceRes).toEqual({
      project_id: "proj_billing",
      removed_workspace_ids: ["ws_billing_main", "ws_feat_billing"],
    });

    // 7. project.remove safe succeeds for proj_harn once only clean ws_chore_docs remains.
    const helloBeforePurge = await transport.call(METHOD_SYSTEM_HELLO, {
      protocol_version: PROTOCOL_VERSION,
      client_kind: "web",
    });
    const projSafeRes = await transport.call(METHOD_PROJECT_REMOVE, {
      project_id: "proj_harn",
      expected_workspace_ids: ["ws_main", "ws_chore_docs"],
      remove_mode: "safe",
    });
    expect(projSafeRes).toEqual({
      project_id: "proj_harn",
      removed_workspace_ids: ["ws_main", "ws_chore_docs"],
    });
    const remainingProjects = await transport.call(METHOD_PROJECT_LIST, {});
    expect(remainingProjects.projects).toHaveLength(0);

    // Purging all workspaces/events must never regress the monotonic latest_event_seq cursor.
    const helloAfterPurge = await transport.call(METHOD_SYSTEM_HELLO, {
      protocol_version: PROTOCOL_VERSION,
      client_kind: "web",
    });
    expect(helloAfterPurge.latest_event_seq).toBe(helloBeforePurge.latest_event_seq);
    expect(helloAfterPurge.latest_event_seq).toBeGreaterThan(0);

    transport.close();
  });

  it("forces permission downgrade on Tab Hand Off", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const outcome = await transport.extensions.handOffThread({
      sourceThreadId: "thr_billing", // permission_mode: "auto"
      targetProviderInstanceId: "prov_agy",
      destination: "current_workspace_tab",
      instruction: "Review webhook deduplication",
    });

    expect(outcome.effectivePermissionMode).toBe("default");
    expect(outcome.downgradedFrom).toBe("auto");
    expect(outcome.thread.permission_mode).toBe("default");
    expect(outcome.snapshotPath).toMatch(/^~\/\.harn\/snapshots\//);

    // Child worktree handoff uses workspace.create and creates only the handoff thread
    const childOutcome = await transport.extensions.handOffThread({
      sourceThreadId: "thr_billing",
      targetProviderInstanceId: "prov_agy",
      destination: "new_child_worktree",
      childBranchName: "feat/billing-handoff",
      instruction: "Continue in child worktree",
    });
    expect(childOutcome.workspace.parent_workspace_id).toBe("ws_feat_billing");
    const handoffWsThreads = await transport.call(METHOD_THREAD_LIST, {
      workspace_id: childOutcome.workspace.id,
    });
    expect(handoffWsThreads.threads).toHaveLength(1);
    expect(handoffWsThreads.threads[0]?.id).toBe(childOutcome.thread.id);
    transport.close();
  });

  it("serves standard workspace.diff and annotation.* RPCs with Old/New anchoring, status transitions, and -32012 annotation_detached", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });

    // 1. workspace.diff returns structured multi-hunk diffs for working_tree vs against_base
    const wtDiff = await transport.call(METHOD_WORKSPACE_DIFF, {
      workspace_id: "ws_feat_auth",
      scope: "working_tree",
      detail: "full",
    });
    expect(wtDiff.scope).toBe("working_tree");
    expect(wtDiff.detail).toBe("full");
    expect(wtDiff.base_ref).toBe("main");
    expect(wtDiff.files).toHaveLength(2);
    expect(wtDiff.files[0]?.hunks).toHaveLength(2);

    const wtSummary = await transport.call(METHOD_WORKSPACE_DIFF, {
      workspace_id: "ws_feat_auth",
      scope: "working_tree",
      detail: "summary",
    });
    expect(wtSummary.detail).toBe("summary");
    expect(wtSummary.total_additions).toBe(wtDiff.total_additions);
    expect(wtSummary.total_deletions).toBe(wtDiff.total_deletions);
    expect(wtSummary.files.every((f) => f.hunks.length === 0)).toBe(true);

    const baseDiff = await transport.call(METHOD_WORKSPACE_DIFF, {
      workspace_id: "ws_feat_auth",
      scope: "against_base",
      detail: "full",
    });
    expect(baseDiff.files.some((f) => f.status === "renamed")).toBe(true);

    // 2. Old-side annotation uses the renamed file’s baseline path; context lines are rejected for old side
    const oldNote = await transport.call(METHOD_ANNOTATION_CREATE, {
      expected_anchor: { target_lines: ["    if verifier.is_empty() { return Err(AuthError::InvalidVerifier); }"], before_context: [], after_context: [] },
      workspace_id: "ws_feat_auth",
      file_path: "crates/harn-daemon/src/legacy_auth.rs",
      side: "old",
      scope: "against_base",
      start_line: 13,
      end_line: 13,
      hunk_fingerprint: "v1:mock-auth-pkce-rename-1",
      body_md: "Confirm empty verifier case is still covered.",
    });
    expect(oldNote.annotation.file_path).toBe("crates/harn-daemon/src/legacy_auth.rs");
    expect(oldNote.annotation.side).toBe("old");
    expect(oldNote.annotation.scope).toBe("against_base");

    await expect(
      transport.call(METHOD_ANNOTATION_CREATE, {
        expected_anchor: { target_lines: ["context"], before_context: [], after_context: [] },
        workspace_id: "ws_feat_auth",
        file_path: "crates/harn-daemon/src/rpc.rs",
        side: "old",
        scope: "working_tree",
        start_line: 214, // context line, not deleted
        end_line: 214,
        body_md: "Should fail on context line",
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_ANCHOR_MISMATCH });

    // 3. New-side creation, body editing, resolve/reopen, and illegal status transition checks
    const newNote = await transport.call(METHOD_ANNOTATION_CREATE, {
      expected_anchor: { target_lines: ["harn thread ls --json", "harn thread approve <thread_id> --allow-once"], before_context: [], after_context: [] },
      workspace_id: "ws_chore_docs",
      file_path: "README.md",
      side: "new",
      scope: "against_base",
      start_line: 35,
      end_line: 36,
      hunk_fingerprint: "v1:mock-readme-1",
      body_md: "Mention `--env` flag",
    });
    const edited = await transport.call(METHOD_ANNOTATION_UPDATE, {
      expected_revision: 1,
      annotation_id: newNote.annotation.id,
      body_md: "Mention `--env` flag and exit codes",
    });
    expect(edited.annotation.body_md).toBe("Mention `--env` flag and exit codes");

    const resolved = await transport.call(METHOD_ANNOTATION_UPDATE, {
      expected_revision: 2,
      annotation_id: newNote.annotation.id,
      status: "resolved",
    });
    expect(resolved.annotation.status).toBe("resolved");

    const reopened = await transport.call(METHOD_ANNOTATION_UPDATE, {
      expected_revision: 3,
      annotation_id: newNote.annotation.id,
      status: "open",
    });
    expect(reopened.annotation.status).toBe("open");

    await expect(
      transport.call(METHOD_ANNOTATION_UPDATE, {
        expected_revision: 4,
        annotation_id: newNote.annotation.id,
        status: "sent",
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });

    // Detached -> open without range re-capture is rejected; detached -> resolved succeeds
    await expect(
      transport.call(METHOD_ANNOTATION_UPDATE, {
        expected_revision: 1,
        annotation_id: "ann_detached_1",
        status: "open",
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });

    const detachedResolved = await transport.call(METHOD_ANNOTATION_UPDATE, {
      expected_revision: 1,
      annotation_id: "ann_detached_1",
      status: "resolved",
    });
    expect(detachedResolved.annotation.status).toBe("resolved");

    // 4. send_batch rejects busy threads, duplicate IDs, and -32012 detached batches before sending
    await expect(
      transport.call(METHOD_ANNOTATION_SEND_BATCH, {
        workspace_id: "ws_feat_auth",
        client_request_id: crypto.randomUUID(),
        items: ["ann_1"].map((id) => ({ id, expected_revision: 1 })),
        target_thread_id: "thr_auth_agy", // running
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });

    const secondDocsNote = await transport.call(METHOD_ANNOTATION_CREATE, {
      expected_anchor: { target_lines: ["harn thread approve <thread_id> --allow-once"], before_context: [], after_context: [] },
      workspace_id: "ws_chore_docs",
      file_path: "README.md",
      side: "new",
      scope: "against_base",
      start_line: 36,
      end_line: 36,
      body_md: "This note will detach on send",
    });

    await expect(
      transport.call(METHOD_ANNOTATION_SEND_BATCH, {
        workspace_id: "ws_chore_docs",
        client_request_id: crypto.randomUUID(),
        items: [newNote.annotation.id, newNote.annotation.id].map((id) => ({ id, expected_revision: reopened.annotation.revision })),
        target_thread_id: "thr_chore_docs",
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });

    await expect(
      transport.call(METHOD_ANNOTATION_SEND_BATCH, {
        workspace_id: "ws_chore_docs",
        client_request_id: crypto.randomUUID(),
        items: Array.from({ length: 201 }, (_, idx) => `ann_bulk_${idx}`).map((id) => ({ id, expected_revision: 1 })),
        target_thread_id: "thr_chore_docs",
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_PARAMS });

    transport.queueDetachOnNextSend([secondDocsNote.annotation.id]);
    let detachedErr: unknown = null;
    try {
      await transport.call(METHOD_ANNOTATION_SEND_BATCH, {
        workspace_id: "ws_chore_docs",
        client_request_id: crypto.randomUUID(),
        items: [newNote.annotation.id, secondDocsNote.annotation.id].map((id) => ({ id, expected_revision: id === newNote.annotation.id ? 4 : 1 })),
        target_thread_id: "thr_chore_docs",
      });
    } catch (err) {
      detachedErr = err;
    }
    expect(detachedErr).toBeInstanceOf(HarnRpcError);
    expect((detachedErr as HarnRpcError).code).toBe(RPC_CODE_ANNOTATION_DETACHED);
    expect((detachedErr as HarnRpcError).structuredKind).toEqual({
      kind: "annotation_detached",
      annotation_ids: [secondDocsNote.annotation.id],
    });

    const docsAnnsAfterDetach = await transport.call(METHOD_ANNOTATION_LIST, {
      workspace_id: "ws_chore_docs",
      reconcile: "live",
    });
    expect(
      docsAnnsAfterDetach.annotations.find((a) => a.id === secondDocsNote.annotation.id)?.status,
    ).toBe("detached");

    // 5. Sending remaining open note succeeds, marks sent, dispatches prompt with extra_note, and locks content editing
    const sendRes = await transport.call(METHOD_ANNOTATION_SEND_BATCH, {
      workspace_id: "ws_chore_docs",
      client_request_id: crypto.randomUUID(),
      items: [{ id: newNote.annotation.id, expected_revision: reopened.annotation.revision }],
      target_thread_id: "thr_chore_docs",
      extra_note: "Prioritize CLI accuracy.",
    });
    expect(sendRes.sent_count).toBe(1);
    expect(sendRes.annotations[0]?.status).toBe("sent");
    expect(sendRes.annotations[0]?.sent_thread_id).toBe("thr_chore_docs");

    await expect(
      transport.call(METHOD_ANNOTATION_UPDATE, {
        expected_revision: 5,
        annotation_id: newNote.annotation.id,
        body_md: "Cannot edit sent note",
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });

    const sentResolved = await transport.call(METHOD_ANNOTATION_UPDATE, {
      expected_revision: 5,
      annotation_id: newNote.annotation.id,
      status: "resolved",
    });
    expect(sentResolved.annotation.status).toBe("resolved");

    // 6. Delete works and second delete returns NOT_FOUND
    const delRes = await transport.call(METHOD_ANNOTATION_DELETE, {
      expected_revision: 2,
      annotation_id: secondDocsNote.annotation.id,
    });
    expect(delRes.ok).toBe(true);
    await expect(
      transport.call(METHOD_ANNOTATION_DELETE, {
        expected_revision: 2,
        annotation_id: secondDocsNote.annotation.id,
      }),
    ).rejects.toMatchObject({ code: RPC_CODE_NOT_FOUND });

    transport.close();
  });
});

describe("orderProjectWorkspaces multi-level tree traversal", () => {
  const makeWs = (
    id: string,
    sortOrder: number,
    parentId: string | null = null,
  ): Workspace => ({
    id,
    project_id: "proj_1",
    parent_workspace_id: parentId,
    name: id,
    vcs_kind: parentId ? "git_worktree" : "project_folder",
    path: `/repo/${id}`,
    branch_or_change: id,
    base_ref: "main",
    preview_port: null,
    memory_limit_mb: null,
    sort_order: sortOrder,
    created_at_ms: 1_700_000_000_000 + sortOrder,
    updated_at_ms: 1_700_000_000_000 + sortOrder,
  });

  it("orders arbitrarily nested descendants via DFS and handles orphan parents and cycles without dropping nodes", () => {
    const ordered = orderProjectWorkspaces([
      makeWs("ws_root", 0, null),
      makeWs("ws_child_a", 1, "ws_root"),
      makeWs("ws_grandchild", 2, "ws_child_a"),
      makeWs("ws_great_grandchild", 3, "ws_grandchild"),
      makeWs("ws_child_b", 4, "ws_root"),
      makeWs("ws_orphan", 5, "ws_deleted_parent"),
      makeWs("ws_cycle_a", 6, "ws_cycle_b"),
      makeWs("ws_cycle_b", 7, "ws_cycle_a"),
    ]);

    expect(ordered.map(({ ws, depth }) => [ws.id, depth])).toEqual([
      ["ws_root", 0],
      ["ws_child_a", 1],
      ["ws_grandchild", 2],
      ["ws_great_grandchild", 3],
      ["ws_child_b", 1],
      ["ws_orphan", 0],
      ["ws_cycle_a", 0],
      ["ws_cycle_b", 1],
    ]);
  });
});

describe("daemon quota availability", () => {
  it("trusts server state even past the advertised reset", () => {
    const limited = { state: "rate_limited" as const, earliest_reset_at_ms: 100 };
    expect(isRateLimited(limited)).toBe(true);
    expect(isRateLimited({ state: "rate_limited" })).toBe(true);
    expect(isRateLimited({ state: "available" })).toBe(false);
    expect(isRateLimited({ state: "unknown" })).toBe(false);
  });

  it("applies runtime limits without replacing the last quota snapshot or timestamp", () => {
    const state = createInitialCatalogState();
    const provider = {
      id: "p", driver_kind: "codex" as const, revision: 1,
      settings: { label: "Work", worker_access: "enabled" as const },
      isolation: { mode: "host_default" as const },
      created_at_ms: 1, updated_at_ms: 2,
    };
    state.providerInstances.push(provider);
    const quota = {
      instance_id: provider.id, state: { state: "rate_limited" as const },
      snapshot: { buckets: [], ordinary_usage_allowed: true }, snapshot_at_ms: 2,
    };
    const updated = applyQuotaUpdated(state, quota);
    expect(updated.quotasById.p).toEqual(quota);
    expect(updated.providerInstances).toEqual([provider]);
  });
});

describe("dual-channel thread streams", () => {
  const base = { thread_id: "thread", workspace_id: "ws", turn_id: "turn", created_at_ms: 10 };
  const status = { state: "running", turn_id: base.turn_id } as const;
  const snapshot: ThreadStreamSnapshotNotification = {
    ...base,
    updated_at_ms: 20,
    items: [
      { kind: "reasoning", item_id: "r", summary_parts: ["Plan"], started_at_ms: 11 },
      { kind: "tool_output", tool_call_id: "c", output: "line", updated_at_ms: 15 },
      { kind: "assistant_message", item_id: "a", text: "Hello", started_at_ms: 18 },
    ],
  };

  it("anchors synthetic activity to status and keeps the driver label for blank reasoning", () => {
    const opts = { driverLabel: "Codex", statusUpdatedAtMs: 10 };
    const before = projectThreadTimeline([], status, { ...opts, liveTurnId: "turn" });
    expect(before.turns[0]).toMatchObject({ startedAtMs: 10, lastActivityAtMs: 10 });
    expect(before.activeTurnLive?.lastActivityAtMs).toBe(10);
    const projected = projectThreadTimeline([], status, {
      ...opts,
      liveStream: {
        snapshotGen: 0,
        turnId: "turn", updatedAtMs: 20,
        items: [{ kind: "reasoning", item_id: "r", summary_parts: ["  "], started_at_ms: 11 }],
      },
    });
    expect(projected.activeTurnLive).toMatchObject({
      label: "Starting Codex…", startedAtMs: 10, lastActivityAtMs: 20,
    });
  });

  it("keeps earlier active indexes immutable across durable appends and anchors snapshot time", () => {
    const cache = new TimelineProjectionCache();
    const live = { turnId: "turn", snapshotGen: 1, items: snapshot.items, updatedAtMs: 20 };
    const before = projectThreadTimelineIncremental(cache, [], status, {
      liveTurnId: "turn", statusUpdatedAtMs: 10,
    });
    const after = projectThreadTimelineIncremental(cache, [
      { ...base, seq: 1, kind: "assistant_message", payload: { item_id: "a", text: "Saved", incomplete: false } },
      { ...base, seq: 2, kind: "reasoning", payload: { item_id: "r", summary_parts: ["Done"] } },
      { ...base, seq: 3, kind: "tool_call", payload: {
        tool_call_id: "c", kind: "command_execution", input: { kind: "command", command: "ls" },
      } },
    ], status);
    expect(overlayLiveTurn(after, live, status)?.activeTurn.items).toMatchObject([
      { text: "Saved" },
      { steps: [{ text: "Done" }, { output: "line" }] },
    ]);
    const old = overlayLiveTurn(before, { ...live, updatedAtMs: 30 }, status);
    expect(old?.activeTurnLive).toMatchObject({ startedAtMs: 10 });
    expect(old?.activeTurn.items).toMatchObject([
      { steps: [{ text: "Plan" }, { title: "Tool output", output: "line" }] },
      { text: "Hello" },
    ]);
    expect(before.turns[0]?.items).toEqual([]);
  });

  it("paces only the latest writing item and yields to a blocking decision", () => {
    const liveStream = { turnId: base.turn_id, updatedAtMs: 20, snapshotGen: 3, items: [
      { kind: "assistant_message", item_id: "a", text: "Earlier", started_at_ms: 11 },
      { kind: "assistant_message", item_id: "b", text: "Now", started_at_ms: 14 },
    ] } as const;
    const writing = projectThreadTimeline([], status, { liveStream });
    expect(writing.turns[0]?.items).toMatchObject([
      { pace: false }, { pace: true, snapshotGen: 3 },
    ]);
    const decision = projectThreadTimeline([], {
      state: "needs_decision", turn_id: base.turn_id, approval_id: "approval",
    }, { liveStream });
    expect(decision.turns[0]?.items).toMatchObject([{ pace: false }, { pace: false }]);
  });

  it("shows Updating you while the assistant streams commentary", () => {
    const projection = projectThreadTimeline([], status, {
      liveStream: {
        snapshotGen: 0,
        turnId: base.turn_id,
        updatedAtMs: 20,
        items: [{
          kind: "assistant_message",
          item_id: "a",
          phase: "commentary",
          text: "Checking the build",
          started_at_ms: 18,
        }],
      },
    });
    expect(projection.turns[0]?.items[0]).toMatchObject({ pace: true });
    expect(projection.activeTurnLive).toMatchObject({ kind: "updating", label: "Updating you" });
  });

  it("batches live items by thread and atomically replaces them with durable milestones", () => {
    const store = new WorkbenchController(new MockTransport()).threadStream;
    const history = () => store.getThreadEventsSnapshot(base.thread_id);
    const live = () => store.getThreadLiveStreamSnapshot(base.thread_id);
    const cache = new TimelineProjectionCache();
    const project = () => projectThreadTimelineIncremental(cache, history(), status, { liveStream: live() });
    store.ingestNotificationEvent({
      ...base, seq: 1, kind: "tool_call",
      payload: { tool_call_id: "c", kind: "command_execution", input: { kind: "command", command: "ls" } },
    });
    const durable = history();
    const observed: [number, number][] = [];
    store.subscribeThreadEvents("thread", () => observed.push([history().length, live()?.items.length ?? 0]));
    store.subscribeThreadEvents("other", () => { throw new Error("unrelated subscriber notified"); });

    const deltas: StreamDelta[] = [
      { kind: "reasoning", item_id: "r", summary_index: 1, delta: "Second" },
      { kind: "reasoning", item_id: "r", summary_index: 0, delta: "First" },
      { kind: "tool_output", tool_call_id: "c", delta: "line" },
      { kind: "assistant_message", item_id: "a", delta: "Hello" },
    ];
    for (const delta of deltas) store.ingestStreamDelta({ ...base, delta });
    expect(observed).toEqual([]);
    store.flushPendingDeltas();
    expect(history()).toBe(durable);
    const streamed = project();
    expect(streamed.activeTurnLive?.kind).toBe("running_tool");
    expect(streamed.turns[0]?.items).toMatchObject([
      { kind: "work_rail", steps: [
        { kind: "tool", status: "running", output: "line", lastOutputAtMs: 10 },
        { kind: "reasoning", streaming: true, summaryParts: ["First", "Second"] },
      ] },
      { kind: "assistant", text: "Hello", streaming: true, phase: "final_answer", pace: false, snapshotGen: 0 },
    ]);

    for (const delta of deltas) store.ingestStreamDelta({ ...base, delta });
    store.ingestNotificationEvent({
      ...base, seq: 2, kind: "assistant_message", payload: { item_id: "a", text: "Saved", incomplete: true },
    });
    store.ingestNotificationEvent({
      ...base, seq: 3, kind: "tool_result",
      payload: { tool_call_id: "c", kind: "command_execution", status: "completed", output: "result" },
    });
    expect(project().activeTurnLive?.kind).toBe("thinking");
    store.ingestNotificationEvent({
      ...base, seq: 4, kind: "reasoning", payload: { item_id: "r", summary_parts: ["Done"], duration_ms: 1500 },
    });
    store.flushPendingDeltas();
    expect(live()).toBeNull();
    expect(project().turns[0]?.items).toMatchObject([
      { steps: [{ kind: "tool", status: "completed", output: "result" }] },
      { kind: "assistant", text: "Saved", streaming: false, incomplete: true },
      { steps: [{ kind: "reasoning", streaming: false, text: "Done", durationMs: 1500 }] },
    ]);
    for (const delta of deltas) store.ingestStreamDelta({ ...base, delta });
    store.ingestStreamSnapshot(snapshot);
    store.flushPendingDeltas();
    expect(live()).toBeNull();
    expect(observed).toEqual([[1, 3], [2, 2], [3, 1], [4, 0]]);
  });

  it("restores unfinished items before replay and rejects queued or late updates after termination", () => {
    const store = new WorkbenchController(new MockTransport()).threadStream;
    const live = () => store.getThreadLiveStreamSnapshot(base.thread_id);
    const chunk = { ...base, delta: { kind: "assistant_message", item_id: "a", delta: "!" } } as const;
    store.ingestStreamDelta(chunk);
    store.ingestStreamSnapshot(snapshot);
    store.flushPendingDeltas();
    expect(live()?.items).toEqual(snapshot.items);
    expect(live()?.snapshotGen).toBe(1);
    const projected = projectThreadTimeline([], status, { liveStream: live() });
    expect(projected.turns[0]?.items).toMatchObject([
      { steps: [
        { kind: "reasoning", streaming: true, text: "Plan" },
        { kind: "tool", toolKind: "generic", output: "line", lastOutputAtMs: 15 },
      ] },
      { kind: "assistant", streaming: true, text: "Hello" },
    ]);
    store.ingestStreamDelta(chunk);
    store.flushPendingDeltas();
    expect(live()?.items[2]).toMatchObject({ text: "Hello!" });
    expect(live()?.snapshotGen).toBe(1);
    store.ingestStreamSnapshot(snapshot);
    expect(live()?.snapshotGen).toBe(2);
    store.ingestStreamSnapshot({ ...snapshot, items: [] });
    expect(live()).toBeNull();

    store.ingestStreamSnapshot(snapshot);
    store.ingestStreamDelta(chunk);
    store.ingestNotificationEvent({ ...base, seq: 1, kind: "turn_completed", payload: { turn_id: "turn" } });
    expect(live()).toBeNull();
    store.ingestStreamSnapshot(snapshot);
    store.ingestStreamDelta(chunk);
    store.flushPendingDeltas();
    expect(live()).toBeNull();
  });
});

describe("projectThreadTimeline delta merging and phase projection", () => {
  it.each([
    ["deny_always", "reject_always", "Reject always", "denied"],
    ["cancel_turn", "abort", "Stop turn", "denied"],
    ["allow_always", "proceed_always_and_save", "Save and allow", "allowed"],
  ] as const)("uses the advertised %s kind and label in the audit", (kind, option_id, label, outcome) => {
    const base = { thread_id: "thr", turn_id: "turn", created_at_ms: 1 };
    const events: ThreadEvent[] = [
      { ...base, seq: 1, kind: "approval_requested", payload: {
        approval_id: "req", action: { kind: "command_execution", command: "cargo test" },
        options: [{ option_id, kind, label }],
      } },
      { ...base, seq: 2, kind: "approval_resolved", payload: {
        approval_id: "req", resolution: { by: "user", decision: { decision: "select_option", option_id } },
      } },
    ];
    const timeline = projectThreadTimeline(events, { state: "ready" });
    const rail = timeline.turns[0]?.items.find((item) => item.kind === "work_rail");
    expect(rail?.steps[0]).toMatchObject({ kind: "decision_audit", outcome, label });
  });

  it("keeps an unmatched option neutral when the request is outside the event page", () => {
    const timeline = projectThreadTimeline([{
      thread_id: "thr", turn_id: "turn", created_at_ms: 1, seq: 2, kind: "approval_resolved",
      payload: {
        approval_id: "req", resolution: { by: "user", decision: { decision: "select_option", option_id: "deny" } },
      },
    }], { state: "ready" });
    const rail = timeline.turns[0]?.items.find((item) => item.kind === "work_rail");
    expect(rail?.steps[0]).toMatchObject({ outcome: "unknown", label: 'Selected "deny"' });
  });

  it("keeps the review on its tool after a decision and never infers one from success", () => {
    const base = { thread_id: "thr", turn_id: "turn", created_at_ms: 1 };
    const approved = { decision: "approved" as const, mode: "accept-edits" };
    const escalated = {
      decision: "escalated" as const,
      mode: "accept-edits",
      trigger: "default_fallback",
    };
    const events: ThreadEvent[] = [
      { ...base, seq: 1, kind: "user_message", payload: { text: "test" } },
      { ...base, seq: 2, kind: "tool_result", payload: {
        tool_call_id: "read", kind: "read", status: "completed",
      } },
      { ...base, seq: 3, kind: "tool_result", payload: {
        tool_call_id: "edit", kind: "file_change", status: "completed", auto_review: approved,
      } },
      { ...base, seq: 4, kind: "tool_call", payload: {
        tool_call_id: "run", kind: "command_execution", input: { kind: "command", command: "echo ok" },
      } },
      { ...base, seq: 5, kind: "approval_requested", payload: {
        tool_call_id: "run", approval_id: "ask", action: { kind: "command_execution", command: "echo ok" },
        options: [],
        auto_review: escalated,
      } },
    ];
    const cache = new TimelineProjectionCache();
    const live = projectThreadTimelineIncremental(cache, events, {
      state: "needs_decision", turn_id: "turn", approval_id: "ask",
    });
    expect(live.activeDecision).toMatchObject({ toolCallId: "run", autoReview: escalated });

    const history: ThreadEvent[] = [
      ...events,
      {
        ...base,
        seq: 6,
        kind: "approval_resolved",
        payload: { approval_id: "ask", resolution: { by: "provider" } },
      },
      {
        ...base,
        seq: 7,
        kind: "tool_result",
        payload: {
          tool_call_id: "run",
          kind: "command_execution",
          status: "declined",
        },
      },
    ];
    const replay = projectThreadTimeline(history, { state: "ready" });
    expect(projectThreadTimelineIncremental(cache, history, { state: "ready" })).toEqual(replay);
    expect(replay.activeDecision).toBeNull();
    const rail = replay.turns[0]?.items.find((item) => item.kind === "work_rail");
    expect(rail?.steps[0]).not.toHaveProperty("autoReview");
    expect(rail?.steps[1]).toMatchObject({ id: "edit", autoReview: approved });
    expect(rail?.steps[2]).toMatchObject({ id: "run", autoReview: escalated, status: "declined" });
  });

  it("projects durable messages and pairs active approval", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const res = await transport.call(METHOD_THREAD_EVENTS, { thread_id: "thr_auth_codex", cursor: { kind: "after", seq: 0 } });
    const projected = projectThreadTimeline(res.events, {
      state: "needs_decision",
      turn_id: "turn_auth_1",
      approval_id: "apr_auth_cmd_1",
    });

    expect(projected.activeDecision?.kind).toBe("approval");
    expect(projected.activeDecision?.approvalId).toBe("apr_auth_cmd_1");
    expect(projected.latestUsage?.context_used_tokens).toBe(14_200);
    const turnItems = projected.turns.flatMap((t) => t.items);
    expect(turnItems.some((i) => i.kind === "work_rail")).toBe(true);
    expect(
      turnItems.some(
        (i) => i.kind === "assistant" && i.phase === "commentary",
      ),
    ).toBe(true);

    transport.close();
  });

  it("reuses settled turn object identity across streaming deltas, preserves reasoning summary_index, drops empty reasoning, and cleans terminal streaming/running state without forging tool success", () => {
    const now = 1_700_000_000_000;
    const cache = new TimelineProjectionCache();

    const turn1Events: ThreadEvent[] = [
      {
        seq: 1,
        thread_id: "thr_1",
        turn_id: "turn_1",
        kind: "user_message" as const,
        payload: { text: "First prompt" },
        created_at_ms: now,
      },
      {
        seq: 2,
        thread_id: "thr_1",
        turn_id: "turn_1",
        kind: "turn_started" as const,
        payload: { turn_id: "turn_1" },
        created_at_ms: now + 10,
      },
      {
        seq: 3,
        thread_id: "thr_1",
        turn_id: "turn_1",
        kind: "reasoning" as const,
        payload: { item_id: "r1", summary_parts: ["First part", "Second part"] },
        created_at_ms: now + 30,
      },
      {
        seq: 5,
        thread_id: "thr_1",
        turn_id: "turn_1",
        kind: "reasoning" as const,
        payload: { item_id: "r_empty", summary_parts: [] },
        created_at_ms: now + 40,
      },
      {
        seq: 6,
        thread_id: "thr_1",
        turn_id: "turn_1",
        kind: "tool_call" as const,
        payload: {
          tool_call_id: "tc_dangling",
          kind: "command_execution",
          input: { kind: "command", command: "cargo test" },
        },
        created_at_ms: now + 50,
      },
      {
        seq: 7,
        thread_id: "thr_1",
        turn_id: "turn_1",
        kind: "assistant_message" as const,
        payload: { item_id: "a1", text: "Done.", phase: "final_answer" },
        created_at_ms: now + 60,
      },
      {
        seq: 8,
        thread_id: "thr_1",
        turn_id: "turn_1",
        kind: "turn_completed" as const,
        payload: { turn_id: "turn_1", duration_ms: 1500 },
        created_at_ms: now + 1500,
      },
    ];

    const first = projectThreadTimelineIncremental(cache, turn1Events, { state: "ready" });
    expect(first.turns).toHaveLength(1);
    const settledTurn1 = first.turns[0]!;
    expect(settledTurn1.settled).toBe(true);
    expect(settledTurn1.durationMs).toBe(1500);

    // Reasoning preserved summary_index paragraph breaks and dropped empty ReasoningCompleted.
    const rail = settledTurn1.items.find((i) => i.kind === "work_rail");
    expect(rail?.kind).toBe("work_rail");
    if (rail?.kind === "work_rail") {
      expect(rail.isCompleted).toBe(true);
      const reasoningSteps = rail.steps.filter((s) => s.kind === "reasoning");
      expect(reasoningSteps).toHaveLength(1);
      expect(reasoningSteps[0]?.text).toBe("First part\n\nSecond part");
      expect(reasoningSteps[0]?.streaming).toBe(false);

      // Dangling running tool on turn_completed becomes `incomplete`, NEVER forged as `completed`.
      const toolStep = rail.steps.find((s) => s.kind === "tool");
      expect(toolStep?.kind).toBe("tool");
      if (toolStep?.kind === "tool") {
        expect(toolStep.status).toBe("incomplete");
      }
    }

    const assistant1 = settledTurn1.items.find((i) => i.kind === "assistant");
    expect(assistant1?.kind === "assistant" && assistant1.streaming).toBe(false);

    // Now Turn 2 starts and streams deltas -> Turn 1 must preserve exact object identity!
    const withTurn2Start: ThreadEvent[] = [
      ...turn1Events,
      {
        seq: 9,
        thread_id: "thr_1",
        turn_id: "turn_2",
        kind: "user_message" as const,
        payload: { text: "Second prompt" },
        created_at_ms: now + 2000,
      },
    ];
    const projStarting = projectThreadTimelineIncremental(
      cache,
      withTurn2Start,
      { state: "running", turn_id: "turn_2" },
      { driverLabel: "Codex" },
    );
    expect(projStarting.turns[0]).toBe(settledTurn1);
    expect(projStarting.activeTurnLive?.label).toBe("Starting Codex…");

    const withTurn2Streaming: ThreadEvent[] = [
      ...withTurn2Start,
      {
        seq: 10,
        thread_id: "thr_1",
        turn_id: "turn_2",
        kind: "turn_started" as const,
        payload: { turn_id: "turn_2" },
        created_at_ms: now + 2100,
      },
    ];
    for (const text of ["Work", "Working"]) {
      const projWriting = projectThreadTimelineIncremental(
        cache,
        withTurn2Streaming,
        { state: "running", turn_id: "turn_2" },
        { liveStream: {
          snapshotGen: 0,
          turnId: "turn_2",
          items: [{ kind: "assistant_message", item_id: "a2", text, started_at_ms: now + 2200 }],
          updatedAtMs: now + 2200,
        } },
      );
      expect(projWriting.turns[0]).toBe(settledTurn1);
      expect(projWriting.turns[1]?.items[0]).toMatchObject({ text, streaming: true });
      expect(projWriting.activeTurnLive?.label).toBe("Writing response");
    }
  });

  it("merges events with O(k) tail-append fast path and deduplicates out-of-order overlaps", () => {
    const mk = (seq: number): ThreadEvent => ({
      seq,
      thread_id: "thr_1",
      turn_id: "t1",
      kind: "assistant_message",
      payload: { item_id: "a1", text: `${seq}` },
      created_at_ms: seq,
    });

    const base = [mk(1), mk(2)];
    const tail = mergeEventsBatch(base, [mk(3), mk(4)]);
    expect(tail.map((e) => e.seq)).toEqual([1, 2, 3, 4]);

    const dup = mergeEventsBatch(tail, [mk(2), mk(4)]);
    expect(dup).toBe(tail);

    const outOfOrder = mergeEventsBatch(tail, [mk(0), mk(3), mk(5)]);
    expect(outOfOrder.map((e) => e.seq)).toEqual([0, 1, 2, 3, 4, 5]);
  });

  it("keeps unanchored diff headers as quotes", () => {
    const parsed = parsePromptAttachments("[Context: Diff · src/lib.rs (L2)]\n```\ncheck\n```");
    expect(parsed.attachments).toEqual([
      { id: "att_0", kind: "quote", label: "Diff · src/lib.rs (L2)", payload: "check" },
    ]);
  });

  it("round-trips structured prompt attachments safely across backticks and blank lines, and sanitizes Markdown URLs", () => {
    const raw = serializeComposerPrompt("Check this fix", [
      {
        id: "c1",
        kind: "file",
        label: "crates/harn-daemon/src/rpc.rs",
        payload: "crates/harn-daemon/src/rpc.rs",
        file_path: "crates/harn-daemon/src/rpc.rs",
      },
      {
        id: "c2",
        kind: "paste",
        label: "Pasted 55 lines",
        payload: "```rs\nfn a() {}\n```\n\nsecond paragraph",
      },
    ]);

    const parsed = parsePromptAttachments(raw);
    expect(parsed.bodyText).toBe("Check this fix");
    expect(parsed.attachments).toHaveLength(2);
    expect(parsed.attachments[0]).toMatchObject({
      kind: "file",
      label: "crates/harn-daemon/src/rpc.rs",
      file_path: "crates/harn-daemon/src/rpc.rs",
    });
    expect(parsed.attachments[1]).toMatchObject({
      kind: "paste",
      label: "Pasted 55 lines",
      payload: "```rs\nfn a() {}\n```\n\nsecond paragraph",
    });

    // Labels containing `]` (such as dynamic routes) parse cleanly and never leak fence markers into summaries.
    const bracketedRaw = serializeComposerPrompt("", [
      {
        id: "c3",
        kind: "file",
        label: "src/routes/[id].tsx",
        payload: "src/routes/[id].tsx",
        file_path: "src/routes/[id].tsx",
      },
      {
        id: "c4",
        kind: "paste",
        label: "Pasted 60 lines",
        payload: "line 1\nline 2",
      },
    ]);
    const parsedBracketed = parsePromptAttachments(bracketedRaw);
    expect(parsedBracketed.attachments).toHaveLength(2);
    expect(parsedBracketed.attachments[0]?.label).toBe("src/routes/[id].tsx");
    expect(summarizePromptFirstLine(bracketedRaw, "Turn 1")).toBe("src/routes/[id].tsx");
    expect(summarizePromptFirstLine(raw, "Turn 1")).toBe("Check this fix");

    expect(sanitizeMarkdownUrl("https://example.com/docs")).toBe("https://example.com/docs");
    expect(sanitizeMarkdownUrl("mailto:dev@example.com")).toBe("mailto:dev@example.com");
    expect(sanitizeMarkdownUrl("#section-1")).toBe("#section-1");
    expect(sanitizeMarkdownUrl("javascript:alert(1)")).toBe("");
    expect(sanitizeMarkdownUrl("data:text/html,<script>alert(1)</script>")).toBe("");
    expect(sanitizeMarkdownUrl("//evil.example/tracker.png")).toBe("");

    const chunks = splitStreamingMarkdownBlocks(
      "Intro paragraph.\n\n```rust\nfn main() {\n  println!(\"hi\");",
    );
    expect(chunks).toHaveLength(2);
    expect(chunks[0]?.isUnclosedFence).toBe(false);
    expect(chunks[1]?.isUnclosedFence).toBe(true);
  });

  it("incrementally folds active-turn streaming deltas in O(k) while preserving untouched WorkRail/commentary references and stripping shell wrappers", () => {
    expect(stripShellWrapper("/usr/bin/zsh -lc 'cargo test --workspace --locked'")).toBe(
      "cargo test --workspace --locked",
    );
    expect(stripShellWrapper('/bin/bash -lc "rg -n foo src/"')).toBe("rg -n foo src/");
    expect(stripShellWrapper("cargo check")).toBe("cargo check");

    const cache = new TimelineProjectionCache();
    const now = 1_750_000_000_000;
    const allEvents: ThreadEvent[] = [
      {
        seq: 1,
        thread_id: "thr_perf",
        turn_id: "trn_1",
        kind: "user_message",
        payload: { text: "Audit the repo" },
        created_at_ms: now,
      },
      {
        seq: 2,
        thread_id: "thr_perf",
        turn_id: "trn_1",
        kind: "assistant_message",
        payload: { item_id: "c1", text: "Checking repository layout.", phase: "commentary" },
        created_at_ms: now + 10,
      },
      {
        seq: 3,
        thread_id: "thr_perf",
        turn_id: "trn_1",
        kind: "tool_call",
        payload: {
          tool_call_id: "tc_1",
          kind: "command_execution",
          input: { kind: "command", command: "/usr/bin/zsh -lc 'cargo test --quiet'" },
        },
        created_at_ms: now + 20,
      },
    ];
    const store = new WorkbenchController(new MockTransport()).threadStream;
    const base = { thread_id: "thr_perf", workspace_id: "ws", turn_id: "trn_1" };
    for (const ev of allEvents) store.ingestNotificationEvent({ ...ev, workspace_id: "ws" });
    for (let i = 0; i < 400; i += 1) {
      store.ingestStreamDelta({
        ...base,
        delta: { kind: "tool_output", tool_call_id: "tc_1", delta: "line " + i + "\n" },
        created_at_ms: now + 20 + i,
      });
    }
    store.flushPendingDeltas();
    expect(store.getThreadLiveStreamSnapshot("thr_perf")?.items[0]).toMatchObject({
      output: expect.stringContaining("line 399\n"),
    });
    let seq = 4;
    allEvents.push(
      {
        seq: seq++,
        thread_id: "thr_perf",
        turn_id: "trn_1",
        kind: "tool_result",
        payload: { tool_call_id: "tc_1", kind: "command_execution", status: "completed", output: "ok", duration_ms: 420 },
        created_at_ms: now + 500,
      },
      {
        seq: seq++,
        thread_id: "thr_perf",
        turn_id: "trn_1",
        kind: "reasoning",
        payload: { item_id: "rs_empty", summary_parts: [] },
        created_at_ms: now + 510,
      },
    );

    const statusRunning = { state: "running" as const, turn_id: "trn_1" };
    for (const ev of allEvents.slice(3)) store.ingestNotificationEvent({ ...ev, workspace_id: "ws" });
    const streamed = store.getThreadEventsSnapshot("thr_perf");
    const beforeAnswer = projectThreadTimelineIncremental(cache, streamed, statusRunning);
    const commentaryBefore = beforeAnswer.turns[0]!.items[0];
    const railBefore = beforeAnswer.turns[0]!.items[1];
    expect(commentaryBefore?.kind).toBe("assistant");
    expect(railBefore?.kind).toBe("work_rail");

    // Stream 600 final-answer deltas incrementally; untouched commentary & WorkRail keep exact identity!
    for (let i = 0; i < 600; i += 1) {
      store.ingestStreamDelta({
        ...base,
        delta: { kind: "assistant_message", item_id: "final_1", delta: "ok " },
        created_at_ms: now + 600 + i,
      });
      if (i % 20 === 0 || i === 599) {
        store.flushPendingDeltas();
        expect(store.getThreadEventsSnapshot("thr_perf")).toBe(streamed);
        const liveStream = store.getThreadLiveStreamSnapshot("thr_perf");
        const proj = projectThreadTimelineIncremental(cache, streamed, statusRunning, { liveStream });
        expect(proj.turns[0]!.items[0]).toBe(commentaryBefore);
        expect(proj.turns[0]!.items[1]).toBe(railBefore);
      }
    }

    const liveStream = store.getThreadLiveStreamSnapshot("thr_perf");
    expect(liveStream?.items[0]).toMatchObject({ text: "ok ".repeat(600) });
    const incrementalFinal = projectThreadTimelineIncremental(cache, streamed, statusRunning, { liveStream });
    const scratchFinal = projectThreadTimeline(streamed, statusRunning, { liveStream });
    expect(incrementalFinal).toEqual(scratchFinal);
  });

  it("truncates safely on UTF-16 surrogate pairs, preserves runnable shell commands, and retains ACP context telemetry across end_turn usage", () => {
    // 1. Code-point-safe truncation never produces lone UTF-16 surrogates.
    const emojiEdge = `${"a".repeat(25)}😀hello world`;
    const truncated = truncateCodePoints(emojiEdge, 29, "...");
    expect(truncated).toBe(`${"a".repeat(25)}😀...`);
    expect(/[\uD800-\uDFFF]/.test(truncated.replace(/[\uD800-\uDBFF][\uDC00-\uDFFF]/g, ""))).toBe(
      false,
    );

    // 2. Shell unwrapping preserves runnable commands when double-quote escapes are present,
    //    and single-action Codex commands prefer the provider's native unescaped `command`.
    const escapedDoubleQuoted = `/usr/bin/zsh -lc "python3 -c \\"print('attempt-2-ok')\\""`;
    expect(stripShellWrapper(escapedDoubleQuoted)).toBe(escapedDoubleQuoted);
    expect(stripShellWrapper("bash -nc 'echo syntax-check-only'")).toBe(
      "bash -nc 'echo syntax-check-only'",
    );
    const singleAction = summarizeToolStep({
      toolKind: "command_execution",
      title: escapedDoubleQuoted,
      command: escapedDoubleQuoted,
      actions: [{ kind: "run", command: `python3 -c "print('attempt-2-ok')"` }],
    });
    expect(singleAction.fullCommand).toBe(`python3 -c "print('attempt-2-ok')"`);

    // 3. ACP `usage_update` context window survives subsequent `end_turn` usage with null context fields.
    const now = 1_760_000_000_000;
    const acpEvents: ThreadEvent[] = [
      {
        seq: 1,
        thread_id: "thr_acp",
        turn_id: "trn_1",
        kind: "user_message",
        payload: { text: "Check ACP usage" },
        created_at_ms: now,
      },
      {
        seq: 2,
        thread_id: "thr_acp",
        turn_id: "trn_1",
        kind: "usage_reported",
        payload: {
          usage: {
            scope: "cumulative",
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
            context_used_tokens: 11_168,
            context_window_tokens: 1_048_576,
          },
          delta_input_tokens: 0,
          delta_output_tokens: 0,
        },
        created_at_ms: now + 100,
      },
      {
        seq: 3,
        thread_id: "thr_acp",
        turn_id: "trn_1",
        kind: "usage_reported",
        payload: {
          usage: {
            scope: "cumulative",
            input_tokens: 13_137,
            output_tokens: 281,
            total_tokens: 13_418,
            context_used_tokens: null,
            context_window_tokens: null,
          },
          delta_input_tokens: 13_137,
          delta_output_tokens: 281,
        },
        created_at_ms: now + 200,
      },
      {
        seq: 4,
        thread_id: "thr_acp",
        turn_id: "trn_1",
        kind: "turn_completed",
        payload: { turn_id: "trn_1", duration_ms: 200 },
        created_at_ms: now + 210,
      },
    ];
    const projected = projectThreadTimeline(acpEvents, { state: "ready" });
    expect(projected.latestUsage?.context_used_tokens).toBe(11_168);
    expect(projected.latestUsage?.context_window_tokens).toBe(1_048_576);
    expect(projected.latestUsage?.input_tokens).toBe(13_137);
  });

  it("summarizes Tier-1 tools (including sub_agent and image_generation), refines tool_result input in place, projects neutral agent_activity, and preserves auto_review rationale", () => {
    expect(
      summarizeToolStep({ toolKind: "search", title: "rust 2024 edition" }),
    ).toMatchObject({ icon: "search", action: "Search", target: "rust 2024 edition" });
    expect(
      summarizeToolStep({ toolKind: "fetch", title: "https://doc.rust-lang.org/edition-guide/" }),
    ).toMatchObject({ icon: "fetch", action: "Fetch", target: "https://doc.rust-lang.org/edition-guide/" });
    expect(
      summarizeToolStep({ toolKind: "read", title: "/workspace/demo-repo/screenshots/login.png" }),
    ).toMatchObject({ icon: "read", action: "Read", target: "login.png" });
    expect(
      summarizeToolStep({ toolKind: "read", title: "crates/harn-agent/src/lib.rs" }),
    ).toMatchObject({ icon: "read", action: "Read", target: "src/lib.rs" });
    expect(
      summarizeToolStep({ toolKind: "read", title: "Read README.md" }),
    ).toMatchObject({ icon: "read", action: "Read", target: "README.md" });
    expect(
      summarizeToolStep({ toolKind: "sub_agent", title: "spawn agent" }),
    ).toMatchObject({ icon: "sub_agent", action: "Sub-agent", target: "spawn agent" });
    expect(
      summarizeToolStep({ toolKind: "image_generation", title: "" }),
    ).toMatchObject({ icon: "image_generation", action: "Generate image", target: "" });
    expect(
      summarizeToolStep({ toolKind: "image_generation", title: "/workspace/demo-repo/diagram.png" }),
    ).toMatchObject({ icon: "image_generation", action: "Generate image", target: "diagram.png" });
    expect(
      summarizeToolStep({ toolKind: "generic", title: "context7/query-docs" }),
    ).toMatchObject({ icon: "tool", action: "Tool", target: "context7/query-docs" });
    expect(
      formatToolArguments({
        toolKind: "read",
        arguments: { path: "/workspace/demo-repo/screenshots/login.png" },
      }),
    ).toBeNull();
    expect(
      formatToolArguments({
        toolKind: "sub_agent",
        arguments: { prompt: "Audit tests" },
      }),
    ).toBe('{\n  "prompt": "Audit tests"\n}');

    const now = 1_770_000_000_000;
    const base = { thread_id: "thr_codex_t1", turn_id: "trn_1" };
    const statusRunning = { state: "running" as const, turn_id: "trn_1" };

    // 1. Running webSearch surfaces in LiveStatusBar instead of falling back to "Waiting for agent".
    const wsRunningEvents: ThreadEvent[] = [
      { ...base, seq: 1, kind: "user_message", payload: { text: "Check docs" }, created_at_ms: now },
      { ...base, seq: 2, kind: "turn_started", payload: { turn_id: "trn_1" }, created_at_ms: now + 5 },
      {
        ...base,
        seq: 3,
        kind: "tool_call",
        payload: { tool_call_id: "ws_1", kind: "search", input: { kind: "generic", title: "web" } },
        created_at_ms: now + 10,
      },
    ];
    const projWsRunning = projectThreadTimeline(wsRunningEvents, statusRunning);
    expect(projWsRunning.activeTurnLive).toMatchObject({
      kind: "running_tool",
      label: "Search web",
      isToolOutputQuietCandidate: false,
    });

    // 2. Single `tool_result` carrying refined `kind` + `input` updates webSearch in place (no duplicate
    //    `tool_call`), and active context_compaction shows "Compacting context" outside running tool counts.
    const compactingEvents: ThreadEvent[] = [
      ...wsRunningEvents,
      {
        ...base,
        seq: 4,
        kind: "tool_result",
        payload: {
          tool_call_id: "ws_1",
          kind: "fetch",
          input: {
            kind: "generic",
            title: "https://example.com/docs",
            arguments: { action: "openPage", url: "https://example.com/docs" },
          },
          status: "completed",
          output: "- Docs",
        },
        created_at_ms: now + 30,
      },
      {
        ...base,
        seq: 5,
        kind: "agent_activity",
        payload: {
          activity_id: "cmp_1",
          activity: { kind: "context_compaction", phase: "active" },
        },
        created_at_ms: now + 50,
      },
      {
        ...base,
        seq: 6,
        kind: "agent_activity",
        payload: {
          activity_id: "sa_1",
          activity: {
            kind: "sub_agent",
            agent_path: "reviewer",
            agent_thread_id: "thr_sub_1",
            activity: "started",
            model: "gpt-5.4",
            reasoning_effort: "high",
          },
        },
        created_at_ms: now + 60,
      },
    ];
    const projCompacting = projectThreadTimeline(compactingEvents, statusRunning);
    expect(projCompacting.activeTurnLive).toMatchObject({
      kind: "compacting",
      label: "Compacting context",
    });
    expect(workWindow(projCompacting.turns[0]!).hidden.has(5)).toBe(false);

    // 3. Compaction completes in place, MCP streams progress, and detached child approval (`tool_call_id: null`)
    //    does NOT overwrite a parent tool's autoReview.
    const mcpProgressEvents: ThreadEvent[] = [
      ...compactingEvents,
      {
        ...base,
        seq: 7,
        kind: "agent_activity",
        payload: {
          activity_id: "cmp_1",
          activity: { kind: "context_compaction", phase: "completed" },
        },
        created_at_ms: now + 80,
      },
      {
        ...base,
        seq: 8,
        kind: "tool_call",
        payload: {
          tool_call_id: "mcp_1",
          kind: "generic",
          input: {
            kind: "generic",
            title: "context7/query-docs",
            arguments: { libraryId: "/tokio-rs/tokio" },
          },
        },
        created_at_ms: now + 100,
      },
      {
        ...base,
        seq: 10,
        kind: "approval_requested",
        payload: {
          approval_id: "apr_child_stdin",
          action: { kind: "command_execution", command: "python3 repl.py" },
          options: [],
          auto_review: {
            decision: "escalated",
            mode: "auto",
            trigger: "risk_high",
            rationale: "Interactive stdin write requires confirmation.",
          },
        },
        created_at_ms: now + 5_100,
      },
      {
        ...base,
        seq: 11,
        kind: "approval_resolved",
        payload: { approval_id: "apr_child_stdin", resolution: { by: "provider" } },
        created_at_ms: now + 5_200,
      },
    ];
    const projMcpRunning = projectThreadTimeline(mcpProgressEvents, statusRunning, {
      liveStream: {
        snapshotGen: 0,
        turnId: base.turn_id,
        updatedAtMs: now + 5_000,
        items: [{
          kind: "tool_output", tool_call_id: "mcp_1", output: "Fetching docs...\n", updated_at_ms: now + 5_000,
        }],
      },
    });
    expect(projMcpRunning.activeTurnLive).toMatchObject({
      kind: "running_tool",
      label: "Tool context7/query-docs",
      lastActivityAtMs: now + 5_000,
    });
    expect(workWindow(projMcpRunning.turns[0]!).primary).toBe(8);

    // 4. Hard guardian denial preserves `rationale`, completed-only `tool_result` uses `kind` + `input`,
    //    and incremental projection matches full replay.
    const deniedEvents: ThreadEvent[] = [
      ...mcpProgressEvents,
      {
        ...base,
        seq: 12,
        kind: "tool_result",
        payload: {
          tool_call_id: "mcp_1",
          kind: "generic",
          status: "declined",
          auto_review: {
            decision: "denied",
            mode: "auto",
            reason: "risk_critical",
            rationale: "External write blocked by policy.",
          },
        },
        created_at_ms: now + 6_000,
      },
      {
        ...base,
        seq: 13,
        kind: "tool_result",
        payload: {
          tool_call_id: "img_1",
          kind: "image_generation",
          input: {
            kind: "generic",
            title: "/workspace/demo-repo/diagram.png",
            arguments: { transparentBackground: true },
          },
          status: "completed",
          output: "Saved to: /workspace/demo-repo/diagram.png",
        },
        created_at_ms: now + 6_100,
      },
      {
        ...base,
        seq: 14,
        kind: "turn_completed",
        payload: { turn_id: "trn_1", duration_ms: 6_100 },
        created_at_ms: now + 6_100,
      },
    ];
    const cache = new TimelineProjectionCache();
    const projDone = projectThreadTimeline(deniedEvents, { state: "ready" });
    expect(projectThreadTimelineIncremental(cache, deniedEvents, { state: "ready" })).toEqual(projDone);
    const rail = projDone.turns[0]!.items.find((item) => item.kind === "work_rail");
    expect(rail?.kind).toBe("work_rail");
    if (rail?.kind === "work_rail") {
      // 1 webSearch + 1 compaction (upserted in place) + 1 subAgent activity + 1 MCP + 1 decision + 1 imageGeneration = 6 steps.
      expect(rail.steps).toHaveLength(6);
      expect(rail.steps[0]).toMatchObject({
        kind: "tool",
        id: "ws_1",
        toolKind: "fetch",
        title: "https://example.com/docs",
        arguments: { action: "openPage", url: "https://example.com/docs" },
        status: "completed",
      });
      expect(rail.steps[1]).toMatchObject({
        kind: "activity",
        id: "cmp_1",
        activity: { kind: "context_compaction", phase: "completed" },
      });
      expect(rail.steps[2]).toMatchObject({
        kind: "activity",
        id: "sa_1",
        activity: { kind: "sub_agent", agent_path: "reviewer", activity: "started" },
      });
      expect(rail.steps[3]).toMatchObject({
        kind: "tool",
        id: "mcp_1",
        status: "declined",
        arguments: { libraryId: "/tokio-rs/tokio" },
        autoReview: {
          decision: "denied",
          mode: "auto",
          reason: "risk_critical",
          rationale: "External write blocked by policy.",
        },
      });
      expect(rail.steps[4]).toMatchObject({
        kind: "decision_audit",
      });
      expect(rail.steps[5]).toMatchObject({
        kind: "tool",
        id: "img_1",
        toolKind: "image_generation",
        title: "/workspace/demo-repo/diagram.png",
        arguments: { transparentBackground: true },
        status: "completed",
      });
    }

    // 5. Dangling active compaction transitions to `interrupted` when the turn is cancelled.
    const cancelledCompaction: ThreadEvent[] = [
      { ...base, seq: 1, kind: "user_message", payload: { text: "Compact" }, created_at_ms: now },
      { ...base, seq: 2, kind: "turn_started", payload: { turn_id: "trn_1" }, created_at_ms: now + 5 },
      {
        ...base,
        seq: 3,
        kind: "agent_activity",
        payload: {
          activity_id: "cmp_cancel",
          activity: { kind: "context_compaction", phase: "active" },
        },
        created_at_ms: now + 10,
      },
      { ...base, seq: 4, kind: "turn_cancelled", payload: { turn_id: "trn_1" }, created_at_ms: now + 20 },
    ];
    const projCancelled = projectThreadTimeline(cancelledCompaction, { state: "idle" });
    const cancelledRail = projCancelled.turns[0]!.items.find((item) => item.kind === "work_rail");
    expect(cancelledRail?.kind === "work_rail" && cancelledRail.steps[0]).toMatchObject({
      kind: "activity",
      id: "cmp_cancel",
      activity: { kind: "context_compaction", phase: "interrupted" },
    });
  });
});

describe("worker projections", () => {
  it("keeps dispatch, assignments and wakes outside work rails and gives explicit dispatch its own turn", () => {
    const base = { thread_id: "trace", turn_id: "parent-turn", created_at_ms: 1 };
    const { turns } = projectThreadTimeline([
      { ...base, seq: 1, kind: "reasoning", payload: { item_id: "r", summary_parts: ["thought"] } },
      dispatched,
      { ...base, seq: 4, kind: "turn_completed", payload: { turn_id: "parent-turn" } },
      { ...dispatched, turn_id: null, seq: 6 },
      wake,
    ], { state: "idle" });
    expect(turns.map((turn) => turn.items.map((item) => item.kind))).toEqual([
      ["work_rail", "worker_dispatched"], ["worker_dispatched"], ["worker_wake"],
    ]);
    expect(turns[1]?.turnKey).toBe("seq:6");
    expect(turns[2]?.startedAtMs).toBe(wake.created_at_ms);
    const worker = projectThreadTimeline([brief, {
      ...base, thread_id: "child", turn_id: "child-turn", seq: 6, created_at_ms: 9,
      kind: "turn_started", payload: { turn_id: "child-turn" },
    }], { state: "idle" });
    expect(worker.turns[0]).toMatchObject({
      startedAtMs: brief.created_at_ms, items: [{ kind: "worker_brief", paths: ["src/lib.rs"] }],
    });
  });

  it("attaches workers in sibling order and leaves handoffs and orphans at top level", async () => {
    const transport = new MockTransport();
    const parent = (await transport.call(METHOD_THREAD_LIST, {})).threads[0]!;
    const worker: Thread = {
      ...parent, id: "worker", parent_thread_id: parent.id, role: { kind: "worker", dispatch_depth: 1 },
    };
    const handoff = { ...parent, id: "handoff", parent_thread_id: parent.id };
    const orphan = { ...worker, id: "orphan", parent_thread_id: "removed" };
    const sibling = { ...worker, id: "second" };
    expect(orderWorkspaceThreads([worker, parent, handoff, orphan, sibling]))
      .toEqual([parent, worker, sibling, handoff, orphan]);
    transport.close();
  });

  it("excludes manual reviews and submitted history from queue holds", () => {
    const delivered = workerBatch("trace", {
      state: "settled", delivery: { state: "submitted", parent_turn_id: "wake" }, settled_at_ms: 10,
      outcome: { kind: "completed", changes: { kind: "not_tracked" }, summary: { kind: "empty" }, usage: null },
    });
    expect(summarizeAutoWorkers([{ ...workerBatch("trace"), wake_mode: "manual" }, delivered]))
      .toMatchObject({ hasWaitingAutoWorkers: false, runningCount: 0, totalInActiveCount: 0 });
  });
});

describe("MockTransport thread deletion", () => {
  it("blocks busy targets and publishes sorted detached batches before focus", async () => {
    const batch = workerBatch("thr_billing", {
      state: "settled", settled_at_ms: 9, delivery: { state: "pending" },
      outcome: { kind: "cancelled", reason: "worker_cancel" },
    });
    const run = { ...batch.runs[0]!, worker_thread_id: "thr_main" };
    const transport = new MockTransport({
      workerBatches: ["z", "a"].map((batch_id) => ({ ...batch, batch_id, runs: [run] })),
    });
    const pushed: RpcNotificationEvent[] = [];
    transport.onNotification((event) => pushed.push(event));
    for (const thread_id of ["thr_billing", "thr_auth_codex"]) {
      await expect(transport.call(METHOD_THREAD_DELETE, { thread_id })).rejects.toMatchObject({
        code: RPC_CODE_INVALID_STATE_TRANSITION,
      });
    }
    await transport.call(METHOD_THREAD_DELETE, { thread_id: "thr_main" });
    expect(pushed.map((n) => n.method)).toEqual([
      NOTIF_CATALOG_CHANGED, NOTIF_WORKER_BATCH_CHANGED, NOTIF_WORKER_BATCH_CHANGED, NOTIF_FOCUS_COUNTS_CHANGED,
    ]);
    expect(pushed[0]?.params).toMatchObject({ kind: "thread_removed", thread_id: "thr_main" });
    expect(pushed.slice(1, 3).map((n) => n.params)).toMatchObject(["a", "z"].map((batch_id) => ({
      batch: { batch_id, runs: [{ worker_thread_id: null }] },
    })));
    expect(run.worker_thread_id).toBe("thr_main");
    await expect(transport.call(METHOD_THREAD_DELETE, { thread_id: "thr_main" }))
      .rejects.toMatchObject({ code: RPC_CODE_NOT_FOUND });
    transport.close();
  });

  it.each(["running", "claimed", "pending", "uncertain_delivery"] as const)(
    "checks parent worker state %s before deleting",
    async (state) => {
      const batch = workerBatch("thr_main", state === "running" ? { state } : {
        state: "settled", settled_at_ms: 9,
        delivery: state === "pending" ? { state } : { state, parent_turn_id: "wake" },
        outcome: { kind: "cancelled", reason: "worker_cancel" },
      });
      const transport = new MockTransport({ workerBatches: [batch] });
      await expect(transport.call(METHOD_THREAD_DELETE, { thread_id: "thr_main" }))
        .rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });
      if (state === "pending" || state === "uncertain_delivery") {
        await transport.call(METHOD_WORKER_STOP_ALL, { parent_thread_id: "thr_main" });
        await transport.call(METHOD_THREAD_DELETE, { thread_id: "thr_main" });
        const pushed: RpcNotificationEvent[] = [];
        transport.onNotification((event) => pushed.push(event));
        await transport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, { after_seq: 0 });
        expect(pushed.some((n) => n.method === NOTIF_WORKER_BATCH_CHANGED)).toBe(false);
      }
      transport.close();
    },
  );

  it.each(["run tests", "review"])("retains detached Hand Off turns for %s", async (text) => {
    vi.useFakeTimers();
    const transport = new MockTransport({ streamDelayMs: 5 });
    try {
      const pushed: RpcNotificationEvent[] = [];
      transport.onNotification((event) => pushed.push(event));
      const { thread } = await transport.extensions.handOffThread({
        sourceThreadId: "thr_main", targetProviderInstanceId: "prov_agy",
        destination: "current_workspace_tab", instruction: "Check this",
      });
      const thread_id = thread.id;
      await transport.call(METHOD_THREAD_SEND_MESSAGE, { thread_id, text });
      const result = await transport.call(METHOD_THREAD_DELETE, { thread_id: "thr_main" });
      expect(result.detached_child_ids).toContain(thread_id);
      await vi.runAllTimersAsync();
      const current = async () => (await transport.call(METHOD_THREAD_LIST, {})).threads.find((t) => t.id === thread_id)!;
      if (text === "run tests") {
        const { status } = await current();
        if (status.state !== "needs_decision") throw new Error("Expected a live approval");
        await transport.call(METHOD_THREAD_RESOLVE_APPROVAL, {
          thread_id, approval_id: status.approval_id, decision: { decision: "allow_once" },
        });
        await vi.runAllTimersAsync();
      }
      expect(await current()).toMatchObject({ parent_thread_id: null, status: { state: "ready" } });
      expect((await current()).total_input_tokens).toBeGreaterThan(0);
      pushed.length = 0;
      await transport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, { after_seq: 0 });
      const snapshot = pushed.find((n) => n.method === NOTIF_CATALOG_SNAPSHOT);
      expect(snapshot?.params.threads.find((t) => t.id === thread_id)).toEqual(await current());
      expect(pushed.find((n) => n.method === NOTIF_FOCUS_COUNTS_CHANGED)?.params.ready)
        .toBe(snapshot?.params.threads.filter((t) => t.status.state === "ready").length);
      await transport.call(METHOD_THREAD_SEND_MESSAGE, { thread_id, text: "again" });
      await vi.runAllTimersAsync();
      const last = Math.max(...pushed.map((n) => n.method === NOTIF_EVENT_APPENDED ? n.params.seq : 0));
      await transport.call(METHOD_THREAD_DELETE, { thread_id });
      pushed.length = 0;
      await vi.runAllTimersAsync();
      expect(pushed).toEqual([]);
      const sent = await transport.call(METHOD_THREAD_SEND_MESSAGE, { thread_id: "thr_billing_oom", text: "again" });
      expect(sent.event_seq).toBeGreaterThan(last);
    } finally {
      transport.close();
      vi.useRealTimers();
    }
  });

  it("keeps sent annotations but drops both backlinks after draining a paused queue", async () => {
    vi.useFakeTimers();
    const transport = new MockTransport({ streamDelayMs: 10 });
    try {
      const workspace_id = "ws_feat_auth";
      const { thread } = await transport.call(METHOD_THREAD_CREATE, {
        workspace_id, provider_instance_id: "prov_agy",
      });
      const thread_id = thread.id;
      const sent = await transport.call(METHOD_ANNOTATION_SEND_BATCH, {
        workspace_id, target_thread_id: thread_id, client_request_id: crypto.randomUUID(), items: [{ id: "ann_1", expected_revision: 1 }],
      });
      await transport.call(METHOD_THREAD_QUEUE, {
        thread_id, revision: 0,
        action: { kind: "enqueue", turn_id: sent.turn_id, message: { text: "later" } },
      });
      await transport.call(METHOD_THREAD_CANCEL_TURN, { thread_id, target: { kind: "active_turn" } });
      await expect(transport.call(METHOD_THREAD_DELETE, { thread_id }))
        .rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });
      const queue = await transport.call(METHOD_THREAD_QUEUE, { thread_id, revision: 0, action: { kind: "get" } });
      expect(queue.paused).toBe(true);
      await transport.call(METHOD_THREAD_QUEUE, {
        thread_id, revision: queue.revision, action: { kind: "remove", index: 0 },
      });
      await transport.call(METHOD_THREAD_DELETE, { thread_id });
      const { annotations } = await transport.call(METHOD_ANNOTATION_LIST, { workspace_id, reconcile: "skip" });
      expect(annotations.find((a) => a.id === "ann_1")).toMatchObject({
        status: "sent", sent_thread_id: null, sent_turn_id: null,
      });
      expect(sent.annotations[0]?.sent_thread_id).toBe(thread_id);
      const events: RpcNotificationEvent[] = [];
      transport.onNotification((event) => events.push(event));
      await vi.runAllTimersAsync();
      expect(events).toEqual([]);
      await transport.call(METHOD_SYSTEM_SUBSCRIBE_EVENTS, { after_seq: 0 });
      expect(events.some((e) => e.method === NOTIF_EVENT_APPENDED && e.params.thread_id === thread_id)).toBe(false);
    } finally {
      transport.close();
      vi.useRealTimers();
    }
  });

  it("rechecks the Hand Off source after creating a child workspace", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    const handoff = transport.extensions.handOffThread({
      sourceThreadId: "thr_main", targetProviderInstanceId: "prov_agy",
      destination: "new_child_worktree", childBranchName: "feat/detach", instruction: "Review",
    });
    await transport.call(METHOD_THREAD_DELETE, { thread_id: "thr_main" });
    expect((await handoff).thread.parent_thread_id).toBeNull();
    transport.close();
  });
});
