import { AlertTriangle, X } from "lucide-react";
import {
  formatDiffLineRange,
  formatDiffScopeLabel,
  type DiffLineTarget,
  type DiffTargetResolution,
} from "@/lib/diffTarget";
import { useWorkbench } from "@/state/workbenchStore";

interface DiffTargetBannerProps {
  target: DiffLineTarget;
  baseRef: string;
  resolution: DiffTargetResolution | "disconnected" | "awaiting" | null;
  onDismiss: () => void;
  onViewCurrentFile: (fileKey: string) => void;
}

export function DiffTargetBanner({
  target,
  baseRef,
  resolution,
  onDismiss,
  onViewCurrentFile,
}: DiffTargetBannerProps) {
  const wb = useWorkbench();
  if (!resolution) return null;

  const range = formatDiffLineRange(target.side, target.startLine, target.endLine);
  if (resolution === "awaiting") {
    return (
      <div
        role="status"
        className="rounded-[8px] px-3 py-2 text-[12px]"
        style={{
          background: "var(--harn-elevated)",
          border: "1px solid var(--harn-border)",
          color: "var(--harn-fg-2)",
        }}
      >
        Locating {target.filePath} ({range})...
      </div>
    );
  }

  if (resolution !== "disconnected" && resolution.status === "resolved") {
    if (!resolution.relocated) return null;
    return (
      <div
        role="status"
        data-diff-target-status="relocated"
        className="flex items-center justify-between gap-2 rounded-[8px] px-3 py-2 text-[12px]"
        style={{
          background: "var(--harn-running-bg)",
          border: "1px solid var(--harn-running)",
          color: "var(--harn-fg)",
        }}
      >
        <span className="harn-mono text-[11.5px]">
          Relocated {resolution.filePath} ({range} →{" "}
          {formatDiffLineRange(
            resolution.side,
            resolution.startLine,
            resolution.endLine,
          )}
          )
        </span>
        <button
          type="button"
          onClick={onDismiss}
          aria-label="Dismiss relocation notice"
          className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
        >
          <X size={11} />
        </button>
      </div>
    );
  }

  const unresolved = resolution === "disconnected" ? null : resolution;
  const fallbackFileKey = unresolved?.fallbackFileKey;
  return (
    <div
      role="alert"
      data-diff-target-status="unresolved"
      data-diff-target-reason={unresolved?.reason ?? "disconnected"}
      className="flex flex-col gap-2 rounded-[8px] px-3 py-2.5 text-[12px]"
      style={{
        background: "var(--harn-decision-bg)",
        border: "1px solid var(--harn-decision-bd)",
        color: "var(--harn-decision-fg)",
      }}
    >
      <div className="flex items-start justify-between gap-2">
        <div className="flex items-start gap-2">
          <AlertTriangle size={13.5} className="mt-0.5 shrink-0" />
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="font-medium">
              {unresolved?.message ??
                "Cannot verify target lines while disconnected from harnd. Reconnect to inspect the current diff."}
            </span>
            <span className="harn-mono text-[11px] opacity-85">
              {target.filePath} · {range} · {formatDiffScopeLabel(target.scope, baseRef)}
            </span>
          </div>
        </div>
        <button
          type="button"
          onClick={onDismiss}
          aria-label="Dismiss navigation warning"
          className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
        >
          <X size={11} />
        </button>
      </div>

      {target.evidence &&
        target.evidence.targetLines.length > 0 && (
          <pre
            data-diff-historical-snapshot="true"
            className="harn-mono harn-scroll max-h-36 overflow-x-auto rounded-[6px] px-2.5 py-1.5 text-[11.5px] leading-[1.5]"
            style={{
              background: "var(--harn-code-bg)",
              border: "1px solid var(--harn-border)",
              color: "var(--harn-fg)",
            }}
          >
            {target.evidence.targetLines
              .map((line) => (target.side === "old" ? `-${line}` : line))
              .join("\n")}
          </pre>
        )}

      {target.historicalNote && (
        <div
          className="rounded-[6px] px-2.5 py-1.5 text-[12px]"
          style={{ background: "var(--harn-canvas)", color: "var(--harn-fg)" }}
        >
          {target.historicalNote}
        </div>
      )}

      {(unresolved?.reason === "scope_mismatch" || fallbackFileKey) && (
        <div className="flex flex-wrap items-center gap-2">
          {unresolved?.reason === "scope_mismatch" && unresolved.expectedScope && (
            <button
              type="button"
              onClick={() =>
                wb.openDiffReview({
                  lineTarget: target,
                  switchScope: true,
                })
              }
              className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
              style={{
                background: "var(--harn-canvas)",
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            >
              Switch to {formatDiffScopeLabel(unresolved.expectedScope, baseRef)}
            </button>
          )}
          {fallbackFileKey && (
            <button
              type="button"
              onClick={() => onViewCurrentFile(fallbackFileKey)}
              className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
              style={{
                background: "var(--harn-canvas)",
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            >
              View current file
            </button>
          )}
        </div>
      )}
    </div>
  );
}
