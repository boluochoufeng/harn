import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  type ComponentProps,
  type ReactNode,
  type RefObject,
} from "react";
import { ArrowDown, CornerLeftUp } from "lucide-react";
import { truncateCodePoints } from "@/lib/format";
import {
  overlayLiveTurn,
  projectThreadTimelineIncremental,
  TimelineProjectionCache,
  type ProjectedTimeline,
  type ProjectedTurn,
} from "@/state/timelineProjection";
import { useLiveTurnPresence, useThreadEvents, useThreadLiveStream, useWorkbench } from "@/state/workbenchStore";
import { Composer, type MentionableFile } from "./Composer";
import { QuestionDock } from "./question";
import { NewThreadCanvas } from "./NewThreadCanvas";
import type { StageDiffJumpInput } from "./ReportedEdits";
import { StageHeader } from "./StageHeader";
import { useThreadSearch } from "./ThreadSearch";
import { TimelineStream } from "./TimelineStream";
import { TurnTickRail } from "./TurnTickRail";
import { StageConnectionBanners, StageOnboardingHero } from "./StageEmptyStates";
import { useStageComposerConfig } from "./useStageComposerConfig";
import { useStageScroll } from "./useStageScroll";

const EMPTY_PROJECTION: ProjectedTimeline = {
  preambleItems: [],
  turns: [],
  activeDecision: null,
  latestUsage: null,
  activeTurnLive: null,
  activeIndexes: null,
};

function summarizeSelectionLabel(text: string): string {
  const firstLine = text.split("\n").find((l) => l.trim().length > 0)?.trim() ?? "Selection";
  return truncateCodePoints(firstLine, 36);
}

export function WorkspaceStage() {
  const wb = useWorkbench();
  const {
    openDiffReview,
    setComposerDraft,
    setActiveModal,
    notify,
    addComposerChip,
    startNewThreadDraft,
    startNewThreadDraftWith,
    startThreadAndSend,
    sendMessage,
    getThreadScrollTop,
  } = wb;
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const neutralFocusRef = useRef<HTMLDivElement | null>(null);

  // Per-thread incremental projection cache so settled turns preserve object identity.
  const projectionCacheByThreadRef = useRef(new Map<string, TimelineProjectionCache>());
  useEffect(() => {
    const live = new Set(wb.threads.map((t) => t.id));
    for (const id of projectionCacheByThreadRef.current.keys()) {
      if (!live.has(id)) projectionCacheByThreadRef.current.delete(id);
    }
  }, [wb.threads]);

  const wsThreads = useMemo(
    () => wb.threads.filter((t) => t.workspace_id === wb.activeWorkspaceId),
    [wb.threads, wb.activeWorkspaceId],
  );

  const {
    activeThread,
    isComposingNew,
    driverDisplayLabel,
    alternateSameDriver,
    effectiveHealth,
    isSelectedUnauth,
    queueForTurn,
    effortOverride,
    clearSentEffort,
    composerConfig,
  } = useStageComposerConfig(wb);
  const {
    effectiveProviderId,
    effectiveModelId,
    effectiveModeId,
    probingEfforts,
    isRunning,
    isBlocked,
  } = composerConfig;
  const activeThreadId = activeThread?.id ?? null;
  const activeEvents = useThreadEvents(activeThreadId);
  const status = activeThread?.status;
  const runningId = status?.state === "running" || status?.state === "needs_decision" ? status.turn_id : null;
  const missingTurnId = useMemo(() => {
    if (!runningId) return null;
    for (let i = activeEvents.length - 1; i >= 0; i -= 1) {
      if (activeEvents[i]!.turn_id === runningId) return null;
    }
    return runningId;
  }, [activeEvents, runningId]);
  const liveTurnId = useLiveTurnPresence(activeThreadId, missingTurnId);
  const overrideRef = useRef<ProjectedTurn | null>(null);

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

  const projection = useMemo(() => {
    if (!activeThread) return EMPTY_PROJECTION;
    let cache = projectionCacheByThreadRef.current.get(activeThread.id);
    if (!cache) {
      cache = new TimelineProjectionCache();
      projectionCacheByThreadRef.current.set(activeThread.id, cache);
    }
    return projectThreadTimelineIncremental(cache, activeEvents, activeThread.status, {
      liveTurnId,
      driverLabel: driverDisplayLabel,
      statusUpdatedAtMs: activeThread.updated_at_ms,
    });
  }, [activeEvents, activeThread, driverDisplayLabel, liveTurnId]);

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

  const ctxUsed = projection.latestUsage?.context_used_tokens ?? null;
  const ctxWin = projection.latestUsage?.context_window_tokens ?? null;

  const scroll = useStageScroll(wb, activeThread, projection, showNewThreadBrief);
  const { scrollRef, turnsRef, updateFollowingState } = scroll;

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
        source_thread_id: activeThreadId ?? undefined,
        source_turn_id: sourceTurnId ?? undefined,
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
            source_thread_id: activeThreadId ?? undefined,
            source_turn_id: sourceTurnId ?? undefined,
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
    const override = overrideRef.current;
    for (let i = turns.length - 1; i >= 0; i -= 1) {
      const turn = override?.turnKey === turns[i]!.turnKey ? override : turns[i]!;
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
        source_thread_id: activeThreadId ?? undefined,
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
    if (sent) clearSentEffort();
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
    clearSentEffort,
    setComposerDraft,
    setActiveModal,
    updateFollowingState,
    notify,
    startThreadAndSend,
    sendMessage,
  ]);

  const hasSendTarget = Boolean(
    wb.activeWorkspaceId && (activeThread || (isComposingNew && effectiveProviderId)),
  );
  const canSend =
    hasSendTarget &&
    !probingEfforts &&
    !isEnvReadOnly &&
    (!isRunning || Boolean(queueForTurn)) &&
    !isBlocked &&
    !isSelectedUnauth &&
    (wb.composerDraft.trim().length > 0 || wb.composerChips.length > 0);

  const dockedQuestion =
    activeThread &&
    !showNewThreadBrief &&
    projection.activeDecision?.kind === "question"
      ? projection.activeDecision
      : null;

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
      />

      {/* Neutral focus target for Mod+J focus jumps */}
      <div
        ref={neutralFocusRef}
        tabIndex={-1}
        aria-label={activeThread ? `Thread ${activeThread.title}` : "Conversation stage"}
        className="sr-only"
      />

      <StageConnectionBanners activeEnv={activeEnv} />

      <ReadingViewport
        scroll={scroll}
        base={projection}
        driverLabel={driverDisplayLabel}
        overrideRef={overrideRef}
        timeline={{
          activeThread,
          pendingSend: wb.pendingSend,
          visualTurnKeys: wb.visualTurnKeys,
          isEnvReadOnly,
          alternateSameDriver,
          onQuoteSelection: handleQuoteSelection,
          onNewTabFromSelection: handleNewTabFromSelection,
          onUseInNextReply: handleUseInNextReply,
          onJumpToDiff: handleJumpToDiff,
        }}
      >
        {!wb.booted || !wb.activeWorkspace ? (
          <StageOnboardingHero />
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
        ) : null}
      </ReadingViewport>

      {dockedQuestion && activeThread ? (
        <QuestionDock
          key={dockedQuestion.approvalId}
          threadId={activeThread.id}
          decision={dockedQuestion}
          readOnly={isEnvReadOnly}
        />
      ) : (
        <Composer
          textareaRef={textareaRef}
          draft={wb.composerDraft}
          setDraft={wb.setComposerDraft}
          activeThread={activeThread}
          {...composerConfig}
          isEnvReadOnly={isEnvReadOnly}
          canSend={canSend}
          ctxUsed={ctxUsed}
          ctxWin={ctxWin}
          mentionableFiles={mentionableFiles}
          userPromptHistory={userPromptHistory}
          onSend={handleSend}
          onJumpToDiff={handleJumpToDiff}
          onNewDraftFromSelection={handleNewDraftFromContextRing}
        />
      )}
    </main>
  );
}

