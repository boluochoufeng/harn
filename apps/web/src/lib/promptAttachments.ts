import type {
  AnnotationAnchorSnapshot,
  DiffAnnotation,
  DiffNoteAttachmentOrigin,
  DiffSide,
  FileDiff,
  PromptContext,
} from "@/generated/protocol";
import { truncateCodePoints } from "@/lib/format";
import type { ComposerChip } from "@/state/types";

export function formatDiffNoteRangeLabel(startLine: number, endLine: number): string {
  return startLine === endLine ? `L${startLine}` : `L${startLine}-L${endLine}`;
}

export function formatDiffNoteLabel(
  filePath: string,
  side: DiffSide,
  startLine: number,
  endLine: number,
): string {
  const base = filePath.split("/").pop() || filePath;
  return `${base}:${formatDiffNoteRangeLabel(startLine, endLine)} (${side})`;
}

/**
 * Extracts anchored lines and up to 2 lines of surrounding context from live `FileDiff` entries
 * when a `DiffAnnotation` does not already carry an authoritative daemon `anchor` snapshot.
 */
export function extractAnchorSnapshotFromDiff(
  files: readonly FileDiff[],
  note: Pick<DiffAnnotation, "file_path" | "side" | "start_line" | "end_line" | "hunk_fingerprint">,
): AnnotationAnchorSnapshot | undefined {
  const span = note.end_line - note.start_line + 1;
  if (span < 1) return undefined;

  for (const file of files) {
    const matchesFile =
      note.side === "old" ? file.old_path === note.file_path : file.new_path === note.file_path;
    if (!matchesFile || file.is_binary || file.is_truncated) continue;

    if (note.side === "old") {
      for (const hunk of file.hunks) {
        if (note.hunk_fingerprint && hunk.hunk_fingerprint !== note.hunk_fingerprint) continue;
        const oldLines = hunk.lines.filter((l) => l.old_line != null);
        const pos = oldLines.findIndex((l) => l.old_line === note.start_line);
        if (pos < 0 || pos + span > oldLines.length) continue;
        const window = oldLines.slice(pos, pos + span);
        if (!window.every((l, idx) => l.kind === "deleted" && l.old_line === note.start_line + idx)) {
          continue;
        }
        return {
          target_lines: window.map((l) => l.content),
          before_context: oldLines.slice(Math.max(0, pos - 2), pos).map((l) => l.content),
          after_context: oldLines.slice(pos + span, pos + span + 2).map((l) => l.content),
        };
      }
      continue;
    }

    const newLines = file.hunks.flatMap((h) =>
      h.lines.filter((l) => l.kind !== "deleted" && l.new_line != null),
    );
    const pos = newLines.findIndex((l) => l.new_line === note.start_line);
    if (pos < 0 || pos + span > newLines.length) continue;
    const window = newLines.slice(pos, pos + span);
    if (!window.every((l, idx) => l.new_line === note.start_line + idx)) continue;
    return {
      target_lines: window.map((l) => l.content),
      before_context: newLines
        .slice(Math.max(0, pos - 2), pos)
        .filter((l, idx, arr) => {
          const expected = note.start_line - (arr.length - idx);
          return l.new_line === expected;
        })
        .map((l) => l.content),
      after_context: newLines
        .slice(pos + span, pos + span + 2)
        .filter((l, idx) => l.new_line === note.end_line + 1 + idx)
        .map((l) => l.content),
    };
  }
  return undefined;
}

export function buildDiffNoteChip(
  note: DiffAnnotation,
  opts?: {
    origin?: DiffNoteAttachmentOrigin;
    diffFiles?: readonly FileDiff[];
  },
): Omit<ComposerChip, "id"> {
  const anchor =
    note.anchor && note.anchor.target_lines?.length
      ? note.anchor
      : opts?.diffFiles
        ? extractAnchorSnapshotFromDiff(opts.diffFiles, note)
        : undefined;
  return {
    kind: "diff_note",
    label: formatDiffNoteLabel(note.file_path, note.side, note.start_line, note.end_line),
    payload: note.body_md.trim(),
    filePath: note.file_path,
    diffNote: {
      annotation_id: note.id,
      scope: note.scope,
      side: note.side,
      start_line: note.start_line,
      end_line: note.end_line,
      hunk_fingerprint: note.hunk_fingerprint,
      origin: opts?.origin ?? "manual",
      ...(anchor ? { anchor } : {}),
    },
  };
}

