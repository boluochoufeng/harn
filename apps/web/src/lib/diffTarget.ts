//! Exact diff-target matching, unique shift relocation, and staleness protection against `workspace.diff`.

import type {
  AnnotationId,
  DiffLine,
  DiffScope,
  DiffSide,
  FileDiff,
  WorkspaceDiffResult,
  WorkspaceId,
} from "@/generated/protocol";

/** Mirrors `TRIVIAL_SINGLE_LINE_MIN_BYTES` in `crates/harn-daemon/src/annotations/anchor.rs`. */
const TRIVIAL_SINGLE_LINE_MIN_BYTES = 8;

export interface DiffAnchorEvidence {
  targetLines: string[];
  beforeContext: string[];
  afterContext: string[];
}

export interface DiffLineTarget {
  workspaceId: WorkspaceId;
  scope: DiffScope;
  filePath: string;
  /** Optional alternate path (e.g. new path on rename) used only for fallback file viewing. */
  alternateFilePath?: string;
  side: DiffSide;
  /** 1-based inclusive starting line number on `side`. */
  startLine: number;
  /** 1-based inclusive ending line number on `side` (`>= startLine`). */
  endLine: number;
  /** Optional hunk fingerprint hint captured at origin (never sufficient alone). */
  hunkFingerprint?: string;
  /** Optional content + surrounding context captured at origin for verification and relocation. */
  evidence?: DiffAnchorEvidence;
  /** Optional originating annotation identifier (navigation never mutates annotation status). */
  annotationId?: AnnotationId;
  /** Human-readable origin label preserved when exact location cannot be confirmed. */
  sourceLabel?: string;
  /** Optional historical review note preserved when target is stale or missing. */
  historicalNote?: string;
}

export type DiffTargetUnresolvedReason =
  | "scope_mismatch"
  | "file_missing"
  | "binary"
  | "truncated"
  | "not_in_diff"
  | "content_changed"
  | "ambiguous";

export type DiffTargetResolution =
  | {
      status: "resolved";
      fileKey: string;
      filePath: string;
      side: DiffSide;
      startLine: number;
      endLine: number;
      /** True when resolved coordinates shifted from `target.startLine..=target.endLine`. */
      relocated: boolean;
      hunkIndex: number;
      /** Exact DOM line keys (`getDiffLineKey`) matched by this resolution. */
      matchedLineKeys: ReadonlySet<string>;
      /** First matched DOM line key for scrolling into view inside DiffPane. */
      firstLineKey: string;
    }
  | {
      status: "unresolved";
      reason: DiffTargetUnresolvedReason;
      message: string;
      /** File key in `diffResult` when the file itself can still be opened for inspection. */
      fallbackFileKey: string | null;
      expectedScope?: DiffScope;
    };

export function getDiffFileKey(file: FileDiff): string {
  return `${file.status}:${file.old_path ?? ""}:${file.new_path ?? ""}`;
}

export function getDiffLineKey(fileKey: string, hunkIndex: number, lineIndex: number): string {
  return `${fileKey}:${hunkIndex}:${lineIndex}`;
}

export function formatDiffScopeLabel(scope: DiffScope, baseRef?: string): string {
  return scope === "working_tree" ? "Working tree" : baseRef ? `Against ${baseRef}` : "Against base";
}

export function formatDiffLineRange(side: DiffSide, startLine: number, endLine: number): string {
  const sideLabel = side === "old" ? "Old" : "New";
  const range = endLine !== startLine ? `${startLine}-${endLine}` : `${startLine}`;
  return `${sideLabel} L${range}`;
}

function utf8ByteLength(text: string): number {
  if (typeof TextEncoder !== "undefined") {
    return new TextEncoder().encode(text).length;
  }
  return text.length;
}

function isTrivialSingleLine(lines: readonly string[]): boolean {
  return lines.length === 1 && utf8ByteLength(lines[0]!.trim()) < TRIVIAL_SINGLE_LINE_MIN_BYTES;
}

function scoreContext(
  beforeActual: readonly string[],
  afterActual: readonly string[],
  evidence: DiffAnchorEvidence,
): { matches: number; mismatches: number } {
  let matches = 0;
  let mismatches = 0;

  // Align `beforeContext` backwards from the line immediately preceding the target.
  const beforeCompare = Math.min(beforeActual.length, evidence.beforeContext.length);
  for (let i = 1; i <= beforeCompare; i += 1) {
    const actual = beforeActual[beforeActual.length - i];
    const expected = evidence.beforeContext[evidence.beforeContext.length - i];
    if (actual === expected) {
      matches += 1;
    } else {
      mismatches += 1;
    }
  }

  const afterCompare = Math.min(afterActual.length, evidence.afterContext.length);
  for (let i = 0; i < afterCompare; i += 1) {
    if (afterActual[i] === evidence.afterContext[i]) {
      matches += 1;
    } else {
      mismatches += 1;
    }
  }

  return { matches, mismatches };
}

