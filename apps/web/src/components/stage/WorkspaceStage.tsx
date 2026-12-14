import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, ArrowDown, CornerLeftUp, FolderPlus, KeyRound, RefreshCw } from "lucide-react";
import type { ModelInfo, PermissionModeOption, ProbeFreshness } from "@/generated/protocol";
import { truncateCodePoints } from "@/lib/format";
import { summarizePromptFirstLine } from "@/lib/promptAttachments";
import {
  projectThreadTimelineIncremental,
  TimelineProjectionCache,
  type ProjectedTimeline,
} from "@/state/timelineProjection";
import { useThreadEvents, useWorkbench } from "@/state/workbenchStore";
import { Composer, type MentionableFile } from "./Composer";
import { NewThreadCanvas } from "./NewThreadCanvas";
import type { StageDiffJumpInput } from "./ReportedEdits";
import { StageHeader } from "./StageHeader";
import { useThreadSearch } from "./ThreadSearch";
import { TimelineStream } from "./TimelineStream";

/** Bottom proximity threshold (px) that counts as following the live edge (spec §6). */
const STICKY_BOTTOM_THRESHOLD_PX = 48;
/** Tighter downward re-attach threshold so small upward wheel nudges never snap back. */
const REATTACH_BOTTOM_THRESHOLD_PX = 24;

const EMPTY_MODES: PermissionModeOption[] = [];
const EMPTY_MODELS: ModelInfo[] = [];
const EMPTY_EFFORTS: string[] = [];

const EMPTY_PROJECTION: ProjectedTimeline = {
  preambleItems: [],
  turns: [],
  activeDecision: null,
  latestUsage: null,
  activeTurnLive: null,
};

interface PromptBreadcrumb {
  turnKey: string;
  turnIndex: number;
  summary: string;
}

function summarizeSelectionLabel(text: string): string {
  const firstLine = text.split("\n").find((l) => l.trim().length > 0)?.trim() ?? "Selection";
  return truncateCodePoints(firstLine, 36);
}

