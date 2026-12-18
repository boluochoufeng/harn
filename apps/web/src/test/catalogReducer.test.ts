import { describe, expect, it } from "vitest";
import type {
  ModelInfo,
  Project,
  ProviderInstance,
  QuotaSnapshot,
  Thread,
  ThreadQueue,
  Workspace,
} from "@/generated/protocol";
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
  mergeWorkerBatch,
} from "@/state/catalogReducer";

import { workerBatch } from "./workerFixtures";

const NOW = 1_700_000_000_000;

function makeProject(id: string, name = id): Project {
  return {
    id,
    environment_id: "local",
    name,
    root_path: `/repos/${id}`,
    root_workspace_id: `ws_${id}`,
    default_base_ref: "main",
    created_at_ms: NOW,
    updated_at_ms: NOW,
  };
}

function makeWorkspace(
  id: string,
  projectId: string,
  parentId: string | null = null,
): Workspace {
  return {
    id,
    project_id: projectId,
    parent_workspace_id: parentId,
    name: id,
    vcs_kind: parentId ? "git_worktree" : "project_folder",
    path: `/repos/${projectId}/${id}`,
    branch_or_change: id,
    base_ref: "main",
    preview_port: null,
    memory_limit_mb: null,
    sort_order: 0,
    created_at_ms: NOW,
    updated_at_ms: NOW,
  };
}

function makeThread(
  id: string,
  workspaceId: string,
  status: Thread["status"] = { state: "idle" },
): Thread {
  return {
    id,
    workspace_id: workspaceId,
    role: { kind: "user" },
    hold_auto_wake: false,
    parent_thread_id: null,
    provider_instance_id: "prv_1",
    model_id: "gpt-5.4",
    permission_mode: "auto",
    provider_session_id: null,
    title: id,
    status,
    total_input_tokens: 0,
    total_output_tokens: 0,
    created_at_ms: NOW,
    updated_at_ms: NOW,
  };
}

function makeProvider(
  id: string,
  overrides: Partial<ProviderInstance> = {},
): ProviderInstance {
  return {
    id,
    driver_kind: "agy",
    label: id,
    allow_as_worker: true,
    isolated_home_dir: null,
    system_prompt_append: null,
    quota_availability: { state: "unknown" },
    quota_snapshot: null,
    quota_updated_at_ms: null,
    created_at_ms: NOW,
    updated_at_ms: NOW,
    ...overrides,
  };
}

function makeQuota(usedPercent: number): QuotaSnapshot {
  return {
    plan_type: "pro",
    ordinary_usage_allowed: usedPercent < 100,
    buckets: [
      {
        limit_id: "primary",
        limit_name: "Primary",
        primary: { used_percent: usedPercent, window_duration_mins: 300, resets_at_ms: null },
      },
    ],
  };
}

