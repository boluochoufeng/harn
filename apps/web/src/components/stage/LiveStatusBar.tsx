import { memo, useEffect, useState, useTransition } from "react";
import {
  ArrowDown,
  Brain,
  Loader2,
  PenLine,
  ShieldAlert,
  Terminal,
  WifiOff,
} from "lucide-react";
import type { Thread } from "@/generated/protocol";
import { summarizeAutoWorkers } from "@/lib/workerThreads";
import { useWorkbench } from "@/state/workbenchStore";
import { workerActionClass } from "./WorkerBatchCard";
import type { ActiveTurnLiveState } from "@/state/timelineProjection";

/** Silence duration before surfacing honest quiet-output / last-update notice (spec §4.2). */
const QUIET_NOTICE_THRESHOLD_SEC = 10;

function formatElapsed(sec: number): string {
  if (sec < 60) return `${sec}s`;
  const mins = Math.floor(sec / 60);
  const rem = sec % 60;
  return `${mins}m ${rem}s`;
}

export interface LiveStatusBarProps {
  liveState: ActiveTurnLiveState;
  /** True when the user has scrolled upward away from the live bottom edge. */
  isDetached: boolean;
  onJumpToLatest: () => void;
}

/**
 * Single-slot 26px inline-to-sticky live activity row (spec §4.2).
 * Isolates its 1Hz elapsed timer so ticking seconds never re-render parent turn trees.
 */
export const LiveStatusBar = memo(function LiveStatusBar({
  liveState,
  isDetached,
  onJumpToLatest,
}: LiveStatusBarProps) {
  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    setNowMs(Date.now());
    const id = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(id);
  }, [liveState.startedAtMs, liveState.turnId]);

  const elapsedSec = Math.max(0, Math.floor((nowMs - liveState.startedAtMs) / 1000));
  const quietSec = Math.max(0, Math.floor((nowMs - liveState.lastActivityAtMs) / 1000));

  const isDecision = liveState.kind === "needs_decision";
  const isReconnecting = liveState.kind === "reconnecting";
  const isLocalAck = liveState.kind === "creating_thread" || liveState.kind === "sending";

  let quietNote: string | null = null;
  if (isReconnecting && quietSec >= 1) {
    quietNote = `last update ${formatElapsed(quietSec)} ago`;
  } else if (!isDecision && !isLocalAck && quietSec >= QUIET_NOTICE_THRESHOLD_SEC) {
    quietNote = liveState.isToolOutputQuietCandidate
      ? `No output for ${formatElapsed(quietSec)}`
      : `Last update ${formatElapsed(quietSec)} ago`;
  }

  const quiet = quietSec >= QUIET_NOTICE_THRESHOLD_SEC &&
    (liveState.kind === "writing" || liveState.kind === "updating" || liveState.kind === "thinking");
  const kind = quiet ? "waiting" : liveState.kind;
  const label = quiet ? "Waiting for agent" : liveState.label;
  const showElapsed = !isDecision && !isReconnecting && (!isLocalAck || elapsedSec >= 2);

  return (
    <div
      role="status"
      aria-live="polite"
      className="sticky bottom-0 z-10 mt-2 flex h-[26px] w-full items-center justify-between gap-3 rounded-[6px] px-1 text-[12px] transition-[background-color,border-color] duration-150"
      style={{
        background: "var(--harn-canvas)",
        borderTop: isDetached ? "1px solid var(--harn-border)" : "1px solid transparent",
        color: isDecision || isReconnecting ? "var(--harn-decision-fg)" : "var(--harn-fg-muted)",
      }}
    >
      <div className="flex min-w-0 items-center gap-2">
        {isDecision ? (
          <ShieldAlert
            size={13}
            className="shrink-0"
            style={{ color: "var(--harn-decision-fg)" }}
            aria-hidden="true"
          />
        ) : isReconnecting ? (
          <WifiOff
            size={13}
            className="shrink-0"
            style={{ color: "var(--harn-decision-fg)" }}
            aria-hidden="true"
          />
        ) : liveState.kind === "running_tool" ? (
          <Terminal
            size={13}
            className="shrink-0"
            style={{ color: "var(--harn-running)" }}
            aria-hidden="true"
          />
        ) : kind === "thinking" ? (
          <Brain
            size={13}
            className="shrink-0"
            style={{ color: "var(--harn-running)" }}
            aria-hidden="true"
          />
        ) : kind === "writing" || kind === "updating" ? (
          <PenLine
            size={12.5}
            className="shrink-0"
            style={{ color: "var(--harn-running)" }}
            aria-hidden="true"
          />
        ) : (
          <Loader2
            size={12.5}
            className="shrink-0 animate-spin"
            style={{ color: "var(--harn-running)" }}
            aria-hidden="true"
          />
        )}

        <span
          key={`${kind}:${label}`}
          className="harn-status-swap truncate font-medium"
          style={{
            color: isDecision || isReconnecting ? "var(--harn-decision-fg)" : "var(--harn-fg-2)",
          }}
        >
          {label}
        </span>

        {liveState.detail && (
          <span className="harn-mono hidden truncate text-[11.5px] sm:inline" style={{ color: "var(--harn-fg-muted)" }}>
            · {liveState.detail}
          </span>
        )}

        {quietNote && (
          <span
            className="harn-mono shrink-0 text-[11.5px]"
            style={{ color: isReconnecting ? "var(--harn-decision-fg)" : "var(--harn-fg-muted)" }}
          >
            · {quietNote}
          </span>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-2.5">
        {isDetached && liveState.plan && liveState.plan.steps.length > 0 && (
          <span className="hidden tabular-nums sm:inline">
            Plan {liveState.plan.completed}/{liveState.plan.steps.length}
          </span>
        )}
        {showElapsed && (
          <span className="harn-mono text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
            {formatElapsed(elapsedSec)}
          </span>
        )}

        {isDetached && (
          <button
            type="button"
            onClick={onJumpToLatest}
            className="inline-flex h-[22px] cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
            style={{
              color: isDecision ? "var(--harn-decision-fg)" : "var(--harn-fg)",
            }}
          >
            <span>{isDecision && liveState.decisionKind === "approval" ? "Review approval" : "Jump to latest"}</span>
            <ArrowDown size={11} />
          </button>
        )}
      </div>
    </div>
  );
});

