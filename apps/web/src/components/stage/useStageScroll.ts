import { useCallback, useEffect, useRef, useState } from "react";
import type { Thread } from "@/generated/protocol";
import { summarizePromptFirstLine } from "@/lib/promptAttachments";
import type { ProjectedTimeline } from "@/state/timelineProjection";
import type { WorkbenchContextValue } from "@/state/types";
import type { ThreadSearchOrigin } from "./ThreadSearch";

/** Bottom proximity threshold (px) that counts as following the live edge (spec §6). */
const STICKY_BOTTOM_THRESHOLD_PX = 48;
/** Tighter downward re-attach threshold so small upward wheel nudges never snap back. */
const REATTACH_BOTTOM_THRESHOLD_PX = 24;

interface PromptBreadcrumb {
  turnKey: string;
  turnIndex: number;
  summary: string;
}

export function useStageScroll(
  wb: WorkbenchContextValue,
  activeThread: Thread | null,
  projection: ProjectedTimeline,
  showNewThreadBrief: boolean,
) {
  const {
    clearPendingTurnJump,
    clearPendingScrollRestore,
    confirmThreadOutcomeVisible,
    saveThreadScrollTop,
    getThreadScrollTop,
    notify,
  } = wb;
  const activeThreadId = activeThread?.id ?? null;
  const activeThreadIdRef = useRef<string | null>(activeThreadId);
  activeThreadIdRef.current = activeThreadId;
  const searchOrigin = useRef<ThreadSearchOrigin | null>(null);

  // Viewport-owned scroll state (spec §6)
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const contentRef = useRef<HTMLDivElement | null>(null);
  const followByThreadRef = useRef(new Map<string, boolean>());
  const isFollowingRef = useRef(true);
  const programmaticScrollRef = useRef(false);
  const lastScrollTopRef = useRef(0);
  const scrollMetricsRafRef = useRef<number | null>(null);
  const [isFollowing, setIsFollowing] = useState(true);
  const [visibleTurnIndex, setVisibleTurnIndex] = useState(1);
  const [promptBreadcrumb, setPromptBreadcrumb] = useState<PromptBreadcrumb | null>(null);

  const updateFollowingState = useCallback((next: boolean) => {
    isFollowingRef.current = next;
    setIsFollowing(next);
    const tid = activeThreadIdRef.current;
    if (tid) {
      followByThreadRef.current.set(tid, next);
    }
  }, []);

  const isScrollNearBottom = useCallback((el: HTMLDivElement, threshold = STICKY_BOTTOM_THRESHOLD_PX): boolean => {
    return el.scrollHeight - el.scrollTop - el.clientHeight <= threshold;
  }, []);

  const scrollProgrammatically = useCallback((el: HTMLDivElement, targetTop: number) => {
    programmaticScrollRef.current = true;
    el.scrollTop = targetTop;
    lastScrollTopRef.current = targetTop;
    queueMicrotask(() => {
      programmaticScrollRef.current = false;
    });
  }, []);

  const handleDisclosureClick = (event: React.MouseEvent<HTMLDivElement>) => {
    if (!(event.target instanceof Element) || !event.target.closest("button[aria-expanded]")) return;
    const el = event.currentTarget;
    const threadId = activeThreadId;
    // Measure the user's disclosure before ResizeObserver follows the new bottom.
    requestAnimationFrame(() => {
      if (threadId !== activeThreadIdRef.current || searchOrigin.current) return;
      lastScrollTopRef.current = el.scrollTop;
      updateFollowingState(isScrollNearBottom(el, REATTACH_BOTTOM_THRESHOLD_PX));
    });
  };

  const alignScrollToBottom = useCallback(
    (el: HTMLDivElement) => {
      scrollProgrammatically(el, Math.max(0, el.scrollHeight - el.clientHeight));
    },
    [scrollProgrammatically],
  );

  const hasActiveTimelineSelection = useCallback((): boolean => {
    if (typeof window === "undefined") return false;
    const sel = window.getSelection();
    const content = contentRef.current;
    if (!sel || sel.isCollapsed || !content || !sel.anchorNode) return false;
    return content.contains(sel.anchorNode);
  }, []);

  const checkOutcomeVisibilityAndMarkRead = useCallback(() => {
    if (showNewThreadBrief || !activeThread) return;
    if (activeThread.status.state !== "ready") return;
    if (wb.connectionState !== "connected") return;
    if (
      typeof document !== "undefined" &&
      (document.visibilityState !== "visible" ||
        (typeof document.hasFocus === "function" && !document.hasFocus()))
    ) {
      return;
    }
    // Require authoritative paginated history to be fully loaded before clearing `ready`.
    if (!wb.loadedThreadIds.has(activeThread.id)) return;
    const el = scrollRef.current;
    if (el && isScrollNearBottom(el)) {
      confirmThreadOutcomeVisible(activeThread.id);
    }
  }, [
    showNewThreadBrief,
    activeThread,
    wb.connectionState,
    wb.loadedThreadIds,
    isScrollNearBottom,
    confirmThreadOutcomeVisible,
  ]);

  const turnsRef = useRef(projection.turns);
  turnsRef.current = projection.turns;

  const computeScrollOverlays = useCallback(() => {
    const scrollEl = scrollRef.current;
    const turns = turnsRef.current;
    if (!scrollEl || showNewThreadBrief || turns.length === 0) {
      setPromptBreadcrumb(null);
      return;
    }

    const viewportRect = scrollEl.getBoundingClientRect();
    const turnEls = scrollEl.querySelectorAll<HTMLElement>("[data-turn-key]");
    if (turnEls.length === 0) {
      setPromptBreadcrumb(null);
      return;
    }

    let currentIdx = turns.length;
    let nextBreadcrumb: PromptBreadcrumb | null = null;

    for (const el of turnEls) {
      const rect = el.getBoundingClientRect();
      if (rect.bottom > viewportRect.top + 32) {
        const idxAttr = Number(el.getAttribute("data-turn-index") ?? "1");
        if (Number.isFinite(idxAttr) && idxAttr >= 1) {
          currentIdx = idxAttr;
        }
        const promptEl = el.querySelector<HTMLElement>("[data-turn-prompt]");
        const turnKey = el.getAttribute("data-turn-key") ?? "";
        const tallEnough = rect.height > Math.max(240, viewportRect.height * 0.85);
        if (promptEl && tallEnough) {
          const promptRect = promptEl.getBoundingClientRect();
          if (promptRect.bottom < viewportRect.top + 4) {
            const turn = turns.find((t) => t.turnKey === turnKey);
            nextBreadcrumb = {
              turnKey,
              turnIndex: idxAttr,
              summary: summarizePromptFirstLine(turn?.userItem?.text ?? "", `Turn ${idxAttr}`, 84, turn?.userItem?.context),
            };
          }
        }
        break;
      }
    }

    setVisibleTurnIndex(currentIdx);
    setPromptBreadcrumb((prev) => {
      if (
        prev?.turnKey === nextBreadcrumb?.turnKey &&
        prev?.summary === nextBreadcrumb?.summary
      ) {
        return prev;
      }
      return nextBreadcrumb;
    });
  }, [showNewThreadBrief]);

  const scheduleScrollOverlays = useCallback(() => {
    if (scrollMetricsRafRef.current !== null) return;
    if (typeof requestAnimationFrame === "function") {
      scrollMetricsRafRef.current = requestAnimationFrame(() => {
        scrollMetricsRafRef.current = null;
        computeScrollOverlays();
      });
    } else {
      computeScrollOverlays();
    }
  }, [computeScrollOverlays]);

  // Attach ResizeObserver once per thread (never recreated on stream ticks) for smooth sticky bottom.
  useEffect(() => {
    const scrollEl = scrollRef.current;
    const contentEl = contentRef.current;
    if (!scrollEl || !contentEl || typeof ResizeObserver === "undefined") return;

    const ro = new ResizeObserver(() => {
      if (isFollowingRef.current && !hasActiveTimelineSelection()) {
        alignScrollToBottom(scrollEl);
      }
      scheduleScrollOverlays();
    });

    ro.observe(scrollEl);
    ro.observe(contentEl);
    return () => ro.disconnect();
  }, [alignScrollToBottom, scheduleScrollOverlays, hasActiveTimelineSelection, activeThreadId, showNewThreadBrief]);

  // Restore scroll mode ONLY on thread switch or explicit `Mod+[` / Diff-review return anchor.
  const computeScrollOverlaysRef = useRef(computeScrollOverlays);
  computeScrollOverlaysRef.current = computeScrollOverlays;
  const lastRestoredNonceRef = useRef(0);
  const lastThreadRestoredRef = useRef<string | null>(null);
  const turnHighlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const turnHighlightElRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const scrollEl = scrollRef.current;

    if (!activeThreadId || !scrollEl) {
      lastThreadRestoredRef.current = null;
      setPromptBreadcrumb(null);
      setIsFollowing(true);
      isFollowingRef.current = true;
      setVisibleTurnIndex(1);
      return;
    }

    // While a cross-thread "View message" jump is pending for this thread, suppress auto-follow
    // so history pagination never snaps the viewport to the bottom before the target turn mounts.
    if (wb.pendingTurnJump && wb.pendingTurnJump.threadId === activeThreadId) {
      lastThreadRestoredRef.current = activeThreadId;
      setPromptBreadcrumb(null);
      updateFollowingState(false);
      return;
    }

    if (
      wb.pendingScrollRestore &&
      wb.pendingScrollRestore.threadId === activeThreadId &&
      wb.pendingScrollRestore.nonce !== lastRestoredNonceRef.current
    ) {
      lastThreadRestoredRef.current = activeThreadId;
      setPromptBreadcrumb(null);
      if (!wb.loadedThreadIds.has(activeThreadId)) {
        updateFollowingState(false);
        return;
      }
      lastRestoredNonceRef.current = wb.pendingScrollRestore.nonce;
      const { scrollTop, turnKey, nonce } = wb.pendingScrollRestore;
      clearPendingScrollRestore(nonce);
      if (scrollTop !== undefined) {
        saveThreadScrollTop(activeThreadId, scrollTop);
        scrollProgrammatically(scrollEl, scrollTop);
        const near = scrollEl.scrollHeight > 0 ? isScrollNearBottom(scrollEl) : scrollTop === 0;
        updateFollowingState(near);
      } else if (turnKey) {
        const target =
          Array.from(scrollEl.querySelectorAll<HTMLElement>("[data-turn-key]")).find(
            (el) => el.getAttribute("data-turn-key") === turnKey,
          ) ?? null;
        updateFollowingState(false);
        if (target) {
          programmaticScrollRef.current = true;
          target.scrollIntoView?.({ behavior: "auto", block: "start" });
          queueMicrotask(() => {
            programmaticScrollRef.current = false;
            computeScrollOverlaysRef.current();
          });
        }
      }
      computeScrollOverlaysRef.current();
      return;
    }

    // Never re-run default thread-entry scroll restoration just because pending jump/restore
    // cleared or `loadedThreadIds` updated for the already-active thread.
    if (lastThreadRestoredRef.current === activeThreadId) {
      return;
    }
    lastThreadRestoredRef.current = activeThreadId;
    setPromptBreadcrumb(null);

    const savedFollow = followByThreadRef.current.get(activeThreadId) ?? true;
    updateFollowingState(savedFollow);

    if (savedFollow) {
      if (!hasActiveTimelineSelection()) {
        alignScrollToBottom(scrollEl);
      }
    } else {
      const savedTop = getThreadScrollTop(activeThreadId);
      if (savedTop !== undefined) {
        scrollProgrammatically(scrollEl, savedTop);
      }
    }
    computeScrollOverlaysRef.current();
  }, [
    activeThreadId,
    wb.pendingScrollRestore,
    wb.pendingTurnJump,
    wb.loadedThreadIds,
    clearPendingScrollRestore,
    saveThreadScrollTop,
    getThreadScrollTop,
    scrollProgrammatically,
    alignScrollToBottom,
    hasActiveTimelineSelection,
    isScrollNearBottom,
    updateFollowingState,
  ]);

  // Execute cross-thread or same-thread "View message" jumps once history is loaded and the target turn mounts.
  useEffect(() => {
    const jump = wb.pendingTurnJump;
    if (!jump || !activeThreadId || jump.threadId !== activeThreadId || showNewThreadBrief) return;
    // Wait until full history pagination completes so a live `event_appended` on an unvisited
    // thread cannot prematurely consume the jump before older turns are prepended above it.
    if (!wb.loadedThreadIds.has(activeThreadId)) return;
    const scrollEl = scrollRef.current;
    if (!scrollEl) return;

    const targetTurn = jump.turnId
      ? projection.turns.find((t) => t.turnId === jump.turnId)
      : jump.annotationId
        ? projection.turns.find((t) =>
            t.userItem?.context?.attachments.some(
              (att) =>
                att.kind === "diff_note" &&
                att.diff_note?.origin === "batch" &&
                att.diff_note.annotation_id === jump.annotationId,
            ),
          )
        : undefined;

    if (!targetTurn) {
      clearPendingTurnJump(jump.nonce);
      notify("Receiving message could not be found in thread history.");
      return;
    }

    const turnNode =
      Array.from(scrollEl.querySelectorAll<HTMLElement>("[data-turn-key]")).find(
        (el) => el.getAttribute("data-turn-key") === targetTurn.turnKey,
      ) ?? null;
    if (!turnNode) return;

    updateFollowingState(false);
    programmaticScrollRef.current = true;
    turnNode.scrollIntoView?.({ behavior: "auto", block: "start" });
    lastScrollTopRef.current = scrollEl.scrollTop;

    const highlightTarget =
      turnNode.querySelector<HTMLElement>("[data-turn-prompt]") ?? turnNode;
    if (turnHighlightTimerRef.current) clearTimeout(turnHighlightTimerRef.current);
    if (turnHighlightElRef.current && turnHighlightElRef.current !== highlightTarget) {
      delete turnHighlightElRef.current.dataset.turnJumpHighlight;
    }
    turnHighlightElRef.current = highlightTarget;
    highlightTarget.dataset.turnJumpHighlight = "true";
    if (!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) {
      highlightTarget.animate?.(
        [
          { outlineColor: "var(--harn-running)", outlineWidth: "2px", outlineStyle: "solid" },
          { outlineColor: "transparent", outlineWidth: "2px", outlineStyle: "solid" },
        ],
        600,
      );
    }
    turnHighlightTimerRef.current = setTimeout(() => {
      delete highlightTarget.dataset.turnJumpHighlight;
      if (turnHighlightElRef.current === highlightTarget) {
        turnHighlightElRef.current = null;
      }
      turnHighlightTimerRef.current = null;
    }, 900);

    clearPendingTurnJump(jump.nonce);
    queueMicrotask(() => {
      programmaticScrollRef.current = false;
      computeScrollOverlaysRef.current();
    });
  }, [
    activeThreadId,
    wb.pendingTurnJump,
    wb.loadedThreadIds,
    projection.turns,
    showNewThreadBrief,
    updateFollowingState,
    clearPendingTurnJump,
    notify,
  ]);

  useEffect(() => {
    return () => {
      if (turnHighlightTimerRef.current) clearTimeout(turnHighlightTimerRef.current);
      if (turnHighlightElRef.current) {
        delete turnHighlightElRef.current.dataset.turnJumpHighlight;
        turnHighlightElRef.current = null;
      }
    };
  }, []);

  // Align bottom when new turns/decisions arrive while following (for environments without ResizeObserver ticks).
  useEffect(() => {
    const scrollEl = scrollRef.current;
    if (!scrollEl || showNewThreadBrief) return;
    if (isFollowingRef.current && !hasActiveTimelineSelection()) {
      alignScrollToBottom(scrollEl);
    }
  }, [
    projection.turns.length,
    projection.activeDecision?.approvalId,
    wb.pendingSend?.localId,
    showNewThreadBrief,
    alignScrollToBottom,
    hasActiveTimelineSelection,
  ]);

  // Visibility-gated `thread.mark_read`: only mark ready threads read when loaded, focused, and at bottom.
  useEffect(() => {
    checkOutcomeVisibilityAndMarkRead();
    const onFocusOrVisible = () => checkOutcomeVisibilityAndMarkRead();
    window.addEventListener("focus", onFocusOrVisible);
    document.addEventListener("visibilitychange", onFocusOrVisible);
    return () => {
      window.removeEventListener("focus", onFocusOrVisible);
      document.removeEventListener("visibilitychange", onFocusOrVisible);
    };
  }, [checkOutcomeVisibilityAndMarkRead, isFollowing, activeThreadId, projection.turns.length]);

  useEffect(() => {
    return () => {
      if (scrollMetricsRafRef.current !== null && typeof cancelAnimationFrame === "function") {
        cancelAnimationFrame(scrollMetricsRafRef.current);
      }
    };
  }, []);

  const handleScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;

    if (searchOrigin.current) return;
    const tid = activeThreadIdRef.current;
    if (tid) {
      saveThreadScrollTop(tid, el.scrollTop);
    }

    if (!programmaticScrollRef.current) {
      const delta = el.scrollTop - lastScrollTopRef.current;
      const near = isScrollNearBottom(el);
      if (delta < -2) {
        // Any upward scroll detaches sticky follow — never snap back even inside the bottom band.
        if (isFollowingRef.current) {
          updateFollowingState(false);
        }
      } else if (
        delta > 0 &&
        !isFollowingRef.current &&
        isScrollNearBottom(el, REATTACH_BOTTOM_THRESHOLD_PX)
      ) {
        updateFollowingState(true);
      } else if (!near && isFollowingRef.current) {
        updateFollowingState(false);
      }
    }
    lastScrollTopRef.current = el.scrollTop;

    if (isScrollNearBottom(el)) {
      checkOutcomeVisibilityAndMarkRead();
    }

    scheduleScrollOverlays();
  }, [
    searchOrigin,
    saveThreadScrollTop,
    isScrollNearBottom,
    updateFollowingState,
    checkOutcomeVisibilityAndMarkRead,
    scheduleScrollOverlays,
  ]);

  const handleWheel = useCallback(
    (e: React.WheelEvent<HTMLDivElement>) => {
      const el = scrollRef.current;
      if (!el) return;
      if (e.deltaY < 0 && el.scrollHeight > el.clientHeight + 4) {
        if (isFollowingRef.current) {
          updateFollowingState(false);
        }
      }
    },
    [updateFollowingState],
  );

  const handleJumpToLatest = useCallback(() => {
    const el = scrollRef.current;
    updateFollowingState(true);
    if (el) {
      alignScrollToBottom(el);
    }
    checkOutcomeVisibilityAndMarkRead();
  }, [updateFollowingState, alignScrollToBottom, checkOutcomeVisibilityAndMarkRead]);

  const handleJumpToTurn = useCallback(
    (turnKey: string) => {
      const el = scrollRef.current;
      if (!el) return;
      const target = el.querySelector<HTMLElement>(`[data-turn-key="${CSS.escape(turnKey)}"]`);
      if (!target) return;
      updateFollowingState(false);
      programmaticScrollRef.current = true;
      target.scrollIntoView({ behavior: "auto", block: "start" });
      queueMicrotask(() => {
        programmaticScrollRef.current = false;
        computeScrollOverlays();
      });
    },
    [updateFollowingState, computeScrollOverlays],
  );

  return {
    scrollRef,
    contentRef,
    searchOrigin,
    isFollowing,
    isFollowingRef,
    visibleTurnIndex,
    promptBreadcrumb,
    turnsRef,
    scrollProgrammatically,
    updateFollowingState,
    handleScroll,
    handleWheel,
    handleDisclosureClick,
    handleJumpToLatest,
    handleJumpToTurn,
  };
}