function ReadingViewport({
  scroll,
  base,
  driverLabel,
  overrideRef,
  timeline,
  children,
}: {
  scroll: ReturnType<typeof useStageScroll>;
  base: ProjectedTimeline;
  driverLabel: string;
  overrideRef: RefObject<ProjectedTurn | null>;
  timeline: Omit<ComponentProps<typeof TimelineStream>, "projection" | "override" | "snapshotGen" | "isDetached" | "onJumpToLatest">;
  children: ReactNode;
}) {
  const wb = useWorkbench();
  const { activeThread } = timeline;
  const activeThreadId = activeThread?.id ?? null;
  const live = useThreadLiveStream(activeThreadId);
  const overlay = useMemo(
    () => activeThread && overlayLiveTurn(base, live, activeThread.status, driverLabel),
    [base, live, activeThread, driverLabel],
  );
  const override = overlay?.activeTurn ?? null;
  const projection = overlay ? { ...base, activeTurnLive: overlay.activeTurnLive } : base;
  useLayoutEffect(() => {
    overrideRef.current = override;
    return () => { overrideRef.current = null; };
  }, [activeThreadId, override, overrideRef]);

  const {
    scrollRef,
    contentRef,
    searchOrigin,
    isFollowing,
    isFollowingRef,
    visibleTurnIndex,
    promptBreadcrumb,
    scrollProgrammatically,
    handleScroll,
    handleWheel,
    handleDisclosureClick,
    handleJumpToLatest,
    handleJumpToTurn,
  } = scroll;
  const search = useThreadSearch(
    children || wb.activeModal ? null : activeThreadId,
    base,
    override,
    scrollRef,
    isFollowingRef,
    searchOrigin,
    scrollProgrammatically,
  );

  const showFloatingJumpPill =
    !search.bar &&
    !isFollowing &&
    !children &&
    (projection.turns.length > 0 || Boolean(wb.pendingSend));

  return (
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
        className="harn-scroll harn-stage-gutter relative min-h-0 flex-1 overflow-y-auto py-6"
      >
        <div ref={contentRef}>
          {children ?? (
            <TimelineStream
              {...timeline}
              matchTurnKey={search.turnKey}
              matchSeq={search.seq}
              promptPart={search.promptPart}
              projection={projection}
              override={override}
              snapshotGen={live?.snapshotGen ?? 0}
              isDetached={!search.bar && !isFollowing}
              onJumpToLatest={handleJumpToLatest}
            />
          )}
        </div>
      </div>

      {!children && (
        <TurnTickRail
          turns={base.turns}
          activeTurnIndex={isFollowing ? Math.max(1, base.turns.length) : visibleTurnIndex}
          onJumpToTurn={handleJumpToTurn}
        />
      )}

      {/* Floating Jump to latest / Review approval pill 8px above Composer dock (spec §6) */}
      {showFloatingJumpPill && (
        <div className="pointer-events-none absolute inset-x-0 bottom-2 z-20 flex justify-center">
          <button
            type="button"
            onClick={handleJumpToLatest}
            className="pointer-events-auto inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-full px-3 text-[12px] font-medium transition-[background-color,transform] duration-100 active:scale-95"
            style={
              projection.activeDecision?.kind === "approval"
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
            <span>
              {projection.activeDecision?.kind === "approval" ? "Review approval" : "Jump to latest"}
            </span>
            <ArrowDown size={12} />
          </button>
        </div>
      )}
    </div>
  );
}
