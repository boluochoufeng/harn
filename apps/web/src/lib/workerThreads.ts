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

export function detachWorker(batch: WorkerBatchSummary, threadId: ThreadId): WorkerBatchSummary {
  if (!batch.runs.some((run) => run.worker_thread_id === threadId)) return batch;
  return {
    ...batch,
    runs: batch.runs.map((run) =>
      run.worker_thread_id === threadId ? { ...run, worker_thread_id: null } : run,
    ),
  };
}

export function threadDeletionRules(thread: Thread, queued: number, batches: WorkerBatchSummary[]) {
  let running = 0;
  let claimed = false;
  let pending = 0;
  let uncertain = 0;
  let assigned = false;
  let undeliveredWorkerCount = 0;
  for (const batch of batches) {
    for (const run of batch.runs) {
      if (run.worker_thread_id === thread.id && run.status.state === "running") assigned = true;
      if (batch.parent_thread_id !== thread.id) continue;
      if (run.status.state === "running") running++;
      if (run.status.state === "settled") {
        const delivery = run.status.delivery.state;
        if (delivery === "claimed") claimed = true;
        if (delivery === "pending" || delivery === "uncertain_delivery") {
          undeliveredWorkerCount++;
          if (batch.wake_mode !== "auto" || thread.hold_auto_wake) continue;
          if (delivery === "pending") pending++;
          else uncertain++;
        }
      }
    }
  }
  let blocker = null;
  if (thread.status.state === "running" || thread.status.state === "needs_decision") {
    blocker = "Cancel the active turn or resolve the pending approval first.";
  } else if (queued) blocker = "Remove queued messages first.";
  else if (running) blocker = "Cancel running workers or choose Stop all first.";
  else if (claimed) blocker = "Worker wake delivery is in flight.";
  else if (pending) blocker = "Wait for automatic delivery or choose Wake now.";
  else if (uncertain) blocker = "Choose Retry wake to confirm delivery. This may resend results.";
  else if (assigned) blocker = "Cancel the running worker assignment first.";
  return { blocker, undeliveredWorkerCount };
}