function findFallbackFileKey(files: readonly FileDiff[], target: DiffLineTarget): string | null {
  const candidates = [target.filePath, target.alternateFilePath].filter(
    (p): p is string => Boolean(p),
  );
  for (const path of candidates) {
    const found = files.find((f) => f.new_path === path || f.old_path === path);
    if (found) return getDiffFileKey(found);
  }
  return null;
}

interface MatchCandidate {
  fileKey: string;
  filePath: string;
  hunkIndex: number;
  startLine: number;
  endLine: number;
  exactPosition: boolean;
  fpMatch: boolean;
  ctxMatches: number;
  ctxMismatches: number;
  lineKeys: string[];
}

interface IndexedLine {
  line: DiffLine;
  lineNo: number;
  hunkIndex: number;
  lineIndex: number;
  hunkFingerprint: string;
}

function collectOldSideCandidates(
  file: FileDiff,
  fileKey: string,
  target: DiffLineTarget,
): MatchCandidate[] {
  const evidence = target.evidence && target.evidence.targetLines.length > 0 ? target.evidence : null;
  const span = evidence ? evidence.targetLines.length : target.endLine - target.startLine + 1;
  if (span < 1) return [];

  const trivialSingle = evidence ? isTrivialSingleLine(evidence.targetLines) : false;
  const maxCtx = evidence ? evidence.beforeContext.length + evidence.afterContext.length : 0;
  const candidates: MatchCandidate[] = [];

  file.hunks.forEach((hunk, hunkIndex) => {
    const oldLines: IndexedLine[] = [];
    hunk.lines.forEach((line, lineIndex) => {
      if (line.old_line != null) {
        oldLines.push({
          line,
          lineNo: line.old_line,
          hunkIndex,
          lineIndex,
          hunkFingerprint: hunk.hunk_fingerprint,
        });
      }
    });
    if (oldLines.length < span) return;

    const fpMatch = Boolean(target.hunkFingerprint && hunk.hunk_fingerprint === target.hunkFingerprint);

    for (let idx = 0; idx <= oldLines.length - span; idx += 1) {
      const window = oldLines.slice(idx, idx + span);
      const candStart = window[0]!.lineNo;
      const candEnd = candStart + span - 1;

      // Old-side targets must match consecutive `deleted` lines within a single hunk.
      const consecutiveDeleted = window.every(
        (entry, offset) =>
          entry.line.kind === "deleted" && entry.lineNo === candStart + offset,
      );
      if (!consecutiveDeleted) continue;

      const exactPosition = candStart === target.startLine && candEnd === target.endLine;

      if (!evidence) {
        // Without content evidence, never relocate or guess; require exact coordinate (+ fp if supplied).
        if (!exactPosition) continue;
        if (target.hunkFingerprint && !fpMatch) continue;
        candidates.push({
          fileKey,
          filePath: file.old_path ?? target.filePath,
          hunkIndex,
          startLine: candStart,
          endLine: candEnd,
          exactPosition: true,
          fpMatch,
          ctxMatches: 0,
          ctxMismatches: 0,
          lineKeys: window.map((w) => getDiffLineKey(fileKey, w.hunkIndex, w.lineIndex)),
        });
        continue;
      }

      const contentMatches = window.every(
        (entry, offset) => entry.line.content === evidence.targetLines[offset],
      );
      if (!contentMatches) continue;

      const beforeActual = oldLines
        .slice(Math.max(0, idx - evidence.beforeContext.length), idx)
        .map((entry) => entry.line.content);
      const afterActual = oldLines
        .slice(idx + span, idx + span + evidence.afterContext.length)
        .map((entry) => entry.line.content);
      const { matches: ctxMatches, mismatches: ctxMismatches } = scoreContext(
        beforeActual,
        afterActual,
        evidence,
      );
      const moved = !exactPosition;

      if (trivialSingle && !fpMatch && ctxMatches === 0 && (moved || maxCtx > 0)) {
        continue;
      }
      if (moved && !fpMatch && maxCtx > 0 && ctxMatches === 0) {
        continue;
      }

      candidates.push({
        fileKey,
        filePath: file.old_path ?? target.filePath,
        hunkIndex,
        startLine: candStart,
        endLine: candEnd,
        exactPosition,
        fpMatch,
        ctxMatches,
        ctxMismatches,
        lineKeys: window.map((w) => getDiffLineKey(fileKey, w.hunkIndex, w.lineIndex)),
      });
    }
  });

  return candidates;
}

