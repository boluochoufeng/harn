//! Dispatch progress, worker assignments and delivered results in the conversation.

import { useEffect, useState, useTransition } from "react";
import { ArrowLeft, ArrowUpRight, ChevronRight, Loader2, Users } from "lucide-react";
import type { ThreadId, WorkerRunOutcome, WorkerChangeReport, WorkerResultSummary } from "@/generated/protocol";
import { driverDisplayName } from "@/lib/driver";
import { summarizeWorkers } from "@/lib/workerThreads";
import type { TimelineItem } from "@/state/timelineProjection";
import { useWorkbench } from "@/state/workbenchStore";

const card = "rounded-xl border border-[var(--harn-border)] text-[13px] text-[var(--harn-fg-2)]";
const badge = "rounded-md bg-[var(--harn-elevated)] px-1.5 py-0.5 text-[11px]";
export const workerActionClass = "inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md px-2 py-1 text-[12px] font-medium text-[var(--harn-fg)] hover:bg-[var(--harn-hover)] disabled:pointer-events-none disabled:opacity-50";

function WorkerResult({ outcome }: { outcome: WorkerRunOutcome }) {
  if (outcome.kind === "failed") {
    return <span className="text-[var(--harn-error)]">Failed · {outcome.message} ({outcome.code})</span>;
  }
  if (outcome.kind === "cancelled") {
    return <span>Cancelled · {outcome.reason.replaceAll("_", " ")}</span>;
  }
  return <>
    <WorkerAnswer summary={outcome.summary} />
    <WorkerChanges changes={outcome.changes} />
  </>;
}

function WorkerChanges({ changes }: { changes: WorkerChangeReport }) {
  if (changes.kind === "not_tracked") return null;
  if (changes.kind === "unavailable") return <p title={changes.reason}>Changes unavailable</p>;
  return (
    <p className="tabular-nums">
      {changes.total_files} files (+{changes.total_additions} / -{changes.total_deletions})
      {changes.is_truncated && " · Truncated"}
    </p>
  );
}

function WorkerAnswer({ summary }: { summary: WorkerResultSummary }) {
  if (summary.kind === "empty_after_denial") {
    return <span className="text-[var(--harn-decision-fg)]">No output · approval denied</span>;
  }
  if (summary.kind === "empty") return <span>Completed (no output)</span>;
  return (
    <details className="group/result">
      <summary className="flex cursor-pointer items-center gap-1.5">
        <ChevronRight size={12} className="shrink-0 group-open/result:rotate-90" />
        <span className="text-[var(--harn-ready)]">Completed</span>
        <span className="truncate group-open/result:hidden">{summary.text}</span>
      </summary>
      <p className="mt-1 whitespace-pre-wrap">{summary.text}{summary.truncated && "…"}</p>
    </details>
  );
}

export function WorkerBatchCard({ item, parentThreadId, readOnly }: {
  item: Extract<TimelineItem, { kind: "worker_dispatched" }>;
  parentThreadId: ThreadId;
  readOnly: boolean;
}) {
  const wb = useWorkbench();
  const [busy, start] = useTransition();
  const [loadFailed, setLoadFailed] = useState(false);
  const batch = wb.workerBatches[parentThreadId]?.find((b) => b.batch_id === item.batchId);
  const { loadWorkerBatch } = wb;
  const connected = wb.connectionState === "connected";
  useEffect(() => {
    if (batch || !connected) return;
    let cancelled = false;
    setLoadFailed(false);
    void loadWorkerBatch(parentThreadId, item.batchId).then((result) => {
      if (!cancelled) setLoadFailed(!result);
    });
    return () => { cancelled = true; };
  }, [batch, connected, loadWorkerBatch, parentThreadId, item.batchId]);

  const { runningCount, pendingCount, uncertainTurnIds } = summarizeWorkers(batch ? [batch] : []);
  const retryParentTurnId = uncertainTurnIds[0];
  const manual = item.wakeMode === "manual";
  const parent = wb.threads.find((t) => t.id === parentThreadId);
  const canWake = parent !== undefined && parent.status.state !== "running" && parent.status.state !== "needs_decision";
  const wakeBatch = pendingCount > 0 &&
    (manual || parent?.hold_auto_wake || runningCount > 0 || parent?.status.state === "error");
  const total = item.runs.length;
  const progress = runningCount ? `${total - runningCount}/${total} settled` : "Done";

  return (
    <section data-trace-seq={item.seq} aria-label="Worker batch" className={card}>
      <header className="flex flex-wrap items-center gap-2 px-3 py-2">
        <Users size={14} />
        <strong className="font-medium text-[var(--harn-fg)]">{manual ? "Manual workers" : "Workers"}</strong>
        <span className="mr-auto text-[12px] text-[var(--harn-fg-muted)] tabular-nums">
          {batch ? progress : loadFailed ? "Status unavailable" : "Loading…"}
        </span>
        {(retryParentTurnId || wakeBatch) && (
          <button type="button" className={workerActionClass} disabled={readOnly || busy || !canWake}
            onClick={() => start(async () => {
              await wb.wakeWorkers(parentThreadId, { batchId: item.batchId, retryParentTurnId });
            })}>
            {retryParentTurnId ? "Retry wake" : "Wake batch"}
          </button>
        )}
        {runningCount > 0 && (
          <button type="button" className={workerActionClass} disabled={readOnly || busy}
            onClick={() => start(async () => { await wb.stopAllWorkers(parentThreadId); })}>
            Stop all
          </button>
        )}
      </header>
      {retryParentTurnId && (
        <p className="px-3 pb-2 text-[12px] text-[var(--harn-decision-fg)]">
          Delivery unconfirmed. Retrying may send these results again.
        </p>
      )}
      {item.runs.map((run) => {
        const live = batch?.runs.find((r) => r.run_id === run.run_id);
        const childId = live ? live.worker_thread_id : run.worker_thread_id;
        const workspace = live?.workspace ?? run.workspace;
        const child = childId == null ? undefined : wb.threads.find((t) => t.id === childId);
        const running = live?.status.state === "running";
        const approval = running && child?.status.state === "needs_decision";
        return (
          <div key={run.run_id} className="space-y-1 border-t border-[var(--harn-border)] px-3 py-2 wrap-anywhere">
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="font-medium text-[var(--harn-fg)]">{run.provider.label}</span>
              <span className={badge}>{driverDisplayName(run.provider.driver_kind)}</span>
              {workspace.mode === "isolated" && <span className={badge}>{workspace.branch_or_change}</span>}
              <div className="mr-auto" />
              {running && !approval && (
                <span className="inline-flex items-center gap-1 text-[12px] text-[var(--harn-running)]">
                  <Loader2 size={12} className="animate-spin" /> Running
                </span>
              )}
              {child && (
                <button type="button" className={workerActionClass}
                  style={approval ? { color: "var(--harn-decision-fg)", background: "var(--harn-elevated)" } : undefined}
                  onClick={() => wb.jumpToThreadTurn({
                    workspaceId: child.workspace_id, threadId: child.id, turnId: run.child_turn_id,
                  })}>
                  {approval ? "Needs approval → Open worker" : "Open worker"}
                  <ArrowUpRight size={12} />
                </button>
              )}
              {running && !readOnly && (
                <button type="button" className={workerActionClass} disabled={busy}
                  onClick={() => start(async () => { await wb.cancelWorkerRun(parentThreadId, run.run_id); })}>
                  Cancel
                </button>
              )}
            </div>
            <p className="text-[var(--harn-fg-muted)]">{run.brief_preview}</p>
            {live?.status.state === "settled" && <WorkerResult outcome={live.status.outcome} />}
          </div>
        );
      })}
    </section>
  );
}

