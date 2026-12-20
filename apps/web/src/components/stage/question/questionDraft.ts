import type { QuestionConstraint, QuestionItem } from "@/generated/protocol";

/**
 * Per-question draft keeping preset option selections decoupled from custom "Other" text.
 */
export interface QuestionAnswerDraft {
  selected: string[];
  otherSelected: boolean;
  otherText: string;
}

export type QuestionDraftMap = Record<string, QuestionAnswerDraft>;

export type QuestionViewMode = "step" | "all";

export type QuestionValidationResult =
  | { state: "valid" }
  | { state: "missing_required"; error: string }
  | { state: "invalid"; error: string };

export interface StoredQuestionSession {
  drafts: QuestionDraftMap;
  activeIndex: number;
  viewMode: QuestionViewMode;
  collapsed: boolean;
}

/** Maximum number of in-memory question drafts retained across thread switches. */
const MAX_STORED_SESSIONS = 32;

/** Signed 64-bit integer bounds matching Rust's `i64::from_str` in ACP validation. */
const I64_MIN = -9223372036854775808n;
const I64_MAX = 9223372036854775807n;

/** Decimal float syntax accepted by Rust's `f64::from_str` (rejecting JS hex/binary/octal literals). */
const DECIMAL_NUMBER_RE = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/;

const storedSessions = new Map<string, StoredQuestionSession>();

export function emptyDraft(): QuestionAnswerDraft {
  return { selected: [], otherSelected: false, otherText: "" };
}

export function getQuestionDraft(drafts: QuestionDraftMap, id: string): QuestionAnswerDraft {
  return drafts[id] ?? emptyDraft();
}

export function unicodeCharCount(text: string, preserveWhitespace = false): number {
  if (text.trim().length === 0) return 0;
  return Array.from(preserveWhitespace ? text : text.trim()).length;
}

export function selectPresetOption(
  question: QuestionItem,
  draft: QuestionAnswerDraft,
  label: string,
): QuestionAnswerDraft {
  if (!question.allow_multiple) {
    // Preserve `otherText` untouched so switching between preset and Other never loses or copies text.
    return { ...draft, selected: [label], otherSelected: false };
  }
  const exists = draft.selected.includes(label);
  const selected = exists
    ? draft.selected.filter((item) => item !== label)
    : [...draft.selected, label];
  return { ...draft, selected };
}

export function toggleOtherOption(
  question: QuestionItem,
  draft: QuestionAnswerDraft,
): QuestionAnswerDraft {
  if (!question.allow_multiple) {
    return { ...draft, selected: [], otherSelected: true };
  }
  return { ...draft, otherSelected: !draft.otherSelected };
}

export function setOtherText(
  question: QuestionItem,
  draft: QuestionAnswerDraft,
  text: string,
): QuestionAnswerDraft {
  const hasOptions = Boolean(question.options && question.options.length > 0);
  if (!hasOptions) {
    return { ...draft, otherText: text };
  }
  if (!question.allow_multiple) {
    return { ...draft, selected: [], otherSelected: true, otherText: text };
  }
  return { ...draft, otherSelected: true, otherText: text };
}

export function isQuestionAnswered(
  question: QuestionItem,
  draft: QuestionAnswerDraft | undefined,
): boolean {
  if (!draft) return false;
  const hasOptions = Boolean(question.options && question.options.length > 0);
  const hasOtherValue = draft.otherText.trim().length > 0;
  if (!hasOptions) {
    return hasOtherValue;
  }
  if (!question.allow_multiple) {
    return draft.otherSelected ? hasOtherValue : draft.selected.length > 0;
  }
  return draft.selected.length > 0 || (draft.otherSelected && hasOtherValue);
}

export function countAnsweredQuestions(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): number {
  let count = 0;
  for (const q of questions) {
    if (isQuestionAnswered(q, drafts[q.id])) count += 1;
  }
  return count;
}

export function firstUnansweredIndex(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): number {
  return questions.findIndex((q) => !isQuestionAnswered(q, drafts[q.id]));
}

export function buildAnswerPayload(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): Record<string, string[]> {
  const payload: Record<string, string[]> = {};
  for (const q of questions) {
    const draft = drafts[q.id];
    if (!draft) continue;
    const hasOptions = Boolean(q.options && q.options.length > 0);
    // Preserve leading/trailing whitespace on non-blank secret values while omitting blank inputs.
    const otherValue = q.is_secret ? draft.otherText : draft.otherText.trim();
    const hasValue = draft.otherText.trim().length > 0;

    if (!hasOptions) {
      if (hasValue) payload[q.id] = [otherValue];
      continue;
    }

    if (!q.allow_multiple) {
      if (draft.otherSelected) {
        if (hasValue) payload[q.id] = [otherValue];
      } else if (draft.selected[0] !== undefined) {
        payload[q.id] = [draft.selected[0]];
      }
      continue;
    }

    const values = [...draft.selected];
    if (draft.otherSelected && hasValue && !values.includes(otherValue)) {
      values.push(otherValue);
    }
    if (values.length > 0) payload[q.id] = values;
  }
  return payload;
}

