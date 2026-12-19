import type { QuestionItem } from "@/generated/protocol";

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

export interface StoredQuestionSession {
  drafts: QuestionDraftMap;
  activeIndex: number;
  viewMode: QuestionViewMode;
  collapsed: boolean;
}

/** Maximum number of in-memory question drafts retained across thread switches. */
const MAX_STORED_SESSIONS = 32;

const storedSessions = new Map<string, StoredQuestionSession>();

export function emptyDraft(): QuestionAnswerDraft {
  return { selected: [], otherSelected: false, otherText: "" };
}

export function getQuestionDraft(drafts: QuestionDraftMap, id: string): QuestionAnswerDraft {
  return drafts[id] ?? emptyDraft();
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
  const otherValue = question.is_secret ? draft.otherText : draft.otherText.trim();
  if (!hasOptions) {
    return otherValue.length > 0;
  }
  if (!question.allow_multiple) {
    return draft.otherSelected
      ? otherValue.length > 0
      : draft.selected.length > 0;
  }
  return (
    draft.selected.length > 0 ||
    (draft.otherSelected && otherValue.length > 0)
  );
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
    // Preserve leading/trailing whitespace on secret values forwarded verbatim to drivers.
    const otherValue = q.is_secret ? draft.otherText : draft.otherText.trim();

    if (!hasOptions) {
      if (otherValue.length > 0) payload[q.id] = [otherValue];
      continue;
    }

    if (!q.allow_multiple) {
      if (draft.otherSelected) {
        if (otherValue.length > 0) payload[q.id] = [otherValue];
      } else if (draft.selected[0] !== undefined) {
        payload[q.id] = [draft.selected[0]];
      }
      continue;
    }

    const values = [...draft.selected];
    if (draft.otherSelected && otherValue.length > 0 && !values.includes(otherValue)) {
      values.push(otherValue);
    }
    if (values.length > 0) payload[q.id] = values;
  }
  return payload;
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