export function promptContext(text: string, chips: readonly ComposerChip[]): PromptContext | undefined {
  const body_text = text.trim();
  // Preserve literal user text that would otherwise look like an attachment on replay.
  if (!chips.length && !body_text.startsWith("[Context: ")) return undefined;
  return {
    body_text,
    attachments: chips.map(({ id, kind, label, payload, filePath, sourceThreadId, sourceTurnId, diffNote }) => ({
      id,
      kind,
      label,
      payload,
      file_path: filePath,
      source_thread_id: sourceThreadId,
      source_turn_id: sourceTurnId ?? undefined,
      diff_note: diffNote,
    })),
  };
}

export interface ParsedPrompt {
  attachments: ComposerChip[];
  bodyText: string;
}

const KIND_PREFIX: Record<ComposerChip["kind"], string> = {
  dom: "DOM · ",
  diff_note: "Diff · ",
  file: "File · ",
  quote: "Quote · ",
  paste: "Paste · ",
};

function formatHeaderLabel(chip: Pick<ComposerChip, "kind" | "label">): string {
  const prefix = KIND_PREFIX[chip.kind];
  if (chip.label.startsWith(prefix)) {
    return chip.label;
  }
  return `${prefix}${chip.label}`;
}

function classifyHeaderLabel(headerLabel: string): {
  kind: ComposerChip["kind"];
  label: string;
  filePath?: string;
  sourceThreadId?: string;
  sourceTurnId?: string;
} {
  if (headerLabel.startsWith("DOM · ")) {
    return { kind: "dom", label: headerLabel };
  }
  if (headerLabel.startsWith("File · ")) {
    const path = headerLabel.slice("File · ".length).trim();
    return { kind: "file", label: path || headerLabel, filePath: path || undefined };
  }
  if (headerLabel.startsWith("Diff · ")) {
    const rest = headerLabel.slice("Diff · ".length).trim();
    const pathMatch = /^([^:\s]+)/.exec(rest);
    return { kind: "diff_note", label: rest || headerLabel, filePath: pathMatch?.[1] };
  }
  if (headerLabel.startsWith("Quote · ")) {
    return { kind: "quote", label: headerLabel.slice("Quote · ".length).trim() || "Quote" };
  }
  if (headerLabel.startsWith("Paste · ")) {
    return { kind: "paste", label: headerLabel.slice("Paste · ".length).trim() || "Pasted text" };
  }
  return { kind: "quote", label: headerLabel };
}

