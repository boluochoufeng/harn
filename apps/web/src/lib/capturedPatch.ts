//! Unified-diff parser for per-turn `FileChangeEntry.diff` captured patches.

import type { DiffSide } from "@/generated/protocol";
import type { DiffAnchorEvidence } from "./diffTarget";

const HUNK_HEADER_RE = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/;
const CONTEXT_RADIUS = 2;

export interface CapturedLineJumpSpec {
  filePath: string;
  alternateFilePath?: string;
  side: DiffSide;
  startLine: number;
  endLine: number;
  evidence: DiffAnchorEvidence;
}

export type CapturedPatchLine =
  | {
      kind: "meta";
      raw: string;
    }
  | {
      kind: "no_newline";
      raw: string;
    }
  | {
      kind: "context";
      raw: string;
      content: string;
      oldLine: number;
      newLine: number;
    }
  | {
      kind: "added";
      raw: string;
      content: string;
      newLine: number;
      target: CapturedLineJumpSpec;
    }
  | {
      kind: "deleted";
      raw: string;
      content: string;
      oldLine: number;
      target: CapturedLineJumpSpec;
    };

export interface ParsedCapturedHunk {
  header: string;
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  lines: CapturedPatchLine[];
  /** Primary changed block target for hunk-level navigation, when the hunk has changed lines. */
  primaryTarget: CapturedLineJumpSpec | null;
}

export interface ParsedCapturedPatch {
  /** True only when every hunk header parsed cleanly with reliable old/new coordinates. */
  hasReliableCoords: boolean;
  preamble: string[];
  hunks: ParsedCapturedHunk[];
  /** Raw text preserved verbatim when coordinates are missing or unreliable. */
  rawText: string;
}

interface RawHunkLine {
  kind: "context" | "added" | "deleted" | "no_newline";
  raw: string;
  content: string;
  oldLine: number | null;
  newLine: number | null;
}

interface RawHunk {
  header: string;
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  lines: RawHunkLine[];
}

function splitPatchLines(raw: string): string[] {
  const withoutTrailingNl = raw.endsWith("\n") ? raw.slice(0, -1) : raw;
  if (withoutTrailingNl.length === 0) return [];
  return withoutTrailingNl.split("\n").map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line));
}

