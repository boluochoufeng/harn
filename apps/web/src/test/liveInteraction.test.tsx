import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { LiveStatusBar } from "@/components/stage/LiveStatusBar";
import { QuestionDock } from "@/components/stage/question";
import { resetStoredQuestionSessionsForTest } from "@/components/stage/question/questionDraft";

const answerQuestion = vi.fn().mockResolvedValue({ ok: true });
const cancelTurn = vi.fn().mockResolvedValue(undefined);
vi.mock("@/state/workbenchStore", () => ({
  useWorkbench: () => ({ answerQuestion, cancelTurn }),
}));

afterEach(() => {
  vi.useRealTimers();
  vi.clearAllMocks();
  resetStoredQuestionSessionsForTest();
});

it.each(["writing", "updating", "thinking", "running_tool"] as const)(
  "reports quiet %s activity without hiding running tools",
  (kind) => {
    vi.useFakeTimers();
    const startedAtMs = Date.now();
    const status = (lastActivityAtMs: number) => (
      <LiveStatusBar isDetached={false} onJumpToLatest={vi.fn()}
        liveState={{ kind, label: "Original", startedAtMs, lastActivityAtMs,
          turnId: "turn", isToolOutputQuietCandidate: kind === "running_tool" }} />
    );
    const { container, rerender } = render(status(startedAtMs));
    act(() => vi.advanceTimersByTime(9000));
    expect(screen.getByText("Original")).toBeTruthy();
    act(() => vi.advanceTimersByTime(1000));
    if (kind === "running_tool") {
      expect(screen.getByText("Original")).toBeTruthy();
      expect(screen.getByText(/No output for 10s/)).toBeTruthy();
    } else {
      expect(screen.getByText("Waiting for agent")).toBeTruthy();
      expect(container.querySelector(".animate-spin")).toBeTruthy();
      expect(screen.getByText(/Last update 10s ago/)).toBeTruthy();
    }
    rerender(status(Date.now()));
    expect(screen.getByText("Original")).toBeTruthy();
    expect(screen.queryByText(/10s ago|No output/)).toBeNull();
  },
);

it.each([true, false])("submits options with allow_multiple=%s", async (multiple) => {
  render(<QuestionDock threadId="thread" decision={{
    kind: "question", seq: 1, approvalId: `approval_${multiple}`, toolCallId: null,
    questions: [{
      id: "options", question: "Choose", allow_multiple: multiple, allow_other: false,
      is_secret: false, options: ["One", "Two", "Three"].map((label) => ({ label })),
    }],
  }} />);
  for (const label of ["One", "Two", "One", "Three"]) fireEvent.click(screen.getByText(label));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Submit" })); });
  expect(answerQuestion).toHaveBeenCalledWith("thread", `approval_${multiple}`, {
    options: multiple ? ["Two", "Three"] : ["Three"],
  });
});
