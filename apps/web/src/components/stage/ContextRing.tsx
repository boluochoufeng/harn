import { useCallback, useRef, useState } from "react";
import { ArrowUpRight } from "lucide-react";
import type { Thread } from "@/generated/protocol";
import { useClickOutside } from "@/hooks/useClickOutside";
import { formatTokensCompact } from "@/lib/format";

const RING_CIRCUMFERENCE = 40.84;

export function ContextRing({
  thread,
  ctxUsed,
  ctxWin,
  onNewDraftFromSelection,
}: {
  thread: Thread;
  ctxUsed: number | null;
  ctxWin: number | null;
  onNewDraftFromSelection?: () => void;
}) {
  const [hovered, setHovered] = useState(false);
  const [pinned, setPinned] = useState(false);
  const hostRef = useRef<HTMLDivElement | null>(null);

  const unpin = useCallback(() => setPinned(false), []);
  useClickOutside(hostRef, pinned, unpin);

  const hasContextTelemetry = ctxUsed !== null && ctxWin !== null && ctxWin > 0;
  const ctxPct = hasContextTelemetry ? Math.min(1, ctxUsed / ctxWin) : 0;
  const ctxPercentLabel = hasContextTelemetry ? `${Math.round(ctxPct * 100)}%` : null;
  const ctxStrokeColor = !hasContextTelemetry
    ? "var(--harn-fg-muted)"
    : ctxPct >= 0.9
      ? "var(--harn-error)"
      : ctxPct >= 0.75
        ? "var(--harn-decision)"
        : "var(--harn-fg)";
  const showCard = hovered || pinned;
  const totalTok = thread.total_input_tokens + thread.total_output_tokens;

  return (
    <div
      ref={hostRef}
      className="relative flex items-center"
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      <button
        type="button"
        onClick={() => setPinned((v) => !v)}
        aria-label={
          ctxPercentLabel ? `Context window ${ctxPercentLabel} used` : "Context window usage unavailable"
        }
        aria-expanded={showCard}
        className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-full transition-[background-color] duration-100 hover:bg-[var(--harn-hover)]"
        style={{ background: showCard ? "var(--harn-hover)" : "transparent" }}
      >
        <svg width="16" height="16" viewBox="0 0 18 18" aria-hidden="true">
          {hasContextTelemetry ? (
            <>
              <circle
                cx="9"
                cy="9"
                r="6.5"
                fill="none"
                stroke="var(--harn-border-strong)"
                strokeWidth="2.1"
              />
              <circle
                cx="9"
                cy="9"
                r="6.5"
                fill="none"
                stroke={ctxStrokeColor}
                strokeWidth="2.1"
                strokeLinecap="round"
                strokeDasharray={RING_CIRCUMFERENCE}
                strokeDashoffset={RING_CIRCUMFERENCE * (1 - Math.max(0.03, ctxPct))}
                transform="rotate(-90 9 9)"
              />
            </>
          ) : (
            /* Empty dashed ring when driver has not reported context window telemetry (spec §5.3) */
            <circle
              cx="9"
              cy="9"
              r="6.5"
              fill="none"
              stroke="var(--harn-border-strong)"
              strokeWidth="1.8"
              strokeDasharray="3 3"
              data-testid="context-ring-dashed"
            />
          )}
        </svg>
      </button>

      {showCard && (
        <div
          role="tooltip"
          aria-label="Context window details"
          className="absolute bottom-9 right-0 z-40 flex w-[240px] flex-col gap-2.5 rounded-[10px] p-3 text-[12px]"
          style={{
            background: "var(--harn-canvas)",
            border: "1px solid var(--harn-border-strong)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          <div className="flex items-center justify-between">
            <span className="font-medium" style={{ color: "var(--harn-fg)" }}>
              Context window
            </span>
            <span className="harn-mono font-semibold" style={{ color: ctxStrokeColor }}>
              {ctxPercentLabel ?? (totalTok > 0 ? `${formatTokensCompact(totalTok)} tok` : "—")}
            </span>
          </div>

          {hasContextTelemetry ? (
            <>
              <div
                className="h-[4px] w-full overflow-hidden rounded-full"
                style={{ background: "var(--harn-elevated-2)" }}
              >
                <div
                  className="h-full rounded-full transition-[width] duration-150"
                  style={{
                    width: `${Math.max(2, Math.round(ctxPct * 100))}%`,
                    background: ctxStrokeColor,
                  }}
                />
              </div>
              <div className="harn-mono text-[11.5px]" style={{ color: "var(--harn-fg-2)" }}>
                {formatTokensCompact(ctxUsed)} / {formatTokensCompact(ctxWin)} tokens
              </div>
            </>
          ) : (
            <div className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              Context window usage has not been reported by this driver yet.
            </div>
          )}

          <div
            className="harn-mono flex items-center justify-between pt-2 text-[11px]"
            style={{
              borderTop: "1px solid var(--harn-border-subtle)",
              color: "var(--harn-fg-muted)",
            }}
          >
            <span>Input {formatTokensCompact(thread.total_input_tokens)}</span>
            <span>Output {formatTokensCompact(thread.total_output_tokens)}</span>
          </div>

          {hasContextTelemetry && ctxPct >= 0.75 && (
            <div
              className="text-[11px]"
              style={{
                color: ctxPct >= 0.9 ? "var(--harn-error-fg)" : "var(--harn-decision-fg)",
              }}
            >
              {ctxPct >= 0.9
                ? "Context nearly full — consider starting a fresh thread"
                : "Context usage is getting high"}
            </div>
          )}

          {onNewDraftFromSelection && (
            <button
              type="button"
              onClick={() => {
                setPinned(false);
                setHovered(false);
                onNewDraftFromSelection();
              }}
              className="flex h-7 w-full cursor-pointer items-center justify-between rounded-[6px] px-2 text-left text-[12px] font-medium transition-[background-color] duration-100 hover:bg-[var(--harn-hover)]"
              style={{
                borderTop: "1px solid var(--harn-border-subtle)",
                color: "var(--harn-fg)",
              }}
            >
              <span>New draft from selection</span>
              <ArrowUpRight size={12} style={{ color: "var(--harn-fg-muted)" }} />
            </button>
          )}
        </div>
      )}
    </div>
  );
}
