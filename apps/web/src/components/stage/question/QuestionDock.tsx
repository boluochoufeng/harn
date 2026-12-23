import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";
import {
  AlertCircle,
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronDown,
  ChevronUp,
  HelpCircle,
  Square,
} from "lucide-react";
import { InlineCodeText } from "@/components/ui/InlineCodeText";
import type { QuestionItem, ThreadId } from "@/generated/protocol";
import { ESCAPE_LAYER_POPOVER, useEscapeLayer } from "@/hooks/useEscapeLayer";
import { summarizeAutoWorkers } from "@/lib/workerThreads";
import type { ActiveDecision } from "@/state/timelineProjection";
import { useWorkbench } from "@/state/workbenchStore";
import { QueueBand } from "../QueueBand";
import {
  buildAnswerPayload,
  canSubmitQuestions,
  clearStoredQuestionSession,
  countAnsweredQuestions,
  countInvalidQuestions,
  countMissingRequiredQuestions,
  firstInvalidIndex,
  firstMissingRequiredIndex,
  firstUnansweredIndex,
  formatQuestionMeta,
  getQuestionDraft,
  isQuestionAnswered,
  loadStoredQuestionSession,
  saveStoredQuestionSession,
  selectPresetOption,
  setOtherText,
  toggleOtherOption,
  validateQuestionDraft,
  type QuestionDraftMap,
  type QuestionViewMode,
} from "./questionDraft";
import { QuestionOptionList } from "./QuestionOptionList";

/** Brief highlight window after choosing a single-select preset before advancing to the next question. */
const AUTO_ADVANCE_DELAY_MS = 150;

