import { fireEvent, renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { useWorkbenchShortcuts } from "@/hooks/useWorkbenchShortcuts";

const workbench = vi.hoisted(() => ({
  activeThread: { id: "thread", status: { state: "running", turn_id: "a" } },
  notify: vi.fn(),
  cancelTurn: vi.fn(),
}));

vi.mock("@/state/workbenchStore", () => ({ useWorkbench: () => workbench }));

it("requires two independent Escape presses for the same observed thread and turn", () => {
  const clock = vi.spyOn(Date, "now").mockReturnValue(1000);
  const { rerender, unmount } = renderHook(() => useWorkbenchShortcuts());
  const esc = (extra = {}) => fireEvent.keyDown(window, { key: "Escape", ...extra });
  try {
    esc();
    workbench.activeThread.status.turn_id = "b";
    rerender();
    esc();
    workbench.activeThread.id = "next";
    rerender();
    esc({ isComposing: true });
    esc();
    esc({ repeat: true });
    expect(workbench.cancelTurn).not.toHaveBeenCalled();
    clock.mockReturnValue(1650);
    esc();
    expect(workbench.cancelTurn).not.toHaveBeenCalled();
    esc();
    expect(workbench.cancelTurn).toHaveBeenCalledExactlyOnceWith("next", "b");
  } finally {
    unmount();
    clock.mockRestore();
  }
});
