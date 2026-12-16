import type {
  AnnotationId,
  DiffAnnotation,
  DiffFileStatus,
  DiffHunk,
  DiffScope,
  DiffSide,
  FileDiff,
  ThreadStatus,
  WorkspaceId,
} from "@/generated/protocol";
import { getDiffFileKey } from "@/lib/diffTarget";

interface AnchoredLineSnapshot {
  line: number;
  content: string;
}

export interface NoteDraftAnchor {
  workspaceId: WorkspaceId;
  scope: DiffScope;
  fileKey: string;
  filePath: string;
  side: DiffSide;
  hunkIndex: number;
  hunkFingerprint: string;
  hunkFingerprints: string[];
  capturedLines: AnchoredLineSnapshot[];
  anchorLine: number;
  startLine: number;
  endLine: number;
}

export interface WorkspaceNoteDraft {
  anchor: NoteDraftAnchor;
  body: string;
  error: string | null;
}

export interface ActionErrorState {
  workspaceId: WorkspaceId;
  message: string;
  detachedIds: AnnotationId[];
}

export function findElementByDataAttr(
  root: HTMLElement | null,
  attr: string,
  value: string,
): HTMLElement | null {
  if (!root) return null;
  const nodes = root.querySelectorAll<HTMLElement>(`[${attr}]`);
  for (const node of nodes) {
    if (node.getAttribute(attr) === value) return node;
  }
  return null;
}

export function getFileDisplayPath(file: FileDiff): string {
  if (
    file.status === "renamed" &&
    file.old_path &&
    file.new_path &&
    file.old_path !== file.new_path
  ) {
    return `${file.old_path} → ${file.new_path}`;
  }
  return file.new_path ?? file.old_path ?? "(unknown)";
}

export function getFileAnchorPath(file: FileDiff, side: DiffSide): string {
  if (side === "old") {
    return file.old_path ?? file.new_path ?? "";
  }
  return file.new_path ?? file.old_path ?? "";
}

export function fileMatchesAnnotation(file: FileDiff, ann: DiffAnnotation): boolean {
  return ann.side === "old" ? file.old_path === ann.file_path : file.new_path === ann.file_path;
}

/**
 * Mirrors `extract_old_side_anchor` in `crates/harn-daemon/src/annotations/anchor.rs`:
 * `old`-side annotations may span only consecutive `deleted` lines within a single hunk.
 */
export function isContiguousDeletedRange(hunk: DiffHunk, startLine: number, endLine: number): boolean {
  const expectedLen = endLine - startLine + 1;
  if (expectedLen < 1) return false;
  const oldLines = hunk.lines.filter((line) => line.old_line != null);
  const pos = oldLines.findIndex((line) => line.old_line === startLine);
  if (pos < 0 || pos + expectedLen > oldLines.length) return false;
  for (let i = 0; i < expectedLen; i += 1) {
    const line = oldLines[pos + i];
    if (!line || line.kind !== "deleted" || line.old_line !== startLine + i) {
      return false;
    }
  }
  return true;
}

export function captureAnchoredLines(
  file: FileDiff,
  side: DiffSide,
  startLine: number,
  endLine: number,
  hunk?: DiffHunk,
): AnchoredLineSnapshot[] {
  if (side === "old") {
    if (!hunk) return [];
    const out: AnchoredLineSnapshot[] = [];
    for (const line of hunk.lines) {
      if (
        line.kind === "deleted" &&
        line.old_line != null &&
        line.old_line >= startLine &&
        line.old_line <= endLine
      ) {
        out.push({ line: line.old_line, content: line.content });
      }
    }
    return out;
  }

  const out: AnchoredLineSnapshot[] = [];
  for (const h of file.hunks) {
    for (const line of h.lines) {
      if (
        line.kind !== "deleted" &&
        line.new_line != null &&
        line.new_line >= startLine &&
        line.new_line <= endLine
      ) {
        out.push({ line: line.new_line, content: line.content });
      }
    }
  }
  return out;
}

export function collectNewSideHunkFingerprints(
  file: FileDiff,
  startLine: number,
  endLine: number,
  fallbackFingerprint: string,
): string[] {
  const fps: string[] = [];
  const seen = new Set<string>();
  for (const h of file.hunks) {
    const intersects = h.lines.some(
      (line) =>
        line.kind !== "deleted" &&
        line.new_line != null &&
        line.new_line >= startLine &&
        line.new_line <= endLine,
    );
    if (intersects && !seen.has(h.hunk_fingerprint)) {
      seen.add(h.hunk_fingerprint);
      fps.push(h.hunk_fingerprint);
    }
  }
  return fps.length > 0 ? fps : [fallbackFingerprint];
}

export function isDraftAnchorValidInDiff(files: readonly FileDiff[], anchor: NoteDraftAnchor): boolean {
  const file = files.find((f) => getDiffFileKey(f) === anchor.fileKey);
  if (!file || file.is_binary || file.is_truncated) return false;
  if (anchor.capturedLines.length === 0) return false;

  if (anchor.side === "old") {
    const hunk = file.hunks.find(
      (h) =>
        h.hunk_fingerprint === anchor.hunkFingerprint &&
        isContiguousDeletedRange(h, anchor.startLine, anchor.endLine),
    );
    if (!hunk) return false;
    const current = captureAnchoredLines(file, "old", anchor.startLine, anchor.endLine, hunk);
    if (current.length !== anchor.capturedLines.length) return false;
    return current.every(
      (item, idx) =>
        item.line === anchor.capturedLines[idx]?.line &&
        item.content === anchor.capturedLines[idx]?.content,
    );
  }

  const fileFingerprints = new Set(file.hunks.map((h) => h.hunk_fingerprint));
  if (!anchor.hunkFingerprints.every((fp) => fileFingerprints.has(fp))) {
    return false;
  }
  const current = captureAnchoredLines(file, "new", anchor.startLine, anchor.endLine);
  if (current.length !== anchor.capturedLines.length) return false;
  return current.every(
    (item, idx) =>
      item.line === anchor.capturedLines[idx]?.line &&
      item.content === anchor.capturedLines[idx]?.content,
  );
}

export function isThreadSendable(state: ThreadStatus["state"]): boolean {
  return state === "idle" || state === "ready" || state === "error";
}

export function threadUnavailableReason(state: ThreadStatus["state"]): string {
  if (state === "running") return "running";
  if (state === "needs_decision") return "needs decision";
  return state;
}

export function fileStatusStyle(status: DiffFileStatus): { bg: string; fg: string } {
  switch (status) {
    case "added":
      return { bg: "var(--harn-diff-add-bg)", fg: "var(--harn-diff-add-fg)" };
    case "deleted":
      return { bg: "var(--harn-diff-del-bg)", fg: "var(--harn-diff-del-fg)" };
    case "renamed":
      return { bg: "var(--harn-running-bg)", fg: "var(--harn-running-fg)" };
    case "modified":
    default:
      return { bg: "var(--harn-hover)", fg: "var(--harn-fg-2)" };
  }
}
