import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { QuestionDock } from "@/components/stage/question";
import {
  buildAnswerPayload,
  clearStoredQuestionSession,
  emptyDraft,
  isQuestionAnswered,
  loadStoredQuestionSession,
  resetStoredQuestionSessionsForTest,
  saveStoredQuestionSession,
  selectPresetOption,
  setOtherText,
  toggleOtherOption,
} from "@/components/stage/question/questionDraft";
import type { QuestionItem, ThreadEvent, ThreadQueue } from "@/generated/protocol";
import { ESCAPE_LAYER_GLOBAL, useEscapeLayer } from "@/hooks/useEscapeLayer";
import { summarizeQuestionAnswers } from "@/lib/questionFormat";
import { projectThreadTimeline } from "@/state/timelineProjection";

const answerQuestion = vi.fn().mockResolvedValue({ ok: true });
const cancelTurn = vi.fn().mockResolvedValue(undefined);
const updateQueue = vi.fn().mockResolvedValue(true);
let mockActiveQueue: ThreadQueue | undefined;

vi.mock("@/state/workbenchStore", () => ({
  useWorkbench: () => ({
    answerQuestion,
    cancelTurn,
    updateQueue,
    activeQueue: mockActiveQueue,
  }),
}));

afterEach(() => {
  vi.useRealTimers();
  vi.clearAllMocks();
  mockActiveQueue = undefined;
  resetStoredQuestionSessionsForTest();
});

const singleQuestion: QuestionItem = {
  id: "pkce_ttl",
  header: "PKCE TTL",
  question: "Prune `pkce_state` lazily or on a timer?",
  options: [
    { label: "Lazy on lookup", description: "Uses `BTreeMap` lookup cleanup." },
    { label: "60s sweep task", description: "Bounds memory under bursts." },
  ],
  allow_other: true,
  allow_multiple: false,
  is_secret: false,
};

const multiQuestions: QuestionItem[] = [
  {
    id: "ttl",
    header: "PKCE TTL",
    question: "How should expired entries be pruned?",
    options: [
      { label: "Lazy on lookup", description: "No background task." },
      { label: "60s sweep task", description: "Bounded memory." },
    ],
    allow_other: true,
    allow_multiple: false,
    is_secret: false,
  },
  {
    id: "scopes",
    header: "Scopes",
    question: "Which scopes should be enabled?",
    options: [
      { label: "read", description: "Read workspace data." },
      { label: "write", description: "Modify workspace data." },
    ],
    allow_other: true,
    allow_multiple: true,
    is_secret: false,
  },
  {
    id: "token",
    question: "Provide optional API token",
    options: [],
    allow_other: true,
    allow_multiple: false,
    is_secret: true,
  },
];

