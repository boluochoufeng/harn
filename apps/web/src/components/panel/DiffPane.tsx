import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  Check,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  PanelRightClose,
  Plus,
  RefreshCw,
  Send,
  X,
} from "lucide-react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import {
  RPC_CODE_ANNOTATION_DETACHED,
  type AnnotationId,
  type AnnotationStatus,
  type DiffAnnotation,
  type DiffFileStatus,
  type DiffHunk,
  type DiffScope,
  type DiffSide,
  type FileDiff,
  type ThreadId,
  type ThreadStatus,
  type WorkspaceId,
} from "@/generated/protocol";
import { useClickOutside } from "@/hooks/useClickOutside";
import {
  formatDiffLineRange,
  formatDiffScopeLabel,
  getDiffFileKey,
  getDiffLineKey,
  resolveDiffTarget,
  type DiffTargetResolution,
} from "@/lib/diffTarget";
import { buildDiffNoteChip } from "@/lib/promptAttachments";
import { HarnRpcError } from "@/rpc";
import { useWorkbench } from "@/state/workbenchStore";
import { AnnotationCard } from "./AnnotationCard";

interface AnchoredLineSnapshot {
  line: number;
  content: string;
}

interface NoteDraftAnchor {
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

interface WorkspaceNoteDraft {
  anchor: NoteDraftAnchor;
  body: string;
  error: string | null;
}

interface ActionErrorState {
  workspaceId: WorkspaceId;
  message: string;
  detachedIds: AnnotationId[];
}

function findElementByDataAttr(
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

function getFileDisplayPath(file: FileDiff): string {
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

function getFileAnchorPath(file: FileDiff, side: DiffSide): string {
  if (side === "old") {
    return file.old_path ?? file.new_path ?? "";
  }
  return file.new_path ?? file.old_path ?? "";
}

function fileMatchesAnnotation(file: FileDiff, ann: DiffAnnotation): boolean {
  return ann.side === "old" ? file.old_path === ann.file_path : file.new_path === ann.file_path;
}

/**
 * Mirrors `extract_old_side_anchor` in `crates/harn-daemon/src/diff_annotations.rs`:
 * `old`-side annotations may span only consecutive `deleted` lines within a single hunk.
 */
function isContiguousDeletedRange(hunk: DiffHunk, startLine: number, endLine: number): boolean {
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

function captureAnchoredLines(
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

function collectNewSideHunkFingerprints(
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

function isDraftAnchorValidInDiff(files: readonly FileDiff[], anchor: NoteDraftAnchor): boolean {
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

function isThreadSendable(state: ThreadStatus["state"]): boolean {
  return state === "idle" || state === "ready" || state === "error";
}

function threadUnavailableReason(state: ThreadStatus["state"]): string {
  if (state === "running") return "running";
  if (state === "needs_decision") return "needs decision";
  return state;
}

function fileStatusStyle(status: DiffFileStatus): { bg: string; fg: string } {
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

export function DiffPane({
  paneId,
  isActive,
  singlePane,
}: {
  paneId: string;
  isActive: boolean;
  singlePane: boolean;
}) {
  const wb = useWorkbench();
  const [draftByWs, setDraftByWs] = useState<Record<WorkspaceId, WorkspaceNoteDraft>>({});
  const [extraNoteByWs, setExtraNoteByWs] = useState<Record<WorkspaceId, string>>({});
  const [collapsedFilesByWs, setCollapsedFilesByWs] = useState<
    Record<WorkspaceId, Record<string, boolean>>
  >({});
  const [savingDraft, setSavingDraft] = useState(false);
  const [sendingBatch, setSendingBatch] = useState(false);
  const [sendingNoteIds, setSendingNoteIds] = useState<Record<AnnotationId, boolean>>({});
  const [busyNoteIds, setBusyNoteIds] = useState<Record<AnnotationId, boolean>>({});
  const [editDraftByWs, setEditDraftByWs] = useState<
    Record<WorkspaceId, Record<AnnotationId, string>>
  >({});
  const [actionError, setActionError] = useState<ActionErrorState | null>(null);
  const [sendMenuOpen, setSendMenuOpen] = useState(false);
  const [scopeMenuOpen, setScopeMenuOpen] = useState(false);
  const [detachedOpenByWs, setDetachedOpenByWs] = useState<Record<WorkspaceId, boolean>>({});
  const [fallbackReveal, setFallbackReveal] = useState<{ fileKey: string; nonce: number } | null>(
    null,
  );

  const scopeMenuRef = useRef<HTMLDivElement | null>(null);
  const sendMenuRef = useRef<HTMLDivElement | null>(null);
  const sendingBatchRef = useRef(false);
  const lastAppliedLineJumpKeyRef = useRef<string | null>(null);
  const lastAppliedFileJumpNonceRef = useRef(0);
  const lastAppliedFallbackNonceRef = useRef(0);
  const fallbackRevealNonceRef = useRef(0);

  const closeScopeMenu = useCallback(() => setScopeMenuOpen(false), []);
  const closeSendMenu = useCallback(() => setSendMenuOpen(false), []);
  useClickOutside(scopeMenuRef, scopeMenuOpen, closeScopeMenu);
  useClickOutside(sendMenuRef, sendMenuOpen, closeSendMenu);

  const activeWsId = wb.activeWorkspaceId;
  const detachedOpen = activeWsId ? Boolean(detachedOpenByWs[activeWsId]) : false;
  const activeDraft = useMemo(() => {
    if (!activeWsId) return null;
    const entry = draftByWs[activeWsId];
    if (!entry || entry.anchor.scope !== wb.diffScope) return null;
    return entry;
  }, [activeWsId, draftByWs, wb.diffScope]);

  const activeExtraNote = activeWsId ? (extraNoteByWs[activeWsId] ?? "") : "";
  const activeActionError =
    actionError && activeWsId && actionError.workspaceId === activeWsId ? actionError : null;
  const highlightedDetachedSet = useMemo(
    () => new Set(activeActionError?.detachedIds ?? []),
    [activeActionError],
  );

  const fullDiffResult =
    wb.activeDiffResult && wb.activeDiffResult.detail !== "summary" ? wb.activeDiffResult : null;
  const diffFiles = useMemo(() => fullDiffResult?.files ?? [], [fullDiffResult]);
  // Keep annotation matching, draft validation and totals scoped to the workspace.
  const activeReview =
    wb.diffReview && activeWsId && wb.diffReview.workspaceId === activeWsId ? wb.diffReview : null;
  const activeOrigin =
    wb.diffReviewOrigin && activeWsId && wb.diffReviewOrigin.workspaceId === activeWsId
      ? wb.diffReviewOrigin
      : null;

  const isDisconnectedForTarget = Boolean(
    activeReview?.lineTarget && wb.connectionState !== "connected",
  );

  const isAwaitingTargetDiff = Boolean(
    activeReview?.lineTarget &&
      !isDisconnectedForTarget &&
      (!wb.diffError || wb.diffRefreshing) &&
      (!fullDiffResult ||
        wb.diffRefreshing ||
        (activeReview.awaitingScope != null &&
          fullDiffResult.scope !== activeReview.awaitingScope)),
  );

  const lineResolution: DiffTargetResolution | null = useMemo(() => {
    if (
      !activeReview?.lineTarget ||
      isDisconnectedForTarget ||
      isAwaitingTargetDiff ||
      wb.diffError ||
      !fullDiffResult
    ) {
      return null;
    }
    return resolveDiffTarget(fullDiffResult, activeReview.lineTarget);
  }, [
    activeReview,
    isDisconnectedForTarget,
    isAwaitingTargetDiff,
    wb.diffError,
    fullDiffResult,
  ]);

  const visibleFiles = useMemo(() => {
    if (!activeReview?.paths) return diffFiles;
    const paths = new Set(activeReview.paths);
    return diffFiles.filter((file) => {
      const key = getDiffFileKey(file);
      if (lineResolution?.status === "resolved" && lineResolution.fileKey === key) {
        return true;
      }
      return Boolean(
        (file.new_path && paths.has(file.new_path)) ||
          (file.old_path && paths.has(file.old_path)),
      );
    });
  }, [activeReview, diffFiles, lineResolution]);

  const target =
    !activeReview?.lineTarget && activeReview?.target
      ? visibleFiles.find(
          (file) => file.new_path === activeReview.target || file.old_path === activeReview.target,
        )
      : undefined;
  const targetKey = target ? getDiffFileKey(target) : null;
  const targetRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const collapsedMap = useMemo(
    () => (activeWsId ? (collapsedFilesByWs[activeWsId] ?? {}) : {}),
    [activeWsId, collapsedFilesByWs],
  );

  // Precision line/hunk/diff-note navigation: expand target file first, then scroll & pulse once mounted.
  useEffect(() => {
    if (
      !isActive ||
      !activeWsId ||
      !activeReview?.lineTarget ||
      !lineResolution ||
      lineResolution.status !== "resolved"
    ) {
      return;
    }
    const jumpKey = `${activeReview.nonce}:${lineResolution.firstLineKey}`;
    if (lastAppliedLineJumpKeyRef.current === jumpKey) return;

    if (collapsedMap[lineResolution.fileKey]) {
      setCollapsedFilesByWs((prev) => ({
        ...prev,
        [activeWsId]: { ...prev[activeWsId], [lineResolution.fileKey]: false },
      }));
      return;
    }

    const lineEl = findElementByDataAttr(
      listRef.current,
      "data-diff-line-key",
      lineResolution.firstLineKey,
    );
    if (!lineEl) return;

    lastAppliedLineJumpKeyRef.current = jumpKey;
    lineEl.scrollIntoView?.({ block: "center", inline: "nearest" });
    if (!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) {
      lineEl.animate?.(
        [
          { outline: "2px solid var(--harn-running)", outlineOffset: "-1px" },
          { outline: "2px solid transparent", outlineOffset: "-1px" },
        ],
        600,
      );
    }
  }, [isActive, activeWsId, activeReview, lineResolution, collapsedMap]);

  // File-level jump (`Review ↗` / single-file chip without precision lineTarget).
  useEffect(() => {
    if (!isActive || !activeReview || activeReview.lineTarget || !activeWsId) return;
    if (lastAppliedFileJumpNonceRef.current === activeReview.nonce) return;

    if (!activeReview.target) {
      if (listRef.current) listRef.current.scrollTop = 0;
      lastAppliedFileJumpNonceRef.current = activeReview.nonce;
      return;
    }
    if (!targetKey) return;

    if (collapsedMap[targetKey]) {
      setCollapsedFilesByWs((prev) => ({
        ...prev,
        [activeWsId]: { ...prev[activeWsId], [targetKey]: false },
      }));
      return;
    }

    const node = targetRef.current;
    if (!node) return;
    lastAppliedFileJumpNonceRef.current = activeReview.nonce;
    node.scrollIntoView?.({ block: "start" });
    if (!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) {
      node.animate?.(
        [{ borderColor: "var(--harn-running)" }, { borderColor: "var(--harn-border)" }],
        600,
      );
    }
  }, [activeReview, targetKey, activeWsId, isActive, collapsedMap]);

  // Honest fallback "View current file" from an unresolved target callout (never highlights lines).
  useEffect(() => {
    if (!isActive || !activeWsId || !fallbackReveal) return;
    if (lastAppliedFallbackNonceRef.current === fallbackReveal.nonce) return;

    if (collapsedMap[fallbackReveal.fileKey]) {
      setCollapsedFilesByWs((prev) => ({
        ...prev,
        [activeWsId]: { ...prev[activeWsId], [fallbackReveal.fileKey]: false },
      }));
      return;
    }

    const card = findElementByDataAttr(
      listRef.current,
      "data-diff-file-key",
      fallbackReveal.fileKey,
    );
    if (!card) return;
    lastAppliedFallbackNonceRef.current = fallbackReveal.nonce;
    card.scrollIntoView?.({ block: "start" });
    if (!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) {
      card.animate?.(
        [{ borderColor: "var(--harn-running)" }, { borderColor: "var(--harn-border)" }],
        600,
      );
    }
  }, [isActive, activeWsId, fallbackReveal, collapsedMap]);

  const baseRef = wb.activeDiffResult?.base_ref ?? wb.activeWorkspace?.base_ref ?? "main";
  const totalAdd = wb.activeDiffResult?.total_additions ?? 0;
  const totalDel = wb.activeDiffResult?.total_deletions ?? 0;
  const isActiveDraftStale = useMemo(() => {
    if (!activeDraft || !fullDiffResult) return false;
    return !isDraftAnchorValidInDiff(diffFiles, activeDraft.anchor);
  }, [activeDraft, fullDiffResult, diffFiles]);
  const activeDraftFileExists = useMemo(
    () =>
      Boolean(
        activeDraft && diffFiles.some((file) => getDiffFileKey(file) === activeDraft.anchor.fileKey),
      ),
    [activeDraft, diffFiles],
  );

  const activeEditDrafts = useMemo(
    () => (activeWsId ? (editDraftByWs[activeWsId] ?? {}) : {}),
    [activeWsId, editDraftByWs],
  );
  const openNotes = useMemo(
    () => wb.activeAnnotations.filter((a) => a.status === "open"),
    [wb.activeAnnotations],
  );
  const hasEditingOpenNotes = useMemo(
    () => openNotes.some((n) => activeEditDrafts[n.id] !== undefined),
    [openNotes, activeEditDrafts],
  );
  const detachedNotes = useMemo(
    () => wb.activeAnnotations.filter((a) => a.status === "detached"),
    [wb.activeAnnotations],
  );
  const wsThreads = useMemo(
    () => wb.threads.filter((t) => t.workspace_id === activeWsId),
    [wb.threads, activeWsId],
  );
  const threadTitleById = useMemo(
    () => new Map(wsThreads.map((t) => [t.id, t.title])),
    [wsThreads],
  );

  const { notesByFileKey, unmatchedNotes } = useMemo(() => {
    const byKey = new Map<string, DiffAnnotation[]>();
    const matchedIds = new Set<AnnotationId>();
    for (const file of diffFiles) {
      const key = getDiffFileKey(file);
      const list = wb.activeAnnotations.filter(
        (ann) => ann.status !== "detached" && fileMatchesAnnotation(file, ann),
      );
      if (list.length > 0) {
        byKey.set(key, list);
        for (const ann of list) matchedIds.add(ann.id);
      }
    }
    const unmatched = wb.activeAnnotations.filter(
      (ann) => ann.status !== "detached" && !matchedIds.has(ann.id),
    );
    return { notesByFileKey: byKey, unmatchedNotes: unmatched };
  }, [diffFiles, wb.activeAnnotations]);

  useEffect(() => {
    setSendMenuOpen(false);
    setScopeMenuOpen(false);
    setFallbackReveal(null);
  }, [activeWsId]);

  useEffect(() => {
    if (openNotes.length === 0) {
      setSendMenuOpen(false);
    }
  }, [openNotes.length]);

  const handleEditDraftChange = useCallback(
    (id: AnnotationId, nextDraft: string | null) => {
      if (!activeWsId) return;
      setEditDraftByWs((prev) => {
        const currentWs = prev[activeWsId] ?? {};
        if (nextDraft === null) {
          if (!(id in currentWs)) return prev;
          const nextWs = { ...currentWs };
          delete nextWs[id];
          if (Object.keys(nextWs).length === 0) {
            const next = { ...prev };
            delete next[activeWsId];
            return next;
          }
          return { ...prev, [activeWsId]: nextWs };
        }
        if (currentWs[id] === nextDraft) return prev;
        return { ...prev, [activeWsId]: { ...currentWs, [id]: nextDraft } };
      });
    },
    [activeWsId],
  );

  // Clear pending edit drafts only for annotations explicitly observed as no longer `open`.
  useEffect(() => {
    if (!activeWsId) return;
    const nonOpenIds = new Set(
      wb.activeAnnotations.filter((a) => a.status !== "open").map((a) => a.id),
    );
    if (nonOpenIds.size === 0) return;
    setEditDraftByWs((prev) => {
      const currentWs = prev[activeWsId];
      if (!currentWs) return prev;
      let changed = false;
      const nextWs: Record<AnnotationId, string> = {};
      for (const [id, text] of Object.entries(currentWs)) {
        if (nonOpenIds.has(id)) {
          changed = true;
        } else {
          nextWs[id] = text;
        }
      }
      if (!changed) return prev;
      if (Object.keys(nextWs).length === 0) {
        const next = { ...prev };
        delete next[activeWsId];
        return next;
      }
      return { ...prev, [activeWsId]: nextWs };
    });
  }, [activeWsId, wb.activeAnnotations]);

  const setNoteBusy = (id: AnnotationId, busy: boolean) => {
    setBusyNoteIds((prev) => {
      if (busy) return { ...prev, [id]: true };
      const next = { ...prev };
      delete next[id];
      return next;
    });
  };

  const clearDraftForWorkspace = (wsId: WorkspaceId) => {
    setDraftByWs((prev) => {
      if (!(wsId in prev)) return prev;
      const next = { ...prev };
      delete next[wsId];
      return next;
    });
  };

  const handleLineClick = (
    e: React.MouseEvent,
    file: FileDiff,
    hunk: DiffHunk,
    hunkIndex: number,
    side: DiffSide,
    lineNumber: number,
  ) => {
    if (!activeWsId || !fullDiffResult) return;
    const fileKey = getDiffFileKey(file);
    const filePath = getFileAnchorPath(file, side);
    const scope = fullDiffResult.scope;
    const prevAnchor = activeDraft?.anchor ?? null;

    if (
      e.shiftKey &&
      prevAnchor &&
      !isActiveDraftStale &&
      prevAnchor.fileKey === fileKey &&
      prevAnchor.side === side &&
      prevAnchor.scope === scope
    ) {
      const nextStart = Math.min(prevAnchor.anchorLine, lineNumber);
      const nextEnd = Math.max(prevAnchor.anchorLine, lineNumber);
      const canExtendOld =
        side === "old" &&
        prevAnchor.hunkFingerprint === hunk.hunk_fingerprint &&
        isContiguousDeletedRange(hunk, nextStart, nextEnd);

      if (side === "new" || canExtendOld) {
        const nextCaptured = captureAnchoredLines(file, side, nextStart, nextEnd, hunk);
        const nextFingerprints =
          side === "old"
            ? [hunk.hunk_fingerprint]
            : collectNewSideHunkFingerprints(file, nextStart, nextEnd, hunk.hunk_fingerprint);
        setDraftByWs((prev) => {
          const existing = prev[activeWsId];
          return {
            ...prev,
            [activeWsId]: {
              anchor: {
                ...prevAnchor,
                startLine: nextStart,
                endLine: nextEnd,
                hunkFingerprints: nextFingerprints,
                capturedLines: nextCaptured,
              },
              body: existing?.body ?? "",
              error: null,
            },
          };
        });
        return;
      }

      // Invalid Old-side Shift+click range: keep existing anchor and typed draft intact.
      setDraftByWs((prev) => {
        const existing = prev[activeWsId];
        if (!existing) return prev;
        return {
          ...prev,
          [activeWsId]: {
            ...existing,
            error: "Old-side ranges must cover consecutive deleted lines within the same hunk.",
          },
        };
      });
      return;
    }

    const capturedLines = captureAnchoredLines(file, side, lineNumber, lineNumber, hunk);
    const hunkFingerprints =
      side === "old"
        ? [hunk.hunk_fingerprint]
        : collectNewSideHunkFingerprints(file, lineNumber, lineNumber, hunk.hunk_fingerprint);

    setDraftByWs((prev) => {
      const existing = prev[activeWsId];
      // When re-anchoring a stale draft after a diff refresh, preserve the user's typed text.
      const preservedBody = isActiveDraftStale ? (existing?.body ?? "") : "";
      return {
        ...prev,
        [activeWsId]: {
          anchor: {
            workspaceId: activeWsId,
            scope,
            fileKey,
            filePath,
            side,
            hunkIndex,
            hunkFingerprint: hunk.hunk_fingerprint,
            hunkFingerprints,
            capturedLines,
            anchorLine: lineNumber,
            startLine: lineNumber,
            endLine: lineNumber,
          },
          body: preservedBody,
          error: null,
        },
      };
    });
  };

  const handleSaveDraft = async () => {
    if (!activeWsId || !activeDraft || savingDraft || isActiveDraftStale || wb.diffRefreshing) {
      return;
    }
    const trimmed = activeDraft.body.trim();
    if (!trimmed) return;
    const targetWsId = activeWsId;
    const anchor = activeDraft.anchor;
    setSavingDraft(true);
    try {
      await wb.createDiffAnnotation({
        workspaceId: targetWsId,
        filePath: anchor.filePath,
        side: anchor.side,
        scope: anchor.scope,
        startLine: anchor.startLine,
        endLine: anchor.endLine,
        hunkFingerprint: anchor.hunkFingerprint,
        bodyMd: trimmed,
      });
      clearDraftForWorkspace(targetWsId);
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to save review note";
      setDraftByWs((prev) => {
        const cur = prev[targetWsId];
        if (!cur) return prev;
        return { ...prev, [targetWsId]: { ...cur, error: message } };
      });
    } finally {
      setSavingDraft(false);
    }
  };

  const handleUpdateBody = async (note: DiffAnnotation, nextBody: string) => {
    setNoteBusy(note.id, true);
    try {
      await wb.updateDiffAnnotation({ annotationId: note.id, bodyMd: nextBody });
    } finally {
      setNoteBusy(note.id, false);
    }
  };

  const dismissResolvedDetachedError = (wsId: WorkspaceId, noteId: AnnotationId) => {
    setActionError((prev) => {
      if (!prev || prev.workspaceId !== wsId || prev.detachedIds.length === 0) return prev;
      if (!prev.detachedIds.includes(noteId)) return prev;
      const remaining = prev.detachedIds.filter((id) => id !== noteId);
      if (remaining.length === 0) return null;
      return { ...prev, detachedIds: remaining };
    });
  };

  const handleUpdateStatus = async (note: DiffAnnotation, nextStatus: AnnotationStatus) => {
    if (!activeWsId) return;
    const targetWsId = activeWsId;
    setNoteBusy(note.id, true);
    try {
      await wb.updateDiffAnnotation({ annotationId: note.id, status: nextStatus });
      if (nextStatus === "resolved") {
        dismissResolvedDetachedError(targetWsId, note.id);
      }
    } catch (err) {
      setActionError({
        workspaceId: targetWsId,
        message: err instanceof Error ? err.message : "Failed to update review note status",
        detachedIds: [],
      });
    } finally {
      setNoteBusy(note.id, false);
    }
  };

  const handleDeleteNote = async (note: DiffAnnotation) => {
    if (!activeWsId) return;
    const targetWsId = activeWsId;
    setNoteBusy(note.id, true);
    try {
      await wb.deleteDiffAnnotation(note.id);
      handleEditDraftChange(note.id, null);
      dismissResolvedDetachedError(targetWsId, note.id);
    } catch (err) {
      setActionError({
        workspaceId: targetWsId,
        message: err instanceof Error ? err.message : "Failed to delete review note",
        detachedIds: [],
      });
    } finally {
      setNoteBusy(note.id, false);
    }
  };

  const handleSendBatch = async (targetThreadId: ThreadId) => {
    if (
      !activeWsId ||
      openNotes.length === 0 ||
      sendingBatch ||
      sendingBatchRef.current ||
      hasEditingOpenNotes
    ) {
      return;
    }
    const targetWsId = activeWsId;
    const batchIds = openNotes.map((n) => n.id);
    sendingBatchRef.current = true;
    setSendingBatch(true);
    setSendingNoteIds(Object.fromEntries(batchIds.map((id) => [id, true])));
    setActionError((prev) => (prev?.workspaceId === targetWsId ? null : prev));
    try {
      await wb.sendAnnotationsBatch({
        workspaceId: targetWsId,
        annotationIds: batchIds,
        targetThreadId,
        extraNote: activeExtraNote,
      });
      setSendMenuOpen(false);
      setExtraNoteByWs((prev) => {
        if (!(targetWsId in prev)) return prev;
        const next = { ...prev };
        delete next[targetWsId];
        return next;
      });
    } catch (err) {
      setSendMenuOpen(false);
      if (
        err instanceof HarnRpcError &&
        (err.code === RPC_CODE_ANNOTATION_DETACHED ||
          err.structuredKind?.kind === "annotation_detached")
      ) {
        const detachedIds =
          err.structuredKind?.kind === "annotation_detached"
            ? err.structuredKind.annotation_ids
            : [];
        setDetachedOpenByWs((prev) => ({ ...prev, [targetWsId]: true }));
        setActionError({
          workspaceId: targetWsId,
          message:
            detachedIds.length > 0
              ? `${detachedIds.length} review ${detachedIds.length === 1 ? "note" : "notes"} detached because the target code changed. Review or resolve detached notes below, then send remaining open notes.`
              : err.message,
          detachedIds,
        });
      } else {
        setActionError({
          workspaceId: targetWsId,
          message: err instanceof Error ? err.message : "Failed to send review notes",
          detachedIds: [],
        });
      }
    } finally {
      sendingBatchRef.current = false;
      setSendingBatch(false);
      setSendingNoteIds({});
    }
  };

  const handleJumpToSentTurn = useCallback(
    (note: DiffAnnotation) => {
      if (!activeWsId || !note.sent_thread_id || !note.sent_turn_id) return;
      wb.jumpToThreadTurn({
        workspaceId: activeWsId,
        threadId: note.sent_thread_id,
        turnId: note.sent_turn_id,
        annotationId: note.id,
      });
    },
    [activeWsId, wb],
  );

  const handleLocateAnnotationInDiff = useCallback(
    (note: DiffAnnotation) => {
      if (!activeWsId) return;
      const targetLines = note.anchor?.target_lines ?? [];
      const evidence =
        targetLines.length > 0
          ? {
              targetLines,
              beforeContext: note.anchor?.before_context ?? [],
              afterContext: note.anchor?.after_context ?? [],
            }
          : undefined;
      wb.openDiffReview({
        lineTarget: {
          workspaceId: activeWsId,
          scope: note.scope,
          filePath: note.file_path,
          side: note.side,
          startLine: note.start_line,
          endLine: note.end_line,
          hunkFingerprint: note.hunk_fingerprint,
          evidence,
          annotationId: note.id,
          historicalNote: note.body_md,
        },
        switchScope: false,
      });
    },
    [activeWsId, wb],
  );

  const handleViewCurrentFile = (fallbackFileKey: string) => {
    if (!activeWsId) return;
    const exists = diffFiles.some((f) => getDiffFileKey(f) === fallbackFileKey);
    if (!exists) return;
    setCollapsedFilesByWs((prev) =>
      prev[activeWsId]?.[fallbackFileKey]
        ? { ...prev, [activeWsId]: { ...prev[activeWsId], [fallbackFileKey]: false } }
        : prev,
    );
    if (
      activeReview?.paths &&
      !visibleFiles.some((f) => getDiffFileKey(f) === fallbackFileKey)
    ) {
      wb.setDiffReview({ ...activeReview, paths: undefined });
    }
    const nextNonce = ++fallbackRevealNonceRef.current;
    setFallbackReveal({ fileKey: fallbackFileKey, nonce: nextNonce });
  };

  const dismissLineTarget = () => {
    if (!activeReview) return;
    if (activeReview.paths) {
      wb.setDiffReview({
        ...activeReview,
        lineTarget: undefined,
        awaitingScope: undefined,
      });
    } else {
      wb.setDiffReview(null);
    }
  };

  const canJumpToSentTurn = (note: DiffAnnotation) =>
    Boolean(
      (note.status === "sent" || note.status === "resolved") &&
        note.sent_thread_id &&
        note.sent_turn_id,
    );

  const originLabel = useMemo(() => {
    if (!activeOrigin) return null;
    if (activeOrigin.composingNewThread) return "new thread";
    if (activeOrigin.threadTitle && activeOrigin.turnIndex) {
      return `${activeOrigin.threadTitle} · Turn ${activeOrigin.turnIndex}`;
    }
    if (activeOrigin.threadTitle) return activeOrigin.threadTitle;
    if (activeOrigin.turnIndex) return `Turn ${activeOrigin.turnIndex}`;
    return "conversation";
  }, [activeOrigin]);

  const toggleFileCollapsed = (fileKey: string) => {
    if (!activeWsId) return;
    setCollapsedFilesByWs((prev) => {
      const wsMap = prev[activeWsId] ?? {};
      return {
        ...prev,
        [activeWsId]: { ...wsMap, [fileKey]: !wsMap[fileKey] },
      };
    });
  };

  return (
    <div className={isActive ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
      <header
        className={`relative flex shrink-0 items-center justify-between gap-2 px-3 select-none ${
          singlePane ? "h-[44px]" : "h-[36px]"
        }`}
        style={{
          borderBottom: `1px solid ${singlePane ? "var(--harn-border)" : "var(--harn-border-subtle)"}`,
        }}
      >
        <div className="flex min-w-0 items-center gap-2">
          {singlePane && (
            <span
              className="text-[13px] font-semibold tracking-[-0.015em]"
              style={{ color: "var(--harn-fg)" }}
            >
              Changes
            </span>
          )}

          <div ref={scopeMenuRef} className="relative">
            <button
              type="button"
              onClick={() => setScopeMenuOpen((v) => !v)}
              aria-expanded={scopeMenuOpen}
              aria-label="Diff scope"
              className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[6px] px-1.5 text-[11.5px] font-medium transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
              style={{
                background: scopeMenuOpen ? "var(--harn-hover)" : "transparent",
                color: "var(--harn-fg-2)",
              }}
            >
              <span className="truncate">
                {wb.diffScope === "working_tree" ? "Working tree" : `Against ${baseRef}`}
              </span>
              <ChevronDown size={11} style={{ opacity: 0.7 }} />
            </button>

            {scopeMenuOpen && (
              <div
                role="menu"
                aria-label="Diff source scope"
                className="absolute left-0 top-7 z-30 flex w-[184px] flex-col gap-0.5 rounded-[9px] p-1"
                style={{
                  background: "var(--harn-canvas)",
                  border: "1px solid var(--harn-border-strong)",
                  boxShadow: "var(--harn-popover-shadow)",
                }}
              >
                {(
                  [
                    ["working_tree", "Working tree"],
                    ["against_base", `Against ${baseRef}`],
                  ] as [DiffScope, string][]
                ).map(([scope, label]) => (
                  <button
                    key={scope}
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      wb.setDiffScope(scope);
                      setScopeMenuOpen(false);
                    }}
                    className="flex cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                    style={{
                      background: wb.diffScope === scope ? "var(--harn-active)" : "transparent",
                      color: "var(--harn-fg)",
                    }}
                  >
                    <span className="truncate">{label}</span>
                    {wb.diffScope === scope && <Check size={12} className="shrink-0" />}
                  </button>
                ))}
              </div>
            )}
          </div>

          {(totalAdd > 0 || totalDel > 0) && (
            <span className="harn-mono text-[11.5px]">
              <span style={{ color: "var(--harn-diff-add-fg)" }}>+{totalAdd}</span>{" "}
              <span style={{ color: "var(--harn-diff-del-fg)" }}>-{totalDel}</span>
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {openNotes.length > 0 && (
            <div ref={sendMenuRef} className="relative mr-1">
              <button
                type="button"
                disabled={sendingBatch}
                onClick={() => setSendMenuOpen((v) => !v)}
                aria-expanded={sendMenuOpen}
                className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-60"
                style={{
                  border: "1px solid var(--harn-border-strong)",
                  color: "var(--harn-fg)",
                }}
              >
                <Send size={10.5} />
                <span>
                  Send {openNotes.length} {openNotes.length === 1 ? "note" : "notes"} to ▾
                </span>
              </button>

              {sendMenuOpen && (
                <div
                  role="dialog"
                  aria-label="Send review notes batch"
                  className="absolute right-0 top-8 z-30 flex w-[256px] flex-col gap-1.5 rounded-[9px] p-2"
                  style={{
                    background: "var(--harn-canvas)",
                    border: "1px solid var(--harn-border-strong)",
                    boxShadow: "var(--harn-popover-shadow)",
                  }}
                >
                  <textarea
                    rows={2}
                    value={activeExtraNote}
                    disabled={sendingBatch}
                    aria-label="Extra note for batch"
                    onChange={(e) => {
                      if (!activeWsId) return;
                      setExtraNoteByWs((prev) => ({ ...prev, [activeWsId]: e.target.value }));
                    }}
                    placeholder="Optional instruction for the agent..."
                    className="w-full resize-none rounded-[6px] px-2 py-1.5 text-[12px] outline-none"
                    style={{
                      background: "var(--harn-elevated)",
                      border: "1px solid var(--harn-border)",
                      color: "var(--harn-fg)",
                    }}
                  />

                  {hasEditingOpenNotes && (
                    <div
                      role="alert"
                      className="rounded-[6px] px-2 py-1.5 text-[11.5px]"
                      style={{
                        background: "var(--harn-decision-bg)",
                        border: "1px solid var(--harn-decision-bd)",
                        color: "var(--harn-decision-fg)",
                      }}
                    >
                      Save or cancel open note edits before sending.
                    </div>
                  )}

                  <div className="harn-scroll flex max-h-[220px] flex-col gap-0.5 overflow-y-auto">
                    {wsThreads.length === 0 ? (
                      <div
                        className="flex items-center justify-between px-1.5 py-1 text-[11.5px]"
                        style={{ color: "var(--harn-fg-muted)" }}
                      >
                        <span>No threads yet</span>
                        <button
                          type="button"
                          onClick={() => {
                            setSendMenuOpen(false);
                            wb.startNewThreadDraft();
                          }}
                          className="cursor-pointer font-medium hover:underline"
                          style={{ color: "var(--harn-fg)" }}
                        >
                          New thread
                        </button>
                      </div>
                    ) : (
                      wsThreads.map((t) => {
                        const sendable = isThreadSendable(t.status.state);
                        return (
                          <button
                            key={t.id}
                            type="button"
                            disabled={!sendable || sendingBatch || hasEditingOpenNotes}
                            onClick={() => void handleSendBatch(t.id)}
                            className="flex cursor-pointer items-center justify-between gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                            style={{ color: "var(--harn-fg)" }}
                          >
                            <span className="inline-flex min-w-0 items-center gap-1.5">
                              <StatusGlyph state={t.status.state} />
                              <span className="truncate">{t.title}</span>
                            </span>
                            {!sendable && (
                              <span
                                className="harn-mono shrink-0 text-[10.5px]"
                                style={{ color: "var(--harn-fg-muted)" }}
                              >
                                {threadUnavailableReason(t.status.state)}
                              </span>
                            )}
                          </button>
                        );
                      })
                    )}
                  </div>

                  <button
                    type="button"
                    disabled={sendingBatch}
                    onClick={() => {
                      setSendMenuOpen(false);
                      for (const n of openNotes) {
                        wb.addComposerChip(buildDiffNoteChip(n, { origin: "manual", diffFiles }));
                      }
                      wb.notify(`Attached ${openNotes.length} note(s) as composer chips`);
                    }}
                    className="cursor-pointer rounded-[5px] px-2 py-1.5 text-left text-[12px] hover:bg-[var(--harn-hover)] disabled:opacity-50"
                    style={{
                      borderTop: "1px solid var(--harn-border-subtle)",
                      color: "var(--harn-fg-2)",
                    }}
                  >
                    Attach as composer chips
                  </button>
                </div>
              )}
            </div>
          )}

          <button
            type="button"
            disabled={!activeWsId || wb.diffLoading}
            onClick={() => void wb.refreshDiff()}
            aria-label="Refresh diff"
            className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <RefreshCw size={12.5} className={wb.diffLoading ? "animate-spin" : ""} />
          </button>

          {singlePane && (
            <>
              <button
                type="button"
                onClick={wb.openNewLauncherPane}
                aria-label="Add side panel"
                className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <Plus size={14} />
              </button>
              <button
                type="button"
                onClick={() => wb.setInspectorOpen(false)}
                aria-label="Hide panel"
                className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <PanelRightClose size={13.5} />
              </button>
              <button
                type="button"
                onClick={() => wb.closeSidePane(paneId)}
                aria-label="Close panel"
                className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <X size={14} />
              </button>
            </>
          )}
        </div>
      </header>

      {(activeOrigin || activeReview?.paths) && (
        <div
          className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--harn-border)] px-3 py-1.5 text-[12px]"
          style={{ background: "var(--harn-elevated)" }}
        >
          <div className="flex min-w-0 items-center gap-2">
            {activeOrigin && originLabel && (
              <button
                type="button"
                onClick={() => wb.returnFromDiffReview()}
                className="inline-flex h-6 min-w-0 cursor-pointer items-center gap-1 rounded-[5px] px-1.5 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg)" }}
              >
                <ArrowLeft size={11.5} className="shrink-0" />
                <span className="truncate">Back to {originLabel}</span>
              </button>
            )}
            {activeReview?.paths && (
              <span className="text-[var(--harn-fg-2)]">Turn files · {visibleFiles.length}</span>
            )}
          </div>
          {activeReview?.paths && (
            <button
              type="button"
              onClick={() =>
                wb.setDiffReview(
                  activeReview.lineTarget ? { ...activeReview, paths: undefined } : null,
                )
              }
              className="shrink-0 cursor-pointer hover:underline"
            >
              Show all {diffFiles.length}
            </button>
          )}
        </div>
      )}
      <div ref={listRef} className="harn-scroll flex flex-1 flex-col gap-3 overflow-y-auto p-3">
        {isDisconnectedForTarget && activeReview?.lineTarget && (
          <div
            role="alert"
            data-diff-target-status="unresolved"
            data-diff-target-reason="disconnected"
            className="flex flex-col gap-2 rounded-[8px] px-3 py-2.5 text-[12px]"
            style={{
              background: "var(--harn-decision-bg)",
              border: "1px solid var(--harn-decision-bd)",
              color: "var(--harn-decision-fg)",
            }}
          >
            <div className="flex items-start justify-between gap-2">
              <div className="flex items-start gap-2">
                <AlertTriangle size={13.5} className="mt-0.5 shrink-0" />
                <div className="flex min-w-0 flex-col gap-0.5">
                  <span className="font-medium">
                    Cannot verify target lines while disconnected from harnd. Reconnect to inspect
                    the current diff.
                  </span>
                  <span className="harn-mono text-[11px] opacity-85">
                    {activeReview.lineTarget.filePath} ·{" "}
                    {formatDiffLineRange(
                      activeReview.lineTarget.side,
                      activeReview.lineTarget.startLine,
                      activeReview.lineTarget.endLine,
                    )}{" "}
                    · {formatDiffScopeLabel(activeReview.lineTarget.scope, baseRef)}
                  </span>
                </div>
              </div>
              <button
                type="button"
                onClick={dismissLineTarget}
                aria-label="Dismiss navigation warning"
                className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
              >
                <X size={11} />
              </button>
            </div>
            {activeReview.lineTarget.evidence &&
              activeReview.lineTarget.evidence.targetLines.length > 0 && (
                <pre
                  data-diff-historical-snapshot="true"
                  className="harn-mono harn-scroll max-h-36 overflow-x-auto rounded-[6px] px-2.5 py-1.5 text-[11.5px] leading-[1.5]"
                  style={{
                    background: "var(--harn-code-bg)",
                    border: "1px solid var(--harn-border)",
                    color: "var(--harn-fg)",
                  }}
                >
                  {activeReview.lineTarget.evidence.targetLines
                    .map((line) => (activeReview.lineTarget!.side === "old" ? `-${line}` : line))
                    .join("\n")}
                </pre>
              )}
            {activeReview.lineTarget.historicalNote && (
              <div
                className="rounded-[6px] px-2.5 py-1.5 text-[12px]"
                style={{ background: "var(--harn-canvas)", color: "var(--harn-fg)" }}
              >
                {activeReview.lineTarget.historicalNote}
              </div>
            )}
          </div>
        )}

        {isAwaitingTargetDiff && activeReview?.lineTarget && (
          <div
            role="status"
            className="rounded-[8px] px-3 py-2 text-[12px]"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border)",
              color: "var(--harn-fg-2)",
            }}
          >
            Locating {activeReview.lineTarget.filePath} (
            {formatDiffLineRange(
              activeReview.lineTarget.side,
              activeReview.lineTarget.startLine,
              activeReview.lineTarget.endLine,
            )}
            )...
          </div>
        )}

        {!isAwaitingTargetDiff &&
          activeReview?.lineTarget &&
          lineResolution?.status === "resolved" &&
          lineResolution.relocated && (
            <div
              role="status"
              data-diff-target-status="relocated"
              className="flex items-center justify-between gap-2 rounded-[8px] px-3 py-2 text-[12px]"
              style={{
                background: "var(--harn-running-bg)",
                border: "1px solid var(--harn-running)",
                color: "var(--harn-fg)",
              }}
            >
              <span className="harn-mono text-[11.5px]">
                Relocated {lineResolution.filePath} (
                {formatDiffLineRange(
                  activeReview.lineTarget.side,
                  activeReview.lineTarget.startLine,
                  activeReview.lineTarget.endLine,
                )}{" "}
                →{" "}
                {formatDiffLineRange(
                  lineResolution.side,
                  lineResolution.startLine,
                  lineResolution.endLine,
                )}
                )
              </span>
              <button
                type="button"
                onClick={dismissLineTarget}
                aria-label="Dismiss relocation notice"
                className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
              >
                <X size={11} />
              </button>
            </div>
          )}

        {!isAwaitingTargetDiff &&
          activeReview?.lineTarget &&
          lineResolution?.status === "unresolved" && (
            <div
              role="alert"
              data-diff-target-status="unresolved"
              data-diff-target-reason={lineResolution.reason}
              className="flex flex-col gap-2 rounded-[8px] px-3 py-2.5 text-[12px]"
              style={{
                background: "var(--harn-decision-bg)",
                border: "1px solid var(--harn-decision-bd)",
                color: "var(--harn-decision-fg)",
              }}
            >
              <div className="flex items-start justify-between gap-2">
                <div className="flex items-start gap-2">
                  <AlertTriangle size={13.5} className="mt-0.5 shrink-0" />
                  <div className="flex min-w-0 flex-col gap-0.5">
                    <span className="font-medium">{lineResolution.message}</span>
                    <span className="harn-mono text-[11px] opacity-85">
                      {activeReview.lineTarget.filePath} ·{" "}
                      {formatDiffLineRange(
                        activeReview.lineTarget.side,
                        activeReview.lineTarget.startLine,
                        activeReview.lineTarget.endLine,
                      )}{" "}
                      · {formatDiffScopeLabel(activeReview.lineTarget.scope, baseRef)}
                    </span>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={dismissLineTarget}
                  aria-label="Dismiss navigation warning"
                  className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
                >
                  <X size={11} />
                </button>
              </div>

              {activeReview.lineTarget.evidence &&
                activeReview.lineTarget.evidence.targetLines.length > 0 && (
                  <pre
                    data-diff-historical-snapshot="true"
                    className="harn-mono harn-scroll max-h-36 overflow-x-auto rounded-[6px] px-2.5 py-1.5 text-[11.5px] leading-[1.5]"
                    style={{
                      background: "var(--harn-code-bg)",
                      border: "1px solid var(--harn-border)",
                      color: "var(--harn-fg)",
                    }}
                  >
                    {activeReview.lineTarget.evidence.targetLines
                      .map((line) => (activeReview.lineTarget!.side === "old" ? `-${line}` : line))
                      .join("\n")}
                  </pre>
                )}

              {activeReview.lineTarget.historicalNote && (
                <div
                  className="rounded-[6px] px-2.5 py-1.5 text-[12px]"
                  style={{ background: "var(--harn-canvas)", color: "var(--harn-fg)" }}
                >
                  {activeReview.lineTarget.historicalNote}
                </div>
              )}

              {(lineResolution.reason === "scope_mismatch" || lineResolution.fallbackFileKey) && (
                <div className="flex flex-wrap items-center gap-2">
                  {lineResolution.reason === "scope_mismatch" && lineResolution.expectedScope && (
                    <button
                      type="button"
                      onClick={() =>
                        wb.openDiffReview({
                          lineTarget: activeReview.lineTarget,
                          switchScope: true,
                        })
                      }
                      className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
                      style={{
                        background: "var(--harn-canvas)",
                        border: "1px solid var(--harn-border-strong)",
                        color: "var(--harn-fg)",
                      }}
                    >
                      Switch to {formatDiffScopeLabel(lineResolution.expectedScope, baseRef)}
                    </button>
                  )}
                  {lineResolution.fallbackFileKey && (
                    <button
                      type="button"
                      onClick={() => handleViewCurrentFile(lineResolution.fallbackFileKey!)}
                      className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
                      style={{
                        background: "var(--harn-canvas)",
                        border: "1px solid var(--harn-border-strong)",
                        color: "var(--harn-fg)",
                      }}
                    >
                      View current file
                    </button>
                  )}
                </div>
              )}
            </div>
          )}
        {activeActionError && (
          <div
            role="alert"
            className="flex items-start justify-between gap-2 rounded-[8px] px-3 py-2 text-[12px]"
            style={{
              background:
                activeActionError.detachedIds.length > 0
                  ? "var(--harn-decision-bg)"
                  : "var(--harn-error-bg)",
              border: `1px solid ${
                activeActionError.detachedIds.length > 0
                  ? "var(--harn-decision-bd)"
                  : "var(--harn-error-bd)"
              }`,
              color:
                activeActionError.detachedIds.length > 0
                  ? "var(--harn-decision-fg)"
                  : "var(--harn-error-fg)",
            }}
          >
            <div className="flex items-start gap-2">
              <AlertTriangle size={13} className="mt-0.5 shrink-0" />
              <span>{activeActionError.message}</span>
            </div>
            <button
              type="button"
              onClick={() => setActionError(null)}
              aria-label="Dismiss error"
              className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
            >
              <X size={11} />
            </button>
          </div>
        )}

        {wb.annotationsError && (
          <div
            role="alert"
            className="flex items-center justify-between gap-2 rounded-[8px] px-3 py-2 text-[12px]"
            style={{
              background: "var(--harn-error-bg)",
              border: "1px solid var(--harn-error-bd)",
              color: "var(--harn-error-fg)",
            }}
          >
            <span>{wb.annotationsError}</span>
            <button
              type="button"
              onClick={() => void wb.refreshDiff()}
              className="shrink-0 cursor-pointer font-medium hover:underline"
            >
              Retry
            </button>
          </div>
        )}

        {wb.activeDiffResult?.is_truncated && (
          <div
            className="rounded-[8px] px-3 py-2 text-[12px]"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border)",
              color: "var(--harn-fg-2)",
            }}
          >
            Diff truncated to stay within size limits; some files or hunks may be omitted.
          </div>
        )}

        {detachedNotes.length > 0 && (
          <div
            className="rounded-[8px] px-3 py-2 text-[12px]"
            style={{
              background: "var(--harn-elevated)",
              border: `1px solid ${
                highlightedDetachedSet.size > 0 ? "var(--harn-decision-bd)" : "var(--harn-border)"
              }`,
            }}
          >
            <button
              type="button"
              onClick={() =>
                activeWsId &&
                setDetachedOpenByWs((prev) => ({ ...prev, [activeWsId]: !prev[activeWsId] }))
              }
              aria-expanded={detachedOpen}
              className="flex w-full cursor-pointer items-center justify-between text-left font-medium"
              style={{ color: "var(--harn-fg-2)" }}
            >
              <span className="inline-flex items-center gap-1.5">
                {detachedOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                <span>Detached notes ({detachedNotes.length})</span>
              </span>
              <span className="harn-mono text-[11px]" style={{ color: "var(--harn-decision-fg)" }}>
                outdated lines
              </span>
            </button>
            {detachedOpen && (
              <div className="mt-2 flex flex-col gap-1.5">
                {detachedNotes.map((dn) => (
                  <AnnotationCard
                    key={dn.id}
                    note={dn}
                    currentScope={wb.diffScope}
                    showFilePath
                    highlighted={highlightedDetachedSet.has(dn.id)}
                    busy={Boolean(busyNoteIds[dn.id])}
                    onLocateInDiff={handleLocateAnnotationInDiff}
                    onUpdateBody={handleUpdateBody}
                    onUpdateStatus={handleUpdateStatus}
                    onDelete={handleDeleteNote}
                  />
                ))}
              </div>
            )}
          </div>
        )}

        {wb.diffError && (
          <div
            role="alert"
            className="flex flex-col items-center gap-2 rounded-[9px] px-4 py-6 text-center text-[12.5px]"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border)",
              color: "var(--harn-fg-2)",
            }}
          >
            <AlertTriangle size={16} style={{ color: "var(--harn-decision-fg)" }} />
            <div style={{ color: "var(--harn-fg)" }}>{wb.diffError}</div>
            <button
              type="button"
              onClick={() => void wb.refreshDiff()}
              className="mt-1 inline-flex h-7 cursor-pointer items-center gap-1 rounded-[6px] px-2.5 text-[12px] font-medium hover:bg-[var(--harn-hover)]"
              style={{
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            >
              <RefreshCw size={11.5} />
              <span>Retry</span>
            </button>
          </div>
        )}

        {!wb.diffError && !activeWsId && (
          <div className="py-12 text-center text-[13px]" style={{ color: "var(--harn-fg-muted)" }}>
            Select a workspace to inspect changes.
          </div>
        )}

        {!wb.diffError && activeWsId && (wb.diffLoading || wb.diffRefreshing) && !fullDiffResult && (
          <div className="py-12 text-center text-[13px]" style={{ color: "var(--harn-fg-muted)" }}>
            Loading diff...
          </div>
        )}

        {!wb.diffError &&
          activeWsId &&
          fullDiffResult &&
          visibleFiles.length === 0 && (
            <div className="py-12 text-center text-[13px]" style={{ color: "var(--harn-fg-muted)" }}>
              {activeReview?.paths ? "No files from this turn in the current diff." :
                wb.diffScope === "working_tree"
                ? `Working tree clean for ${wb.activeWorkspace?.name ?? "workspace"}.`
                : `No changes against ${baseRef} for ${wb.activeWorkspace?.name ?? "workspace"}.`}
            </div>
          )}

        {visibleFiles.map((file) => {
          const fileKey = getDiffFileKey(file);
          const displayPath = getFileDisplayPath(file);
          const editorTargetPath = file.new_path ?? file.old_path ?? displayPath;
          const collapsed = Boolean(collapsedMap[fileKey]);
          const fileNotes = notesByFileKey.get(fileKey) ?? [];
          const statusStyle = fileStatusStyle(file.status);
          const fileDraft = activeDraft && activeDraft.anchor.fileKey === fileKey ? activeDraft : null;

          return (
            <div
              key={fileKey}
              ref={fileKey === targetKey ? targetRef : undefined}
              data-diff-file-key={fileKey}
              data-file-status={file.status}
              className="shrink-0 overflow-hidden rounded-[9px]"
              style={{
                background: "var(--harn-code-bg)",
                border: "1px solid var(--harn-border)",
              }}
            >
              <div
                className="harn-mono flex items-center justify-between gap-2 px-2.5 py-2 text-[12px]"
                style={{
                  background: "var(--harn-elevated)",
                  borderBottom: collapsed ? undefined : "1px solid var(--harn-border)",
                }}
              >
                <button
                  type="button"
                  onClick={() => toggleFileCollapsed(fileKey)}
                  aria-expanded={!collapsed}
                  className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left"
                >
                  <span className="shrink-0" style={{ color: "var(--harn-fg-muted)" }}>
                    {collapsed ? <ChevronRight size={12.5} /> : <ChevronDown size={12.5} />}
                  </span>
                  <span
                    className="shrink-0 rounded-[4px] px-1 py-0.5 text-[10px] font-medium"
                    style={{ background: statusStyle.bg, color: statusStyle.fg }}
                  >
                    {file.status}
                  </span>
                  <span className="truncate" style={{ color: "var(--harn-fg)" }}>
                    {displayPath}
                  </span>
                </button>

                <div className="flex shrink-0 items-center gap-2">
                  {!file.is_binary && (file.additions > 0 || file.deletions > 0) && (
                    <span>
                      <span style={{ color: "var(--harn-diff-add-fg)" }}>+{file.additions}</span>{" "}
                      <span style={{ color: "var(--harn-diff-del-fg)" }}>-{file.deletions}</span>
                    </span>
                  )}
                  <button
                    type="button"
                    onClick={() => {
                      if (!wb.hasExtensions) {
                        wb.notify("Open in $EDITOR requires desktop shell integration (Gate 2+)");
                        return;
                      }
                      wb.notify(`Opened ${editorTargetPath} in $EDITOR`);
                    }}
                    aria-label={`Open ${editorTargetPath} in $EDITOR`}
                    className="cursor-pointer hover:opacity-100"
                    style={{ color: "var(--harn-fg-muted)" }}
                  >
                    <ExternalLink size={12} />
                  </button>
                </div>
              </div>

              {!collapsed && (
                <>
                  {file.is_binary ? (
                    <div
                      className="px-3 py-2.5 text-[12px]"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      Binary file diff is not displayed.
                    </div>
                  ) : file.is_truncated ? (
                    <div
                      className="px-3 py-2.5 text-[12px]"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      File diff truncated due to size limits.
                    </div>
                  ) : file.hunks.length === 0 ? (
                    <div
                      className="px-3 py-2.5 text-[12px]"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      {file.status === "renamed"
                        ? "Renamed without textual changes."
                        : "No textual hunks."}
                    </div>
                  ) : (
                    <div className="harn-scroll overflow-x-auto">
                      {file.hunks.map((hunk, hunkIdx) => (
                        <div key={`${fileKey}_hunk_${hunkIdx}_${hunk.hunk_fingerprint}`}>
                          <div
                            className="harn-mono px-3 py-1 text-[11px]"
                            style={{
                              background: "var(--harn-elevated)",
                              color: "var(--harn-fg-muted)",
                              borderTop: hunkIdx > 0 ? "1px solid var(--harn-border-subtle)" : undefined,
                              borderBottom: "1px solid var(--harn-border-subtle)",
                            }}
                          >
                            {hunk.header}
                          </div>

                          <div className="py-1">
                            {hunk.lines.map((line, lineIdx) => {
                              const lineKey = getDiffLineKey(fileKey, hunkIdx, lineIdx);
                              const isTargetLine = Boolean(
                                lineResolution?.status === "resolved" &&
                                  lineResolution.matchedLineKeys.has(lineKey),
                              );
                              const isSelected = Boolean(
                                fileDraft &&
                                  !isActiveDraftStale &&
                                  ((fileDraft.anchor.side === "old" &&
                                    line.kind === "deleted" &&
                                    line.old_line != null &&
                                    fileDraft.anchor.hunkFingerprint === hunk.hunk_fingerprint &&
                                    line.old_line >= fileDraft.anchor.startLine &&
                                    line.old_line <= fileDraft.anchor.endLine) ||
                                    (fileDraft.anchor.side === "new" &&
                                      line.kind !== "deleted" &&
                                      line.new_line != null &&
                                      line.new_line >= fileDraft.anchor.startLine &&
                                      line.new_line <= fileDraft.anchor.endLine)),
                              );

                              const rowBg = isSelected
                                ? "var(--harn-running-bg)"
                                : line.kind === "added"
                                  ? "var(--harn-diff-add-bg)"
                                  : line.kind === "deleted"
                                    ? "var(--harn-diff-del-bg)"
                                    : "transparent";
                              const rowFg =
                                line.kind === "added"
                                  ? "var(--harn-diff-add-fg)"
                                  : line.kind === "deleted"
                                    ? "var(--harn-diff-del-fg)"
                                    : "var(--harn-fg-2)";

                              return (
                                <div
                                  key={lineKey}
                                  data-diff-line-key={lineKey}
                                  data-diff-target-line={isTargetLine ? "true" : undefined}
                                  data-diff-target-side={
                                    isTargetLine && lineResolution?.status === "resolved"
                                      ? lineResolution.side
                                      : undefined
                                  }
                                  className="harn-mono flex min-w-max pr-4 text-[12px] leading-[1.6]"
                                  style={{ background: rowBg, color: rowFg }}
                                >
                                  {line.kind === "deleted" && line.old_line != null ? (
                                    <button
                                      type="button"
                                      onClick={(e) =>
                                        handleLineClick(e, file, hunk, hunkIdx, "old", line.old_line!)
                                      }
                                      aria-label={`Annotate ${getFileAnchorPath(file, "old")} old line ${line.old_line}`}
                                      className="w-9 shrink-0 cursor-pointer pr-1.5 text-right select-none hover:bg-[var(--harn-hover)] hover:font-semibold"
                                      style={{ color: "var(--harn-fg-muted)" }}
                                    >
                                      {line.old_line}
                                    </button>
                                  ) : (
                                    <span
                                      className="w-9 shrink-0 pr-1.5 text-right select-none opacity-55"
                                      style={{ color: "var(--harn-fg-muted)" }}
                                    >
                                      {line.old_line ?? ""}
                                    </span>
                                  )}

                                  {line.kind !== "deleted" && line.new_line != null ? (
                                    <button
                                      type="button"
                                      onClick={(e) =>
                                        handleLineClick(e, file, hunk, hunkIdx, "new", line.new_line!)
                                      }
                                      aria-label={`Annotate ${getFileAnchorPath(file, "new")} new line ${line.new_line}`}
                                      className="w-9 shrink-0 cursor-pointer pr-2 text-right select-none hover:bg-[var(--harn-hover)] hover:font-semibold"
                                      style={{ color: "var(--harn-fg-muted)" }}
                                    >
                                      {line.new_line}
                                    </button>
                                  ) : (
                                    <span
                                      className="w-9 shrink-0 pr-2 select-none"
                                      aria-hidden="true"
                                    />
                                  )}

                                  <span className="whitespace-pre">
                                    {line.kind === "added"
                                      ? "+"
                                      : line.kind === "deleted"
                                        ? "-"
                                        : " "}
                                    {line.content}
                                  </span>
                                </div>
                              );
                            })}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}

                  {fileNotes.length > 0 && (
                    <div className="flex flex-col gap-1.5 px-2.5 pb-2.5 pt-1">
                      {fileNotes.map((note) => (
                        <AnnotationCard
                          key={note.id}
                          note={note}
                          currentScope={wb.diffScope}
                          sentThreadTitle={
                            note.sent_thread_id
                              ? (threadTitleById.get(note.sent_thread_id) ?? null)
                              : null
                          }
                          canJumpToSentTurn={canJumpToSentTurn(note)}
                          busy={Boolean(busyNoteIds[note.id] || sendingNoteIds[note.id])}
                          editingDraft={activeEditDrafts[note.id]}
                          onEditDraftChange={handleEditDraftChange}
                          onJumpToSentTurn={handleJumpToSentTurn}
                          onLocateInDiff={handleLocateAnnotationInDiff}
                          onUpdateBody={handleUpdateBody}
                          onUpdateStatus={handleUpdateStatus}
                          onDelete={handleDeleteNote}
                        />
                      ))}
                    </div>
                  )}

                  {fileDraft && (
                    <div
                      className="mx-2.5 mb-2.5 flex flex-col gap-2 rounded-[7px] p-2.5"
                      style={{
                        background: "var(--harn-canvas)",
                        border: `1px solid ${
                          isActiveDraftStale
                            ? "var(--harn-decision-bd)"
                            : "var(--harn-border-strong)"
                        }`,
                      }}
                    >
                      <div
                        className="harn-mono flex items-center justify-between text-[11px]"
                        style={{ color: "var(--harn-fg-muted)" }}
                      >
                        <span>
                          {fileDraft.anchor.side === "old" ? "Old" : "New"} L
                          {fileDraft.anchor.startLine}
                          {fileDraft.anchor.endLine !== fileDraft.anchor.startLine
                            ? `-${fileDraft.anchor.endLine}`
                            : ""}{" "}
                          · Shift+click for range
                        </span>
                      </div>
                      {isActiveDraftStale && (
                        <div
                          role="alert"
                          className="rounded-[6px] px-2 py-1.5 text-[11.5px]"
                          style={{
                            background: "var(--harn-decision-bg)",
                            border: "1px solid var(--harn-decision-bd)",
                            color: "var(--harn-decision-fg)",
                          }}
                        >
                          Selected lines changed after diff refresh. Click a line to re-anchor this
                          draft, or cancel.
                        </div>
                      )}
                      <textarea
                        rows={2}
                        value={fileDraft.body}
                        disabled={savingDraft}
                        onChange={(e) => {
                          if (!activeWsId) return;
                          const nextVal = e.target.value;
                          setDraftByWs((prev) => {
                            const cur = prev[activeWsId];
                            if (!cur) return prev;
                            return { ...prev, [activeWsId]: { ...cur, body: nextVal } };
                          });
                        }}
                        onKeyDown={(e) => {
                          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                            e.preventDefault();
                            void handleSaveDraft();
                          } else if (e.key === "Escape" && activeWsId) {
                            e.preventDefault();
                            e.stopPropagation();
                            clearDraftForWorkspace(activeWsId);
                          }
                        }}
                        placeholder="Write Markdown review note..."
                        className="w-full resize-none rounded-[6px] px-2.5 py-1.5 text-[12.5px] outline-none"
                        style={{
                          background: "var(--harn-elevated)",
                          border: "1px solid var(--harn-border)",
                          color: "var(--harn-fg)",
                        }}
                      />
                      {fileDraft.error && (
                        <div
                          role="alert"
                          className="text-[11.5px]"
                          style={{ color: "var(--harn-error-fg)" }}
                        >
                          {fileDraft.error}
                        </div>
                      )}
                      <div className="flex justify-end gap-1.5">
                        <button
                          type="button"
                          disabled={savingDraft}
                          onClick={() => activeWsId && clearDraftForWorkspace(activeWsId)}
                          className="h-6 cursor-pointer rounded-[5px] px-2 text-[12px] hover:bg-[var(--harn-hover)] disabled:opacity-50"
                          style={{ color: "var(--harn-fg-2)" }}
                        >
                          Cancel
                        </button>
                        <button
                          type="button"
                          disabled={
                            savingDraft ||
                            isActiveDraftStale ||
                            wb.diffRefreshing ||
                            !fileDraft.body.trim()
                          }
                          onClick={() => void handleSaveDraft()}
                          className="h-6 cursor-pointer rounded-[5px] px-2.5 text-[12px] font-medium disabled:cursor-not-allowed disabled:opacity-50"
                          style={{
                            background: "var(--harn-ink-bg)",
                            color: "var(--harn-ink-fg)",
                          }}
                        >
                          {savingDraft ? "Saving..." : "Save note"}
                        </button>
                      </div>
                    </div>
                  )}
                </>
              )}
            </div>
          );
        })}

        {fullDiffResult && activeDraft && !activeDraftFileExists && (
          <div
            role="alert"
            className="flex flex-col gap-2 rounded-[8px] p-2.5 text-[12px]"
            style={{
              background: "var(--harn-decision-bg)",
              border: "1px solid var(--harn-decision-bd)",
              color: "var(--harn-decision-fg)",
            }}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="harn-mono text-[11px]">
                Draft on {activeDraft.anchor.filePath} (
                {activeDraft.anchor.side === "old" ? "Old" : "New"} L{activeDraft.anchor.startLine}
                {activeDraft.anchor.endLine !== activeDraft.anchor.startLine
                  ? `-${activeDraft.anchor.endLine}`
                  : ""}
                ) is no longer in this diff. Click a line to re-anchor, or discard.
              </span>
              <button
                type="button"
                onClick={() => activeWsId && clearDraftForWorkspace(activeWsId)}
                className="shrink-0 cursor-pointer rounded-[5px] px-2 py-0.5 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
              >
                Discard
              </button>
            </div>
            {activeDraft.body.trim() && (
              <div
                className="rounded-[6px] px-2.5 py-1.5 text-[12px]"
                style={{ background: "var(--harn-canvas)", color: "var(--harn-fg)" }}
              >
                {activeDraft.body}
              </div>
            )}
          </div>
        )}

        {unmatchedNotes.length > 0 && (
          <div
            className="flex flex-col gap-1.5 rounded-[9px] p-2.5"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border)",
            }}
          >
            <div
              className="text-[11.5px] font-medium"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              Notes outside current diff ({unmatchedNotes.length})
            </div>
            {unmatchedNotes.map((note) => (
              <AnnotationCard
                key={note.id}
                note={note}
                currentScope={wb.diffScope}
                showFilePath
                sentThreadTitle={
                  note.sent_thread_id
                    ? (threadTitleById.get(note.sent_thread_id) ?? null)
                    : null
                }
                canJumpToSentTurn={canJumpToSentTurn(note)}
                busy={Boolean(busyNoteIds[note.id] || sendingNoteIds[note.id])}
                editingDraft={activeEditDrafts[note.id]}
                onEditDraftChange={handleEditDraftChange}
                onJumpToSentTurn={handleJumpToSentTurn}
                onLocateInDiff={handleLocateAnnotationInDiff}
                onUpdateBody={handleUpdateBody}
                onUpdateStatus={handleUpdateStatus}
                onDelete={handleDeleteNote}
              />
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