export function WorkerStatusBar({ thread, readOnly }: { thread: Thread; readOnly: boolean }) {
  const wb = useWorkbench();
  const [busy, start] = useTransition();
  const summary = summarizeAutoWorkers(wb.workerBatches[thread.id]);
  if (!summary.hasWaitingAutoWorkers) return null;

  const { runningCount, settledInActiveCount, totalInActiveCount, pendingCount, uncertainTurnIds } = summary;
  const retryParentTurnId = uncertainTurnIds[0];
  const label = runningCount
    ? `Waiting for workers (${settledInActiveCount}/${totalInActiveCount})${thread.hold_auto_wake ? " · auto-wake held" : ""}`
    : retryParentTurnId
      ? "Worker wake needs retry"
      : `Workers ready (${pendingCount}${thread.hold_auto_wake ? " · held" : ""})`;

  return (
    <div role="status" className="sticky bottom-0 z-10 flex flex-wrap items-center gap-1 bg-[var(--harn-canvas)] px-1 text-[12px] text-[var(--harn-fg-2)]">
      {runningCount > 0 && <Loader2 size={13} className="animate-spin text-[var(--harn-running)]" />}
      <span className="mr-auto font-medium tabular-nums">{label}</span>
      {retryParentTurnId && (
        <span className="text-[var(--harn-decision-fg)]">Delivery unconfirmed. Retrying may resend results.</span>
      )}
      {(retryParentTurnId || pendingCount > 0) && (
        <button type="button" className={workerActionClass} disabled={readOnly || busy}
          onClick={() => start(async () => {
            await wb.wakeWorkers(thread.id, retryParentTurnId ? { retryParentTurnId } : undefined);
          })}>
          {retryParentTurnId ? "Retry wake" : "Wake now"}
        </button>
      )}
      {runningCount > 0 && (
        <button type="button" className={workerActionClass} disabled={readOnly || busy}
          onClick={() => start(async () => { await wb.stopAllWorkers(thread.id); })}>
          Stop all
        </button>
      )}
    </div>
  );
}