describe("questionDraft pure helpers", () => {
  it("keeps preset selection decoupled from custom Other text", () => {
    let single = emptyDraft();
    single = selectPresetOption(singleQuestion, single, "Lazy on lookup");
    expect(single).toEqual({ selected: ["Lazy on lookup"], otherSelected: false, otherText: "" });

    single = toggleOtherOption(singleQuestion, single);
    expect(single).toEqual({ selected: [], otherSelected: true, otherText: "" });

    single = setOtherText(singleQuestion, single, "  300s TTL  ");
    expect(single.otherText).toBe("  300s TTL  ");

    single = selectPresetOption(singleQuestion, single, "60s sweep task");
    expect(single).toEqual({
      selected: ["60s sweep task"],
      otherSelected: false,
      otherText: "  300s TTL  ",
    });
    expect(buildAnswerPayload([singleQuestion], { pkce_ttl: single })).toEqual({
      pkce_ttl: ["60s sweep task"],
    });

    const multiQ = multiQuestions[1]!;
    let multi = emptyDraft();
    multi = selectPresetOption(multiQ, multi, "read");
    multi = setOtherText(multiQ, multi, " admin ");
    expect(multi).toEqual({ selected: ["read"], otherSelected: true, otherText: " admin " });
    expect(buildAnswerPayload([multiQ], { scopes: multi })).toEqual({
      scopes: ["read", "admin"],
    });

    // Deduplicate when custom text matches a selected preset label.
    multi = setOtherText(multiQ, multi, "read");
    expect(buildAnswerPayload([multiQ], { scopes: multi })).toEqual({
      scopes: ["read"],
    });
  });

  it("preserves leading and trailing whitespace for is_secret values", () => {
    const secretQ: QuestionItem = {
      id: "passphrase",
      question: "Enter passphrase",
      options: [],
      allow_other: true,
      allow_multiple: false,
      is_secret: true,
    };
    const draft = setOtherText(secretQ, emptyDraft(), "  secret value ");
    expect(isQuestionAnswered(secretQ, draft)).toBe(true);
    expect(buildAnswerPayload([secretQ], { passphrase: draft })).toEqual({
      passphrase: ["  secret value "],
    });
  });

  it("strips is_secret drafts from in-memory session cache keyed by thread and approval", () => {
    saveStoredQuestionSession("thr_1:apr_secret", multiQuestions, {
      drafts: {
        ttl: { selected: ["Lazy on lookup"], otherSelected: false, otherText: "" },
        token: { selected: [], otherSelected: false, otherText: "super-secret" },
      },
      activeIndex: 99,
      viewMode: "all",
      collapsed: false,
    });

    expect(loadStoredQuestionSession("thr_2:apr_secret", multiQuestions)).toBeNull();
    const restored = loadStoredQuestionSession("thr_1:apr_secret", multiQuestions);
    expect(restored).toEqual({
      drafts: {
        ttl: { selected: ["Lazy on lookup"], otherSelected: false, otherText: "" },
      },
      activeIndex: 2,
      viewMode: "all",
      collapsed: false,
    });

    clearStoredQuestionSession("thr_1:apr_secret");
    expect(loadStoredQuestionSession("thr_1:apr_secret", multiQuestions)).toBeNull();
  });

  it("formats single- and multi-question answer summaries with headers", () => {
    expect(summarizeQuestionAnswers([singleQuestion], { pkce_ttl: ["Lazy on lookup"] })).toBe(
      "PKCE TTL: Lazy on lookup",
    );
    expect(
      summarizeQuestionAnswers(multiQuestions, {
        ttl: ["Lazy on lookup"],
        scopes: ["read", "admin"],
        token: ["[REDACTED]"],
      }),
    ).toBe("PKCE TTL: Lazy on lookup · Scopes: read, admin · token: [REDACTED]");
    expect(summarizeQuestionAnswers(undefined, { a: ["Yes"], b: ["No"] })).toBe("Yes / No");
  });

  it("projects question_answered audit detail using requested question headers", () => {
    const events: ThreadEvent[] = [
      {
        thread_id: "thr_1",
        seq: 1,
        turn_id: "turn_1",
        created_at_ms: 1000,
        kind: "turn_started",
        payload: { turn_id: "turn_1" },
      },
      {
        thread_id: "thr_1",
        seq: 2,
        turn_id: "turn_1",
        created_at_ms: 1100,
        kind: "question_asked",
        payload: {
          approval_id: "q_1",
          is_blocking: true,
          questions: multiQuestions,
        },
      },
      {
        thread_id: "thr_1",
        seq: 3,
        turn_id: "turn_1",
        created_at_ms: 1200,
        kind: "question_answered",
        payload: {
          approval_id: "q_1",
          answers: {
            ttl: ["60s sweep task"],
            scopes: ["read", "write"],
          },
        },
      },
    ];

    const projection = projectThreadTimeline(events, { state: "running", turn_id: "turn_1" });
    const rail = projection.turns[0]?.items.find((it) => it.kind === "work_rail");
    expect(rail?.kind === "work_rail" ? rail.steps[0] : null).toMatchObject({
      kind: "decision_audit",
      outcome: "answered",
      label: "Answered",
      detail: "PKCE TTL: 60s sweep task · Scopes: read, write",
    });
  });
});

