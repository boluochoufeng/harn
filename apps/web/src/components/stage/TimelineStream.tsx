import { AuthInstructions } from "@/components/ui/AuthInstructions";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  ArrowRightLeft,
  ArrowUpRight,
  Check,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  CircleSlash,
  Clock,
  Copy,
  CornerDownRight,
  MessageSquarePlus,
  MessageSquareQuote,
  ShieldAlert,
  Wrench,
} from "lucide-react";
import { InlineCodeText } from "@/components/ui/InlineCodeText";
import { MarkdownContent } from "@/components/ui/MarkdownContent";
import type { PromptContext, ProviderInstance, Thread } from "@/generated/protocol";
import { useCopyFeedback } from "@/hooks/useCopyFeedback";
import { ESCAPE_LAYER_POPOVER, useEscapeLayer } from "@/hooks/useEscapeLayer";
import { formatClock, formatCountdown, formatTokensCompact } from "@/lib/format";
import { parsePromptAttachments, promptContext } from "@/lib/promptAttachments";
import type {
  ActiveTurnLiveState,
  ProjectedTimeline,
  ProjectedTurn,
  TimelineItem,
} from "@/state/timelineProjection";
import type { PendingTurnSend } from "@/state/types";
import { useWorkbench } from "@/state/workbenchStore";
import { InlineDecisionCard } from "./InlineDecisionCard";
import { WorkerBatchCard, WorkerBrief, WorkerWake } from "./WorkerBatchCard";
import { LiveStatusBar, WorkerStatusBar } from "./LiveStatusBar";
import { PromptAttachments } from "./PromptAttachments";
import { ReportedEdits, type StageDiffJumpInput } from "./ReportedEdits";
import { PlanHeader, WorkRail } from "./WorkRail";
import { workWindow } from "./workTrace";

/** Prompts taller than 8 lines fold automatically after sending (spec §4.1). */
const PROMPT_FOLD_LINE_THRESHOLD = 8;

function HandoffCard({
  item,
}: {
  item: Extract<TimelineItem, { kind: "handoff_in" }>;
}) {
  return (
    <div
      data-trace-seq={item.seq}
      className="flex flex-col gap-1.5 rounded-[10px] px-3.5 py-2.5 text-[13px]"
      style={{
        background: "var(--harn-elevated)",
        border: "1px solid var(--harn-border)",
      }}
    >
      <div className="flex items-center justify-between gap-2 font-medium">
        <span className="inline-flex items-center gap-1.5">
          <ArrowRightLeft size={13} style={{ color: "var(--harn-fg-muted)" }} />
          <span>
            Tab Hand Off
            {item.sourceThreadTitle ? ` from "${item.sourceThreadTitle}"` : ""}
          </span>
        </span>
        {item.downgradedPermissionMode && (
          <span
            className="harn-mono text-[11px]"
            style={{ color: "var(--harn-decision-fg)" }}
          >
            mode reset: {item.downgradedPermissionMode}
          </span>
        )}
      </div>
      <div style={{ color: "var(--harn-fg-2)" }}>{item.summary}</div>
      {item.snapshotPath && (
        <div className="harn-mono text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
          Snapshot: {item.snapshotPath}
        </div>
      )}
    </div>
  );
}

function isLeadingTurnTrigger(item: TimelineItem): boolean {
  return item.kind === "worker_brief" || item.kind === "worker_wake" || item.kind === "handoff_in";
}

function formatDurationCompact(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const sec = ms / 1000;
  if (sec < 10) return `${Math.round(sec * 10) / 10}s`;
  const seconds = Math.round(sec);
  if (seconds < 60) return `${seconds}s`;
  const mins = Math.floor(seconds / 60);
  const rem = seconds % 60;
  return rem ? `${mins}m ${rem}s` : `${mins}m`;
}

