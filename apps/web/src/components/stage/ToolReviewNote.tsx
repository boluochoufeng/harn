import type { ToolAutoReview } from "@/generated/protocol";

export function ToolReviewNote({ review }: { review: ToolAutoReview }) {
  const approved = review.decision === "approved";
  const trigger = !approved && review.trigger;
  return (
    <div className="flex flex-wrap items-baseline gap-x-1.5 text-[11.5px]">
      <span
        className="font-medium"
        style={{ color: approved ? "var(--harn-ready)" : "var(--harn-decision-fg)" }}
      >
        {approved ? "Auto-approved" : "Sent for review"}
      </span>
      <span style={{ color: "var(--harn-fg-muted)" }}>
        {review.mode}
        {trigger && <span title={trigger}> · {trigger.replaceAll("_", " ")}</span>}
      </span>
    </div>
  );
}
