import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import type { Thread } from "@/generated/protocol";
import { useClickOutside } from "@/hooks/useClickOutside";
import { ESCAPE_LAYER_POPOVER, useEscapeLayer } from "@/hooks/useEscapeLayer";
import { formatClock } from "@/lib/format";
import { summarizePromptFirstLine } from "@/lib/promptAttachments";
import type { ProjectedTurn } from "@/state/timelineProjection";

const HOVER_CLOSE_DELAY_MS = 120;

function revealInContainer(
  container: HTMLElement | null,
  child: HTMLElement | null,
  center = false,
): void {
  if (!container || !child) return;
  const cRect = container.getBoundingClientRect();
  const tRect = child.getBoundingClientRect();
  if (cRect.height <= 0 || tRect.height <= 0) return;
  if (center) {
    container.scrollTop += tRect.top - cRect.top - (cRect.height - tRect.height) / 2;
  } else if (tRect.top < cRect.top) {
    container.scrollTop -= cRect.top - tRect.top + 8;
  } else if (tRect.bottom > cRect.bottom) {
    container.scrollTop += tRect.bottom - cRect.bottom + 8;
  }
}

function turnStatusState(turn: ProjectedTurn): Thread["status"]["state"] {
  switch (turn.outcome) {
    case "running":
      return "running";
    case "needs_decision":
      return "needs_decision";
    case "error":
      return "error";
    case "completed":
      return "ready";
    default:
      return "idle";
  }
}

function firstPromptLine(turn: ProjectedTurn): string {
  if (!turn.userItem) {
    for (const item of turn.items) {
      if (item.kind === "worker_brief") return summarizePromptFirstLine(item.brief, "Worker task", 52);
      if (item.kind === "worker_wake") return `Worker results · ${item.runs.length}`;
      if (item.kind === "worker_dispatched") return `Workers dispatched · ${item.runs.length}`;
    }
  }
  return summarizePromptFirstLine(turn.userItem?.text ?? "", `Turn ${turn.index}`, 52, turn.userItem?.context);
}

function tickColor(turn: ProjectedTurn, isCurrent: boolean): string {
  if (isCurrent) return "var(--harn-fg)";
  switch (turn.outcome) {
    case "needs_decision":
      return "var(--harn-decision-fg)";
    case "error":
      return "var(--harn-error-fg)";
    case "running":
      return "var(--harn-running)";
    default:
      return "var(--harn-border-strong)";
  }
}

