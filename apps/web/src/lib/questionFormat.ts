import type { QuestionItem } from "@/generated/protocol";

/**
 * Formats submitted question answers for audit rows using original question headers in order.
 */
export function summarizeQuestionAnswers(
  questions: QuestionItem[] | undefined,
  answers: Record<string, string[] | undefined>,
): string {
  if (!questions || questions.length === 0) {
    const joined = Object.values(answers)
      .map((vals) => (vals ?? []).filter((v) => v.trim().length > 0).join(", "))
      .filter((s) => s.length > 0)
      .join(" / ");
    return joined || "submitted";
  }

  const seen = new Set<string>();
  const parts: string[] = [];
  const isSingle = questions.length === 1;

  for (const q of questions) {
    seen.add(q.id);
    const values = (answers[q.id] ?? []).filter((v) => v.trim().length > 0);
    if (values.length === 0) continue;
    const joined = values.join(", ");
    if (isSingle) {
      parts.push(q.header?.trim() ? `${q.header.trim()}: ${joined}` : joined);
    } else {
      parts.push(`${q.header?.trim() || q.id}: ${joined}`);
    }
  }

  for (const [key, rawValues] of Object.entries(answers)) {
    if (seen.has(key)) continue;
    const values = (rawValues ?? []).filter((v) => v.trim().length > 0);
    if (values.length === 0) continue;
    parts.push(`${key}: ${values.join(", ")}`);
  }

  return parts.length > 0 ? parts.join(" · ") : "submitted";
}