describe("catalogReducer", () => {
  it("keeps worker batches chronological and preserves identical projections", () => {
    const newer = workerBatch("thr_1");
    const older = { ...newer, batch_id: "older", created_at_ms: 1 };
    let state = mergeWorkerBatch({ ...createInitialCatalogState(), threads: [makeThread("thr_1", "ws_1")] }, newer);
    state = mergeWorkerBatch(state, older);
    expect(state.workerBatches.thr_1).toEqual([older, newer]);
    expect(mergeWorkerBatch(state, structuredClone(older))).toBe(state);
    const updated = { ...older, wake_mode: "manual" as const };
    expect(mergeWorkerBatch(state, updated).workerBatches.thr_1).toEqual([updated, newer]);
  });

  it("replaces catalog arrays, recomputes focusCounts, and resets sessionModels/queues on snapshot", () => {
    const model: ModelInfo = { id: "gpt-5.4", display_name: "GPT-5.4", is_default: true, reasoning_efforts: { state: "unsupported" } };
    const queue: ThreadQueue = { revision: 3, paused: false, items: [] };

    let state = createInitialCatalogState();
    state.threads = [makeThread("thr_stale", "ws_stale"), makeThread("thr_1", "ws_1")];
    state = applyThreadModelChanged(state, {
      thread_id: "thr_stale",
      workspace_id: "ws_stale",
      model,
    });
    state = applyThreadQueueChanged(state, { thread_id: "thr_stale", queue });

    state = mergeWorkerBatch(state, workerBatch("thr_1"));
    expect(state.sessionModels.thr_stale).toBe(model);
    expect(state.queues.thr_stale).toBe(queue);
    expect(state.workerBatches.thr_1).toHaveLength(1);
    const p1 = makeProject("prj_1");
    const w1 = makeWorkspace("ws_1", "prj_1");
    const t1 = makeThread("thr_1", "ws_1", {
      state: "needs_decision",
      turn_id: "trn_1",
      approval_id: "apr_1",
    });
    const t2 = makeThread("thr_2", "ws_1", { state: "ready" });
    const t3 = makeThread("thr_3", "ws_1", {
      state: "error",
      code: "rate_limited",
      message: "limit",
    });
    const prov1 = makeProvider("prv_1");

    state = {
      ...state,
      projects: [p1, makeProject("prj_stale")],
      workspaces: [w1, makeWorkspace("ws_stale", "prj_stale")],
      threads: [t1, makeThread("thr_stale", "ws_stale")],
    };
    const { state: next, removed } = applyCatalogSnapshot(state, {
      projects: [p1],
      workspaces: [w1],
      threads: [t1, t2, t3],
      provider_instances: [prov1],
    });

    expect(removed).toEqual({
      projectIds: new Set(["prj_stale"]),
      workspaceIds: new Set(["ws_stale"]),
      threadIds: new Set(["thr_stale"]),
      providerInstanceIds: new Set(),
      preferredProjectId: null,
    });
    expect(next.projects).toEqual([p1]);
    expect(next.workspaces).toEqual([w1]);
    expect(next.threads).toEqual([t1, t2, t3]);
    expect(next.providerInstances).toEqual([prov1]);
    expect(next.focusCounts).toEqual({ needs_decision: 1, ready: 1, error: 1 });
    expect(next.sessionModels).toEqual({});
    expect(next.queues).toEqual({});
    expect(next.workerBatches).toEqual({});
  });

  it("shares the empty removal sets across upserts", () => {
    const initial = createInitialCatalogState();
    const project = applyCatalogChanged(initial, { kind: "project_upserted", project: makeProject("p") });
    const workspace = applyCatalogChanged(project.state, {
      kind: "workspace_upserted",
      workspace: makeWorkspace("w", "p"),
    });
    expect(workspace.removed).toBe(project.removed);
    expect(workspace.removed).toEqual({
      projectIds: new Set(),
      workspaceIds: new Set(),
      threadIds: new Set(),
      providerInstanceIds: new Set(),
      preferredProjectId: null,
    });
  });

  it("handles catalog.changed variants deterministically", () => {
    const p1 = makeProject("prj_1", "Alpha");
    const p2 = makeProject("prj_2", "Beta");
    const w1 = makeWorkspace("ws_1", "prj_1");
    const w2 = makeWorkspace("ws_2", "prj_1", "ws_1");
    const w3 = makeWorkspace("ws_3", "prj_2");
    const t1 = makeThread("thr_1", "ws_1");
    const t2 = makeThread("thr_2", "ws_2");
    const t3 = makeThread("thr_3", "ws_3");
    const prov1 = makeProvider("prv_1");

    let state = applyCatalogSnapshot(createInitialCatalogState(), {
      projects: [p1],
      workspaces: [w1, w2],
      threads: [t1, t2],
      provider_instances: [prov1],
    }).state;

    const model: ModelInfo = { id: "neon", display_name: "Neon", is_default: true, reasoning_efforts: { state: "unsupported" } };
    state = applyThreadModelChanged(state, {
      thread_id: "thr_1",
      workspace_id: "ws_1",
      model,
    });
    state = applyThreadQueueChanged(state, {
      thread_id: "thr_1",
      queue: { revision: 1, paused: false, items: [] },
    });

    // 1. project_upserted (insert + update in place)
    state = applyCatalogChanged(state, { kind: "project_upserted", project: p2 }).state;
    expect(state.projects.map((p) => p.id)).toEqual(["prj_1", "prj_2"]);
    state = applyCatalogChanged(state, {
      kind: "project_upserted",
      project: { ...p2, name: "Beta Renamed" },
    }).state;
    expect(state.projects.find((p) => p.id === "prj_2")?.name).toBe("Beta Renamed");

    // 2. workspace_upserted (insert + update in place)
    state = applyCatalogChanged(state, { kind: "workspace_upserted", workspace: w3 }).state;
    expect(state.workspaces.map((w) => w.id)).toEqual(["ws_1", "ws_2", "ws_3"]);
    state = applyCatalogChanged(state, {
      kind: "workspace_upserted",
      workspace: { ...w3, memory_limit_mb: 8192 },
    }).state;
    expect(state.workspaces.find((w) => w.id === "ws_3")?.memory_limit_mb).toBe(8192);

    // 3. thread_upserted (insert + update in place)
    state = applyCatalogChanged(state, { kind: "thread_upserted", thread: t3 }).state;
    state = applyThreadModelChanged(state, {
      thread_id: "thr_3",
      workspace_id: "ws_3",
      model,
    });
    expect(state.sessionModels.thr_3).toBe(model);
    expect(state.threads.map((t) => t.id)).toEqual(["thr_1", "thr_2", "thr_3"]);
    state = applyCatalogChanged(state, {
      kind: "thread_upserted",
      thread: { ...t3, title: "Updated Title" },
    }).state;
    expect(state.threads.find((t) => t.id === "thr_3")?.title).toBe("Updated Title");

    // 4. provider_instance_upserted (insert + update in place)
    const prov2 = makeProvider("prv_2", { label: "Codex" });
    state = applyCatalogChanged(state, { kind: "provider_instance_upserted", instance: prov2 }).state;
    expect(state.providerInstances.map((i) => i.id)).toEqual(["prv_1", "prv_2"]);
    state = applyCatalogChanged(state, {
      kind: "provider_instance_upserted",
      instance: { ...prov2, label: "Codex Renamed" },
    }).state;
    expect(state.providerInstances.find((i) => i.id === "prv_2")?.label).toBe("Codex Renamed");

    const providerRemoval = applyCatalogChanged(state, {
      kind: "provider_instance_removed",
      instance_id: "prv_2",
    });
    state = providerRemoval.state;
    expect(providerRemoval.removed.providerInstanceIds).toEqual(new Set(["prv_2"]));
    expect(state.providerInstances.map((i) => i.id)).toEqual(["prv_1"]);

    // 5. provider_system_prompt_updated
    state = applyCatalogChanged(state, {
      kind: "provider_system_prompt_updated",
      instance_id: "prv_1",
      system_prompt_append: "Be concise.",
      updated_at_ms: NOW + 100,
    }).state;
    expect(state.providerInstances.find((i) => i.id === "prv_1")).toMatchObject({
      system_prompt_append: "Be concise.",
      updated_at_ms: NOW + 100,
    });

    state = applyCatalogChanged(state, {
      kind: "provider_worker_access_updated", instance_id: "prv_1", allow_as_worker: false,
      updated_at_ms: NOW + 101,
    }).state;
    expect(state.providerInstances[0]).toMatchObject({
      allow_as_worker: false, updated_at_ms: NOW + 101, system_prompt_append: "Be concise.",
    });
    state = applyCatalogChanged(state, {
      kind: "thread_hold_auto_wake_updated", workspace_id: "ws_1", thread_id: "thr_1",
      hold_auto_wake: true, updated_at_ms: NOW + 102,
    }).state;
    expect(state.threads[0]).toMatchObject({ hold_auto_wake: true, updated_at_ms: NOW + 102 });
    state = mergeWorkerBatch(state, workerBatch("thr_1"));
    state = mergeWorkerBatch(state, { ...workerBatch("thr_3"), workspace_id: "ws_3" });

    // 6. workspaces_removed (removes ws_1, detaches child ws_2, removes thr_1 + its model/queue)
    const workspaceRemoval = applyCatalogChanged(state, {
      kind: "workspaces_removed",
      removed_workspace_ids: ["ws_1"],
      detached_child_ids: ["ws_2"],
    });
    state = workspaceRemoval.state;
    expect(workspaceRemoval.removed).toEqual({
      projectIds: new Set(),
      workspaceIds: new Set(["ws_1"]),
      threadIds: new Set(["thr_1"]),
      providerInstanceIds: new Set(),
      preferredProjectId: "prj_1",
    });
    expect(state.workspaces.map((w) => w.id)).toEqual(["ws_2", "ws_3"]);
    expect(state.workspaces.find((w) => w.id === "ws_2")?.parent_workspace_id).toBeNull();
    expect(state.threads.map((t) => t.id)).toEqual(["thr_2", "thr_3"]);
    expect(state.sessionModels["thr_1"]).toBeUndefined();
    expect(state.queues["thr_1"]).toBeUndefined();
    expect(Object.keys(state.workerBatches)).toEqual(["thr_3"]);

    // 7. project_removed (removes prj_2, ws_3, thr_3 + its sessionModel)
    const projectRemoval = applyCatalogChanged(state, {
      kind: "project_removed",
      project_id: "prj_2",
      removed_workspace_ids: ["ws_missing"],
    });
    state = projectRemoval.state;
    expect(projectRemoval.removed).toEqual({
      projectIds: new Set(["prj_2"]),
      workspaceIds: new Set(["ws_3", "ws_missing"]),
      threadIds: new Set(["thr_3"]),
      providerInstanceIds: new Set(),
      preferredProjectId: null,
    });
    expect(state.projects.map((p) => p.id)).toEqual(["prj_1"]);
    expect(state.workspaces.map((w) => w.id)).toEqual(["ws_2"]);
    expect(state.threads.map((t) => t.id)).toEqual(["thr_2"]);
    expect(state.sessionModels["thr_3"]).toBeUndefined();
    expect(state.workerBatches).toEqual({});

    const threadRemoval = applyCatalogChanged(state, {
      kind: "thread_removed", thread_id: "thr_2", workspace_id: "ws_2", detached_child_ids: [],
    });
    expect(threadRemoval.state.threads).toEqual([]);
    expect(threadRemoval.state.workspaces).toBe(state.workspaces);
    expect(threadRemoval.removed.threadIds).toEqual(new Set(["thr_2"]));
  });

  it("keeps provider_system_prompt_updated and quota.updated strictly disjoint in both orders", () => {
    const prov = makeProvider("prv_agy");
    let state = applyCatalogSnapshot(createInitialCatalogState(), {
      projects: [],
      workspaces: [],
      threads: [],
      provider_instances: [prov],
    }).state;

    // Order A: prompt update -> quota update -> prompt clear
    state = applyCatalogChanged(state, {
      kind: "provider_system_prompt_updated",
      instance_id: prov.id,
      system_prompt_append: "Always cite files.",
      updated_at_ms: NOW + 10,
    }).state;
    state = applyQuotaUpdated(state, {
      provider_instance_id: prov.id,
      quota_availability: { state: "available" },
      quota_snapshot: makeQuota(40),
      updated_at_ms: NOW + 20,
    });
    expect(state.providerInstances[0]).toMatchObject({
      system_prompt_append: "Always cite files.",
      quota_updated_at_ms: NOW + 20,
    });
    expect(state.providerInstances[0]?.quota_snapshot?.buckets[0]?.primary?.used_percent).toBe(40);

    // Order B: equal-ms quota update followed by prompt update keeps both fields intact
    state = applyQuotaUpdated(state, {
      provider_instance_id: prov.id,
      quota_availability: { state: "available" },
      quota_snapshot: makeQuota(95),
      updated_at_ms: NOW + 20,
    });
    state = applyCatalogChanged(state, {
      kind: "provider_system_prompt_updated",
      instance_id: prov.id,
      system_prompt_append: null,
      updated_at_ms: NOW + 30,
    }).state;
    expect(state.providerInstances[0]).toMatchObject({
      system_prompt_append: null,
      updated_at_ms: NOW + 30,
      quota_updated_at_ms: NOW + 20,
    });
    expect(state.providerInstances[0]?.quota_snapshot?.buckets[0]?.primary?.used_percent).toBe(95);
  });

  it("applies status, focus counts, model, queue revision guards, and local thread config", () => {
    const t1 = makeThread("thr_1", "ws_1");
    let state = applyCatalogSnapshot(createInitialCatalogState(), {
      projects: [makeProject("prj_1")],
      workspaces: [makeWorkspace("ws_1", "prj_1")],
      threads: [t1],
      provider_instances: [],
    }).state;

    state = applyThreadStatusChanged(state, {
      thread_id: "thr_1",
      workspace_id: "ws_1",
      status: { state: "ready" },
    });
    expect(state.threads[0]?.status).toEqual({ state: "ready" });

    // Unknown thread returns identical reference
    expect(
      applyThreadStatusChanged(state, {
        thread_id: "thr_missing",
        workspace_id: "ws_1",
        status: { state: "idle" },
      }),
    ).toBe(state);

    state = applyFocusCountsChanged(state, { needs_decision: 2, ready: 3, error: 1 });
    expect(state.focusCounts).toEqual({ needs_decision: 2, ready: 3, error: 1 });

    const model: ModelInfo = { id: "carbon", display_name: "Carbon", is_default: false, reasoning_efforts: { state: "unsupported" } };
    state = applyThreadModelChanged(state, {
      thread_id: "thr_1",
      workspace_id: "ws_1",
      model,
    });
    expect(state.sessionModels["thr_1"]).toEqual(model);

    const q2: ThreadQueue = { revision: 2, paused: false, items: [] };
    state = applyThreadQueueChanged(state, { thread_id: "thr_1", queue: q2 });
    expect(state.queues["thr_1"]).toEqual(q2);

    // Stale or equal revision is ignored
    const q1: ThreadQueue = { revision: 1, paused: true, items: [] };
    expect(applyThreadQueueChanged(state, { thread_id: "thr_1", queue: q1 })).toBe(state);
    expect(applyThreadQueueChanged(state, { thread_id: "thr_1", queue: q2 })).toBe(state);

    state = applyLocalThreadConfig(state, "thr_1", {
      model_id: "o3",
      permission_mode: "auto",
    });
    expect(state.threads[0]).toMatchObject({ model_id: "o3", permission_mode: "auto" });
  });
});