export function WorkerBrief({ item }: { item: Extract<TimelineItem, { kind: "worker_brief" }> }) {
  const wb = useWorkbench();
  const parent = wb.threads.find((t) => t.id === item.parentThreadId);
  return (
    <section data-trace-seq={item.seq} className={`${card} space-y-2 p-3 wrap-anywhere`}>
      <header className="flex items-center gap-2">
        <strong className="font-medium">Worker task</strong>
        <span className={badge}>{item.writeAccess === "read_only" ? "Read-only" : "Isolated write"}</span>
        {item.workspace.mode === "isolated" && <span className={badge}>{item.workspace.branch_or_change}</span>}
        {parent && (
          <button type="button" className={`${workerActionClass} ml-auto`}
            onClick={() => wb.selectThread(parent.workspace_id, parent.id)}>
            <ArrowLeft size={12} /> Back to parent
          </button>
        )}
      </header>
      <p className="whitespace-pre-wrap text-[var(--harn-fg)]">{item.brief}</p>
      {item.paths.length > 0 && (
        <div className="flex flex-wrap gap-1">
          {item.paths.map((path) => <code key={path} className={badge}>{path}</code>)}
        </div>
      )}
    </section>
  );
}

export function WorkerWake({ item, matched }: {
  item: Extract<TimelineItem, { kind: "worker_wake" }>;
  matched: boolean;
}) {
  const wb = useWorkbench();
  const [open, setOpen] = useState(false);
  const expanded = open || matched;
  return (
    <section data-trace-seq={item.seq} className="border-y border-[var(--harn-border)] py-1 text-[12px]">
      <button type="button" className={workerActionClass} aria-expanded={expanded} onClick={() => setOpen(!open)}>
        <ChevronRight size={13} className={expanded ? "rotate-90" : ""} />
        {item.runs.length} worker {item.runs.length === 1 ? "result" : "results"} delivered
      </button>
      {expanded && item.runs.map((run) => {
        const child = wb.threads.find((t) => t.id === run.worker_thread_id);
        return (
          <div key={run.run_id} className="space-y-1 px-2 py-2">
            <button type="button" className={workerActionClass} disabled={!child}
              onClick={() => child && wb.jumpToThreadTurn({
                workspaceId: child.workspace_id, threadId: child.id, turnId: run.child_turn_id,
              })}>
              {child?.title ?? "Worker"} <span className={badge}>{run.outcome_kind}</span>
              {child && <ArrowUpRight size={12} />}
            </button>
            {run.workspace.mode === "isolated" && <span className={badge}>{run.workspace.branch_or_change}</span>}
            <p className="whitespace-pre-wrap wrap-anywhere text-[var(--harn-fg-2)]">{run.summary}</p>
            <WorkerChanges changes={run.changes} />
          </div>
        );
      })}
    </section>
  );
}
