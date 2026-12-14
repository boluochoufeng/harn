import { describe, expect, it } from "vitest";
import type { Thread } from "@/generated/protocol";
import { nextAttentionThread } from "@/lib/threadAttention";

const threads: Pick<Thread, "id" | "status">[] = [
  { id: "ready", status: { state: "ready" } },
  { id: "error", status: { state: "error", code: "failed", message: "Failed" } },
  { id: "first", status: { state: "needs_decision", turn_id: "a", approval_id: "1" } },
  { id: "idle", status: { state: "idle" } },
  { id: "second", status: { state: "needs_decision", turn_id: "b", approval_id: "2" } },
];

describe("nextAttentionThread", () => {
  it("cycles through every candidate in priority and catalog order", () => {
    let active = "idle";
    for (const id of ["first", "second", "error", "ready", "first"]) {
      const next = nextAttentionThread(threads, active);
      expect(next?.id).toBe(id);
      active = id;
    }
  });

  it("wraps within a preferred state", () => {
    expect(nextAttentionThread(threads, "second", "needs_decision")?.id).toBe("first");
    expect(nextAttentionThread(threads, null, "ready")?.id).toBe("ready");
  });

  it("returns no target when there are no candidates", () => {
    expect(nextAttentionThread([], null)).toBeUndefined();
    expect(nextAttentionThread(threads.slice(0, 1), null, "error")).toBeUndefined();
  });
});