function collectNewSideCandidates(
  file: FileDiff,
  fileKey: string,
  target: DiffLineTarget,
): MatchCandidate[] {
  const evidence = target.evidence && target.evidence.targetLines.length > 0 ? target.evidence : null;
  const span = evidence ? evidence.targetLines.length : target.endLine - target.startLine + 1;
  if (span < 1) return [];

  const trivialSingle = evidence ? isTrivialSingleLine(evidence.targetLines) : false;
  const maxCtx = evidence ? evidence.beforeContext.length + evidence.afterContext.length : 0;

  // Group all non-deleted new-side lines into contiguous `new_line` runs so cross-hunk gaps never merge.
  const runs: IndexedLine[][] = [];
  let currentRun: IndexedLine[] = [];
  file.hunks.forEach((hunk, hunkIndex) => {
    hunk.lines.forEach((line, lineIndex) => {
      if (line.kind === "deleted" || line.new_line == null) return;
      const entry: IndexedLine = {
        line,
        lineNo: line.new_line,
        hunkIndex,
        lineIndex,
        hunkFingerprint: hunk.hunk_fingerprint,
      };
      const prev = currentRun[currentRun.length - 1];
      if (prev && entry.lineNo !== prev.lineNo + 1) {
        runs.push(currentRun);
        currentRun = [entry];
      } else {
        currentRun.push(entry);
      }
    });
  });
  if (currentRun.length > 0) runs.push(currentRun);

  const candidates: MatchCandidate[] = [];
  for (const run of runs) {
    if (run.length < span) continue;
    for (let idx = 0; idx <= run.length - span; idx += 1) {
      const window = run.slice(idx, idx + span);
      const candStart = window[0]!.lineNo;
      const candEnd = candStart + span - 1;
      const exactPosition = candStart === target.startLine && candEnd === target.endLine;
      const fpMatch = Boolean(
        target.hunkFingerprint &&
          window.some((entry) => entry.hunkFingerprint === target.hunkFingerprint),
      );

      if (!evidence) {
        if (!exactPosition) continue;
        candidates.push({
          fileKey,
          filePath: file.new_path ?? target.filePath,
          hunkIndex: window[0]!.hunkIndex,
          startLine: candStart,
          endLine: candEnd,
          exactPosition: true,
          fpMatch,
          ctxMatches: 0,
          ctxMismatches: 0,
          lineKeys: window.map((w) => getDiffLineKey(fileKey, w.hunkIndex, w.lineIndex)),
        });
        continue;
      }

      const contentMatches = window.every(
        (entry, offset) => entry.line.content === evidence.targetLines[offset],
      );
      if (!contentMatches) continue;

      const beforeActual = run
        .slice(Math.max(0, idx - evidence.beforeContext.length), idx)
        .map((entry) => entry.line.content);
      const afterActual = run
        .slice(idx + span, idx + span + evidence.afterContext.length)
        .map((entry) => entry.line.content);
      const { matches: ctxMatches, mismatches: ctxMismatches } = scoreContext(
        beforeActual,
        afterActual,
        evidence,
      );
      const moved = !exactPosition;

      if (trivialSingle && ctxMatches === 0 && (moved || maxCtx > 0)) {
        continue;
      }
      if (moved && maxCtx > 0 && ctxMatches === 0) {
        continue;
      }

      candidates.push({
        fileKey,
        filePath: file.new_path ?? target.filePath,
        hunkIndex: window[0]!.hunkIndex,
        startLine: candStart,
        endLine: candEnd,
        exactPosition,
        fpMatch,
        ctxMatches,
        ctxMismatches,
        lineKeys: window.map((w) => getDiffLineKey(fileKey, w.hunkIndex, w.lineIndex)),
      });
    }
  }

  return candidates;
}

/**
 * Resolves a precision diff target against the live `workspace.diff` snapshot.
 * Never highlights across mismatched scopes, rewrites, missing/binary/truncated diffs, or
 * ambiguous duplicate snippets.
 */