describe("QuestionDock interactions", () => {
  it("renders single question without tabs/Back/Next, highlights inline code, and formats 1-option hint", () => {
    const { unmount } = render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_single",
          toolCallId: null,
          questions: [singleQuestion],
        }}
      />,
    );

    expect(screen.queryByRole("tablist")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Back" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Next" })).not.toBeInTheDocument();
    expect(screen.getByText("pkce_state").tagName).toBe("CODE");
    expect(screen.getByText("BTreeMap").tagName).toBe("CODE");
    expect(screen.getByText("PKCE TTL")).toBeInTheDocument();
    expect(screen.getByText("1-3 to select · ⌘↵ to submit")).toBeInTheDocument();
    expect(document.activeElement?.tagName).not.toBe("INPUT");
    unmount();

    render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 2,
          approvalId: "apr_one_opt",
          toolCallId: null,
          questions: [
            {
              id: "confirm",
              question: "Proceed?",
              options: [{ label: "Yes" }],
              allow_other: false,
              allow_multiple: false,
              is_secret: false,
            },
          ],
        }}
      />,
    );
    expect(screen.getByText("1 to select · ⌘↵ to submit")).toBeInTheDocument();
  });

  it("navigates options with ArrowDown/ArrowUp on mount and after step switches, and remounts free-text inputs", () => {
    const questions: QuestionItem[] = [
      multiQuestions[0]!,
      {
        id: "free_a",
        header: "First text",
        question: "Enter first value",
        options: [],
        allow_other: true,
        allow_multiple: false,
        is_secret: false,
      },
      {
        id: "free_b",
        header: "Second text",
        question: "Enter second value",
        options: [],
        allow_other: true,
        allow_multiple: false,
        is_secret: false,
      },
    ];

    render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_arrows",
          toolCallId: null,
          questions,
        }}
      />,
    );

    const region = screen.getByRole("region", { name: "Blocking clarification question" });
    fireEvent.keyDown(region, { key: "ArrowDown" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /Lazy on lookup/i }));
    fireEvent.keyDown(region, { key: "ArrowDown" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /60s sweep task/i }));
    fireEvent.keyDown(region, { key: "ArrowUp" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /Lazy on lookup/i }));

    // Switch between two free-text questions -> distinct <input> DOM elements and accessible labels.
    fireEvent.click(screen.getAllByRole("tab")[1]!);
    const inputA = screen.getByLabelText("Enter first value");
    fireEvent.click(screen.getAllByRole("tab")[2]!);
    const inputB = screen.getByLabelText("Enter second value");
    expect(inputB).not.toBe(inputA);
  });

  it("auto-advances on single-select preset after 150ms, keeps focus inside dock, cancels on tab click, and never auto-submits", () => {
    vi.useFakeTimers();
    const { container } = render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_multi",
          toolCallId: null,
          questions: multiQuestions,
        }}
      />,
    );

    const region = screen.getByRole("region", { name: "Blocking clarification question" });
    const tabs = screen.getAllByRole("tab");
    expect(tabs.map((t) => t.textContent)).toEqual(["1.PKCE TTL", "2.Scopes", "3.Q3"]);

    // Focus option button, click single-select -> advances to Q2 after 150ms and restores focus to dock.
    const opt1 = screen.getByRole("button", { name: /Lazy on lookup/i });
    opt1.focus();
    fireEvent.click(opt1);
    expect(tabs[0]).toHaveAttribute("aria-selected", "true");
    act(() => {
      vi.advanceTimersByTime(150);
    });
    expect(screen.getAllByRole("tab")[1]).toHaveAttribute("aria-selected", "true");
    expect(document.activeElement).toBe(region);

    // Multi-select on Q2 works immediately via keyboard and does NOT auto-advance.
    fireEvent.keyDown(document.activeElement!, { key: "1" });
    expect(screen.getByRole("button", { name: /read/i })).toHaveAttribute("aria-pressed", "true");
    act(() => {
      vi.advanceTimersByTime(300);
    });
    expect(screen.getAllByRole("tab")[1]).toHaveAttribute("aria-selected", "true");

    // Selecting Q1 again then immediately jumping to Q3 cancels the pending timer.
    fireEvent.click(screen.getAllByRole("tab")[0]!);
    fireEvent.click(screen.getByRole("button", { name: /60s sweep task/i }));
    fireEvent.click(screen.getAllByRole("tab")[2]!);
    act(() => {
      vi.advanceTimersByTime(250);
    });
    expect(screen.getAllByRole("tab")[2]).toHaveAttribute("aria-selected", "true");
    expect(answerQuestion).not.toHaveBeenCalled();

    // Last question single-select also never auto-submits.
    const twoSingle: QuestionItem[] = [multiQuestions[0]!, { ...singleQuestion, id: "q2" }];
    const second = render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 2,
          approvalId: "apr_two_single",
          toolCallId: null,
          questions: twoSingle,
        }}
      />,
    );
    const secondRegion = within(second.container);
    fireEvent.click(secondRegion.getAllByRole("tab")[1]!);
    fireEvent.click(secondRegion.getByRole("button", { name: /Lazy on lookup/i }));
    act(() => {
      vi.advanceTimersByTime(300);
    });
    expect(answerQuestion).not.toHaveBeenCalled();
    expect(container).toBeTruthy();
  });

  it("expands Other on click without mount auto-focus and returns focus to dock on first Escape before global handler", () => {
    const onGlobalEscape = vi.fn();
    function Wrapper() {
      useEscapeLayer(true, ESCAPE_LAYER_GLOBAL, () => {
        onGlobalEscape();
        return true;
      });
      return (
        <QuestionDock
          threadId="thr_1"
          decision={{
            kind: "question",
            seq: 1,
            approvalId: "apr_other",
            toolCallId: null,
            questions: [singleQuestion],
          }}
        />
      );
    }

    render(<Wrapper />);
    const region = screen.getByRole("region", { name: "Blocking clarification question" });
    expect(screen.queryByLabelText("Other answer")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /Other/i }));
    const input = screen.getByLabelText("Other answer") as HTMLInputElement;
    expect(document.activeElement).toBe(input);

    fireEvent.change(input, { target: { value: "Custom TTL" } });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.activeElement).toBe(region);
    expect(onGlobalEscape).not.toHaveBeenCalled();

    // Shortcuts continue to work directly from the neutral dock container after Escape.
    fireEvent.keyDown(region, { key: "1" });
    expect(screen.getByRole("button", { name: /Lazy on lookup/i })).toHaveAttribute(
      "aria-pressed",
      "true",
    );

    // Second Escape now reaches the global layer.
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onGlobalEscape).toHaveBeenCalledTimes(1);
  });

  it("supports All/Step view toggle, collapse/expand, and restores non-secret drafts across remount", () => {
    const { unmount } = render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_persist",
          toolCallId: null,
          questions: multiQuestions,
        }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "All" }));
    expect(screen.queryByRole("tablist")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /Lazy on lookup/i }));

    const secretInput = screen.getByPlaceholderText("Enter secret value...") as HTMLInputElement;
    fireEvent.change(secretInput, { target: { value: "top-secret" } });
    expect(secretInput.value).toBe("top-secret");

    fireEvent.click(screen.getByRole("button", { name: "Collapse question" }));
    expect(screen.getByRole("button", { name: "Expand question" })).toBeInTheDocument();
    unmount();

    render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_persist",
          toolCallId: null,
          questions: multiQuestions,
        }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Expand question" }));
    expect(screen.getByRole("button", { name: /Lazy on lookup/i })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(
      (screen.getByPlaceholderText("Enter secret value...") as HTMLInputElement).value,
    ).toBe("");
  });

  it("exposes WAI-ARIA tabpanel wiring, roving tabIndex, and moves focus between tabs on ArrowLeft/ArrowRight", () => {
    render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_aria",
          toolCallId: null,
          questions: multiQuestions,
        }}
      />,
    );

    const tabs = screen.getAllByRole("tab");
    const panel = screen.getByRole("tabpanel");
    expect(tabs[0]).toHaveAttribute("tabIndex", "0");
    expect(tabs[1]).toHaveAttribute("tabIndex", "-1");
    expect(tabs[0]).toHaveAttribute("aria-controls", panel.id);
    expect(panel).toHaveAttribute("aria-labelledby", tabs[0]!.id);

    tabs[0]!.focus();
    fireEvent.keyDown(tabs[0]!, { key: "ArrowRight" });
    expect(screen.getAllByRole("tab")[1]).toHaveAttribute("aria-selected", "true");
    expect(document.activeElement).toBe(screen.getAllByRole("tab")[1]);
    expect(screen.getByRole("tabpanel")).toHaveAttribute(
      "aria-labelledby",
      screen.getAllByRole("tab")[1]!.id,
    );
  });

  it("guards readOnly mode against digit shortcuts and disables Stop", () => {
    render(
      <QuestionDock
        threadId="thr_1"
        readOnly={true}
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_ro",
          toolCallId: null,
          questions: [singleQuestion],
        }}
      />,
    );

    const region = screen.getByRole("region", { name: "Blocking clarification question" });
    fireEvent.keyDown(region, { key: "1" });
    expect(screen.getByRole("button", { name: /Lazy on lookup/i })).toHaveAttribute(
      "aria-pressed",
      "false",
    );
    expect(screen.getByRole("button", { name: "Stop" })).toBeDisabled();
  });

  it("isolates approvalId swaps, ignores key repeats, and deduplicates rapid Mod+Enter submits", async () => {
    let resolveSubmit!: (value: { ok: true }) => void;
    answerQuestion.mockImplementationOnce(
      () => new Promise((resolve) => { resolveSubmit = resolve; }),
    );

    const { rerender } = render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_one",
          toolCallId: null,
          questions: [singleQuestion],
        }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: /Lazy on lookup/i }));
    rerender(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 2,
          approvalId: "apr_two",
          toolCallId: null,
          questions: [singleQuestion],
        }}
      />,
    );

    expect(loadStoredQuestionSession("thr_1:apr_two", [singleQuestion])?.drafts).toEqual({});

    const region = screen.getByRole("region", { name: "Blocking clarification question" });
    fireEvent.keyDown(region, { key: "1", repeat: true });
    expect(screen.getByRole("button", { name: /Lazy on lookup/i })).toHaveAttribute(
      "aria-pressed",
      "false",
    );

    fireEvent.keyDown(region, { key: "1" });
    await act(async () => {
      fireEvent.keyDown(region, { key: "Enter", metaKey: true, repeat: true });
    });
    expect(answerQuestion).not.toHaveBeenCalled();

    fireEvent.keyDown(region, { key: "Enter", metaKey: true });
    fireEvent.keyDown(region, { key: "Enter", metaKey: true });
    expect(answerQuestion).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveSubmit({ ok: true });
    });
  });

  it("isolates nested QueueBand keystrokes from QuestionDock shortcuts and submit", () => {
    mockActiveQueue = {
      revision: 1,
      paused: false,
      items: [{ text: "Follow up later", context: undefined }],
    };

    render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_queue",
          toolCallId: null,
          questions: [singleQuestion],
        }}
      />,
    );

    // Pre-select an option so any leaked Mod+Enter would otherwise submit immediately.
    fireEvent.click(screen.getByRole("button", { name: /60s sweep task/i }));

    const queueSection = screen.getByRole("region", { name: "Queued messages" });
    fireEvent.click(within(queueSection).getByRole("button", { name: /Next after this turn/i }));
    const editBtn = within(queueSection).getByRole("button", { name: /Edit/i });
    fireEvent.keyDown(editBtn, { key: "1" });
    expect(screen.getByRole("button", { name: /Lazy on lookup/i })).toHaveAttribute(
      "aria-pressed",
      "false",
    );

    fireEvent.click(editBtn);
    const textarea = within(queueSection).getByLabelText("Edit queued message");
    fireEvent.keyDown(textarea, { key: "Enter", metaKey: true });
    expect(answerQuestion).not.toHaveBeenCalled();
  });

  it("handles keyboard shortcuts, ignores IME composition, shows inline errors, and calls cancelTurn", async () => {
    answerQuestion.mockResolvedValueOnce({ ok: false, error: "Schema mismatch" });
    render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_kb",
          toolCallId: null,
          questions: multiQuestions,
        }}
      />,
    );

    const region = screen.getByRole("region", { name: "Blocking clarification question" });

    // IME composing ignores digit shortcut.
    fireEvent.keyDown(region, { key: "1", isComposing: true });
    expect(screen.getByRole("button", { name: /Lazy on lookup/i })).toHaveAttribute(
      "aria-pressed",
      "false",
    );

    // ArrowRight moves to Q2, digit 1 selects "read", ArrowLeft returns to Q1.
    fireEvent.keyDown(region, { key: "ArrowRight" });
    expect(screen.getAllByRole("tab")[1]).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(region, { key: "1" });
    expect(screen.getByRole("button", { name: /read/i })).toHaveAttribute("aria-pressed", "true");
    fireEvent.keyDown(region, { key: "ArrowLeft" });
    expect(screen.getAllByRole("tab")[0]).toHaveAttribute("aria-selected", "true");

    // Mod+Enter submits and surfaces inline error while preserving draft.
    await act(async () => {
      fireEvent.keyDown(region, { key: "Enter", metaKey: true });
    });
    expect(screen.getByRole("alert")).toHaveTextContent("Schema mismatch");

    // Editing clears the inline error.
    fireEvent.click(screen.getByRole("button", { name: /60s sweep task/i }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    // Stop calls cancelTurn.
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(cancelTurn).toHaveBeenCalledWith("thr_1");
  });

  it("advances on bare Enter inside input on non-final step without blind-submitting final step", () => {
    render(
      <QuestionDock
        threadId="thr_1"
        decision={{
          kind: "question",
          seq: 1,
          approvalId: "apr_enter",
          toolCallId: null,
          questions: [
            { id: "first", question: "First input", allow_other: true, allow_multiple: false, is_secret: false, options: [] },
            { id: "second", question: "Second input", allow_other: true, allow_multiple: false, is_secret: false, options: [] },
          ],
        }}
      />,
    );

    const firstInput = screen.getByLabelText("First input");
    fireEvent.change(firstInput, { target: { value: "alpha" } });
    fireEvent.keyDown(firstInput, { key: "Enter" });
    expect(screen.getAllByRole("tab")[1]).toHaveAttribute("aria-selected", "true");

    const secondInput = screen.getByLabelText("Second input");
    fireEvent.change(secondInput, { target: { value: "beta" } });
    fireEvent.keyDown(secondInput, { key: "Enter" });
    expect(answerQuestion).not.toHaveBeenCalled();
  });
});