const UserPromptBlock = memo(function UserPromptBlock({
  rawText,
  seq,
  promptPart,
  context,
  createdAtMs,
  turnKey,
  turnIndex,
  onJumpToDiff,
}: {
  rawText: string;
  seq?: number;
  promptPart?: number | "body";
  context?: PromptContext;
  createdAtMs: number;
  turnKey?: string | null;
  turnIndex?: number | null;
  onJumpToDiff: (req: StageDiffJumpInput) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const { copiedKey, copy } = useCopyFeedback();
  const copied = copiedKey !== null;

  const { attachments, bodyText } = useMemo(
    () => parsePromptAttachments(rawText, context), [rawText, context],
  );

  const lines = useMemo(() => bodyText.split("\n"), [bodyText]);
  const isLongPrompt = lines.length > PROMPT_FOLD_LINE_THRESHOLD;
  const visibleBody =
    isLongPrompt && !expanded && promptPart !== "body"
      ? lines.slice(0, PROMPT_FOLD_LINE_THRESHOLD).join("\n")
      : bodyText;

  const handleCopy = () => {
    copy(bodyText || rawText);
  };

  return (
    <div
      data-turn-prompt="true"
      data-trace-seq={seq}
      className="group/prompt flex w-full items-end justify-end gap-2"
    >
      <span className="sr-only">You</span>

      <div
        className="flex shrink-0 items-center gap-1 pb-1 text-[11px] opacity-0 transition-opacity duration-100 group-hover/prompt:opacity-100 group-focus-within/prompt:opacity-100"
        style={{ color: "var(--harn-fg-muted)" }}
      >
        <span className="harn-mono">{formatClock(createdAtMs)}</span>
        <button
          type="button"
          onClick={handleCopy}
          aria-label={copied ? "Copied prompt" : "Copy prompt"}
          title="Copy prompt"
          className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
          style={{ color: copied ? "var(--harn-ready-fg)" : "var(--harn-fg-muted)" }}
        >
          {copied ? <Check size={11} strokeWidth={2.4} /> : <Copy size={11} />}
        </button>
      </div>

      <div
        className="flex w-fit max-w-[80%] min-w-0 flex-col gap-2 rounded-[14px] px-[14px] py-[10px] text-left"
        style={{
          background: "var(--harn-elevated)",
          border: "1px solid var(--harn-border)",
          color: "var(--harn-fg)",
        }}
      >
        {attachments.length > 0 && (
          <PromptAttachments
            items={attachments}
            matchedIndex={typeof promptPart === "number" ? promptPart : undefined}
            maxVisible={2}
            turnKey={turnKey}
            turnIndex={turnIndex}
            onJumpToDiff={onJumpToDiff}
          />
        )}

        {visibleBody.length > 0 && (
          <div data-search-prompt={promptPart === "body" ? "" : undefined} className="whitespace-pre-wrap break-words text-[14px] leading-[21px]">
            <InlineCodeText text={visibleBody} />
          </div>
        )}

        {isLongPrompt && (
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            className="inline-flex w-fit cursor-pointer items-center gap-1 rounded-[5px] px-1.5 py-0.5 text-[12px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            {expanded ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
            <span>{expanded ? "Collapse prompt" : `Show all ${lines.length} lines`}</span>
          </button>
        )}
      </div>
    </div>
  );
});

interface TurnArticleProps {
  revealFromStartId?: string;
  turn: ProjectedTurn;
  matchSeq?: number;
  promptPart?: number | "body";
  activeThreadId: string | null;
  isEnvReadOnly: boolean;
  hasExtensions: boolean;
  alternateSameDriver?: ProviderInstance;
  activeWorkspaceId?: string | null;
  workspacePath: string;
  activeWorkspaceMemMb?: number | null;
  onUseInNextReply: (questionText: string) => void;
  onJumpToDiff: (req: StageDiffJumpInput) => void;
  onSwitchAccount: (threadId: string, providerId: string, label: string) => void;
  onHandOff: (threadId: string) => void;
  onRaiseMemory: (workspaceId: string, nextMb: number) => void;
  onOpenTerminal: () => void;
}

const TurnArticle = memo(function TurnArticle({
  revealFromStartId,
  turn,
  matchSeq,
  promptPart,
  activeThreadId,
  isEnvReadOnly,
  hasExtensions,
  alternateSameDriver,
  activeWorkspaceId,
  workspacePath,
  activeWorkspaceMemMb,
  onUseInNextReply,
  onJumpToDiff,
  onSwitchAccount,
  onHandOff,
  onRaiseMemory,
  onOpenTerminal,
}: TurnArticleProps) {
  const [workExpandedOverride, setWorkExpandedOverride] = useState<boolean | undefined>(undefined);
  const [planOpen, setPlanOpen] = useState(false);
  const { copiedKey: copiedAnswerKey, copy: copyAnswer } = useCopyFeedback();
  const copiedAnswer = copiedAnswerKey !== null;

  const [open, setOpen] = useState<Record<number, boolean>>({});
  const toggleStep = useCallback((seq: number, expanded: boolean) => {
    setOpen(prev => ({ ...prev, [seq]: expanded }));
  }, []);
  const { hasWorkRail, hidden, primary } = useMemo(() => workWindow(turn), [turn]);
  const manualOpen = (turn.plan && planOpen) || Object.values(open).some(Boolean);
  const collapsed = hasWorkRail && !(workExpandedOverride ?? (turn.outcome !== "completed" || manualOpen));
  const earlierExpanded = workExpandedOverride === true;
  const earlierRows = new Set([...hidden].filter(seq => !open[seq] && seq !== matchSeq));
  const copyableAnswer = turn.settled
    ? turn.items
        .filter((it): it is Extract<TimelineItem, { kind: "assistant" }> =>
          it.kind === "assistant" && it.phase === "final_answer",
        )
        .map((a) => a.text).join("\n\n").trim()
    : "";
  const showFooter = turn.settled && turn.items.length > 0;
  const showDurationAbove =
    turn.settled && hasWorkRail && !turn.plan && turn.durationMs !== null && turn.durationMs > 0;
  const showFooterDuration = turn.durationMs !== null && !showDurationAbove;
  const hasTurnUsage = turn.usageDeltaInput > 0 || turn.usageDeltaOutput > 0;

  let bodyStart = 0;
  while (bodyStart < turn.items.length && isLeadingTurnTrigger(turn.items[bodyStart]!)) {
    bodyStart += 1;
  }
  const leadingItems = bodyStart > 0 ? turn.items.slice(0, bodyStart) : [];
  const bodyItems = bodyStart > 0 ? turn.items.slice(bodyStart) : turn.items;

  const handleCopyAnswer = () => {
    if (!copyableAnswer) return;
    copyAnswer(copyableAnswer);
  };

  return (
    <article
      data-turn-key={turn.turnKey}
      data-turn-index={turn.index}
      data-turn-id={turn.turnId ?? ""}
      className="group/turn flex w-full flex-col gap-4"
    >
      {turn.userItem && (
        <UserPromptBlock
          seq={turn.userItem.seq}
          promptPart={matchSeq === turn.userItem.seq ? promptPart : undefined}
          rawText={turn.userItem.text}
          context={turn.userItem.context}
          createdAtMs={turn.userItem.createdAtMs}
          turnKey={turn.turnKey}
          turnIndex={turn.index}
          onJumpToDiff={onJumpToDiff}
        />
      )}

      {leadingItems.map((item) => {
        if (item.kind === "handoff_in") {
          return <HandoffCard key={`ho_${item.seq}`} item={item} />;
        }
        if (item.kind === "worker_brief") {
          return <WorkerBrief key={item.seq} item={item} />;
        }
        if (item.kind === "worker_wake") {
          return <WorkerWake key={item.seq} item={item} matched={matchSeq === item.seq} />;
        }
        return null;
      })}

      {turn.plan && (
        <PlanHeader
          plan={turn.plan}
          expanded={matchSeq === turn.plan.seq || (turn.settled && hasWorkRail ? !collapsed : planOpen)}
          onToggle={turn.settled && hasWorkRail ? setWorkExpandedOverride : setPlanOpen}
        />
      )}

      {bodyItems.length > 0 && (
        <div className="flex w-full flex-col gap-3">
          {turn.settled && hasWorkRail && !turn.plan && (
            <button
              type="button"
              aria-expanded={!collapsed}
              className="inline-flex w-fit max-w-full cursor-pointer items-center gap-1.5 rounded-md px-1.5 py-0.5 text-[12.5px] text-[var(--harn-fg-2)] hover:bg-[var(--harn-hover)]"
              onClick={() => setWorkExpandedOverride(collapsed)}
            >
              {collapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
              {turn.durationMs !== null && turn.durationMs > 0
                ? `Worked for ${formatDurationCompact(turn.durationMs)}`
                : "Work details"}
            </button>
          )}
          {earlierRows.size > 0 && (
            <button
              type="button"
              aria-expanded={earlierExpanded}
              className="flex w-fit cursor-pointer items-center gap-1 text-[12px] text-[var(--harn-fg-muted)]"
              onClick={() => setWorkExpandedOverride(earlierExpanded ? undefined : true)}
            >
              {earlierExpanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
              Earlier work · {earlierRows.size}
            </button>
          )}
          {bodyItems.map((item) => {
            if (item.kind === "user") {
              return (
                <UserPromptBlock
                  key={`u_${item.seq}`}
                  seq={item.seq}
                  promptPart={matchSeq === item.seq ? promptPart : undefined}
                  rawText={item.text}
                  context={item.context}
                  createdAtMs={item.createdAtMs}
                  turnKey={turn.turnKey}
                  turnIndex={turn.index}
                  onJumpToDiff={onJumpToDiff}
                />
              );
            }

            if (item.kind === "handoff_in") {
              return <HandoffCard key={`ho_${item.seq}`} item={item} />;
            }

            if (item.kind === "worker_dispatched" && activeThreadId) {
              return <WorkerBatchCard key={item.seq} item={item} parentThreadId={activeThreadId} readOnly={isEnvReadOnly} />;
            }
            if (item.kind === "worker_brief") return <WorkerBrief key={item.seq} item={item} />;
            if (item.kind === "worker_wake") {
              return <WorkerWake key={item.seq} item={item} matched={matchSeq === item.seq} />;
            }

            if (item.kind === "work_rail") {
              let steps = item.steps;
              if (collapsed) {
                if (matchSeq === undefined) return null;
                steps = steps.filter(step => step.seq === matchSeq);
              } else if (!earlierExpanded && earlierRows.size) {
                steps = steps.filter(step => !earlierRows.has(step.seq));
              }
              if (!steps.length) return null;
              return (
                <WorkRail
                  key={`wr_${item.seq}`}
                  match={matchSeq}
                  steps={steps}
                  primary={primary}
                  proposed={turn.activeDecision?.toolCallId}
                  open={open}
                  onToggle={toggleStep}
                />
              );
            }

            if (item.kind === "assistant") {
              const isCommentary = item.phase === "commentary";
              if (isCommentary && item.seq !== matchSeq && (collapsed || (!earlierExpanded && earlierRows.has(item.seq)))) return null;
              return (
                <div
                  data-trace-seq={item.seq}
                  key={`assistant_${item.itemId}`}
                  className={
                    isCommentary
                      ? "ml-0.5 flex items-start gap-2 pl-2.5"
                      : "w-full"
                  }
                  style={
                    isCommentary
                      ? { borderLeft: "2px solid var(--harn-border-strong)" }
                      : undefined
                  }
                >
                  {isCommentary && (
                    <CornerDownRight
                      size={12.5}
                      className="mt-[4px] shrink-0"
                      style={{ color: "var(--harn-fg-muted)" }}
                      aria-hidden="true"
                    />
                  )}
                  <div className="min-w-0 flex-1">
                    <MarkdownContent
                      content={item.text}
                      streaming={item.streaming}
                      revealKey={activeThreadId ? `${activeThreadId}:${item.itemId}` : undefined}
                      revealFromStart={item.itemId === revealFromStartId}
                      flush={item.seq === matchSeq}
                      pace={item.pace && item.seq !== matchSeq}
                      snapshotGen={item.snapshotGen}
                      variant={isCommentary ? "commentary" : "final"}
                    />
                    {item.incomplete && (
                      <span className="text-[11.5px] text-[var(--harn-fg-muted)]">Interrupted</span>
                    )}
                  </div>
                </div>
              );
            }

            if (item.kind === "non_blocking_question") {
              return (
                <div
                  data-trace-seq={item.seq}
                  key={`nbq_${item.seq}`}
                  className="flex flex-col gap-2 rounded-[9px] px-3.5 py-2.5 text-[13px]"
                  style={{
                    background: "var(--harn-elevated)",
                    border: "1px solid var(--harn-border)",
                    color: "var(--harn-fg-2)",
                  }}
                >
                  {item.message && item.message.trim().length > 0 && (
                    <p
                      className="m-0 text-[12.5px] leading-[18px]"
                      style={{ color: "var(--harn-fg-2)" }}
                    >
                      <InlineCodeText text={item.message} compact />
                    </p>
                  )}
                  {item.questions.map((q) => (
                    <div key={q.id} className="flex flex-wrap items-start justify-between gap-2">
                      <span className="min-w-0 flex-1 leading-[20px]">{q.question}</span>
                      <button
                        type="button"
                        onClick={() => onUseInNextReply(q.question)}
                        className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
                        style={{
                          border: "1px solid var(--harn-border-strong)",
                          color: "var(--harn-fg)",
                        }}
                      >
                        <CornerDownRight size={11} />
                        <span>Use in next reply</span>
                      </button>
                    </div>
                  ))}
                </div>
              );
            }

            if (item.kind === "error") {
              const isRateLimit = item.code === "rate_limited";
              const isOom = item.code === "cgroup_oom";
              const isDriverUnavail = item.code === "driver_unavailable";

              return (
                <div
                  data-trace-seq={item.seq}
                  key={`err_${item.seq}`}
                  role="alert"
                  className="flex flex-col gap-2 rounded-[10px] px-3.5 py-3"
                  style={{
                    background: "var(--harn-error-bg)",
                    border: "1px solid var(--harn-error-bd)",
                  }}
                >
                  <div
                    className="flex items-center gap-1.5 text-[13px] font-semibold"
                    style={{ color: "var(--harn-error-fg)" }}
                  >
                    {isOom ? <ShieldAlert size={14} /> : <AlertTriangle size={14} />}
                    <span>
                      {isRateLimit
                        ? "Account rate limit reached"
                        : isOom
                          ? `Workspace memory limit exceeded (${item.limitMb ?? 4096} MiB)`
                          : isDriverUnavail
                            ? "Agent CLI unavailable"
                            : item.authGuidance ? "Sign-in required" : `Error (${item.code})`}
                    </span>
                  </div>

                  <div className="text-[13px]" style={{ color: "var(--harn-fg)" }}>
                    {item.message}
                    {item.authGuidance && <AuthInstructions guidance={item.authGuidance} />}
                    {isRateLimit && item.resetAtMs && (
                      <>
                        {" "}
                        Resets in <strong>{formatCountdown(item.resetAtMs)}</strong>.
                      </>
                    )}
                  </div>

                  {matchSeq === item.seq && item.additionalDetails && (
                    <pre className="harn-scroll m-0 max-h-[220px] overflow-auto">{item.additionalDetails}</pre>
                  )}
                  <div className="flex flex-wrap items-center gap-2 pt-0.5">
                    {isRateLimit && hasExtensions && alternateSameDriver && activeThreadId && (
                      <button
                        type="button"
                        onClick={() =>
                          onSwitchAccount(
                            activeThreadId,
                            alternateSameDriver.id,
                            alternateSameDriver.settings.label,
                          )
                        }
                        className="h-7 cursor-pointer rounded-[6px] px-3 text-[12.5px] font-medium"
                        style={{
                          background: "var(--harn-ink-bg)",
                          color: "var(--harn-ink-fg)",
                        }}
                      >
                        Switch to {alternateSameDriver.settings.label}
                      </button>
                    )}

                    {isRateLimit && activeThreadId && (
                      <button
                        type="button"
                        onClick={() => onHandOff(activeThreadId)}
                        className="h-7 cursor-pointer rounded-[6px] px-3 text-[12.5px] font-medium hover:bg-[var(--harn-hover)]"
                        style={{
                          border: "1px solid var(--harn-border-strong)",
                          color: "var(--harn-fg)",
                        }}
                      >
                        Hand Off to another Agent ↗
                      </button>
                    )}

                    {isOom && activeWorkspaceId && (
                      <button
                        type="button"
                        onClick={() => {
                          const currentMb = activeWorkspaceMemMb ?? 4096;
                          onRaiseMemory(activeWorkspaceId, currentMb + 2048);
                        }}
                        className="h-7 cursor-pointer rounded-[6px] px-3 text-[12.5px] font-medium"
                        style={{
                          background: "var(--harn-ink-bg)",
                          color: "var(--harn-ink-fg)",
                        }}
                      >
                        Raise cap to {((activeWorkspaceMemMb ?? 4096) + 2048) / 1024} GB
                      </button>
                    )}

                    {isDriverUnavail && (
                      <button
                        type="button"
                        onClick={onOpenTerminal}
                        className="h-7 cursor-pointer rounded-[6px] px-3 text-[12.5px] font-medium"
                        style={{
                          background: "var(--harn-ink-bg)",
                          color: "var(--harn-ink-fg)",
                        }}
                      >
                        Open Terminal
                      </button>
                    )}
                  </div>
                </div>
              );
            }

            if (item.kind === "turn_cancelled") {
              return (
                <div
                  key={`cancel_${item.seq}`}
                  className="harn-mono inline-flex items-center gap-1.5 text-[12px]"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  <CircleSlash size={12} />
                  <span>Turn interrupted at {formatClock(item.createdAtMs)}</span>
                </div>
              );
            }

            return null;
          })}
        </div>
      )}

      {activeThreadId && turn.activeDecision?.kind === "approval" && !isEnvReadOnly && (
        <div data-trace-seq={turn.activeDecision.seq}>
          <InlineDecisionCard threadId={activeThreadId} decision={turn.activeDecision} />
        </div>
      )}

      {turn.confirmedChanges.length > 0 && (
        <ReportedEdits
          changes={turn.confirmedChanges}
          root={workspacePath}
          turnKey={turn.turnKey}
          turnIndex={turn.index}
          onJumpToDiff={onJumpToDiff}
        />
      )}
      {showFooter && (
        <footer className="relative flex h-[24px] items-center justify-between gap-2 text-[12px]">
          <div className="flex min-w-0 items-center gap-1.5" style={{ color: "var(--harn-fg-muted)" }}>
            {hasWorkRail && (
              <button
                type="button"
                aria-expanded={!collapsed}
                onClick={() => setWorkExpandedOverride(collapsed)}
                className="inline-flex cursor-pointer items-center gap-1 rounded-[4px] px-1.5 py-0.5 text-[11.5px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <Wrench size={11} />
                <span>{collapsed ? "View work" : "Hide work"}</span>
              </button>
            )}

            {showFooterDuration && (
              <>
                {hasWorkRail && <span aria-hidden="true">·</span>}
                <span className="harn-mono inline-flex items-center gap-1 px-0.5 text-[11.5px]">
                  <Clock size={11} />
                  <span>{formatDurationCompact(turn.durationMs!)}</span>
                </span>
              </>
            )}

            {hasTurnUsage && (
              <>
                {(hasWorkRail || showFooterDuration) && <span aria-hidden="true">·</span>}
                <span
                  className="harn-mono truncate text-[11.5px]"
                  title={`Input: ${turn.usageDeltaInput.toLocaleString()} · Output: ${turn.usageDeltaOutput.toLocaleString()}`}
                >
                  {formatTokensCompact(turn.usageDeltaInput)} in · {formatTokensCompact(turn.usageDeltaOutput)} out
                </span>
              </>
            )}
          </div>

          <div
            className="flex items-center gap-1 opacity-0 transition-opacity duration-100 group-hover/turn:opacity-100 group-focus-within/turn:opacity-100"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            {copyableAnswer && (
              <button
                type="button"
                onClick={handleCopyAnswer}
                aria-label={copiedAnswer ? "Copied response" : "Copy response"}
                className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-1.5 text-[11.5px] hover:bg-[var(--harn-hover)]"
                style={{ color: copiedAnswer ? "var(--harn-ready-fg)" : "var(--harn-fg-muted)" }}
              >
                {copiedAnswer ? <Check size={11} strokeWidth={2.4} /> : <Copy size={11} />}
                <span>{copiedAnswer ? "Copied" : "Copy"}</span>
              </button>
            )}
            {activeThreadId && !isEnvReadOnly && (
              <button
                type="button"
                onClick={() => onHandOff(activeThreadId)}
                className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-1.5 text-[11.5px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <span>Hand Off</span>
                <ArrowUpRight size={11} />
              </button>
            )}
          </div>
        </footer>
      )}
    </article>
  );
});

interface SelectionMenuState {
  text: string;
  x: number;
  y: number;
  sourceTurnId: string | null;
}

export function TimelineStream({
  snapshotGen,
  override,
  matchTurnKey,
  matchSeq,
  promptPart,
  activeThread,
  projection,
  pendingSend,
  visualTurnKeys,
  isEnvReadOnly,
  alternateSameDriver,
  isDetached,
  onJumpToLatest,
  onQuoteSelection,
  onNewTabFromSelection,
  onUseInNextReply,
  onJumpToDiff,
}: {
  activeThread: Thread | null;
  projection: ProjectedTimeline;
  override: ProjectedTurn | null;
  snapshotGen: number;
  matchTurnKey?: string;
  matchSeq?: number;
  promptPart?: number | "body";
  pendingSend: PendingTurnSend | null;
  visualTurnKeys: Record<string, string>;
  isEnvReadOnly: boolean;
  alternateSameDriver?: ProviderInstance;
  isDetached: boolean;
  onJumpToLatest: () => void;
  onQuoteSelection: (payload: string, sourceTurnId?: string | null) => void;
  onNewTabFromSelection: (payload: string, sourceTurnId?: string | null) => void;
  onUseInNextReply: (questionText: string) => void;
  onJumpToDiff: (req: StageDiffJumpInput) => void;
}) {
  const wb = useWorkbench();
  // Only the last committed live turn can establish that a reply began in this viewport.
  const readyId = activeThread && wb.loadedThreadIds.has(activeThread.id) ? activeThread.id : null;
  const baseline = useRef<{ id: string | null; snapshotGen: number; turn: ProjectedTurn | null }>(null);
  const prior = baseline.current;
  const latest = override?.items.find(item => item.kind === "assistant" && item.streaming && item.pace);
  const revealFromStartId = readyId && prior?.id === readyId &&
    (snapshotGen === 0 || snapshotGen === prior.snapshotGen) && latest?.kind === "assistant" &&
    !prior.turn?.items.some(item => item.kind === "assistant" && item.itemId === latest.itemId)
    ? latest.itemId : undefined;
  useLayoutEffect(() => {
    baseline.current = { id: readyId, snapshotGen, turn: override };
  }, [readyId, snapshotGen, override]);

  const {
    updateThreadLocalConfig,
    markThreadRead,
    notify,
    setActiveModal,
    adjustMemoryLimit,
    setAuxShellOpen,
  } = wb;
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [selectionMenu, setSelectionMenu] = useState<SelectionMenuState | null>(null);

  const handleSwitchAccount = useCallback(
    (threadId: string, providerId: string, label: string) => {
      updateThreadLocalConfig(threadId, { provider_instance_id: providerId });
      void markThreadRead(threadId, { kind: "explicit" });
      notify(`Switched thread account to ${label}`);
    },
    [updateThreadLocalConfig, markThreadRead, notify],
  );

  const handleHandOff = useCallback(
    (threadId: string) => {
      setActiveModal({ kind: "hand_off", threadId });
    },
    [setActiveModal],
  );

  const handleRaiseMemory = useCallback(
    (workspaceId: string, nextMb: number) => {
      void adjustMemoryLimit(workspaceId, nextMb);
    },
    [adjustMemoryLimit],
  );

  const handleOpenTerminal = useCallback(() => {
    setAuxShellOpen(true);
  }, [setAuxShellOpen]);

  const updateSelectionMenu = useCallback(() => {
    if (typeof window === "undefined") return;
    const sel = window.getSelection();
    const container = containerRef.current;
    if (!sel || sel.isCollapsed || !container) {
      setSelectionMenu(null);
      return;
    }
    const text = sel.toString().trim();
    if (text.length < 2) {
      setSelectionMenu(null);
      return;
    }
    const anchorNode = sel.anchorNode;
    const focusNode = sel.focusNode;
    if (!anchorNode || !focusNode || !container.contains(anchorNode) || !container.contains(focusNode)) {
      setSelectionMenu(null);
      return;
    }
    const anchorEl =
      anchorNode.nodeType === Node.ELEMENT_NODE
        ? (anchorNode as Element)
        : anchorNode.parentElement;
    if (anchorEl?.closest("input, textarea")) {
      setSelectionMenu(null);
      return;
    }

    const range = sel.getRangeAt(0);
    const rect = range.getBoundingClientRect();
    if (rect.width === 0 && rect.height === 0) {
      setSelectionMenu(null);
      return;
    }

    const turnEl = anchorEl?.closest("[data-turn-id]");
    const sourceTurnId = turnEl?.getAttribute("data-turn-id") || null;

    const clampedX = Math.max(96, Math.min(window.innerWidth - 110, rect.left + rect.width / 2));
    const clampedY = Math.max(52, rect.top - 8);
    setSelectionMenu({ text, x: clampedX, y: clampedY, sourceTurnId });
  }, []);

  useEscapeLayer(selectionMenu !== null, ESCAPE_LAYER_POPOVER, () => {
    setSelectionMenu(null);
  });

  useEffect(() => {
    const onSelectionChange = () => {
      const sel = window.getSelection();
      if (!sel || sel.isCollapsed) {
        setSelectionMenu(null);
      }
    };
    document.addEventListener("selectionchange", onSelectionChange);
    return () => {
      document.removeEventListener("selectionchange", onSelectionChange);
    };
  }, []);

  // Derive single-slot active status state (spec §4.2: never fake progress).
  const effectiveLiveState: ActiveTurnLiveState | null = useMemo(() => {
    if (pendingSend) {
      return {
        kind: pendingSend.stage,
        label: pendingSend.stage === "creating_thread" ? "Creating thread…" : "Sending…",
        startedAtMs: pendingSend.createdAtMs,
        lastActivityAtMs: pendingSend.createdAtMs,
        isToolOutputQuietCandidate: false,
        turnId: pendingSend.reconciledTurnId ?? null,
      };
    }
    if (
      wb.connectionState !== "connected" &&
      activeThread &&
      (activeThread.status.state === "running" || activeThread.status.state === "needs_decision")
    ) {
      return {
        kind: "reconnecting",
        label: "Reconnecting",
        startedAtMs: projection.activeTurnLive?.startedAtMs ?? activeThread.updated_at_ms,
        lastActivityAtMs: projection.activeTurnLive?.lastActivityAtMs ?? activeThread.updated_at_ms,
        isToolOutputQuietCandidate: false,
        turnId: projection.activeTurnLive?.turnId ?? null,
      };
    }
    return projection.activeTurnLive;
  }, [pendingSend, wb.connectionState, activeThread, projection.activeTurnLive]);

  const hasAnyContent =
    projection.preambleItems.length > 0 || projection.turns.length > 0 || pendingSend !== null;
  const decisionRenderedInsideTurn =
    projection.activeDecision?.kind === "approval" &&
    projection.turns.some((t) => t.activeDecision?.kind === "approval");
  const hideDockedQuestionStatus =
    effectiveLiveState?.kind === "needs_decision" &&
    effectiveLiveState.decisionKind === "question";

  return (
    <div
      ref={containerRef}
      onMouseUp={updateSelectionMenu}
      onKeyUp={updateSelectionMenu}
      className="harn-stage-col flex flex-col gap-10"
    >
      {!hasAnyContent && (
        <div className="py-12 text-left" style={{ color: "var(--harn-fg-muted)" }}>
          <div className="text-[15px] font-medium" style={{ color: "var(--harn-fg)" }}>
            {activeThread?.title ?? "Ready"}
          </div>
          <div className="mt-1 text-[13px]">
            Send a prompt below or attach Diff notes, files via @, or Preview DOM selections.
          </div>
        </div>
      )}

      {projection.preambleItems.map((item) => {
        if (item.kind !== "handoff_in") return null;
        return <HandoffCard key={`pre_${item.seq}`} item={item} />;
      })}

      {projection.turns.map((base) => {
        const turn = override?.turnKey === base.turnKey ? override : base;
        const matched = matchTurnKey === turn.turnKey;
        const reactKey =
          visualTurnKeys[turn.turnKey] ??
          visualTurnKeys[`seq:${turn.firstSeq}`] ??
          turn.turnKey;

        return (
          <TurnArticle
            key={reactKey}
            turn={turn}
            revealFromStartId={turn === override ? revealFromStartId : undefined}
            matchSeq={matched ? matchSeq : undefined}
            promptPart={matched ? promptPart : undefined}
            activeThreadId={activeThread?.id ?? null}
            isEnvReadOnly={isEnvReadOnly}
            hasExtensions={wb.hasExtensions}
            alternateSameDriver={alternateSameDriver}
            activeWorkspaceId={wb.activeWorkspace?.id}
            workspacePath={wb.activeWorkspace?.path ?? ""}
            activeWorkspaceMemMb={wb.activeWorkspace?.memory_limit_mb}
            onUseInNextReply={onUseInNextReply}
            onJumpToDiff={onJumpToDiff}
            onSwitchAccount={handleSwitchAccount}
            onHandOff={handleHandOff}
            onRaiseMemory={handleRaiseMemory}
            onOpenTerminal={handleOpenTerminal}
          />
        );
      })}

      {pendingSend && (
        <article
          key={pendingSend.localId}
          data-pending-send="true"
          className="harn-turn-enter flex w-full flex-col gap-3"
        >
          <UserPromptBlock
            rawText={pendingSend.text}
            context={promptContext(pendingSend.text, pendingSend.chips)}
            createdAtMs={pendingSend.createdAtMs}
            onJumpToDiff={onJumpToDiff}
          />
        </article>
      )}

      {/* Fallback when an active approval belongs to an event outside projected turns */}
      {activeThread && projection.activeDecision?.kind === "approval" && !decisionRenderedInsideTurn && !isEnvReadOnly && (
        <InlineDecisionCard threadId={activeThread.id} decision={projection.activeDecision} />
      )}

      {effectiveLiveState && !hideDockedQuestionStatus ? (
        <LiveStatusBar
          liveState={effectiveLiveState}
          isDetached={isDetached}
          onJumpToLatest={onJumpToLatest}
        />
      ) : !hideDockedQuestionStatus && activeThread && (activeThread.status.state === "idle" || activeThread.status.state === "error") && (
        <WorkerStatusBar thread={activeThread} readOnly={isEnvReadOnly} />
      )}

      {selectionMenu && (
        <div
          role="toolbar"
          aria-label="Selection actions"
          onMouseDown={(e) => e.preventDefault()}
          className="fixed z-50 flex -translate-x-1/2 -translate-y-full items-center gap-0.5 rounded-[8px] p-1 text-[12px]"
          style={{
            left: `${selectionMenu.x}px`,
            top: `${selectionMenu.y}px`,
            background: "var(--harn-canvas)",
            border: "1px solid var(--harn-border-strong)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          <button
            type="button"
            onClick={() => {
              onQuoteSelection(selectionMenu.text, selectionMenu.sourceTurnId);
              window.getSelection()?.removeAllRanges();
              setSelectionMenu(null);
            }}
            className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 font-medium hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg)" }}
          >
            <MessageSquareQuote size={12} />
            <span>Quote</span>
          </button>
          <button
            type="button"
            onClick={() => {
              onNewTabFromSelection(selectionMenu.text, selectionMenu.sourceTurnId);
              window.getSelection()?.removeAllRanges();
              setSelectionMenu(null);
            }}
            className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 font-medium hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            <MessageSquarePlus size={12} />
            <span>New tab</span>
          </button>
          <button
            type="button"
            onClick={() => {
              if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
                void navigator.clipboard.writeText(selectionMenu.text).catch(() => {});
              }
              wb.notify("Copied selection");
              window.getSelection()?.removeAllRanges();
              setSelectionMenu(null);
            }}
            className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 font-medium hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            <Copy size={12} />
            <span>Copy</span>
          </button>
        </div>
      )}
    </div>
  );
}