function formatRangeLabel(
  noun: string,
  min: number | null | undefined,
  max: number | null | undefined,
): string {
  if (min != null && max != null) {
    return min === max ? `${noun} (${min})` : `${noun} (${min}–${max})`;
  }
  if (min != null) return `${noun} (>= ${min})`;
  if (max != null) return `${noun} (<= ${max})`;
  return noun;
}

function formatConstraintHint(constraint: QuestionConstraint): string {
  switch (constraint.kind) {
    case "text": {
      const { min_length: min, max_length: max } = constraint;
      if (min != null && max != null) {
        return min === max
          ? `${min} character${min === 1 ? "" : "s"}`
          : `${min}–${max} characters`;
      }
      if (min != null) return `At least ${min} character${min === 1 ? "" : "s"}`;
      if (max != null) return `Up to ${max} character${max === 1 ? "" : "s"}`;
      return "Text";
    }
    case "integer":
      return formatRangeLabel("Integer", constraint.min, constraint.max);
    case "number":
      return formatRangeLabel("Number", constraint.min, constraint.max);
    case "selection": {
      const { min_items: min, max_items: max } = constraint;
      if (min != null && max != null) {
        return min === max
          ? `Select ${min} option${min === 1 ? "" : "s"}`
          : `Select ${min}–${max} options`;
      }
      if (min != null) return `Select at least ${min} option${min === 1 ? "" : "s"}`;
      if (max != null) return `Select up to ${max} option${max === 1 ? "" : "s"}`;
      return "Select all that apply";
    }
  }
}

export function formatQuestionMeta(question: QuestionItem): string | null {
  const parts: string[] = [];
  if (question.required === true) parts.push("Required");
  else if (question.required === false) parts.push("Optional");

  if (question.constraint) {
    parts.push(formatConstraintHint(question.constraint));
  } else if (question.allow_multiple) {
    parts.push("Select all that apply");
  }

  return parts.length > 0 ? parts.join(" · ") : null;
}

function validateConstraint(
  constraint: QuestionConstraint,
  rawText: string,
  values: string[],
  isSecret: boolean,
): QuestionValidationResult {
  const trimmed = rawText.trim();
  switch (constraint.kind) {
    case "text": {
      const len = unicodeCharCount(rawText, isSecret);
      const { min_length: min, max_length: max } = constraint;
      if (min != null && max != null && min === max && len !== min) {
        return {
          state: "invalid",
          error: `Enter exactly ${min} character${min === 1 ? "" : "s"}.`,
        };
      }
      if (min != null && len < min) {
        return {
          state: "invalid",
          error: `Enter at least ${min} character${min === 1 ? "" : "s"}.`,
        };
      }
      if (max != null && len > max) {
        return {
          state: "invalid",
          error: `Enter at most ${max} character${max === 1 ? "" : "s"}.`,
        };
      }
      return { state: "valid" };
    }
    case "integer": {
      if (!/^[+-]?\d+$/.test(trimmed)) {
        return { state: "invalid", error: "Enter a whole number." };
      }
      const parsed = BigInt(trimmed);
      const rawMin = constraint.min != null ? BigInt(Math.trunc(constraint.min)) : null;
      const rawMax = constraint.max != null ? BigInt(Math.trunc(constraint.max)) : null;
      const min = rawMin !== null && rawMin > I64_MIN ? rawMin : I64_MIN;
      const max = rawMax !== null && rawMax < I64_MAX ? rawMax : I64_MAX;
      if (parsed < min || parsed > max) {
        const belowExplicit = rawMin !== null && parsed < rawMin && rawMin >= I64_MIN;
        const aboveExplicit = rawMax !== null && parsed > rawMax && rawMax <= I64_MAX;
        if (!belowExplicit && !aboveExplicit) {
          return { state: "invalid", error: "Enter a 64-bit whole number." };
        }
        if (rawMin !== null && rawMax !== null && rawMin >= I64_MIN && rawMax <= I64_MAX) {
          return {
            state: "invalid",
            error: `Enter an integer between ${min} and ${max}.`,
          };
        }
        return {
          state: "invalid",
          error: belowExplicit
            ? `Enter an integer of at least ${min}.`
            : `Enter an integer of at most ${max}.`,
        };
      }
      return { state: "valid" };
    }
    case "number": {
      if (!DECIMAL_NUMBER_RE.test(trimmed)) {
        return { state: "invalid", error: "Enter a valid number." };
      }
      const parsed = Number(trimmed);
      if (!Number.isFinite(parsed)) {
        return { state: "invalid", error: "Enter a valid number." };
      }
      const { min, max } = constraint;
      if ((min != null && parsed < min) || (max != null && parsed > max)) {
        if (min != null && max != null) {
          return {
            state: "invalid",
            error: `Enter a number between ${min} and ${max}.`,
          };
        }
        return {
          state: "invalid",
          error:
            min != null
              ? `Enter a number of at least ${min}.`
              : `Enter a number of at most ${max}.`,
        };
      }
      return { state: "valid" };
    }
    case "selection": {
      const count = values.length;
      const { min_items: min, max_items: max } = constraint;
      if (min != null && max != null && min === max && count !== min) {
        return {
          state: "invalid",
          error: `Select exactly ${min} option${min === 1 ? "" : "s"}.`,
        };
      }
      if (min != null && count < min) {
        return {
          state: "invalid",
          error: `Select at least ${min} option${min === 1 ? "" : "s"}.`,
        };
      }
      if (max != null && count > max) {
        return {
          state: "invalid",
          error: `Select at most ${max} option${max === 1 ? "" : "s"}.`,
        };
      }
      return { state: "valid" };
    }
  }
}

