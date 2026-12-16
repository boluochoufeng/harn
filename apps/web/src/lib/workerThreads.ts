//! Workspace tab order and delivery progress derived from worker projections.

import type { Thread, ThreadId, TurnId, WorkerBatchSummary } from "@/generated/protocol";

export function orderWorkspaceThreads(threads: readonly Thread[]): Thread[] {
  const roots = new Set(threads.filter((t) => t.role.kind === "user").map((t) => t.id));
  const children = new Map<ThreadId, Thread[]>();
  const topLevel: Thread[] = [];
  for (const thread of threads) {
    const parent = thread.parent_thread_id;
    if (thread.role.kind === "worker" && parent && roots.has(parent)) {
      const siblings = children.get(parent) ?? [];
      siblings.push(thread);
      children.set(parent, siblings);
    } else {
      topLevel.push(thread);
    }
  }
  return topLevel.flatMap((t) => [t, ...(children.get(t.id) ?? [])]);
}

export function summarizeWorkers(batches: readonly WorkerBatchSummary[]) {
  const activeBatches: WorkerBatchSummary[] = [];
  const uncertain = new Set<TurnId>();
  let runningCount = 0;
  let pendingCount = 0;
  let totalInActiveCount = 0;
  for (const batch of batches) {
    let active = false;
    for (const { status } of batch.runs) {
      if (status.state === "running") runningCount++;
      else if (status.delivery.state === "pending") pendingCount++;
      else if (status.delivery.state === "uncertain_delivery") uncertain.add(status.delivery.parent_turn_id);
      else continue;
      active = true;
    }
    if (active) {
      activeBatches.push(batch);
      totalInActiveCount += batch.runs.length;
    }
  }
  return {
    activeBatches,
    runningCount,
    settledInActiveCount: totalInActiveCount - runningCount,
    totalInActiveCount,
    pendingCount,
    uncertainTurnIds: [...uncertain],
  };
}

export function summarizeAutoWorkers(batches: readonly WorkerBatchSummary[] | undefined) {
  const summary = summarizeWorkers(batches?.filter((batch) => batch.wake_mode === "auto") ?? []);
  return { ...summary, hasWaitingAutoWorkers: summary.activeBatches.length > 0 };
}
