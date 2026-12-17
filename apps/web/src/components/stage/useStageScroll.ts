import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { Thread } from "@/generated/protocol";
import { summarizePromptFirstLine } from "@/lib/promptAttachments";
import type { ProjectedTimeline } from "@/state/timelineProjection";
import type { WorkbenchContextValue } from "@/state/types";
import type { ThreadSearchOrigin } from "./ThreadSearch";

/** Bottom proximity threshold (px) that counts as following the live edge (spec §6). */
const STICKY_BOTTOM_THRESHOLD_PX = 48;
/** Tighter downward re-attach threshold so small upward wheel nudges never snap back. */
const REATTACH_BOTTOM_THRESHOLD_PX = 24;

function maxScrollTop(el: HTMLDivElement): number {
  return Math.max(0, el.scrollHeight - el.clientHeight);
}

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
  useEffect(() => {
    const live = new Set(wb.threads.map((t) => t.id));
    for (const id of followByThreadRef.current.keys()) {
      if (!live.has(id)) followByThreadRef.current.delete(id);
    }
  }, [wb.threads]);
  const isFollowingRef = useRef(true);
  const programmaticScrollRef = useRef<number | null>(null);
  const disclosureRafRef = useRef<number | null>(null);
  const lastScrollTopRef = useRef(0);
  const lastMaxScrollTopRef = useRef(0);
  const scrollMetricsRafRef = useRef<number | null>(null);
  const pinnedTurnIndexRef = useRef<number | null>(null);
  const [isFollowing, setIsFollowing] = useState(true);
  const [visibleTurnIndex, setVisibleTurnIndex] = useState(1);
  const [promptBreadcrumb, setPromptBreadcrumb] = useState<PromptBreadcrumb | null>(null);

  useLayoutEffect(() => {
    const el = scrollRef.current!;
    programmaticScrollRef.current = null;
    pinnedTurnIndexRef.current = null;
    lastScrollTopRef.current = el.scrollTop;
    lastMaxScrollTopRef.current = maxScrollTop(el);
  }, [activeThreadId]);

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

  const scrollProgrammatically = useCallback((el: HTMLDivElement, target: number | HTMLElement) => {
    if (typeof target === "number") {
      el.scrollTop = target;
    } else {
      // Scroll ONLY `el` (never outer `overflow-hidden` wrappers) and match `py-6` (24px) top inset.
      const elRect = el.getBoundingClientRect();
      const targetRect = target.getBoundingClientRect();
      const desiredTop = el.scrollTop + (targetRect.top - elRect.top) - 24;
      el.scrollTop = Math.max(0, desiredTop);
    }
    // Scroll events arrive asynchronously and the browser may clamp or round the write.
    programmaticScrollRef.current = el.scrollTop;
    lastScrollTopRef.current = el.scrollTop;
    lastMaxScrollTopRef.current = maxScrollTop(el);
  }, []);

  const handleDisclosureClick = (event: React.MouseEvent<HTMLDivElement>) => {
    if (!(event.target instanceof Element) || !event.target.closest("button[aria-expanded]")) return;
    const el = event.currentTarget;
    const threadId = activeThreadId;
    // Measure the user's disclosure before ResizeObserver follows the new bottom.
    if (disclosureRafRef.current !== null) cancelAnimationFrame(disclosureRafRef.current);
    disclosureRafRef.current = requestAnimationFrame(() => {
      disclosureRafRef.current = null;
      if (threadId !== activeThreadIdRef.current || searchOrigin.current) return;
      lastScrollTopRef.current = el.scrollTop;
      lastMaxScrollTopRef.current = maxScrollTop(el);
      updateFollowingState(isScrollNearBottom(el, REATTACH_BOTTOM_THRESHOLD_PX));
    });
  };

  const alignScrollToBottom = useCallback(
    (el: HTMLDivElement) => {
      const target = maxScrollTop(el);
      if (el.scrollTop !== target) scrollProgrammatically(el, target);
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
    if (searchOrigin.current) return;
    const scrollEl = scrollRef.current;
    const turns = turnsRef.current;
    if (!scrollEl || showNewThreadBrief || turns.length === 0) {
      setPromptBreadcrumb(null);
      return;
    }

    const viewportRect = scrollEl.getBoundingClientRect();
    const top = viewportRect.top + 32;
    let current: Element | null = null;
    let height = 0;
    if (isFollowingRef.current) {
      // Pending sends, the live status and the selection menu can trail the last article.
      const timeline = contentRef.current?.firstElementChild;
      for (let el = timeline?.lastElementChild; el; el = el.previousElementSibling) {
        if (!el.hasAttribute("data-turn-key")) continue;
        const rect = el.getBoundingClientRect();
        if (rect.bottom <= top) break;
        current = el;
        height = rect.height;
      }
    } else {
      for (const el of scrollEl.querySelectorAll<HTMLElement>("[data-turn-key]")) {
        const rect = el.getBoundingClientRect();
        if (rect.bottom > top) {
          current = el;
          height = rect.height;
          break;
        }
      }
    }
    const computedTurnIndex = current ? Number(current.getAttribute("data-turn-index")) : turns.length;
    const turnIndex =
      !isFollowingRef.current && pinnedTurnIndexRef.current !== null
        ? Math.max(1, Math.min(turns.length, pinnedTurnIndexRef.current))
        : computedTurnIndex;
    if (!isFollowingRef.current) setVisibleTurnIndex(turnIndex);

    let nextBreadcrumb: PromptBreadcrumb | null = null;
    if (current && height > Math.max(240, viewportRect.height * 0.85)) {
      const prompt = current.querySelector<HTMLElement>("[data-turn-prompt]");
      if (prompt && prompt.getBoundingClientRect().bottom < viewportRect.top + 4) {
        const { turnKey, userItem } = turns[computedTurnIndex - 1]!;
        nextBreadcrumb = {
          turnKey,
          turnIndex: computedTurnIndex,
          summary: summarizePromptFirstLine(
            userItem?.text ?? "",
            `Turn ${computedTurnIndex}`,
            84,
            userItem?.context,
          ),
        };
      }
    }

    setPromptBreadcrumb((prev) => {
      if (
        prev?.turnKey === nextBreadcrumb?.turnKey &&
        prev?.turnIndex === nextBreadcrumb?.turnIndex &&
        prev?.summary === nextBreadcrumb?.summary
      ) {
        return prev;
      }
      return nextBreadcrumb;
    });
  }, [showNewThreadBrief]);

  useLayoutEffect(() => {
    if (!isFollowing) computeScrollOverlays();
  }, [isFollowing, computeScrollOverlays]);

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
      if (isFollowingRef.current && !searchOrigin.current && !hasActiveTimelineSelection()) {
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
        if (target) scrollProgrammatically(scrollEl, target);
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
      if (!searchOrigin.current && !hasActiveTimelineSelection()) {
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
    scrollProgrammatically(scrollEl, turnNode);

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
    computeScrollOverlaysRef.current();
  }, [
    activeThreadId,
    wb.pendingTurnJump,
    wb.loadedThreadIds,
    projection.turns,
    showNewThreadBrief,
    updateFollowingState,
    scrollProgrammatically,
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
    if (isFollowingRef.current && !searchOrigin.current && !hasActiveTimelineSelection()) {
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
      if (scrollMetricsRafRef.current !== null) cancelAnimationFrame(scrollMetricsRafRef.current);
      if (disclosureRafRef.current !== null) cancelAnimationFrame(disclosureRafRef.current);
      scrollMetricsRafRef.current = null;
      disclosureRafRef.current = null;
    };
  }, [activeThreadId, showNewThreadBrief]);

  const handleScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;

    if (searchOrigin.current) return;
    const tid = activeThreadIdRef.current;
    if (tid) {
      saveThreadScrollTop(tid, el.scrollTop);
    }

    const maxTop = maxScrollTop(el);
    // Settling can clamp the viewport before ResizeObserver runs, with fractional scrollTop on HiDPI.
    const shrunkToBottom =
      isFollowingRef.current && maxTop < lastMaxScrollTopRef.current && maxTop - el.scrollTop <= 1;
    const isEcho = programmaticScrollRef.current === el.scrollTop;
    programmaticScrollRef.current = null;
    if (!isEcho && !shrunkToBottom) {
      pinnedTurnIndexRef.current = null;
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
    lastMaxScrollTopRef.current = maxTop;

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
      pinnedTurnIndexRef.current = null;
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
    pinnedTurnIndexRef.current = null;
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
      const targetIndex = Number(target.getAttribute("data-turn-index"));
      const turns = turnsRef.current;
      scrollProgrammatically(el, target);
      if (targetIndex === turns.length && isScrollNearBottom(el)) {
        pinnedTurnIndexRef.current = null;
        updateFollowingState(true);
        setVisibleTurnIndex(targetIndex);
        checkOutcomeVisibilityAndMarkRead();
        computeScrollOverlays();
        return;
      }
      pinnedTurnIndexRef.current = Number.isFinite(targetIndex) ? targetIndex : null;
      updateFollowingState(false);
      if (Number.isFinite(targetIndex)) setVisibleTurnIndex(targetIndex);
      computeScrollOverlays();
    },
    [
      scrollProgrammatically,
      isScrollNearBottom,
      updateFollowingState,
      checkOutcomeVisibilityAndMarkRead,
      computeScrollOverlays,
    ],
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