export function WorkspaceStage() {
  const wb = useWorkbench();
  const {
    openDiffReview,
    clearPendingTurnJump,
    clearPendingScrollRestore,
    setComposerDraft,
    setActiveModal,
    notify,
    addComposerChip,
    startNewThreadDraft,
    startNewThreadDraftWith,
    startThreadAndSend,
    sendMessage,
    probeModel,
    updateThreadLocalConfig,
    confirmThreadOutcomeVisible,
    saveThreadScrollTop,
    getThreadScrollTop,
  } = wb;
  const [effortChoice, setEffortChoice] = useState<{ value: string } | null>(null);
  const [newDraftProviderId, setNewDraftProviderId] = useState("");
  const [newDraftModelId, setNewDraftModelId] = useState("");
  const [draftModeOverride, setDraftModeOverride] = useState<{
    providerId: string;
    modeId: string;
  } | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const neutralFocusRef = useRef<HTMLDivElement | null>(null);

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

  // Per-thread incremental projection cache so settled turns preserve object identity.
  const projectionCacheByThreadRef = useRef(new Map<string, TimelineProjectionCache>());

  useEffect(() => {
    if (wb.providerInstances.length === 0) {
      if (newDraftProviderId) setNewDraftProviderId("");
      return;
    }
    const existing = wb.providerInstances.find((p) => p.id === newDraftProviderId);
    const chosen = existing ?? wb.providerInstances[0];
    if (!chosen) return;
    if (chosen.id !== newDraftProviderId) {
      setNewDraftProviderId(chosen.id);
    }
    const h = wb.providerHealthById[chosen.id]?.health;
    if (h?.state === "healthy") {
      const initialModel = h.models.find((m) => m.is_default) ?? h.models[0];
      if (!newDraftModelId && initialModel?.id) {
        setNewDraftModelId(initialModel.id);
      }
    }
  }, [newDraftProviderId, newDraftModelId, wb.providerInstances, wb.providerHealthById]);

  const wsThreads = useMemo(
    () => wb.threads.filter((t) => t.workspace_id === wb.activeWorkspaceId),
    [wb.threads, wb.activeWorkspaceId],
  );

  const isComposingNew =
    wb.composingNewThread || (Boolean(wb.activeWorkspaceId) && !wb.activeThread);
  const activeThread = isComposingNew ? null : wb.activeThread;
  const activeThreadId = activeThread?.id ?? null;
  const activeThreadIdRef = useRef<string | null>(activeThreadId);
  activeThreadIdRef.current = activeThreadId;
  const activeEvents = useThreadEvents(activeThreadId);

  // Show TimelineStream immediately when submitting from NewThreadCanvas (zero white flash).
  const showNewThreadBrief = isComposingNew && !wb.pendingSend;

  useEffect(() => {
    if (wb.composingNewThread) {
      textareaRef.current?.focus();
    }
  }, [wb.composingNewThread]);

  // Focus neutral landmark on Mod+J jump (spec §5.2: never auto-focus an approval button).
  useEffect(() => {
    if (wb.focusJumpNonce > 0) {
      neutralFocusRef.current?.focus({ preventScroll: true });
    }
  }, [wb.focusJumpNonce]);

  const effectiveProviderId = isComposingNew
    ? newDraftProviderId
    : activeThread?.provider_instance_id ?? "";
  const effectiveProvider = wb.providerInstances.find((p) => p.id === effectiveProviderId);
  const effectiveHealth = effectiveProvider
    ? wb.providerHealthById[effectiveProvider.id]?.health
    : undefined;
  const nativeModes =
    effectiveHealth?.state === "healthy" ? effectiveHealth.allowed_permission_modes : EMPTY_MODES;
  const nativeModels = effectiveHealth?.state === "healthy" ? effectiveHealth.models : EMPTY_MODELS;
  const defaultModel = nativeModels.find((m) => m.is_default) ?? nativeModels[0];
  const effectiveModelId = isComposingNew
    ? newDraftModelId || defaultModel?.id || ""
    : activeThread?.model_id || defaultModel?.id || "";
  const catalogModel =
    nativeModels.find((m) => m.id === effectiveModelId) ??
    (isComposingNew || !activeThread?.model_id ? defaultModel : undefined);
  const sessionModel = activeThreadId ? wb.sessionModels[activeThreadId] : null;
  const effectiveModelInfo = sessionModel ?? catalogModel;
  // Agy can start on a model without an effort selector (e.g. Orchestrator).
  const needsProbe =
    !sessionModel &&
    effectiveProvider?.driver_kind === "acp" &&
    catalogModel !== undefined &&
    !catalogModel.is_default &&
    catalogModel.supported_reasoning_efforts === undefined &&
    (effectiveProvider.acp_registry_id === "agy" ||
      nativeModels.some((m) => m.supported_reasoning_efforts?.length));
  const [probeFailure, setProbeFailure] = useState<{ model: ModelInfo; message: string } | null>(null);
  const [retryProbeModel, setRetryProbeModel] = useState<ModelInfo | null>(null);
  const probeError = needsProbe && probeFailure?.model === catalogModel ? probeFailure.message : null;
  const retryEfforts = useCallback(() => {
    setProbeFailure(null);
    setRetryProbeModel(catalogModel ?? null);
  }, [catalogModel]);
  useEffect(() => {
    if (!needsProbe || !catalogModel || probeError) return;
    let cancelled = false;
    const freshness: ProbeFreshness =
      retryProbeModel === catalogModel ? "force_refresh" : "cached_or_probe";
    void probeModel(effectiveProviderId, catalogModel, { freshness })
      .then(() => {
        if (!cancelled) {
          setRetryProbeModel((current) => (current === catalogModel ? null : current));
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setProbeFailure({
            model: catalogModel,
            message: err instanceof Error ? err.message : "Failed to load reasoning levels",
          });
        }
      });
    return () => { cancelled = true; };
  }, [probeModel, needsProbe, effectiveProviderId, catalogModel, probeError, retryProbeModel]);

  const reasoningEfforts = effectiveModelInfo?.supported_reasoning_efforts ?? EMPTY_EFFORTS;
  const isAcp = effectiveProvider?.driver_kind === "acp";
  useEffect(() => {
    if (effortChoice && !reasoningEfforts.includes(effortChoice.value)) setEffortChoice(null);
  }, [reasoningEfforts, effortChoice]);
  useEffect(() => {
    if (isAcp) setEffortChoice(null);
  }, [activeThreadId, effectiveProviderId, effectiveModelId, isAcp]);
  // A new thread can appear while its first message is still in flight.
  const selectedEffort = effortChoice?.value ?? (isAcp ? wb.pendingSend?.reasoningEffort : undefined) ?? "";
  const effectiveEffort =
    reasoningEfforts.length === 0
      ? undefined
      : reasoningEfforts.includes(selectedEffort)
        ? selectedEffort
        : effectiveModelInfo?.default_reasoning_effort &&
            reasoningEfforts.includes(effectiveModelInfo.default_reasoning_effort)
          ? effectiveModelInfo.default_reasoning_effort
          : reasoningEfforts[0];
  const queueForTurn = activeThread?.status.state === "running" ? activeThread.status.turn_id : undefined;
  // Queue the displayed choice. A direct ACP turn without an override inherits the live session.
  const effortOverride =
    isAcp && !effortChoice && !queueForTurn
      ? undefined
      : effectiveEffort;
  const explicitDraftMode =
    draftModeOverride && draftModeOverride.providerId === effectiveProviderId
      ? draftModeOverride.modeId
      : undefined;
  const resolvedDefaultMode =
    effectiveProvider?.driver_kind === "codex"
      ? effectiveHealth?.state === "healthy"
        ? effectiveHealth.allowed_permission_modes.some((m) => m.id === "ask")
          ? "ask"
          : effectiveHealth.default_permission_mode ??
            effectiveHealth.allowed_permission_modes[0]?.id ??
            "ask"
        : "ask"
      : effectiveHealth?.state === "healthy"
        ? effectiveHealth.default_permission_mode ?? undefined
        : undefined;
  const effectiveModeId = isComposingNew
    ? explicitDraftMode ?? resolvedDefaultMode ?? ""
    : activeThread?.permission_mode ?? resolvedDefaultMode ?? "";
  const effectiveModeObj = nativeModes.find((m) => m.id === effectiveModeId);

  const driverDisplayLabel = useMemo(() => {
    if (!effectiveProvider) return "agent";
    if (effectiveProvider.driver_kind === "codex") return "Codex";
    return effectiveProvider.acp_registry_id ?? effectiveProvider.label;
  }, [effectiveProvider]);

  const projection = useMemo(() => {
    if (!activeThread) return EMPTY_PROJECTION;
    let cache = projectionCacheByThreadRef.current.get(activeThread.id);
    if (!cache) {
      cache = new TimelineProjectionCache();
      projectionCacheByThreadRef.current.set(activeThread.id, cache);
    }
    return projectThreadTimelineIncremental(cache, activeEvents, activeThread.status, {
      driverLabel: driverDisplayLabel,
      statusUpdatedAtMs: activeThread.updated_at_ms,
    });
  }, [activeEvents, activeThread, driverDisplayLabel]);

  const isSelectedUnauth =
    effectiveHealth?.state === "healthy" && effectiveHealth.auth.state === "unauthenticated";
  const isRunning = Boolean(queueForTurn || wb.pendingSend);
  const isBlocked = activeThread?.status.state === "needs_decision";

  const activeEnv = wb.environments.find(
    (env) =>
      env.id ===
      wb.projects.find((p) => p.id === wb.activeWorkspace?.project_id)?.environment_id,
  );
  const isDisconnected = wb.connectionState !== "connected";
  const isEnvReadOnly = activeEnv?.status === "reconnecting" || isDisconnected;

  const diffAdd = wb.activeDiffResult?.total_additions ?? 0;
  const diffDel = wb.activeDiffResult?.total_deletions ?? 0;
  const diffFilesCount = wb.activeDiffResult?.files.length ?? 0;
  const diffStatus: "loading" | "error" | "ready" = wb.diffError
    ? "error"
    : wb.activeDiffResult
      ? "ready"
      : "loading";
  const openNotesCount = useMemo(
    () => wb.activeAnnotations.filter((a) => a.status === "open").length,
    [wb.activeAnnotations],
  );

  // Scoped `@` candidates: retain array identity across streaming deltas when the file list is unchanged.
  const prevMentionableRef = useRef<MentionableFile[]>([]);
  const mentionableFiles = useMemo(() => {
    const seen = new Set<string>();
    const results: MentionableFile[] = [];
    for (const file of wb.activeDiffResult?.files ?? []) {
      const p = file.new_path ?? file.old_path;
      if (p && !seen.has(p)) {
        seen.add(p);
        results.push({ path: p, source: "changed" });
      }
    }
    for (let i = projection.turns.length - 1; i >= 0; i -= 1) {
      const turn = projection.turns[i]!;
      for (const item of turn.items) {
        if (item.kind !== "work_rail") continue;
        for (const step of item.steps) {
          if (step.kind === "tool" && step.fileChanges) {
            for (const fc of step.fileChanges) {
              if (fc.path && !seen.has(fc.path)) {
                seen.add(fc.path);
                results.push({ path: fc.path, source: "recent" });
              }
            }
          }
        }
      }
    }
    const prev = prevMentionableRef.current;
    if (
      prev.length === results.length &&
      prev.every((item, idx) => item.path === results[idx]!.path && item.source === results[idx]!.source)
    ) {
      return prev;
    }
    prevMentionableRef.current = results;
    return results;
  }, [wb.activeDiffResult, projection.turns]);

  // Previous user prompts in this thread: retain identity across streaming deltas when unchanged.
  const prevPromptHistoryRef = useRef<string[]>([]);
  const userPromptHistory = useMemo(() => {
    const history: string[] = [];
    for (const turn of projection.turns) {
      const text = turn.userItem?.text.trim();
      if (text) history.push(text);
    }
    const prev = prevPromptHistoryRef.current;
    if (prev.length === history.length && prev.every((item, idx) => item === history[idx])) {
      return prev;
    }
    prevPromptHistoryRef.current = history;
    return history;
  }, [projection.turns]);

  const alternateSameDriver = wb.providerInstances.find(
    (inst) =>
      effectiveProvider &&
      inst.driver_kind === effectiveProvider.driver_kind &&
      inst.id !== effectiveProvider.id &&
      inst.quota_snapshot?.ordinary_usage_allowed !== false,
  );

  const ctxUsed = projection.latestUsage?.context_used_tokens ?? null;
  const ctxWin = projection.latestUsage?.context_window_tokens ?? null;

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

  const search = useThreadSearch(
    showNewThreadBrief || wb.activeModal ? null : activeThreadId,
    projection, scrollRef, isFollowingRef, scrollProgrammatically,
  );

  const handleDisclosureClick = (event: React.MouseEvent<HTMLDivElement>) => {
    if (!(event.target instanceof Element) || !event.target.closest("button[aria-expanded]")) return;
    const el = event.currentTarget;
    const threadId = activeThreadId;
    // Measure the user's disclosure before ResizeObserver follows the new bottom.
    requestAnimationFrame(() => {
      if (threadId !== activeThreadIdRef.current || search.origin.current) return;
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

    if (search.origin.current) return;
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
    search.origin,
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

  const handleJumpToDiff = useCallback(
    (req: StageDiffJumpInput) => {
      const workspaceId = wb.activeWorkspaceId;
      if (!workspaceId) return;
      const curScrollTop =
        scrollRef.current?.scrollTop ??
        (activeThreadId ? getThreadScrollTop(activeThreadId) : undefined);
      const origin = {
        workspaceId,
        threadId: isComposingNew ? null : activeThreadId,
        threadTitle: isComposingNew ? undefined : activeThread?.title,
        composingNewThread: isComposingNew,
        turnKey: req.turnKey ?? null,
        turnIndex: req.turnIndex ?? null,
        scrollTop: curScrollTop,
        sourceLabel: req.sourceLabel,
      };
      const lineTarget = req.lineTarget
        ? {
            ...req.lineTarget,
            workspaceId,
            scope: req.lineTarget.scope ?? wb.diffScope,
          }
        : undefined;
      openDiffReview({
        paths: req.paths,
        target: req.target,
        lineTarget,
        origin,
        switchScope: req.switchScope,
      });
    },
    [
      wb.activeWorkspaceId,
      wb.diffScope,
      activeThreadId,
      activeThread?.title,
      isComposingNew,
      getThreadScrollTop,
      openDiffReview,
    ],
  );

  const handleQuoteSelection = useCallback(
    (payload: string, sourceTurnId?: string | null) => {
      addComposerChip({
        kind: "quote",
        label: summarizeSelectionLabel(payload),
        payload,
        sourceThreadId: activeThreadId ?? undefined,
        sourceTurnId,
      });
      textareaRef.current?.focus();
    },
    [addComposerChip, activeThreadId],
  );

  const activeThreadTitle = activeThread?.title ?? "previous thread";
  const handleNewTabFromSelection = useCallback(
    (payload: string, sourceTurnId?: string | null) => {
      startNewThreadDraftWith({
        chips: [
          {
            kind: "quote",
            label: `From ${activeThreadTitle}`,
            payload,
            sourceThreadId: activeThreadId ?? undefined,
            sourceTurnId,
          },
        ],
      });
      textareaRef.current?.focus();
    },
    [startNewThreadDraftWith, activeThreadId, activeThreadTitle],
  );

  const handleNewDraftFromContextRing = useCallback(() => {
    const selected = typeof window !== "undefined" ? window.getSelection()?.toString().trim() ?? "" : "";
    if (selected.length > 0) {
      handleNewTabFromSelection(selected);
      return;
    }
    // Fall back to the latest final assistant summary so continuation always works with one click.
    const turns = turnsRef.current;
    for (let i = turns.length - 1; i >= 0; i -= 1) {
      const turn = turns[i]!;
      const finalAns = [...turn.items]
        .reverse()
        .find(
          (it): it is Extract<(typeof turn.items)[number], { kind: "assistant" }> =>
            it.kind === "assistant" && it.phase === "final_answer" && it.text.trim().length > 0,
        );
      if (finalAns) {
        const excerpt = truncateCodePoints(finalAns.text, 600);
        handleNewTabFromSelection(excerpt, turn.turnId);
        return;
      }
    }
    startNewThreadDraft();
    textareaRef.current?.focus();
  }, [handleNewTabFromSelection, startNewThreadDraft]);

  const handleUseInNextReply = useCallback(
    (questionText: string) => {
      addComposerChip({
        kind: "quote",
        label: summarizeSelectionLabel(questionText),
        payload: questionText,
        sourceThreadId: activeThreadId ?? undefined,
      });
      textareaRef.current?.focus();
    },
    [addComposerChip, activeThreadId],
  );

  const handleSend = useCallback(async () => {
    if (isEnvReadOnly || (isRunning && !queueForTurn) || isBlocked) return;
    const trimmed = wb.composerDraft.trim();

    if (!isComposingNew && activeThread) {
      const handoffMatch = /^\/handoff(?:\s+([\s\S]*))?$/i.exec(trimmed);
      if (handoffMatch) {
        const prefillInstruction = handoffMatch[1]?.trim() || undefined;
        setComposerDraft("");
        setActiveModal({
          kind: "hand_off",
          threadId: activeThread.id,
          prefillInstruction,
        });
        return;
      }
    }

    if (isSelectedUnauth) return;
    if (!trimmed && wb.composerChips.length === 0) return;

    updateFollowingState(true);
    // Keep focus on the composer synchronously on submit (never steal focus after async completion).
    textareaRef.current?.focus();

    let sent: boolean;
    if (isComposingNew) {
      if (!wb.activeWorkspaceId || !effectiveProviderId) {
        notify(
          !wb.activeWorkspaceId
            ? "Add a local project and workspace first"
            : "Add a provider account before starting a thread",
        );
        return;
      }
      sent = await startThreadAndSend({
        workspaceId: wb.activeWorkspaceId,
        providerInstanceId: effectiveProviderId,
        modelId: effectiveModelId || undefined,
        permissionMode: effectiveModeId || undefined,
        reasoningEffort: effortOverride,
        text: wb.composerDraft,
      });
    } else if (activeThread) {
      sent = await sendMessage(activeThread.id, wb.composerDraft, effortOverride, queueForTurn);
    } else {
      return;
    }
    if (sent && isAcp && effortChoice) {
      // A later pick, even of the same level, belongs to the next message.
      setEffortChoice((current) => current === effortChoice ? null : current);
    }
  }, [
    isEnvReadOnly,
    isRunning,
    queueForTurn,
    isBlocked,
    wb.composerDraft,
    wb.composerChips.length,
    wb.activeWorkspaceId,
    isComposingNew,
    activeThread,
    isSelectedUnauth,
    effectiveProviderId,
    effectiveModelId,
    effectiveModeId,
    effortOverride,
    effortChoice,
    isAcp,
    setComposerDraft,
    setActiveModal,
    updateFollowingState,
    notify,
    startThreadAndSend,
    sendMessage,
  ]);

  const configLocked = !wb.hasExtensions && !isComposingNew && Boolean(activeThread);

  const handlePickModel = useCallback(
    (providerId: string, modelId: string) => {
      const prov = wb.providerInstances.find((p) => p.id === providerId);

      if (isComposingNew) {
        setNewDraftProviderId(providerId);
        setNewDraftModelId(modelId);
        setDraftModeOverride((current) =>
          current && current.providerId === providerId ? current : null,
        );
      } else if (activeThread) {
        if (!wb.hasExtensions) {
          notify(
            "Existing thread model and account are fixed in Gate 1; start a new thread to switch",
          );
          return;
        }
        if (prov && effectiveProvider && prov.driver_kind !== effectiveProvider.driver_kind) {
          setActiveModal({
            kind: "hand_off",
            threadId: activeThread.id,
            prefillProviderId: providerId,
          });
          return;
        }
        updateThreadLocalConfig(activeThread.id, {
          provider_instance_id: providerId,
          model_id: modelId,
        });
      }
    },
    [
      wb.providerInstances,
      wb.hasExtensions,
      isComposingNew,
      activeThread,
      effectiveProvider,
      notify,
      setActiveModal,
      updateThreadLocalConfig,
    ],
  );

  const handlePickMode = useCallback(
    (modeId: string) => {
      if (isComposingNew) {
        if (effectiveProviderId) {
          setDraftModeOverride({ providerId: effectiveProviderId, modeId });
        }
      } else if (activeThread) {
        if (!wb.hasExtensions) {
          notify(
            "Existing thread permission mode is fixed in Gate 1; start a new thread to change it",
          );
          return;
        }
        updateThreadLocalConfig(activeThread.id, { permission_mode: modeId });
      }
    },
    [
      isComposingNew,
      effectiveProviderId,
      activeThread,
      wb.hasExtensions,
      notify,
      updateThreadLocalConfig,
    ],
  );

  const hasSendTarget = Boolean(
    wb.activeWorkspaceId && (activeThread || (isComposingNew && effectiveProviderId)),
  );
  const canSend =
    hasSendTarget &&
    !needsProbe &&
    !isEnvReadOnly &&
    (!isRunning || Boolean(queueForTurn)) &&
    !isBlocked &&
    !isSelectedUnauth &&
    (wb.composerDraft.trim().length > 0 || wb.composerChips.length > 0);

  const showFloatingJumpPill =
    !search.bar &&
    !isFollowing &&
    !showNewThreadBrief &&
    Boolean(wb.booted && wb.activeWorkspace) &&
    (projection.turns.length > 0 || Boolean(wb.pendingSend));

  return (
    <main
      className="harn-stage-container relative flex min-w-0 flex-1 flex-col overflow-hidden"
      style={{ background: "var(--harn-canvas)" }}
    >
      <StageHeader
        wsThreads={wsThreads}
        activeThread={activeThread}
        isEnvReadOnly={isEnvReadOnly}
        diffAdd={diffAdd}
        diffDel={diffDel}
        turns={projection.turns}
        visibleTurnIndex={isFollowing ? Math.max(1, projection.turns.length) : visibleTurnIndex}
        onJumpToTurn={handleJumpToTurn}
      />

      {/* Neutral focus target for Mod+J focus jumps */}
      <div
        ref={neutralFocusRef}
        tabIndex={-1}
        aria-label={activeThread ? `Thread ${activeThread.title}` : "Conversation stage"}
        className="sr-only"
      />

      {wb.connectionState === "error" && (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-3 px-4 py-2 text-[12.5px]"
          style={{
            background: "var(--harn-error-bg)",
            borderBottom: "1px solid var(--harn-error-bd)",
            color: "var(--harn-error-fg)",
          }}
        >
          <span className="inline-flex items-center gap-2">
            <AlertTriangle size={14} className="shrink-0" />
            <span>
              {wb.connectionError ?? "Cannot reach local harnd."} Start{" "}
              <code className="harn-mono">harnd --ws-listen 127.0.0.1:4869</code> and retry.
            </span>
          </span>
          <div className="flex items-center gap-2">
            <a
              href="?transport=mock"
              className="inline-flex h-6 items-center rounded-[6px] px-2 text-[12px] hover:underline"
              style={{ color: "var(--harn-fg)" }}
            >
              Mock preview
            </a>
            <button
              type="button"
              onClick={wb.retryConnection}
              className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2.5 text-[12px] font-medium"
              style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
            >
              <RefreshCw size={11} />
              <span>Retry</span>
            </button>
          </div>
        </div>
      )}

      {activeEnv?.status === "reconnecting" && (
        <div
          className="flex items-center justify-between gap-3 px-4 py-2 text-[12.5px]"
          style={{
            background: "var(--harn-decision-bg)",
            borderBottom: "1px solid var(--harn-decision-bd)",
            color: "var(--harn-decision-fg)",
          }}
        >
          <span>
            {activeEnv.label} tunnel disconnected. Remote harnd and running agents remain alive;
            view is read-only until reconnected.
          </span>
          <button
            type="button"
            onClick={() => void wb.setEnvironmentStatus(activeEnv.id, "online")}
            className="h-6 shrink-0 cursor-pointer rounded-[6px] px-2.5 text-[12px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            Reconnect now
          </button>
        </div>
      )}

      {/* Reading viewport container (owns scroll + temporary 24px prompt breadcrumb + jump pill) */}
      <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
        {search.bar}
        {promptBreadcrumb && (
          <div
            className="harn-stage-gutter z-20 shrink-0"
            style={{
              background: "var(--harn-canvas)",
              borderBottom: "1px solid var(--harn-border)",
            }}
          >
            <div className="harn-stage-col flex h-[24px] items-center">
              <button
                type="button"
                onClick={() => handleJumpToTurn(promptBreadcrumb.turnKey)}
                title="Jump back to start of this turn"
                className="inline-flex min-w-0 max-w-full cursor-pointer items-center gap-1.5 rounded-[4px] px-1 text-[11.5px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <CornerLeftUp size={11} className="shrink-0" />
                <span className="harn-mono shrink-0">Turn {promptBreadcrumb.turnIndex}</span>
                <span>·</span>
                <span className="truncate" style={{ color: "var(--harn-fg-2)" }}>
                  {promptBreadcrumb.summary}
                </span>
              </button>
            </div>
          </div>
        )}

        <div
          ref={scrollRef}
          onClick={handleDisclosureClick}
          onScroll={handleScroll}
          onWheel={handleWheel}
          className="harn-scroll harn-stage-gutter min-h-0 flex-1 overflow-y-auto py-6"
        >
          <div ref={contentRef}>
            {!wb.booted ? (
              <div className="mx-auto flex max-w-[520px] flex-col items-center pt-20 text-center">
                <h1
                  className="text-[17px] font-semibold tracking-[-0.02em]"
                  style={{ color: "var(--harn-fg)" }}
                >
                  {wb.connectionState === "error"
                    ? "Local harnd daemon is unreachable"
                    : "Connecting to harnd..."}
                </h1>
                <p className="mt-2 text-[13px] leading-relaxed" style={{ color: "var(--harn-fg-2)" }}>
                  {wb.connectionState === "error" ? (
                    <>
                      {wb.connectionError ?? "WebSocket handshake failed."} Run{" "}
                      <code className="harn-mono">
                        HARN_HOME=/tmp/harn-dev-home harnd --ws-listen 127.0.0.1:4869
                      </code>{" "}
                      and click Retry.
                    </>
                  ) : (
                    <>
                      Handshaking over{" "}
                      <code className="harn-mono">{wb.transportEndpoint ?? "/ws"}</code>.
                    </>
                  )}
                </p>
                {wb.connectionState === "error" && (
                  <div className="mt-5 flex items-center gap-2.5">
                    <button
                      type="button"
                      onClick={wb.retryConnection}
                      className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium"
                      style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
                    >
                      <RefreshCw size={13} />
                      <span>Retry connection</span>
                    </button>
                    <a
                      href="?transport=mock"
                      className="inline-flex h-8 items-center rounded-[7px] px-3 text-[13px] hover:bg-[var(--harn-hover)]"
                      style={{
                        border: "1px solid var(--harn-border-strong)",
                        color: "var(--harn-fg)",
                      }}
                    >
                      Open mock preview
                    </a>
                  </div>
                )}
              </div>
            ) : !wb.activeWorkspace ? (
              <div className="mx-auto flex max-w-[540px] flex-col items-center pt-16 text-center">
                <h1
                  className="text-[18px] font-semibold tracking-[-0.02em]"
                  style={{ color: "var(--harn-fg)" }}
                >
                  Connected to local harnd {wb.hello?.harnd_version ?? ""}
                </h1>
                <p className="mt-1.5 text-[13.5px]" style={{ color: "var(--harn-fg-2)" }}>
                  This daemon database is empty. Add a local project workspace and a provider
                  account to start your first live agent thread.
                </p>
                <div className="mt-6 flex flex-wrap justify-center gap-2.5">
                  {wb.projects.length === 0 ? (
                    <button
                      type="button"
                      onClick={() =>
                        wb.setActiveModal({ kind: "add_project", environmentId: "local" })
                      }
                      className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium"
                      style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
                    >
                      <FolderPlus size={14} />
                      <span>Add local project</span>
                    </button>
                  ) : (
                    <button
                      type="button"
                      onClick={() =>
                        wb.setActiveModal({ kind: "new_workspace", projectId: wb.projects[0]!.id })
                      }
                      className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium"
                      style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
                    >
                      <FolderPlus size={14} />
                      <span>New workspace</span>
                    </button>
                  )}

                  <button
                    type="button"
                    onClick={() =>
                      wb.setActiveModal({ kind: "settings", tab: "providers", addingProvider: true })
                    }
                    className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium hover:bg-[var(--harn-hover)]"
                    style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
                  >
                    <KeyRound size={14} />
                    <span>
                      {wb.providerInstances.length > 0
                        ? `Accounts (${wb.providerInstances.length}) · Add another`
                        : "Add provider account"}
                    </span>
                  </button>
                </div>
              </div>
            ) : showNewThreadBrief ? (
              <NewThreadCanvas
                effectiveHealth={effectiveHealth}
                isSelectedUnauth={isSelectedUnauth}
                diffStatus={diffStatus}
                diffFilesCount={diffFilesCount}
                diffAdd={diffAdd}
                diffDel={diffDel}
                openNotesCount={openNotesCount}
                onSelectPrompt={(prompt) => {
                  wb.setComposerDraft(prompt);
                  textareaRef.current?.focus();
                }}
              />
            ) : (
              <TimelineStream
                matchSeq={search.seq}
                promptPart={search.promptPart}
                activeThread={activeThread}
                projection={projection}
                pendingSend={wb.pendingSend}
                visualTurnKeys={wb.visualTurnKeys}
                isEnvReadOnly={isEnvReadOnly}
                alternateSameDriver={alternateSameDriver}
                isDetached={!search.bar && !isFollowing}
                onJumpToLatest={handleJumpToLatest}
                onQuoteSelection={handleQuoteSelection}
                onNewTabFromSelection={handleNewTabFromSelection}
                onUseInNextReply={handleUseInNextReply}
                onJumpToDiff={handleJumpToDiff}
              />
            )}
          </div>
        </div>

        {/* Floating Jump to latest / Review approval pill 8px above Composer dock (spec §6) */}
        {showFloatingJumpPill && (
          <div className="pointer-events-none absolute inset-x-0 bottom-2 z-20 flex justify-center">
            <button
              type="button"
              onClick={handleJumpToLatest}
              className="pointer-events-auto inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-full px-3 text-[12px] font-medium transition-[background-color,transform] duration-100 active:scale-95"
              style={
                projection.activeDecision
                  ? {
                      background: "var(--harn-canvas)",
                      border: "1px solid var(--harn-decision-bd)",
                      color: "var(--harn-decision-fg)",
                      boxShadow: "var(--harn-popover-shadow)",
                    }
                  : {
                      background: "var(--harn-canvas)",
                      border: "1px solid var(--harn-border-strong)",
                      color: "var(--harn-fg)",
                      boxShadow: "var(--harn-popover-shadow)",
                    }
              }
            >
              <span>{projection.activeDecision ? "Review approval" : "Jump to latest"}</span>
              <ArrowDown size={12} />
            </button>
          </div>
        )}
      </div>

      <Composer
        textareaRef={textareaRef}
        draft={wb.composerDraft}
        setDraft={wb.setComposerDraft}
        activeThread={activeThread}
        effectiveProvider={effectiveProvider}
        effectiveProviderId={effectiveProviderId}
        effectiveModelId={effectiveModelId}
        effectiveModelInfo={effectiveModelInfo}
        effectiveModeId={effectiveModeId}
        effectiveModeObj={effectiveModeObj}
        nativeModes={nativeModes}
        probingEfforts={needsProbe}
        effortError={probeError}
        retryEfforts={retryEfforts}
        reasoningEfforts={reasoningEfforts}
        selectedEffort={effectiveEffort ?? ""}
        setSelectedEffort={(value) => setEffortChoice({ value })}
        configLocked={configLocked}
        isEnvReadOnly={isEnvReadOnly}
        isRunning={isRunning}
        isBlocked={isBlocked}
        canSend={canSend}
        ctxUsed={ctxUsed}
        ctxWin={ctxWin}
        mentionableFiles={mentionableFiles}
        userPromptHistory={userPromptHistory}
        onSend={handleSend}
        onPickModel={handlePickModel}
        onPickMode={handlePickMode}
        onJumpToDiff={handleJumpToDiff}
        onNewDraftFromSelection={handleNewDraftFromContextRing}
      />
    </main>
  );
}
