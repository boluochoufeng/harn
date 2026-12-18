//! Shared wire examples for the parent and worker timelines.

import type { ThreadEvent, WorkerBatchSummary, WorkerRunStatus } from "@/generated/protocol";

const provider = { label: "Reviewer", driver_kind: "codex", instance_id: "prov_codex" } as const;
const run = {
  run_id: "run",
  worker_thread_id: "child",
  child_turn_id: "child-turn",
  provider,
  workspace: { mode: "inherit" } as const,
  write_access: "read_only" as const,
};

export function workerBatch(parent: string, status: WorkerRunStatus = { state: "running" }): WorkerBatchSummary {
  return {
    parent_thread_id: parent, batch_id: "batch", workspace_id: "ws_1", created_at_ms: 5,
    wake_mode: "auto", origin: { kind: "agent_turn", source_turn_id: "parent-turn" },
    runs: [{ ...run, created_at_ms: 5, brief: "Check the diff", status }],
  };
}

export const dispatched: Extract<ThreadEvent, { kind: "worker_dispatched" }> = {
  thread_id: "trace", turn_id: "parent-turn", seq: 3, created_at_ms: 5, kind: "worker_dispatched",
  payload: {
    batch_id: "batch", wake_mode: "auto",
    runs: [{ ...run, brief_preview: "Check the diff" }],
  },
};

export const brief: ThreadEvent = {
  thread_id: "child", turn_id: "child-turn", seq: 5, created_at_ms: 7, kind: "worker_brief",
  payload: {
    batch_id: "batch", run_id: "run", parent_thread_id: "trace", brief: "Review the diff carefully",
    paths: ["src/lib.rs"], workspace: run.workspace, write_access: run.write_access,
  },
};

export const wake: ThreadEvent = {
  thread_id: "trace", turn_id: "wake", seq: 7, created_at_ms: 10, kind: "worker_wake",
  payload: { runs: [{
    run_id: "run", worker_thread_id: "child", child_turn_id: "child-turn",
    batch_id: "batch", outcome_kind: "completed", workspace: run.workspace, changes: { kind: "not_tracked" }, summary: "Verified the patch",
  }] },
};