it("detaches children and worker links without mutating the prior catalog or accepting stale projections", () => {
  const parent = makeThread("parent", "ws_1");
  const child = makeThread("child", "ws_1");
  const orphan: Thread = {
    ...makeThread("worker", "ws_1"), role: { kind: "worker", dispatch_depth: 1 }, parent_thread_id: child.id,
  };
  const batch = workerBatch(parent.id);
  const sibling = { ...batch.runs[0]!, worker_thread_id: "other" };
  batch.runs.push(sibling);
  const untouched = { ...batch, batch_id: "other", runs: [sibling] };
  const queue = { revision: 2, paused: false, items: [] };
  const state = {
    ...createInitialCatalogState(), threads: [parent, child, orphan],
    sessionModels: { child: null }, queues: { child: queue },
    workerBatches: { parent: [batch, untouched], child: [workerBatch(child.id)], worker: [untouched] },
  };
  const change = {
    kind: "thread_removed" as const, thread_id: child.id, workspace_id: "ws_1", detached_child_ids: [orphan.id],
  };
  const { state: next, removed } = applyCatalogChanged(state, change);
  expect(removed.threadIds).toEqual(new Set([child.id]));
  expect(next.threads).toEqual([parent, { ...orphan, parent_thread_id: null }]);
  expect(next.sessionModels).toEqual({});
  expect(next.queues).toEqual({});
  expect(next.workerBatches.child).toBeUndefined();
  expect(next.workerBatches.worker).toBe(state.workerBatches.worker);
  expect(next.workerBatches.parent?.[1]).toBe(untouched);
  expect(next.workerBatches.parent?.[0]?.runs[1]).toBe(sibling);
  expect(next.workerBatches.parent?.[0]?.runs[0]?.worker_thread_id).toBeNull();
  expect(batch.runs[0]?.worker_thread_id).toBe(child.id);
  expect(applyCatalogChanged(next, change)).toEqual({ state: next, removed });
  const route = { thread_id: child.id, workspace_id: "ws_1" };
  const model: ModelInfo = { id: "late", display_name: "Late", is_default: true, reasoning_efforts: { state: "unsupported" } };
  expect(applyThreadModelChanged(next, { ...route, model })).toBe(next);
  expect(applyThreadModelChanged(next, { ...route, model: null })).toBe(next);
  expect(applyThreadQueueChanged(next, { ...route, queue })).toBe(next);
  expect(mergeWorkerBatch(next, workerBatch(child.id))).toBe(next);
});

it.each(["workspaces_removed", "project_removed"] as const)("clears both workspace and thread links on %s", (kind) => {
  const batch = workerBatch("parent");
  const workspace = { mode: "isolated", workspace_id: "removed", branch_or_change: "topic", base_ref: "abc" } as const;
  batch.runs[0]!.workspace = workspace;
  const state = {
    ...createInitialCatalogState(),
    threads: [makeThread("parent", "ws_1"), makeThread("child", "removed"),
      { ...makeThread("orphan", "ws_1"), parent_thread_id: "child" }],
    workerBatches: { parent: [batch], child: [workerBatch("child")] },
  };
  const next = applyCatalogChanged(state, {
    kind, removed_workspace_ids: ["removed"], detached_child_ids: [], project_id: "gone",
  }).state;
  expect(next.threads[1]?.parent_thread_id).toBeNull();
  expect(next.workerBatches.child).toBeUndefined();
  expect(next.workerBatches.parent?.[0]?.runs[0]).toMatchObject({
    worker_thread_id: null, workspace: { ...workspace, workspace_id: null },
  });
  expect(batch.runs[0]?.workspace).toBe(workspace);
});