function isImeComposing(event: KeyboardEvent<HTMLElement>): boolean {
  return event.nativeEvent.isComposing || event.keyCode === 229;
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

export interface QuestionDockProps {
  threadId: ThreadId;
  decision: Extract<ActiveDecision, { kind: "question" }>;
  readOnly?: boolean;
}

/**
 * Bottom-docked adaptive single/multi-question prompt replacing the disabled composer.
 * Keys the inner component by thread and approval ID so stale state can never bleed across requests.
 */
export function QuestionDock(props: QuestionDockProps) {
  return (
    <QuestionDockInner
      key={`${props.threadId}:${props.decision.approvalId}`}
      {...props}
    />
  );
}

function QuestionDockInner({
  threadId,
  decision,
  readOnly = false,
}: QuestionDockProps) {
  const wb = useWorkbench();
  const { questions, approvalId } = decision;
  const sessionKey = `${threadId}:${approvalId}`;
  const baseId = useId();
  const dockRef = useRef<HTMLDivElement | null>(null);
  const stepBodyRef = useRef<HTMLDivElement | null>(null);
  const autoAdvanceTimerRef = useRef<number | null>(null);
  const submittedRef = useRef(false);
  const submittingRef = useRef(false);
  const mountedRef = useRef(true);
  const pendingFocusTargetRef = useRef<"dock" | "tab" | null>(null);

  const [drafts, setDrafts] = useState<QuestionDraftMap>(
    () => loadStoredQuestionSession(sessionKey, questions)?.drafts ?? {},
  );
  const [activeIndex, setActiveIndex] = useState<number>(
    () => loadStoredQuestionSession(sessionKey, questions)?.activeIndex ?? 0,
  );
  const [viewMode, setViewMode] = useState<QuestionViewMode>(
    () => loadStoredQuestionSession(sessionKey, questions)?.viewMode ?? "step",
  );
  const [collapsed, setCollapsed] = useState<boolean>(
    () => loadStoredQuestionSession(sessionKey, questions)?.collapsed ?? false,
  );
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [touchedIds, setTouchedIds] = useState<Record<string, boolean>>({});
  const [showRequiredErrors, setShowRequiredErrors] = useState(false);

  const clearAutoAdvance = useCallback(() => {
    if (autoAdvanceTimerRef.current !== null) {
      window.clearTimeout(autoAdvanceTimerRef.current);
      autoAdvanceTimerRef.current = null;
    }
  }, []);

  const captureFocusIntent = useCallback((target: "dock" | "tab") => {
    if (
      typeof document !== "undefined" &&
      dockRef.current &&
      document.activeElement &&
      dockRef.current.contains(document.activeElement)
    ) {
      pendingFocusTargetRef.current = target;
    }
  }, []);

  // Re-arm `mountedRef` inside effect body so React 19 StrictMode remounts behave accurately.
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearAutoAdvance();
    };
  }, [clearAutoAdvance]);

  useEffect(() => {
    if (submittedRef.current) return;
    saveStoredQuestionSession(sessionKey, questions, {
      drafts,
      activeIndex,
      viewMode,
      collapsed,
    });
  }, [sessionKey, questions, drafts, activeIndex, viewMode, collapsed]);

  // First Escape inside a question text input returns focus to the neutral dock container
  // so shortcuts keep working and a second Escape still falls through to global cancel.
  useEscapeLayer(true, ESCAPE_LAYER_POPOVER, () => {
    const active = typeof document !== "undefined" ? document.activeElement : null;
    if (
      dockRef.current &&
      active instanceof HTMLElement &&
      dockRef.current.contains(active) &&
      (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement)
    ) {
      dockRef.current.focus({ preventScroll: true });
      return true;
    }
    return false;
  });

  const safeIndex = Math.min(Math.max(0, activeIndex), Math.max(0, questions.length - 1));
  const isMulti = questions.length > 1;
  const currentQuestion = questions[safeIndex];
  const answeredCount = countAnsweredQuestions(questions, drafts);
  const allAnswered = questions.length > 0 && answeredCount === questions.length;
  const unansweredCount = Math.max(0, questions.length - answeredCount);
  const invalidCount = countInvalidQuestions(questions, drafts);
  const missingRequiredCount = countMissingRequiredQuestions(questions, drafts);
  const canSubmit = canSubmitQuestions(questions, drafts);
  const hasActiveQueue = Boolean(wb.activeQueue && wb.activeQueue.items.length > 0);

  const visibleFieldError = (question: QuestionItem): string | null => {
    const result = validateQuestionDraft(question, drafts[question.id]);
    if (result.state === "invalid") return result.error;
    if (
      result.state === "missing_required" &&
      (touchedIds[question.id] || showRequiredErrors)
    ) {
      return result.error;
    }
    return null;
  };

  useLayoutEffect(() => {
    const target = pendingFocusTargetRef.current;
    if (!target) return;
    pendingFocusTargetRef.current = null;
    if (target === "tab") {
      dockRef.current
        ?.querySelector<HTMLButtonElement>('[role="tablist"] [role="tab"][aria-selected="true"]')
        ?.focus({ preventScroll: true });
      return;
    }
    if (
      typeof document !== "undefined" &&
      (!document.activeElement ||
        document.activeElement === document.body ||
        !dockRef.current?.contains(document.activeElement))
    ) {
      dockRef.current?.focus({ preventScroll: true });
    }
  }, [safeIndex, viewMode, collapsed]);

  const goToIndex = useCallback(
    (index: number, focusTarget: "dock" | "tab" = "dock") => {
      clearAutoAdvance();
      captureFocusIntent(focusTarget);
      setActiveIndex(Math.min(Math.max(0, index), Math.max(0, questions.length - 1)));
    },
    [clearAutoAdvance, captureFocusIntent, questions.length],
  );

  const handleSelectPreset = useCallback(
    (question: QuestionItem, idx: number, label: string) => {
      clearAutoAdvance();
      setSubmitError(null);
      setDrafts((prev) => ({
        ...prev,
        [question.id]: selectPresetOption(
          question,
          getQuestionDraft(prev, question.id),
          label,
        ),
      }));

      // Advance only on single-select preset choices before the final question; never auto-submit.
      if (
        viewMode === "step" &&
        questions.length > 1 &&
        !question.allow_multiple &&
        idx < questions.length - 1
      ) {
        if (prefersReducedMotion()) {
          captureFocusIntent("dock");
          setActiveIndex(idx + 1);
        } else {
          autoAdvanceTimerRef.current = window.setTimeout(() => {
            autoAdvanceTimerRef.current = null;
            captureFocusIntent("dock");
            setActiveIndex((cur) => (cur === idx && idx + 1 < questions.length ? idx + 1 : cur));
          }, AUTO_ADVANCE_DELAY_MS);
        }
      }
    },
    [clearAutoAdvance, captureFocusIntent, viewMode, questions.length],
  );

  const handleToggleOther = useCallback(
    (question: QuestionItem) => {
      clearAutoAdvance();
      setSubmitError(null);
      setDrafts((prev) => ({
        ...prev,
        [question.id]: toggleOtherOption(question, getQuestionDraft(prev, question.id)),
      }));
    },
    [clearAutoAdvance],
  );

  const handleChangeOtherText = useCallback(
    (question: QuestionItem, text: string) => {
      clearAutoAdvance();
      setSubmitError(null);
      setDrafts((prev) => ({
        ...prev,
        [question.id]: setOtherText(question, getQuestionDraft(prev, question.id), text),
      }));
    },
    [clearAutoAdvance],
  );

  const handleSubmit = useCallback(async () => {
    if (submittingRef.current || readOnly) return;
    if (!canSubmitQuestions(questions, drafts)) {
      if (countInvalidQuestions(questions, drafts) > 0) {
        const target = firstInvalidIndex(questions, drafts);
        if (target >= 0) {
          captureFocusIntent("dock");
          setViewMode("step");
          goToIndex(target);
        }
      } else if (countMissingRequiredQuestions(questions, drafts) > 0) {
        setShowRequiredErrors(true);
        const target = firstMissingRequiredIndex(questions, drafts);
        if (target >= 0) {
          captureFocusIntent("dock");
          setViewMode("step");
          goToIndex(target);
        }
      }
      return;
    }
    const payload = buildAnswerPayload(questions, drafts);

    clearAutoAdvance();
    submittingRef.current = true;
    setSubmitError(null);
    setSubmitting(true);
    try {
      const result = await wb.answerQuestion(threadId, approvalId, payload);
      if (!result || result.ok) {
        submittedRef.current = true;
        clearStoredQuestionSession(sessionKey);
      } else if (mountedRef.current) {
        setSubmitError(result.error);
      }
    } finally {
      submittingRef.current = false;
      if (mountedRef.current) setSubmitting(false);
    }
  }, [
    readOnly,
    questions,
    drafts,
    clearAutoAdvance,
    captureFocusIntent,
    goToIndex,
    wb,
    threadId,
    approvalId,
    sessionKey,
  ]);

  const handleInputEnter = useCallback(
    (idx: number) => {
      // Advance to next question in step mode; never blind-submit on the last or single question.
      if (viewMode === "step" && questions.length > 1 && idx < questions.length - 1) {
        goToIndex(idx + 1);
      }
    },
    [viewMode, questions.length, goToIndex],
  );

  const handleInputModEnter = useCallback(() => {
    if (!readOnly && !submittingRef.current) {
      void handleSubmit();
    }
  }, [readOnly, handleSubmit]);

  const handleDockKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (isImeComposing(event) || submitting || collapsed) return;
    const mod = event.metaKey || event.ctrlKey;

    if (mod && event.key === "Enter") {
      event.preventDefault();
      if (!event.repeat && !readOnly) {
        void handleSubmit();
      }
      return;
    }

    const inTextInput =
      event.target instanceof HTMLElement && Boolean(event.target.closest("input, textarea"));
    if (inTextInput) return;

    if (!mod && !event.altKey && viewMode === "step" && currentQuestion) {
      if (event.key >= "1" && event.key <= "9") {
        if (readOnly || event.repeat) return;
        const optionIdx = Number(event.key) - 1;
        const opts = currentQuestion.options ?? [];
        if (optionIdx < opts.length) {
          event.preventDefault();
          handleSelectPreset(currentQuestion, safeIndex, opts[optionIdx]!.label);
          return;
        }
        if (currentQuestion.allow_other && opts.length > 0 && optionIdx === opts.length) {
          event.preventDefault();
          const willActivate = currentQuestion.allow_multiple
            ? !getQuestionDraft(drafts, currentQuestion.id).otherSelected
            : true;
          handleToggleOther(currentQuestion);
          if (willActivate && typeof window !== "undefined") {
            window.requestAnimationFrame(() => {
              dockRef.current
                ?.querySelector<HTMLInputElement>('input[aria-label="Other answer"]')
                ?.focus();
            });
          }
          return;
        }
      }

      if (isMulti && event.key === "ArrowLeft") {
        event.preventDefault();
        const inTablist = Boolean(document.activeElement?.closest('[role="tablist"]'));
        goToIndex(safeIndex - 1, inTablist ? "tab" : "dock");
        return;
      }

      if (isMulti && event.key === "ArrowRight") {
        event.preventDefault();
        const inTablist = Boolean(document.activeElement?.closest('[role="tablist"]'));
        goToIndex(safeIndex + 1, inTablist ? "tab" : "dock");
        return;
      }

      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        const buttons = Array.from(
          stepBodyRef.current?.querySelectorAll<HTMLButtonElement>(
            "button[data-question-option]:not(:disabled)",
          ) ?? [],
        );
        if (buttons.length === 0) return;
        event.preventDefault();
        const activeIdx = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const delta = event.key === "ArrowDown" ? 1 : -1;
        const nextIdx =
          activeIdx === -1
            ? delta > 0
              ? 0
              : buttons.length - 1
            : (activeIdx + delta + buttons.length) % buttons.length;
        buttons[nextIdx]?.focus();
      }
    }
  };

  const status = wb.activeThread?.id === threadId ? wb.activeThread.status : null;
  const stopTurn = status?.state === "needs_decision" && status.approval_id === approvalId
    ? status.turn_id : null;
  const stopButton = (
    <button
      type="button"
      disabled={readOnly || !stopTurn}
      onClick={() => {
        clearAutoAdvance();
        if (stopTurn) void wb.cancelTurn(threadId, stopTurn);
      }}
      title="Stop turn (Esc twice)"
      aria-label="Stop"
      className="inline-flex h-[30px] w-[30px] shrink-0 cursor-pointer items-center justify-center rounded-[8px] bg-[var(--harn-elevated-2)] transition-[background-color,transform] duration-100 hover:bg-[var(--harn-hover)] active:scale-95 disabled:cursor-not-allowed disabled:opacity-45"
      style={{
        border: "1px solid var(--harn-border-strong)",
        color: "var(--harn-fg)",
      }}
    >
      <Square size={10} fill="currentColor" />
    </button>
  );

  const allOptional = questions.length > 0 && questions.every((q) => q.required === false);
  const submitLabel = submitting
    ? "Submitting…"
    : allAnswered || !isMulti || (allOptional && answeredCount === 0)
      ? "Submit"
      : `Submit (${answeredCount}/${questions.length})`;

  const showStepNextPrimary =
    isMulti && viewMode === "step" && safeIndex < questions.length - 1;
  const maxShortcut = currentQuestion?.options?.length
    ? Math.min(9, currentQuestion.options.length + (currentQuestion.allow_other ? 1 : 0))
    : 0;
  const shortcutHint =
    viewMode === "step" && maxShortcut > 0
      ? maxShortcut === 1
        ? "1 to select · ⌘↵ to submit"
        : `1-${maxShortcut} to select · ⌘↵ to submit`
      : "⌘↵ to submit";

  const stepPromptId = `${baseId}-prompt-${safeIndex}`;
  const panelId = `${baseId}-panel`;

  return (
    <div className="harn-stage-gutter shrink-0 pb-4 pt-1">
      <div
        className="harn-stage-col flex flex-col overflow-hidden rounded-[14px]"
        style={{
          background: "var(--harn-composer-bg)",
          border: "1px solid var(--harn-decision-bd)",
          boxShadow: "var(--harn-composer-shadow)",
        }}
      >
        {/* Keep QueueBand outside QuestionDock's keyboard scope so editing queued prompts cannot trigger answers. */}
        {hasActiveQueue && wb.activeQueue && (
          <div className="px-3.5 pt-2.5">
            <QueueBand
              key={threadId}
              threadId={threadId}
              queue={wb.activeQueue}
              readOnly={readOnly}
              waitingForWorkers={
                summarizeAutoWorkers(wb.workerBatches?.[threadId]).hasWaitingAutoWorkers
              }
            />
          </div>
        )}

        <div
          ref={dockRef}
          role="region"
          aria-label="Blocking clarification question"
          tabIndex={-1}
          onKeyDown={handleDockKeyDown}
          className="flex flex-col outline-none"
        >
          {collapsed ? (
            <div className="flex h-[40px] items-center justify-between gap-2 px-3.5">
              <div className="flex min-w-0 items-center gap-2 text-[13px]">
                <HelpCircle
                  size={14}
                  className="shrink-0"
                  style={{ color: "var(--harn-decision-fg)" }}
                  aria-hidden="true"
                />
                <span className="font-semibold" style={{ color: "var(--harn-decision-fg)" }}>
                  Clarification needed
                </span>
                {questions.length > 0 && (
                  <span
                    className="harn-mono truncate text-[12px] tabular-nums"
                    style={{
                      color:
                        allAnswered && invalidCount === 0
                          ? "var(--harn-ready-fg)"
                          : "var(--harn-fg-muted)",
                    }}
                  >
                    {answeredCount}/{questions.length} answered
                  </span>
                )}
              </div>
              <div className="flex shrink-0 items-center gap-1.5">
                {stopButton}
                <button
                  type="button"
                  onClick={() => {
                    captureFocusIntent("dock");
                    setCollapsed(false);
                  }}
                  aria-label="Expand question"
                  className="inline-flex h-[30px] cursor-pointer items-center gap-1 rounded-[8px] px-2.5 text-[12.5px] font-medium transition-[background-color] duration-150 hover:bg-[var(--harn-hover)]"
                  style={{
                    border: "1px solid var(--harn-border-strong)",
                    color: "var(--harn-fg)",
                  }}
                >
                  <ChevronUp size={13} />
                  <span>Expand</span>
                </button>
              </div>
            </div>
          ) : (
            <>
              <div className="flex items-center justify-between gap-2 px-3.5 py-2.5">
                <div className="flex min-w-0 items-center gap-2">
                  <HelpCircle
                    size={14}
                    className="shrink-0"
                    style={{ color: "var(--harn-decision-fg)" }}
                    aria-hidden="true"
                  />
                  <span
                    className="shrink-0 text-[13px] font-semibold"
                    style={{ color: "var(--harn-decision-fg)" }}
                  >
                    Clarification needed
                  </span>
                  {!isMulti && currentQuestion?.header && (
                    <>
                      <span style={{ color: "var(--harn-fg-muted)" }} aria-hidden="true">
                        ·
                      </span>
                      <span
                        className="truncate text-[12.5px] font-medium"
                        style={{ color: "var(--harn-fg-2)" }}
                      >
                        {currentQuestion.header}
                      </span>
                    </>
                  )}
                  {isMulti && (
                    <span className="flex min-w-0 items-center gap-2 text-[12px] tabular-nums">
                      {viewMode === "step" && (
                        <span
                          className="harn-mono shrink-0"
                          style={{ color: "var(--harn-fg-2)" }}
                        >
                          {safeIndex + 1} / {questions.length}
                        </span>
                      )}
                      <span
                        className="truncate"
                        style={{
                          color:
                            allAnswered && invalidCount === 0
                              ? "var(--harn-ready-fg)"
                              : "var(--harn-fg-muted)",
                        }}
                      >
                        {answeredCount} of {questions.length} answered
                      </span>
                    </span>
                  )}
                </div>

                <div className="flex shrink-0 items-center gap-1">
                  {isMulti && (
                    <button
                      type="button"
                      aria-pressed={viewMode === "all"}
                      title={
                        viewMode === "step"
                          ? "Show all questions"
                          : "Step through one by one"
                      }
                      onClick={() => {
                        clearAutoAdvance();
                        captureFocusIntent("dock");
                        setViewMode((prev) => (prev === "step" ? "all" : "step"));
                      }}
                      className={`h-6 cursor-pointer rounded-[6px] px-2 text-[12px] font-medium transition-[background-color,color] duration-150 ${
                        viewMode === "all"
                          ? "bg-[var(--harn-active)] text-[var(--harn-fg)]"
                          : "bg-transparent text-[var(--harn-fg-2)] hover:bg-[var(--harn-hover)]"
                      }`}
                    >
                      {viewMode === "step" ? "All" : "Step"}
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => {
                      clearAutoAdvance();
                      captureFocusIntent("dock");
                      setCollapsed(true);
                    }}
                    aria-label="Collapse question"
                    title="Collapse to see more conversation"
                    className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-[6px] transition-[background-color] duration-150 hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg-muted)" }}
                  >
                    <ChevronDown size={14} />
                  </button>
                </div>
              </div>

              {decision.message && decision.message.trim().length > 0 && (
                <p
                  className="m-0 px-3.5 pb-2 text-[12.5px] leading-[18px]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  <InlineCodeText text={decision.message} compact />
                </p>
              )}

              {isMulti && viewMode === "step" && (
                <div
                  role="tablist"
                  aria-label="Questions"
                  className="harn-scroll flex items-center gap-1 overflow-x-auto border-b px-3"
                  style={{ borderColor: "var(--harn-border)" }}
                >
                  {questions.map((q, idx) => {
                    const active = idx === safeIndex;
                    const validation = validateQuestionDraft(q, drafts[q.id]);
                    const hasError = Boolean(visibleFieldError(q));
                    const isInvalid = validation.state === "invalid";
                    const answered = isQuestionAnswered(q, drafts[q.id]);
                    const label = q.header?.trim() || `Q${idx + 1}`;
                    return (
                      <button
                        key={q.id}
                        id={`${baseId}-tab-${idx}`}
                        type="button"
                        role="tab"
                        aria-selected={active}
                        aria-controls={panelId}
                        tabIndex={active ? 0 : -1}
                        onClick={() => goToIndex(idx)}
                        className="inline-flex shrink-0 cursor-pointer items-center gap-1.5 border-b-2 px-2 py-1.5 text-[12.5px] transition-[color,border-color,background-color] duration-150 hover:bg-[var(--harn-hover)]"
                        style={{
                          borderColor: active
                            ? hasError
                              ? "var(--harn-error)"
                              : "var(--harn-decision)"
                            : "transparent",
                          color: hasError
                            ? "var(--harn-error-fg)"
                            : active
                              ? "var(--harn-fg)"
                              : "var(--harn-fg-2)",
                          fontWeight: active ? 500 : 400,
                        }}
                      >
                        {hasError ? (
                          <AlertCircle
                            size={11}
                            strokeWidth={2.5}
                            className="shrink-0"
                            style={{ color: "var(--harn-error-fg)" }}
                            aria-label={isInvalid ? "Invalid" : "Required"}
                          />
                        ) : answered ? (
                          <Check
                            size={11}
                            strokeWidth={2.6}
                            className="shrink-0"
                            style={{ color: "var(--harn-ready-fg)" }}
                            aria-hidden="true"
                          />
                        ) : (
                          <span
                            className="harn-mono shrink-0 text-[11px] tabular-nums"
                            style={{ color: "var(--harn-fg-muted)" }}
                            aria-hidden="true"
                          >
                            {idx + 1}.
                          </span>
                        )}
                        <span className="max-w-[160px] truncate">{label}</span>
                        {q.required === true && !answered && !hasError && (
                          <>
                            <span
                              className="shrink-0 text-[11px]"
                              style={{ color: "var(--harn-decision-fg)" }}
                              aria-hidden="true"
                            >
                              *
                            </span>
                            <span className="sr-only"> (required)</span>
                          </>
                        )}
                      </button>
                    );
                  })}
                </div>
              )}

              {questions.length > 0 && viewMode === "step" && currentQuestion && (
                <div
                  ref={stepBodyRef}
                  id={panelId}
                  role={isMulti ? "tabpanel" : undefined}
                  aria-labelledby={isMulti ? `${baseId}-tab-${safeIndex}` : undefined}
                  className="harn-scroll flex max-h-[42vh] flex-col gap-2.5 overflow-y-auto px-3.5 py-3"
                >
                  <div
                    id={stepPromptId}
                    className="text-[14px] leading-[21px]"
                    style={{ color: "var(--harn-fg)" }}
                  >
                    <InlineCodeText text={currentQuestion.question} />
                  </div>
                  <QuestionOptionList
                    key={currentQuestion.id}
                    question={currentQuestion}
                    draft={getQuestionDraft(drafts, currentQuestion.id)}
                    promptId={stepPromptId}
                    metaText={formatQuestionMeta(currentQuestion)}
                    error={visibleFieldError(currentQuestion)}
                    errorId={`${baseId}-err-${safeIndex}`}
                    disabled={submitting || readOnly}
                    showShortcutHints={true}
                    onSelectPreset={(label) =>
                      handleSelectPreset(currentQuestion, safeIndex, label)
                    }
                    onToggleOther={() => handleToggleOther(currentQuestion)}
                    onChangeOtherText={(text) => handleChangeOtherText(currentQuestion, text)}
                    onInputBlur={() =>
                      setTouchedIds((prev) =>
                        prev[currentQuestion.id] ? prev : { ...prev, [currentQuestion.id]: true },
                      )
                    }
                    onInputEnter={() => handleInputEnter(safeIndex)}
                    onInputModEnter={handleInputModEnter}
                  />
                </div>
              )}

              {isMulti && viewMode === "all" && (
                <div
                  className="harn-scroll flex max-h-[48vh] flex-col divide-y overflow-y-auto px-3.5 py-2"
                  style={{ borderColor: "var(--harn-border)" }}
                >
                  {questions.map((q, idx) => {
                    const validation = validateQuestionDraft(q, drafts[q.id]);
                    const hasError = Boolean(visibleFieldError(q));
                    const isInvalid = validation.state === "invalid";
                    const answered = isQuestionAnswered(q, drafts[q.id]);
                    const itemPromptId = `${baseId}-all-prompt-${idx}`;
                    return (
                      <section
                        key={q.id}
                        className="flex flex-col gap-2 py-3 first:pt-1.5 last:pb-1.5"
                        style={{ borderColor: "var(--harn-border)" }}
                      >
                        <div className="flex items-center gap-1.5 text-[12px]">
                          <span
                            className="harn-mono tabular-nums"
                            style={{ color: "var(--harn-fg-muted)" }}
                          >
                            {idx + 1}.
                          </span>
                          {q.header && (
                            <span
                              className="font-semibold"
                              style={{ color: hasError ? "var(--harn-error-fg)" : "var(--harn-fg-2)" }}
                            >
                              {q.header}
                            </span>
                          )}
                          {hasError ? (
                            <AlertCircle
                              size={12}
                              strokeWidth={2.5}
                              style={{ color: "var(--harn-error-fg)" }}
                              aria-label={isInvalid ? "Invalid" : "Required"}
                            />
                          ) : answered ? (
                            <Check
                              size={12}
                              strokeWidth={2.6}
                              style={{ color: "var(--harn-ready-fg)" }}
                              aria-label="Answered"
                            />
                          ) : null}
                        </div>
                        <div
                          id={itemPromptId}
                          className="text-[14px] leading-[21px]"
                          style={{ color: "var(--harn-fg)" }}
                        >
                          <InlineCodeText text={q.question} />
                        </div>
                        <QuestionOptionList
                          question={q}
                          draft={getQuestionDraft(drafts, q.id)}
                          promptId={itemPromptId}
                          metaText={formatQuestionMeta(q)}
                          error={visibleFieldError(q)}
                          errorId={`${baseId}-all-err-${idx}`}
                          disabled={submitting || readOnly}
                          showShortcutHints={false}
                          onSelectPreset={(label) => handleSelectPreset(q, idx, label)}
                          onToggleOther={() => handleToggleOther(q)}
                          onChangeOtherText={(text) => handleChangeOtherText(q, text)}
                          onInputBlur={() =>
                            setTouchedIds((prev) => (prev[q.id] ? prev : { ...prev, [q.id]: true }))
                          }
                          onInputEnter={() => handleInputEnter(idx)}
                          onInputModEnter={handleInputModEnter}
                        />
                      </section>
                    );
                  })}
                </div>
              )}

              {submitError && (
                <div
                  role="alert"
                  className="mx-3.5 mb-2 rounded-[7px] px-2.5 py-1.5 text-[12px]"
                  style={{
                    background: "var(--harn-error-bg)",
                    border: "1px solid var(--harn-error-bd)",
                    color: "var(--harn-error-fg)",
                  }}
                >
                  {submitError}
                </div>
              )}

              <div
                className="flex items-center justify-between gap-2 border-t px-3.5 py-2.5"
                style={{ borderColor: "var(--harn-border)" }}
              >
                <div className="flex min-w-0 items-center gap-2">
                  {stopButton}
                  {isMulti && viewMode === "step" ? (
                    <button
                      type="button"
                      disabled={safeIndex === 0 || submitting}
                      onClick={() => goToIndex(safeIndex - 1)}
                      className="inline-flex h-[30px] cursor-pointer items-center gap-1 rounded-[7px] px-2.5 text-[12.5px] font-medium transition-[background-color,opacity] duration-150 hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-40"
                      style={{ color: "var(--harn-fg-2)" }}
                    >
                      <ArrowLeft size={13} />
                      <span>Back</span>
                    </button>
                  ) : (
                    <span
                      className="hidden truncate text-[11.5px] sm:inline"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      {shortcutHint}
                    </span>
                  )}
                </div>

                <div className="flex shrink-0 items-center gap-2">
                  {invalidCount > 0 ? (
                    <button
                      type="button"
                      onClick={() => {
                        const target = firstInvalidIndex(questions, drafts);
                        if (target >= 0) {
                          captureFocusIntent("dock");
                          setViewMode("step");
                          goToIndex(target);
                        }
                      }}
                      className="cursor-pointer rounded-[6px] px-1.5 py-1 text-[12px] font-medium tabular-nums transition-[background-color] duration-150 hover:bg-[var(--harn-hover)]"
                      style={{ color: "var(--harn-error-fg)" }}
                    >
                      {invalidCount} invalid
                    </button>
                  ) : missingRequiredCount > 0 ? (
                    <button
                      type="button"
                      onClick={() => {
                        setShowRequiredErrors(true);
                        const target = firstMissingRequiredIndex(questions, drafts);
                        if (target >= 0) {
                          captureFocusIntent("dock");
                          setViewMode("step");
                          goToIndex(target);
                        }
                      }}
                      className="cursor-pointer rounded-[6px] px-1.5 py-1 text-[12px] font-medium tabular-nums transition-[background-color] duration-150 hover:bg-[var(--harn-hover)]"
                      style={{ color: "var(--harn-decision-fg)" }}
                    >
                      {missingRequiredCount} required
                    </button>
                  ) : (
                    isMulti &&
                    !allAnswered &&
                    (safeIndex === questions.length - 1 || viewMode === "all") && (
                      <button
                        type="button"
                        onClick={() => {
                          const target = firstUnansweredIndex(questions, drafts);
                          if (target >= 0) {
                            captureFocusIntent("dock");
                            setViewMode("step");
                            goToIndex(target);
                          }
                        }}
                        className="cursor-pointer rounded-[6px] px-1.5 py-1 text-[12px] font-medium tabular-nums transition-[background-color] duration-150 hover:bg-[var(--harn-hover)]"
                        style={{ color: "var(--harn-decision-fg)" }}
                      >
                        {unansweredCount} unanswered
                      </button>
                    )
                  )}

                  {showStepNextPrimary ? (
                    allAnswered && canSubmit ? (
                      <>
                        <button
                          type="button"
                          disabled={submitting}
                          onClick={() => goToIndex(safeIndex + 1)}
                          className="inline-flex h-[30px] cursor-pointer items-center gap-1 rounded-[7px] px-2.5 text-[12.5px] font-medium transition-[background-color,opacity] duration-150 hover:bg-[var(--harn-hover)] disabled:opacity-45"
                          style={{
                            border: "1px solid var(--harn-border-strong)",
                            color: "var(--harn-fg)",
                          }}
                        >
                          <span>Next</span>
                          <ArrowRight size={13} />
                        </button>
                        <button
                          type="button"
                          disabled={submitting || !canSubmit || readOnly}
                          onClick={() => void handleSubmit()}
                          className="inline-flex h-[30px] cursor-pointer items-center rounded-[7px] px-3 text-[13px] font-medium transition-[opacity] duration-150 hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-45"
                          style={{
                            background: "var(--harn-ink-bg)",
                            color: "var(--harn-ink-fg)",
                          }}
                        >
                          {submitLabel}
                        </button>
                      </>
                    ) : (
                      <>
                        {canSubmit && (
                          <button
                            type="button"
                            disabled={submitting || !canSubmit || readOnly}
                            onClick={() => void handleSubmit()}
                            className="inline-flex h-[30px] cursor-pointer items-center rounded-[7px] px-2.5 text-[12.5px] font-medium tabular-nums transition-[background-color,opacity] duration-150 hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-45"
                            style={{
                              border: "1px solid var(--harn-border-strong)",
                              color: "var(--harn-fg)",
                            }}
                          >
                            {submitLabel}
                          </button>
                        )}
                        <button
                          type="button"
                          disabled={submitting}
                          onClick={() => goToIndex(safeIndex + 1)}
                          className="inline-flex h-[30px] cursor-pointer items-center gap-1 rounded-[7px] px-3 text-[13px] font-medium transition-[opacity] duration-150 hover:opacity-90 disabled:opacity-45"
                          style={{
                            background: "var(--harn-ink-bg)",
                            color: "var(--harn-ink-fg)",
                          }}
                        >
                          <span>Next</span>
                          <ArrowRight size={13} />
                        </button>
                      </>
                    )
                  ) : (
                    <button
                      type="button"
                      disabled={submitting || !canSubmit || readOnly}
                      onClick={() => void handleSubmit()}
                      className="inline-flex h-[30px] cursor-pointer items-center rounded-[7px] px-3 text-[13px] font-medium tabular-nums transition-[opacity] duration-150 hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-45"
                      style={{
                        background: "var(--harn-ink-bg)",
                        color: "var(--harn-ink-fg)",
                      }}
                    >
                      {submitLabel}
                    </button>
                  )}
                </div>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