export const TurnTickRail = memo(function TurnTickRail({
  turns,
  activeTurnIndex,
  onJumpToTurn,
}: {
  turns: readonly ProjectedTurn[];
  activeTurnIndex: number;
  onJumpToTurn: (turnKey: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLElement | null>(null);
  const tickListRef = useRef<HTMLDivElement | null>(null);
  const menuListRef = useRef<HTMLDivElement | null>(null);
  const closeTimerRef = useRef<number | null>(null);

  const clearCloseTimer = useCallback(() => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  }, []);

  const closeNow = useCallback(() => {
    clearCloseTimer();
    setOpen(false);
  }, [clearCloseTimer]);

  const openNow = useCallback(() => {
    clearCloseTimer();
    setOpen(true);
  }, [clearCloseTimer]);

  const scheduleClose = useCallback(() => {
    clearCloseTimer();
    closeTimerRef.current = window.setTimeout(() => {
      closeTimerRef.current = null;
      setOpen(false);
    }, HOVER_CLOSE_DELAY_MS);
  }, [clearCloseTimer]);

  useEffect(() => () => clearCloseTimer(), [clearCloseTimer]);
  useClickOutside(rootRef, open, closeNow);
  useEscapeLayer(open, ESCAPE_LAYER_POPOVER, closeNow);

  const clampedTurnIndex = turns.length > 0 ? Math.max(1, Math.min(turns.length, activeTurnIndex)) : 1;

  const revealActiveTick = useCallback(() => {
    const container = tickListRef.current;
    const activeTick = container?.querySelector<HTMLElement>('[aria-current="true"]') ?? null;
    revealInContainer(container, activeTick, false);
  }, []);

  useLayoutEffect(() => {
    if (turns.length <= 1) return;
    revealActiveTick();
  }, [clampedTurnIndex, turns.length, revealActiveTick]);

  useEffect(() => {
    const container = tickListRef.current;
    if (turns.length <= 1 || !container || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(revealActiveTick);
    ro.observe(container);
    return () => ro.disconnect();
  }, [turns.length, revealActiveTick]);

  useLayoutEffect(() => {
    if (!open || turns.length <= 1) return;
    const activeRow = menuListRef.current?.querySelector<HTMLElement>('[aria-current="true"]') ?? null;
    revealInContainer(menuListRef.current, activeRow, true);
  }, [open, clampedTurnIndex, turns.length]);

  if (turns.length <= 1) return null;

  return (
    <nav
      ref={rootRef}
      aria-label={`Turn ${clampedTurnIndex} of ${turns.length}`}
      onMouseEnter={openNow}
      onMouseLeave={scheduleClose}
      onFocus={openNow}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          closeNow();
        }
      }}
      className="harn-turn-tick-rail absolute right-[14px] top-1/2 z-20 flex -translate-y-1/2 items-center select-none"
    >
      {open && (
        <div
          ref={menuListRef}
          role="menu"
          aria-label="Turn index"
          className="harn-scroll absolute right-full top-1/2 mr-2 flex max-h-[300px] w-[290px] -translate-y-1/2 flex-col gap-0.5 overflow-y-auto rounded-[10px] p-1"
          style={{
            background: "var(--harn-canvas)",
            border: "1px solid var(--harn-border-strong)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          {turns.map((turn) => {
            const isCurrent = turn.index === clampedTurnIndex;
            return (
              <button
                key={turn.turnKey}
                type="button"
                role="menuitem"
                aria-current={isCurrent ? "true" : undefined}
                onClick={() => {
                  closeNow();
                  onJumpToTurn(turn.turnKey);
                }}
                className="flex cursor-pointer items-center justify-between gap-2 rounded-[6px] px-2.5 py-1.5 text-left text-[12px] hover:bg-[var(--harn-hover)]"
                style={{
                  background: isCurrent ? "var(--harn-active)" : "transparent",
                  color: "var(--harn-fg)",
                }}
              >
                <span className="inline-flex min-w-0 items-center gap-1.5">
                  <StatusGlyph state={turnStatusState(turn)} />
                  <span
                    className="harn-mono shrink-0 text-[11px]"
                    style={{ color: "var(--harn-fg-muted)" }}
                  >
                    #{turn.index}
                  </span>
                  <span className="truncate">{firstPromptLine(turn)}</span>
                </span>
                <span
                  className="harn-mono shrink-0 text-[10.5px]"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  {formatClock(turn.startedAtMs)}
                </span>
              </button>
            );
          })}
        </div>
      )}

      <div
        ref={tickListRef}
        className="harn-scroll flex max-h-[56vh] flex-col items-end overflow-y-auto py-1"
      >
        {turns.map((turn) => {
          const isCurrent = turn.index === clampedTurnIndex;
          const summary = firstPromptLine(turn);
          return (
            <button
              key={turn.turnKey}
              type="button"
              aria-label={`Jump to turn ${turn.index}: ${summary}`}
              aria-current={isCurrent ? "true" : undefined}
              title={`#${turn.index} · ${summary}`}
              onClick={() => {
                closeNow();
                onJumpToTurn(turn.turnKey);
              }}
              className="group/tick flex cursor-pointer items-center justify-end rounded-[3px] py-[3px] pl-2 pr-0.5 focus-visible:outline-2 focus-visible:outline-[var(--harn-fg)] focus-visible:outline-offset-1"
            >
              <span
                className={`block h-[2px] rounded-full transition-[width,background-color,opacity] duration-150 ${
                  isCurrent
                    ? "opacity-100"
                    : "opacity-75 group-hover/tick:opacity-100 group-focus-visible/tick:opacity-100"
                }`}
                style={{
                  width: isCurrent ? 18 : 10,
                  background: tickColor(turn, isCurrent),
                }}
              />
            </button>
          );
        })}
      </div>
    </nav>
  );
});