function buildCapturedHunk(
  rawHunk: RawHunk,
  paths: { oldPath: string; newPath: string },
): ParsedCapturedHunk {
  const oldSide: { content: string; lineNo: number; kind: "context" | "deleted"; rawIdx: number }[] = [];
  const newSide: { content: string; lineNo: number; kind: "context" | "added"; rawIdx: number }[] = [];
  const oldIdxByRaw = new Map<number, number>();
  const newIdxByRaw = new Map<number, number>();

  rawHunk.lines.forEach((line, rawIdx) => {
    if ((line.kind === "context" || line.kind === "deleted") && line.oldLine != null) {
      oldIdxByRaw.set(rawIdx, oldSide.length);
      oldSide.push({ content: line.content, lineNo: line.oldLine, kind: line.kind, rawIdx });
    }
    if ((line.kind === "context" || line.kind === "added") && line.newLine != null) {
      newIdxByRaw.set(rawIdx, newSide.length);
      newSide.push({ content: line.content, lineNo: line.newLine, kind: line.kind, rawIdx });
    }
  });

  const alternateForOld = paths.newPath !== paths.oldPath ? paths.newPath : undefined;
  const alternateForNew = paths.oldPath !== paths.newPath ? paths.oldPath : undefined;

  const lines: CapturedPatchLine[] = rawHunk.lines.map((line, rawIdx) => {
    if (line.kind === "no_newline") {
      return { kind: "no_newline", raw: line.raw };
    }
    if (line.kind === "context") {
      return {
        kind: "context",
        raw: line.raw,
        content: line.content,
        oldLine: line.oldLine!,
        newLine: line.newLine!,
      };
    }
    if (line.kind === "deleted") {
      const pos = oldIdxByRaw.get(rawIdx)!;
      const beforeContext = oldSide
        .slice(Math.max(0, pos - CONTEXT_RADIUS), pos)
        .map((entry) => entry.content);
      const afterContext = oldSide
        .slice(pos + 1, pos + 1 + CONTEXT_RADIUS)
        .map((entry) => entry.content);
      return {
        kind: "deleted",
        raw: line.raw,
        content: line.content,
        oldLine: line.oldLine!,
        target: {
          filePath: paths.oldPath,
          alternateFilePath: alternateForOld,
          side: "old",
          startLine: line.oldLine!,
          endLine: line.oldLine!,
          evidence: {
            targetLines: [line.content],
            beforeContext,
            afterContext,
          },
        },
      };
    }
    const pos = newIdxByRaw.get(rawIdx)!;
    const beforeContext = newSide
      .slice(Math.max(0, pos - CONTEXT_RADIUS), pos)
      .map((entry) => entry.content);
    const afterContext = newSide
      .slice(pos + 1, pos + 1 + CONTEXT_RADIUS)
      .map((entry) => entry.content);
    return {
      kind: "added",
      raw: line.raw,
      content: line.content,
      newLine: line.newLine!,
      target: {
        filePath: paths.newPath,
        alternateFilePath: alternateForNew,
        side: "new",
        startLine: line.newLine!,
        endLine: line.newLine!,
        evidence: {
          targetLines: [line.content],
          beforeContext,
          afterContext,
        },
      },
    };
  });

  // Primary hunk target: first contiguous added run on New side, else first contiguous deleted run on Old side.
  let primaryTarget: CapturedLineJumpSpec | null = null;
  const firstAddedIdx = newSide.findIndex((entry) => entry.kind === "added");
  if (firstAddedIdx >= 0) {
    let endIdx = firstAddedIdx;
    while (
      endIdx + 1 < newSide.length &&
      newSide[endIdx + 1]!.kind === "added" &&
      newSide[endIdx + 1]!.lineNo === newSide[endIdx]!.lineNo + 1
    ) {
      endIdx += 1;
    }
    const block = newSide.slice(firstAddedIdx, endIdx + 1);
    primaryTarget = {
      filePath: paths.newPath,
      alternateFilePath: alternateForNew,
      side: "new",
      startLine: block[0]!.lineNo,
      endLine: block[block.length - 1]!.lineNo,
      evidence: {
        targetLines: block.map((entry) => entry.content),
        beforeContext: newSide
          .slice(Math.max(0, firstAddedIdx - CONTEXT_RADIUS), firstAddedIdx)
          .map((entry) => entry.content),
        afterContext: newSide
          .slice(endIdx + 1, endIdx + 1 + CONTEXT_RADIUS)
          .map((entry) => entry.content),
      },
    };
  } else {
    const firstDeletedIdx = oldSide.findIndex((entry) => entry.kind === "deleted");
    if (firstDeletedIdx >= 0) {
      let endIdx = firstDeletedIdx;
      while (
        endIdx + 1 < oldSide.length &&
        oldSide[endIdx + 1]!.kind === "deleted" &&
        oldSide[endIdx + 1]!.lineNo === oldSide[endIdx]!.lineNo + 1
      ) {
        endIdx += 1;
      }
      const block = oldSide.slice(firstDeletedIdx, endIdx + 1);
      primaryTarget = {
        filePath: paths.oldPath,
        alternateFilePath: alternateForOld,
        side: "old",
        startLine: block[0]!.lineNo,
        endLine: block[block.length - 1]!.lineNo,
        evidence: {
          targetLines: block.map((entry) => entry.content),
          beforeContext: oldSide
            .slice(Math.max(0, firstDeletedIdx - CONTEXT_RADIUS), firstDeletedIdx)
            .map((entry) => entry.content),
          afterContext: oldSide
            .slice(endIdx + 1, endIdx + 1 + CONTEXT_RADIUS)
            .map((entry) => entry.content),
        },
      };
    }
  }

  return {
    header: rawHunk.header,
    oldStart: rawHunk.oldStart,
    oldCount: rawHunk.oldCount,
    newStart: rawHunk.newStart,
    newCount: rawHunk.newCount,
    lines,
    primaryTarget,
  };
}

/**
 * Parses one captured unified diff independently per `@@` header.
 * Returns `hasReliableCoords: false` when coordinates are absent, fragment-only, or malformed.
 */