export function validateQuestionDraft(
  question: QuestionItem,
  draft: QuestionAnswerDraft | undefined,
): QuestionValidationResult {
  const hasOptions = Boolean(question.options && question.options.length > 0);
  const rawText = draft?.otherText ?? "";
  const values = draft ? (buildAnswerPayload([question], { [question.id]: draft })[question.id] ?? []) : [];
  const empty = hasOptions
    ? values.length === 0 || (question.required === true && values.some((v) => v.trim().length === 0))
    : !isQuestionAnswered(question, draft);

  if (empty) {
    return question.required === true
      ? { state: "missing_required", error: "This field is required." }
      : { state: "valid" };
  }

  if (!question.constraint) {
    return { state: "valid" };
  }

  if (hasOptions && question.constraint.kind !== "selection") {
    if (!draft?.otherSelected) return { state: "valid" };
    return validateConstraint(question.constraint, rawText, values, question.is_secret);
  }

  return validateConstraint(question.constraint, rawText, values, question.is_secret);
}

export function countInvalidQuestions(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): number {
  return questions.filter((q) => validateQuestionDraft(q, drafts[q.id]).state === "invalid").length;
}

export function firstInvalidIndex(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): number {
  return questions.findIndex((q) => validateQuestionDraft(q, drafts[q.id]).state === "invalid");
}

export function countMissingRequiredQuestions(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): number {
  return questions.filter((q) => validateQuestionDraft(q, drafts[q.id]).state === "missing_required")
    .length;
}

export function firstMissingRequiredIndex(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): number {
  return questions.findIndex(
    (q) => validateQuestionDraft(q, drafts[q.id]).state === "missing_required",
  );
}

export function canSubmitQuestions(
  questions: QuestionItem[],
  drafts: QuestionDraftMap,
): boolean {
  if (questions.length === 0) return false;
  if (countInvalidQuestions(questions, drafts) > 0) return false;
  if (questions.some((q) => q.required === true)) {
    return countMissingRequiredQuestions(questions, drafts) === 0;
  }
  if (questions.every((q) => q.required === false)) {
    return true;
  }
  return countAnsweredQuestions(questions, drafts) > 0;
}

export function usesCompactOptionLayout(question: QuestionItem): boolean {
  const opts = question.options ?? [];
  return (
    opts.length > 0 &&
    opts.length <= 3 &&
    !question.allow_other &&
    opts.every((opt) => !opt.description)
  );
}

export function loadStoredQuestionSession(
  approvalId: string,
  questions: QuestionItem[],
): StoredQuestionSession | null {
  const existing = storedSessions.get(approvalId);
  if (!existing) return null;
  const maxIndex = Math.max(0, questions.length - 1);
  const clampedIndex = Math.min(Math.max(0, existing.activeIndex), maxIndex);
  const clonedDrafts: QuestionDraftMap = {};
  for (const [key, entry] of Object.entries(existing.drafts)) {
    clonedDrafts[key] = {
      selected: [...entry.selected],
      otherSelected: entry.otherSelected,
      otherText: entry.otherText,
    };
  }
  return {
    drafts: clonedDrafts,
    activeIndex: clampedIndex,
    viewMode: existing.viewMode,
    collapsed: existing.collapsed,
  };
}

export function saveStoredQuestionSession(
  approvalId: string,
  questions: QuestionItem[],
  session: StoredQuestionSession,
): void {
  const secretIds = new Set(questions.filter((q) => q.is_secret).map((q) => q.id));
  const sanitizedDrafts: QuestionDraftMap = {};
  for (const [key, entry] of Object.entries(session.drafts)) {
    // Never retain secret inputs in cross-thread memory cache.
    if (secretIds.has(key)) continue;
    sanitizedDrafts[key] = {
      selected: [...entry.selected],
      otherSelected: entry.otherSelected,
      otherText: entry.otherText,
    };
  }

  if (!storedSessions.has(approvalId) && storedSessions.size >= MAX_STORED_SESSIONS) {
    const oldestKey = storedSessions.keys().next().value;
    if (oldestKey !== undefined) storedSessions.delete(oldestKey);
  }

  storedSessions.set(approvalId, {
    drafts: sanitizedDrafts,
    activeIndex: session.activeIndex,
    viewMode: session.viewMode,
    collapsed: session.collapsed,
  });
}

export function clearStoredQuestionSession(approvalId: string): void {
  storedSessions.delete(approvalId);
}

export function resetStoredQuestionSessionsForTest(): void {
  storedSessions.clear();
}
