import { useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { ToolAutoReview } from "@/generated/protocol";

export function ToolReviewNote({ review }: { review: ToolAutoReview }) {
  const [expanded, setExpanded] = useState(false);
  const detail =
    review.decision === "escalated"
      ? review.trigger
      : review.decision === "denied"
        ? review.reason
        : null;
  const rationale =
    review.decision === "escalated" || review.decision === "denied"
      ? review.rationale?.trim() || null
      : null;
  const label =
    review.decision === "approved"
      ? "Auto-approved"
      : review.decision === "denied"
        ? "Auto-denied"
        : "Sent for review";
  const color =
    review.decision === "approved"
      ? "var(--harn-ready)"
      : review.decision === "denied"
        ? "var(--harn-error-fg)"
        : "var(--harn-decision-fg)";
  return (
    <div className="flex flex-col gap-1 text-[11.5px]">
      <div className="flex flex-wrap items-baseline gap-x-1.5">
        <span className="font-medium" style={{ color }}>
          {label}
        </span>
        <span style={{ color: "var(--harn-fg-muted)" }}>
          {review.mode}
          {detail && <span title={detail}> · {detail.replaceAll("_", " ")}</span>}
        </span>
        {rationale && (
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => setExpanded((prev) => !prev)}
            className="inline-flex cursor-pointer items-center gap-0.5 rounded-[4px] px-1 text-[11px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            {expanded ? <ChevronDown size={11} /> : <ChevronRight size={11} />}
            <span>Reason</span>
          </button>
        )}
      </div>
      {rationale && expanded && (
        <div
          className="rounded-[6px] px-2.5 py-1.5 text-[11.5px] leading-[17px] whitespace-pre-wrap"
          style={{
            background: "var(--harn-code-bg)",
            border: "1px solid var(--harn-border)",
            color: "var(--harn-fg-2)",
          }}
        >
          {rationale}
        </div>
      )}
    </div>
  );
}