export function parseCapturedPatch(
  rawDiff: string | null | undefined,
  paths: { oldPath: string; newPath: string },
): ParsedCapturedPatch {
  const rawText = rawDiff ?? "";
  if (!rawText) {
    return { hasReliableCoords: false, preamble: [], hunks: [], rawText };
  }

  const rawLines = splitPatchLines(rawText);
  const preamble: string[] = [];
  const rawHunks: RawHunk[] = [];

  let active: RawHunk | null = null;
  let curOld = 0;
  let curNew = 0;
  let oldRemaining = 0;
  let newRemaining = 0;

  for (const line of rawLines) {
    const inHunk = active !== null && (oldRemaining > 0 || newRemaining > 0);
    if (inHunk && active) {
      if (line.startsWith("\\")) {
        active.lines.push({
          kind: "no_newline",
          raw: line,
          content: line,
          oldLine: null,
          newLine: null,
        });
        continue;
      }
      if (line.startsWith("-") && oldRemaining > 0) {
        active.lines.push({
          kind: "deleted",
          raw: line,
          content: line.slice(1),
          oldLine: curOld,
          newLine: null,
        });
        curOld += 1;
        oldRemaining -= 1;
        continue;
      }
      if (line.startsWith("+") && newRemaining > 0) {
        active.lines.push({
          kind: "added",
          raw: line,
          content: line.slice(1),
          oldLine: null,
          newLine: curNew,
        });
        curNew += 1;
        newRemaining -= 1;
        continue;
      }
      if ((line.startsWith(" ") || line === "") && oldRemaining > 0 && newRemaining > 0) {
        active.lines.push({
          kind: "context",
          raw: line,
          content: line.startsWith(" ") ? line.slice(1) : "",
          oldLine: curOld,
          newLine: curNew,
        });
        curOld += 1;
        curNew += 1;
        oldRemaining -= 1;
        newRemaining -= 1;
        continue;
      }
      // Malformed or truncated hunk: refuse unreliable coordinates and keep raw text intact.
      return { hasReliableCoords: false, preamble: [], hunks: [], rawText };
    }

    // Trailing `\ No newline at end of file` immediately following the last line of a hunk.
    if (line.startsWith("\\") && active) {
      active.lines.push({
        kind: "no_newline",
        raw: line,
        content: line,
        oldLine: null,
        newLine: null,
      });
      continue;
    }

    if (line.startsWith("@@ ")) {
      const match = HUNK_HEADER_RE.exec(line);
      if (!match) {
        return { hasReliableCoords: false, preamble: [], hunks: [], rawText };
      }
      const oldStart = Number(match[1]);
      const oldCount = match[2] !== undefined ? Number(match[2]) : 1;
      const newStart = Number(match[3]);
      const newCount = match[4] !== undefined ? Number(match[4]) : 1;
      if (
        (oldCount === 0 && newCount === 0) ||
        (oldCount > 0 && oldStart < 1) ||
        (newCount > 0 && newStart < 1)
      ) {
        return { hasReliableCoords: false, preamble: [], hunks: [], rawText };
      }
      active = {
        header: line,
        oldStart,
        oldCount,
        newStart,
        newCount,
        lines: [],
      };
      rawHunks.push(active);
      curOld = oldStart;
      curNew = newStart;
      oldRemaining = oldCount;
      newRemaining = newCount;
      continue;
    }

    if (rawHunks.length === 0) {
      preamble.push(line);
    } else if (line.trim().length > 0) {
      // Unexpected trailing content outside a hunk makes line attribution ambiguous.
      return { hasReliableCoords: false, preamble: [], hunks: [], rawText };
    }
  }

  if (rawHunks.length === 0 || oldRemaining > 0 || newRemaining > 0) {
    return { hasReliableCoords: false, preamble: [], hunks: [], rawText };
  }

  const hunks = rawHunks.map((rawHunk) => buildCapturedHunk(rawHunk, paths));
  const hasAnyChangedLine = hunks.some((h) => h.primaryTarget !== null);
  return {
    hasReliableCoords: hasAnyChangedLine,
    preamble,
    hunks,
    rawText,
  };
}
