import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, ArrowLeft, ChevronDown, ChevronRight, RefreshCw, X } from "lucide-react";
import {
  RPC_CODE_ANNOTATION_DETACHED,
  type AnnotationId,
  type AnnotationStatus,
  type DiffAnnotation,
  type DiffHunk,
  type DiffSide,
  type FileDiff,
  type ThreadId,
  type WorkspaceId,
} from "@/generated/protocol";
import { getDiffFileKey, resolveDiffTarget, type DiffTargetResolution } from "@/lib/diffTarget";
import { extractAnchorSnapshotFromDiff } from "@/lib/promptAttachments";
import { HarnRpcError } from "@/rpc";
import { useWorkbench } from "@/state/workbenchStore";
import { AnnotationCard, type AnnotationCardProps } from "./diff/AnnotationCard";
import {
  captureAnchoredLines,
  collectNewSideHunkFingerprints,
  fileMatchesAnnotation,
  findElementByDataAttr,
  getFileAnchorPath,
  isContiguousDeletedRange,
  isDraftAnchorValidInDiff,
  type ActionErrorState,
  type WorkspaceNoteDraft,
} from "./diff/diffAnchorUtils";
import { DiffFileCard } from "./diff/DiffFileCard";
import { DiffPaneHeader } from "./diff/DiffPaneHeader";
import { DiffTargetBanner } from "./diff/DiffTargetBanner";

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
    Record<WorkspaceId, Record<AnnotationId, { text: string; revision: number }>>
  >({});
  const [actionError, setActionError] = useState<ActionErrorState | null>(null);
  const [detachedOpenByWs, setDetachedOpenByWs] = useState<Record<WorkspaceId, boolean>>({});
  const [fallbackReveal, setFallbackReveal] = useState<{ fileKey: string; nonce: number } | null>(
    null,
  );

  const sendingBatchRef = useRef(false);
  const lastAppliedLineJumpKeyRef = useRef<string | null>(null);
  const lastAppliedFileJumpNonceRef = useRef(0);
  const lastAppliedFallbackNonceRef = useRef(0);
  const fallbackRevealNonceRef = useRef(0);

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
    setFallbackReveal(null);
  }, [activeWsId]);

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
        if (currentWs[id]?.text === nextDraft) return prev;
        const revision = currentWs[id]?.revision ?? wb.activeAnnotations.find((a) => a.id === id)?.revision;
        if (revision == null) return prev;
        return { ...prev, [activeWsId]: { ...currentWs, [id]: { text: nextDraft, revision } } };
      });
    },
    [activeWsId, wb.activeAnnotations],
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
      const nextWs: typeof currentWs = {};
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

  const handleDraftChange = (body: string) => {
    if (!activeWsId) return;
    setDraftByWs((prev) => {
      const cur = prev[activeWsId];
      if (!cur) return prev;
      return { ...prev, [activeWsId]: { ...cur, body } };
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
      const observed = extractAnchorSnapshotFromDiff(fullDiffResult?.files ?? [], {
        file_path: anchor.filePath,
        side: anchor.side,
        start_line: anchor.startLine,
        end_line: anchor.endLine,
        hunk_fingerprint: anchor.hunkFingerprint,
      });
      if (!observed?.target_lines) throw new Error("Select a contiguous range of visible lines.");
      await wb.createDiffAnnotation({
        expectedAnchor: {
          target_lines: anchor.capturedLines.map((line) => line.content),
          before_context: observed.before_context ?? [],
          after_context: observed.after_context ?? [],
        },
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
      await wb.updateDiffAnnotation({
        annotationId: note.id,
        expectedRevision: activeEditDrafts[note.id]?.revision ?? note.revision,
        bodyMd: nextBody,
      });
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
      await wb.updateDiffAnnotation({ annotationId: note.id, expectedRevision: note.revision, status: nextStatus });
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
      setExtraNoteByWs((prev) => {
        if (!(targetWsId in prev)) return prev;
        const next = { ...prev };
        delete next[targetWsId];
        return next;
      });
    } catch (err) {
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

  const annotationProps = (note: DiffAnnotation): AnnotationCardProps => ({
    note,
    currentScope: wb.diffScope,
    sentThreadTitle: note.sent_thread_id ? (threadTitleById.get(note.sent_thread_id) ?? null) : null,
    canJumpToSentTurn: Boolean(
      (note.status === "sent" || note.status === "resolved") &&
        note.sent_thread_id &&
        note.sent_turn_id,
    ),
    busy: Boolean(busyNoteIds[note.id] || sendingNoteIds[note.id]),
    editingDraft: activeEditDrafts[note.id]?.text,
    onEditDraftChange: handleEditDraftChange,
    onJumpToSentTurn: handleJumpToSentTurn,
    onLocateInDiff: handleLocateAnnotationInDiff,
    onUpdateBody: handleUpdateBody,
    onUpdateStatus: handleUpdateStatus,
    onDelete: handleDeleteNote,
  });

  const handleOpenEditor = (path: string) => {
    if (!wb.hasExtensions) {
      wb.notify("Open in $EDITOR requires desktop shell integration (Gate 2+)");
      return;
    }
    wb.notify(`Opened ${path} in $EDITOR`);
  };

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
      <DiffPaneHeader
        paneId={paneId}
        singlePane={singlePane}
        baseRef={baseRef}
        openNotes={openNotes}
        diffFiles={diffFiles}
        wsThreads={wsThreads}
        activeExtraNote={activeExtraNote}
        hasEditingOpenNotes={hasEditingOpenNotes}
        sendingBatch={sendingBatch}
        onExtraNoteChange={(value) => {
          if (activeWsId) setExtraNoteByWs((prev) => ({ ...prev, [activeWsId]: value }));
        }}
        onSendBatch={handleSendBatch}
      />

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
        {activeReview?.lineTarget && (
          <DiffTargetBanner
            target={activeReview.lineTarget}
            baseRef={baseRef}
            resolution={
              isDisconnectedForTarget ? "disconnected" : isAwaitingTargetDiff ? "awaiting" : lineResolution
            }
            onDismiss={dismissLineTarget}
            onViewCurrentFile={handleViewCurrentFile}
          />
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
          return (
            <DiffFileCard
              key={fileKey}
              fileKey={fileKey}
              file={file}
              targetRef={fileKey === targetKey ? targetRef : undefined}
              collapsed={Boolean(collapsedMap[fileKey])}
              lineResolution={lineResolution}
              fileNotes={notesByFileKey.get(fileKey) ?? []}
              annotationProps={annotationProps}
              fileDraft={activeDraft?.anchor.fileKey === fileKey ? activeDraft : null}
              isActiveDraftStale={isActiveDraftStale}
              savingDraft={savingDraft}
              diffRefreshing={wb.diffRefreshing}
              onToggle={toggleFileCollapsed}
              onOpenEditor={handleOpenEditor}
              onLineClick={handleLineClick}
              onDraftChange={handleDraftChange}
              onCancelDraft={() => activeWsId && clearDraftForWorkspace(activeWsId)}
              onSaveDraft={handleSaveDraft}
            />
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
              <AnnotationCard key={note.id} {...annotationProps(note)} showFilePath />
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