export function resolveDiffTarget(
  diffResult: WorkspaceDiffResult,
  target: DiffLineTarget,
): DiffTargetResolution {
  const rangeDesc = formatDiffLineRange(target.side, target.startLine, target.endLine);

  if (diffResult.scope !== target.scope) {
    return {
      status: "unresolved",
      reason: "scope_mismatch",
      message: `Target (${target.filePath} ${rangeDesc}) was captured in ${formatDiffScopeLabel(target.scope, diffResult.base_ref)}, while Diff is showing ${formatDiffScopeLabel(diffResult.scope, diffResult.base_ref)}.`,
      fallbackFileKey: findFallbackFileKey(diffResult.files, target),
      expectedScope: target.scope,
    };
  }

  const matchedFiles = diffResult.files.filter((file) =>
    target.side === "old"
      ? file.old_path === target.filePath
      : file.new_path === target.filePath,
  );

  if (matchedFiles.length === 0) {
    const fallbackFileKey = findFallbackFileKey(diffResult.files, target);
    if (diffResult.is_truncated) {
      return {
        status: "unresolved",
        reason: "truncated",
        message: `Workspace diff is truncated; ${target.filePath} (${rangeDesc}) could not be verified.`,
        fallbackFileKey,
      };
    }
    return {
      status: "unresolved",
      reason: "file_missing",
      message: `${target.filePath} (${rangeDesc}) is no longer present in the current ${formatDiffScopeLabel(diffResult.scope, diffResult.base_ref)} diff.`,
      fallbackFileKey,
    };
  }

  let sawBinary = false;
  let sawTruncated = false;
  let sawAnyHunk = false;
  let fallbackFileKey: string | null = null;
  const allCandidates: MatchCandidate[] = [];

  for (const file of matchedFiles) {
    const fileKey = getDiffFileKey(file);
    fallbackFileKey ??= fileKey;
    if (file.is_binary) {
      sawBinary = true;
      continue;
    }
    if (file.is_truncated) {
      sawTruncated = true;
      continue;
    }
    if (file.hunks.length === 0) {
      continue;
    }
    sawAnyHunk = true;
    const found =
      target.side === "old"
        ? collectOldSideCandidates(file, fileKey, target)
        : collectNewSideCandidates(file, fileKey, target);
    allCandidates.push(...found);
  }

  if (allCandidates.length === 0) {
    if (sawBinary && !sawAnyHunk) {
      return {
        status: "unresolved",
        reason: "binary",
        message: `${target.filePath} is a binary file; line-level navigation (${rangeDesc}) is unavailable.`,
        fallbackFileKey,
      };
    }
    if (sawTruncated) {
      return {
        status: "unresolved",
        reason: "truncated",
        message: `Diff for ${target.filePath} is truncated due to size limits; ${rangeDesc} could not be verified.`,
        fallbackFileKey,
      };
    }
    if (!sawAnyHunk) {
      return {
        status: "unresolved",
        reason: "not_in_diff",
        message: `${target.filePath} has no textual hunks in the current diff for ${rangeDesc}.`,
        fallbackFileKey,
      };
    }
    return {
      status: "unresolved",
      reason: "content_changed",
      message: `Original lines at ${target.filePath} (${rangeDesc}) were modified or removed from the current diff.`,
      fallbackFileKey,
    };
  }

  // Rank candidates strictly by content + context evidence (never relying on fingerprint or line number alone).
  let bestMatches = -1;
  let bestMismatches = Number.POSITIVE_INFINITY;
  let topCandidates: MatchCandidate[] = [];

  for (const cand of allCandidates) {
    if (
      cand.ctxMatches > bestMatches ||
      (cand.ctxMatches === bestMatches && cand.ctxMismatches < bestMismatches)
    ) {
      bestMatches = cand.ctxMatches;
      bestMismatches = cand.ctxMismatches;
      topCandidates = [cand];
    } else if (cand.ctxMatches === bestMatches && cand.ctxMismatches === bestMismatches) {
      topCandidates.push(cand);
    }
  }

  let winner: MatchCandidate | null = null;
  if (topCandidates.length === 1) {
    winner = topCandidates[0]!;
  } else {
    // Only resolve a tie when a single candidate remains untouched at the exact original line and
    // hunk fingerprint with zero context mismatches; shifted duplicates remain ambiguous.
    const untouchedExact = topCandidates.filter(
      (cand) => cand.exactPosition && cand.fpMatch && cand.ctxMismatches === 0,
    );
    if (untouchedExact.length === 1) {
      winner = untouchedExact[0]!;
    }
  }

  if (!winner) {
    return {
      status: "unresolved",
      reason: "ambiguous",
      message: `Multiple matching snippets found in ${target.filePath}; cannot uniquely confirm ${rangeDesc}.`,
      fallbackFileKey,
    };
  }

  return {
    status: "resolved",
    fileKey: winner.fileKey,
    filePath: winner.filePath,
    side: target.side,
    startLine: winner.startLine,
    endLine: winner.endLine,
    relocated: !winner.exactPosition,
    hunkIndex: winner.hunkIndex,
    matchedLineKeys: new Set(winner.lineKeys),
    firstLineKey: winner.lineKeys[0]!,
  };
}
