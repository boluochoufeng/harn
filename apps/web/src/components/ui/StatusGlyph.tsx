import { AlertCircle, Check, Zap } from "lucide-react";
import type { ThreadStatus } from "@/generated/protocol";

export function StatusGlyph({
  state,
  size = 13,
}: {
  state: ThreadStatus["state"];
  size?: number;
}) {
  if (state === "running") {
    return (
      <span
        className="inline-flex h-4 w-4 shrink-0 items-center justify-center"
        title="running"
        aria-label="running"
      >
        <span className="harn-running-dot" />
      </span>
    );
  }
  if (state === "needs_decision") {
    return (
      <span
        className="inline-flex h-4 w-4 shrink-0 items-center justify-center"
        style={{ color: "var(--harn-decision)" }}
        title="needs_decision"
        aria-label="needs decision"
      >
        <Zap size={size} fill="currentColor" strokeWidth={1.8} />
      </span>
    );
  }
  if (state === "ready") {
    return (
      <span
        className="inline-flex h-4 w-4 shrink-0 items-center justify-center"
        style={{ color: "var(--harn-ready)" }}
        title="ready"
        aria-label="ready"
      >
        <Check size={size} strokeWidth={2.4} />
      </span>
    );
  }
  if (state === "error") {
    return (
      <span
        className="inline-flex h-4 w-4 shrink-0 items-center justify-center"
        style={{ color: "var(--harn-error)" }}
        title="error"
        aria-label="error"
      >
        <AlertCircle size={size} strokeWidth={2.2} />
      </span>
    );
  }
  return (
    <span
      className="inline-flex h-4 w-4 shrink-0 items-center justify-center"
      title="idle"
      aria-label="idle"
    >
      <span
        className="block h-[7px] w-[7px] rounded-full"
        style={{ border: "1.5px solid var(--harn-idle)" }}
      />
    </span>
  );
}