function safeBacktickFence(content: string): string {
  let maxRun = 2;
  const matches = content.match(/`+/g);
  if (matches) {
    for (const m of matches) {
      if (m.length > maxRun) maxRun = m.length;
    }
  }
  return "`".repeat(maxRun + 1);
}

/**
 * Serializes structured composer chips and body text into the canonical plain-text
 * prompt sent over Gate 1 `thread.send_message`.
 */
export function serializeComposerPrompt(text: string, chips: readonly ComposerChip[]): string {
  const trimmedBody = text.trim();
  if (chips.length === 0) {
    return trimmedBody;
  }

  const blocks = chips.map((chip) => {
    if (chip.kind === "diff_note" && chip.diffNote) {
      const range = formatDiffNoteRangeLabel(chip.diffNote.start_line, chip.diffNote.end_line);
      const sideDesc = chip.diffNote.side === "old" ? `deleted old ${range}` : range;
      const header = `[Context: Diff · ${chip.filePath ?? chip.label} (${sideDesc})]`;
      const excerptLines = chip.diffNote.anchor?.target_lines ?? [];
      const excerpt =
        excerptLines.length > 0
          ? chip.diffNote.side === "old"
            ? excerptLines.map((line) => `-${line}`).join("\n")
            : excerptLines.join("\n")
          : "";
      const body = excerpt ? `${excerpt}\n\n${chip.payload}` : chip.payload;
      const fence = safeBacktickFence(body);
      return `${header}\n${fence}\n${body}\n${fence}`;
    }
    const header = `[Context: ${formatHeaderLabel(chip)}]`;
    if (chip.kind === "file" && (!chip.payload || chip.payload === chip.filePath || chip.payload === chip.label)) {
      return header;
    }
    const fence = safeBacktickFence(chip.payload);
    return `${header}\n${fence}\n${chip.payload}\n${fence}`;
  });

  if (!trimmedBody) {
    return blocks.join("\n\n");
  }
  return `${blocks.join("\n\n")}\n\n${trimmedBody}`;
}

/**
 * Uses the original composer data when present and parses leading context blocks
 * for plain-text prompts that carry no attachment metadata.
 */
export function parsePromptAttachments(rawText: string, context?: PromptContext): ParsedPrompt {
  if (context) {
    return {
      bodyText: context.body_text,
      attachments: context.attachments.map(
        ({ id, kind, label, payload, file_path, source_thread_id, source_turn_id, diff_note }) => ({
          id,
          kind,
          label,
          payload,
          filePath: file_path,
          sourceThreadId: source_thread_id,
          sourceTurnId: source_turn_id,
          diffNote: diff_note,
        }),
      ),
    };
  }
  if (!rawText.startsWith("[Context: ")) {
    return { attachments: [], bodyText: rawText };
  }

  const attachments: ComposerChip[] = [];
  let cursor = 0;
  let index = 0;

  while (cursor < rawText.length) {
    const rest = rawText.slice(cursor);
    // Match through the final `]` on the header line so paths like `src/routes/[id].tsx` stay intact.
    const headerMatch = /^\[Context: ([^\n]+)\](?:\n|$)/.exec(rest);
    if (!headerMatch) {
      break;
    }

    const headerLabel = headerMatch[1]!.trim();
    const afterHeaderOffset = cursor + headerMatch[0].length;
    const classified = classifyHeaderLabel(headerLabel);

    // Case 1: Path-only file context with blank line or EOF immediately following header.
    if (
      classified.kind === "file" &&
      (afterHeaderOffset >= rawText.length || rawText[afterHeaderOffset] === "\n")
    ) {
      attachments.push({
        id: `att_${index++}`,
        kind: "file",
        label: classified.label,
        payload: classified.filePath ?? classified.label,
        filePath: classified.filePath,
      });
      cursor = afterHeaderOffset;
      while (rawText[cursor] === "\n") cursor += 1;
      continue;
    }

    // Case 2: Fenced payload block (safe against embedded blank lines and code fences).
    const afterHeader = rawText.slice(afterHeaderOffset);
    const openFenceMatch = /^(`{3,})[^\n]*\n/.exec(afterHeader);
    if (openFenceMatch) {
      const fence = openFenceMatch[1]!;
      const bodyStart = afterHeaderOffset + openFenceMatch[0].length;
      const closePattern = new RegExp(`\\n${fence}(?:\\n|$)`);
      const closeMatch = closePattern.exec(rawText.slice(bodyStart));
      if (closeMatch) {
        const payload = rawText.slice(bodyStart, bodyStart + closeMatch.index);
        attachments.push({
          id: `att_${index++}`,
          kind: classified.kind,
          label: classified.label,
          payload,
          filePath: classified.filePath,
        });
        cursor = bodyStart + closeMatch.index + closeMatch[0].length;
        while (rawText[cursor] === "\n") cursor += 1;
        continue;
      }
    }

    break;
  }

  return {
    attachments,
    bodyText: rawText.slice(cursor),
  };
}

/**
 * Returns a clean single-line summary for Turn indices and sticky prompt breadcrumbs
 * without leaking serialized `[Context: ...]` headers or fenced payload markers.
 */
export function summarizePromptFirstLine(rawText: string, fallback: string, maxLen = 72, context?: PromptContext): string {
  const parsed = parsePromptAttachments(rawText, context);
  const firstBodyLine = parsed.bodyText
    .split("\n")
    .map((line) => line.trim())
    .find((line) => line.length > 0);
  const candidate = firstBodyLine ?? parsed.attachments[0]?.label ?? fallback;
  return truncateCodePoints(candidate, maxLen);
}
