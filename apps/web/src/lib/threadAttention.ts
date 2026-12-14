import type { Thread, ThreadId } from "@/generated/protocol";

const priority = ["needs_decision", "error", "ready"] as const;
type AttentionState = (typeof priority)[number];

export function nextAttentionThread<T extends Pick<Thread, "id" | "status">>(
  threads: readonly T[],
  activeThreadId: ThreadId | null,
  preferredState?: AttentionState,
): T | undefined {
  const order = preferredState ? [preferredState] : priority;
  const candidates = order.flatMap((state) => threads.filter((t) => t.status.state === state));
  if (!candidates.length) return undefined;
  const index = candidates.findIndex((t) => t.id === activeThreadId);
  return candidates[(index + 1) % candidates.length];
}
