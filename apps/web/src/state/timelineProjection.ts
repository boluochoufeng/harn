import type {
  AgentActivity,
  ApprovalAction,
  ApprovalDecision,
  ApprovalId,
  ApprovalOption,
  AssistantMessagePhase,
  EventSeq,
  FileChangeEntry,
  JsonValue,
  PromptContext,
  QuestionItem,
  ThreadEvent,
  ThreadStatus,
  ToolAutoReview,
  UsageReport,
} from "@/generated/protocol";
import { truncateCodePoints } from "@/lib/format";
import { summarizeToolStep } from "@/lib/toolSummary";
import {
  parseAgentActivity,
  parseApprovalRequested,
  parseApprovalResolved,
  parseAssistantMessage,
  parseErrorEvent,
  parseHandoffIn,
  parsePlanUpdated,
  parseQuestionAsked,
  parseQuestionAnswered,
  parseReasoning,
  parseToolCall,
  parseToolResult,
  parseTurnCompleted,
  parseUsageReported,
  parseUserMessage,
  type CommandAction,
  type ToolCallKind,
} from "@/rpc/eventPayloads";

export type ToolStepStatus =
  | "running"
  | "completed"
  | "declined"
  | "cancelled"
  | "failed"
  | "incomplete";

export type WorkRailStep =
  | {
      kind: "reasoning";
      id: string;
      seq: EventSeq;
      text: string;
      summaryParts: string[];
      streaming: boolean;
      startedAtMs: number;
      completedAtMs?: number;
    }
  | {
      kind: "tool";
      id: string;
      seq: EventSeq;
      toolKind: ToolCallKind;
      autoReview?: ToolAutoReview;
      title: string;
      command?: string;
      cwd?: string | null;
      description?: string;
      actions?: CommandAction[];
      arguments?: JsonValue;
      output: string;
      status: ToolStepStatus;
      exitCode?: number | null;
      durationMs?: number | null;
      fileChanges?: FileChangeEntry[];
      startedAtMs: number;
      lastOutputAtMs: number;
    }
  | {
      kind: "activity";
      id: string;
      seq: EventSeq;
      activity: AgentActivity;
    }
  | {
      kind: "decision_audit";
      id: string;
      seq: EventSeq;
      label: string;
      outcome: "allowed" | "denied" | "answered";
      detail?: string;
    };

export type TimelineItem =
  | {
      kind: "user";
      context?: PromptContext;
      seq: EventSeq;
      turnId: string | null;
      text: string;
      createdAtMs: number;
    }
  | {
      kind: "handoff_in";
      seq: EventSeq;
      sourceThreadTitle?: string;
      snapshotPath?: string;
      downgradedPermissionMode?: string;
      summary: string;
      createdAtMs: number;
    }
  | {
      kind: "work_rail";
      seq: EventSeq;
      steps: WorkRailStep[];
      isCompleted: boolean;
    }
  | {
      kind: "assistant";
      seq: EventSeq;
      itemId: string;
      text: string;
      phase: AssistantMessagePhase;
      streaming: boolean;
      createdAtMs: number;
    }
  | {
      kind: "non_blocking_question";
      seq: EventSeq;
      approvalId: ApprovalId;
      questions: QuestionItem[];
    }
  | {
      kind: "error";
      seq: EventSeq;
      code: string;
      message: string;
      additionalDetails?: string | null;
      resetAtMs?: number | null;
      limitMb?: number | null;
      installHint?: string | null;
      transient: boolean;
    }
  | {
      kind: "turn_cancelled";
      seq: EventSeq;
      createdAtMs: number;
    };

export type ActiveDecision =
  | {
      kind: "approval";
      approvalId: ApprovalId;
      toolCallId: string | null;
      action: ApprovalAction;
      autoReview?: ToolAutoReview;
      options: ApprovalOption[];
      seq: EventSeq;
    }
  | {
      kind: "question";
      approvalId: ApprovalId;
      toolCallId: string | null;
      questions: QuestionItem[];
      seq: EventSeq;
    };

export type TurnOutcome =
  | "running"
  | "needs_decision"
  | "completed"
  | "cancelled"
  | "error"
  | "idle";

export interface ProjectedTurn {
  plan: ReturnType<typeof parsePlanUpdated>;
  /** Stable turn key across renders for `React.memo` and list reconciliation. */
  turnKey: string;
  turnId: string | null;
  /** 1-based ordinal among conversational turns in this thread. */
  index: number;
  userItem: Extract<TimelineItem, { kind: "user" }> | null;
  /** Non-user items belonging to this turn in chronological order. */
  items: TimelineItem[];
  startedAtMs: number;
  completedAtMs: number | null;
  durationMs: number | null;
  hasTurnStarted: boolean;
  outcome: TurnOutcome;
  /** True once this turn is terminal and unaffected by future turns. */
  settled: boolean;
  activeDecision: ActiveDecision | null;
  confirmedChanges: FileChangeEntry[];
  usageDeltaInput: number;
  usageDeltaOutput: number;
  firstSeq: EventSeq;
  lastSeq: EventSeq;
  lastActivityAtMs: number;
}

export type LiveActivityKind =
  | "creating_thread"
  | "sending"
  | "starting_driver"
  | "waiting"
  | "compacting"
  | "thinking"
  | "running_tool"
  | "updating"
  | "writing"
  | "needs_decision"
  | "reconnecting";

export interface ActiveTurnLiveState {
  plan?: ProjectedTurn["plan"];
  kind: LiveActivityKind;
  /** Concise evidence-based verb + subject phrase (no fake progress). */
  label: string;
  /** Optional secondary subject (command or concurrent tool count). */
  detail?: string;
  startedAtMs: number;
  lastActivityAtMs: number;
  isToolOutputQuietCandidate: boolean;
  turnId: string | null;
}

export interface ProjectedTimeline {
  preambleItems: TimelineItem[];
  turns: ProjectedTurn[];
  activeDecision: ActiveDecision | null;
  latestUsage: UsageReport | null;
  activeTurnLive: ActiveTurnLiveState | null;
}

export interface ProjectTimelineOptions {
  /** Driver display label for cold-start live status (e.g. "Codex", "Gemini CLI"). */
  driverLabel?: string;
  /** Fallback timestamp when status is `running` before any turn events arrive. */
  statusUpdatedAtMs?: number;
}

interface CachedTurnEntry {
  firstSeq: EventSeq;
  lastSeq: EventSeq;
  count: number;
  statusKey: string;
  index: number;
  turn: ProjectedTurn;
  latestUsageInTurn: UsageReport | null;
}

interface CachedPartition {
  rawCount: number;
  firstSeq: EventSeq;
  lastSeq: EventSeq;
  preambleEvents: ThreadEvent[];
  buckets: TurnBucket[];
  bucketByKey: Map<string, TurnBucket>;
}

interface TurnReducerState {
  plan: ProjectedTurn["plan"];
  turnKey: string;
  turnId: string | null;
  firstSeq: EventSeq;
  lastSeq: EventSeq;
  processedCount: number;
  userItem: Extract<TimelineItem, { kind: "user" }> | null;
  bodyItems: TimelineItem[];
  hasTurnStarted: boolean;
  startedAtMs: number;
  completedAtMs: number | null;
  explicitDurationMs: number | null;
  terminalOutcome: "completed" | "cancelled" | "error" | null;
  confirmedChanges: FileChangeEntry[];
  usageDeltaInput: number;
  usageDeltaOutput: number;
  latestUsageInTurn: UsageReport | null;
  lastActivityAtMs: number;
  assistantIndexByItemId: Map<string, number>;
  streamingReasoningIds: Set<string>;
  reasoningLocByItemId: Map<
    string,
    { railIndex: number; stepIndex: number; partsByIndex: Map<number, string> }
  >;
  toolLocByCallId: Map<string, { railIndex: number; stepIndex: number }>;
  activityLocById: Map<string, { railIndex: number; stepIndex: number }>;
  requestedApprovals: Map<
    ApprovalId,
    Omit<Extract<ActiveDecision, { kind: "approval" }>, "kind" | "approvalId">
  >;
  requestedQuestions: Map<
    ApprovalId,
    { seq: EventSeq; toolCallId: string | null; isBlocking: boolean; questions: QuestionItem[] }
  >;
}

export class TimelineProjectionCache {
  private readonly byTurnKey = new Map<string, CachedTurnEntry>();
  private readonly reducers = new Map<string, TurnReducerState>();
  partition: CachedPartition | null = null;

  get(turnKey: string): CachedTurnEntry | undefined {
    return this.byTurnKey.get(turnKey);
  }

  set(turnKey: string, entry: CachedTurnEntry): void {
    this.byTurnKey.set(turnKey, entry);
  }

  getReducer(turnKey: string): TurnReducerState | undefined {
    return this.reducers.get(turnKey);
  }

  setReducer(turnKey: string, reducer: TurnReducerState): void {
    this.reducers.set(turnKey, reducer);
  }

  prune(validKeys: ReadonlySet<string>): void {
    for (const key of this.byTurnKey.keys()) {
      if (!validKeys.has(key)) {
        this.byTurnKey.delete(key);
      }
    }
    for (const key of this.reducers.keys()) {
      if (!validKeys.has(key)) {
        this.reducers.delete(key);
      }
    }
  }

  clear(): void {
    this.byTurnKey.clear();
    this.reducers.clear();
    this.partition = null;
  }
}

function summarizeDecision(
  decision?: ApprovalDecision,
  byProvider?: boolean,
): {
  outcome: "allowed" | "denied";
  label: string;
} {
  if (byProvider) {
    return { outcome: "allowed", label: "Resolved by provider" };
  }
  if (!decision) {
    return { outcome: "allowed", label: "Resolved" };
  }
  switch (decision.decision) {
    case "allow_once":
      return { outcome: "allowed", label: "Allowed once" };
    case "allow_session":
      return { outcome: "allowed", label: "Allowed for session" };
    case "select_option":
      return {
        outcome:
          decision.option_id.toLowerCase().includes("deny") ||
          decision.option_id.toLowerCase().includes("decline")
            ? "denied"
            : "allowed",
        label: `Selected "${decision.option_id}"`,
      };
    case "deny":
      return {
        outcome: "denied",
        label: decision.reason ? `Denied (${decision.reason})` : "Denied",
      };
  }
}

function summarizeApprovalAction(action: ApprovalAction): string {
  switch (action.kind) {
    case "command_execution": {
      const s = summarizeToolStep({
        toolKind: "command_execution",
        title: action.command,
        command: action.command,
      });
      return s.target ? `${s.action} ${s.target}` : s.action;
    }
    case "file_change":
      return action.changes.map((c) => c.path).join(", ") || "file change";
    case "permissions":
      return action.reason ?? "permission elevation";
    case "tool_call":
      return action.title;
  }
}

function isStrictlyOrdered(events: readonly ThreadEvent[]): boolean {
  for (let i = 1; i < events.length; i += 1) {
    if (events[i]!.seq < events[i - 1]!.seq) {
      return false;
    }
  }
  return true;
}

function mergeUsageReport(
  prev: UsageReport | null,
  next: UsageReport,
): UsageReport {
  if (!prev) return next;
  return {
    ...next,
    context_used_tokens: next.context_used_tokens ?? prev.context_used_tokens ?? null,
    context_window_tokens: next.context_window_tokens ?? prev.context_window_tokens ?? null,
  };
}

function summarizeToolSubject(step: Extract<WorkRailStep, { kind: "tool" }>): string {
  const summary = summarizeToolStep({
    toolKind: step.toolKind,
    title: step.title,
    command: step.command,
    description: step.description,
    actions: step.actions,
    fileChanges: step.fileChanges,
  });
  const combined = summary.target ? `${summary.action} ${summary.target}` : summary.action;
  return truncateCodePoints(combined, 48);
}

function formatToolStepTitle(
  kind: ToolCallKind,
  fields: { command?: string; changes?: FileChangeEntry[]; title?: string },
): string {
  if (kind === "command_execution") return `$ ${fields.command ?? "command"}`;
  if (kind === "file_change") {
    return `Edited ${fields.changes?.map((c) => c.path).join(", ") || "files"}`;
  }
  if (fields.title !== undefined) return fields.title;
  return kind === "image_generation" ? "" : "Tool call";
}

function isActiveCompactionStep(step: WorkRailStep): boolean {
  return (
    step.kind === "activity" &&
    step.activity.kind === "context_compaction" &&
    step.activity.phase === "active"
  );
}

function cloneAndCloseLingeringStreamingState(
  items: readonly TimelineItem[],
  danglingToolStatus: Exclude<ToolStepStatus, "running" | "completed">,
): TimelineItem[] {
  let changed = false;
  const out = items.map((item) => {
    if (item.kind === "assistant") {
      if (!item.streaming) return item;
      changed = true;
      return { ...item, streaming: false };
    }
    if (item.kind === "work_rail") {
      const hasOpenStep = item.steps.some(
        (step) =>
          (step.kind === "reasoning" && step.streaming) ||
          (step.kind === "tool" && step.status === "running") ||
          isActiveCompactionStep(step),
      );
      if (item.isCompleted && !hasOpenStep) return item;
      changed = true;
      return {
        ...item,
        isCompleted: true,
        steps: hasOpenStep
          ? item.steps.map((step) => {
              if (step.kind === "reasoning" && step.streaming) {
                return { ...step, streaming: false };
              }
              if (step.kind === "tool" && step.status === "running") {
                return { ...step, status: danglingToolStatus };
              }
              if (isActiveCompactionStep(step)) {
                return {
                  ...step,
                  activity: { kind: "context_compaction", phase: "interrupted" },
                } as Extract<WorkRailStep, { kind: "activity" }>;
              }
              return step;
            })
          : item.steps,
      };
    }
    return item;
  });
  return changed ? out : (items as TimelineItem[]);
}

function pruneEmptyWorkRails(items: readonly TimelineItem[]): TimelineItem[] {
  let needsPrune = false;
  for (const item of items) {
    if (
      item.kind === "work_rail" &&
      (item.steps.length === 0 ||
        item.steps.some(
          (step) => step.kind === "reasoning" && step.text.trim().length === 0,
        ))
    ) {
      needsPrune = true;
      break;
    }
  }
  if (!needsPrune) return items as TimelineItem[];

  const out: TimelineItem[] = [];
  for (const item of items) {
    if (item.kind !== "work_rail") {
      out.push(item);
      continue;
    }
    const filteredSteps = item.steps.filter((step) => {
      if (step.kind === "reasoning" && step.text.trim().length === 0) {
        return false;
      }
      return true;
    });
    if (filteredSteps.length > 0) {
      out.push(filteredSteps.length === item.steps.length ? item : { ...item, steps: filteredSteps });
    }
  }
  return out;
}

interface TurnBucket {
  turnKey: string;
  turnId: string | null;
  events: ThreadEvent[];
}

function appendEventToPartition(
  ev: ThreadEvent,
  preambleEvents: ThreadEvent[],
  buckets: TurnBucket[],
  bucketByKey: Map<string, TurnBucket>,
): void {
  if (ev.turn_id) {
    const key = `turn:${ev.turn_id}`;
    let bucket = bucketByKey.get(key);
    if (!bucket) {
      bucket = { turnKey: key, turnId: ev.turn_id, events: [] };
      bucketByKey.set(key, bucket);
      buckets.push(bucket);
    }
    bucket.events.push(ev);
    return;
  }

  if (ev.kind === "handoff_in" && buckets.length === 0) {
    preambleEvents.push(ev);
    return;
  }

  if (ev.kind === "user_message" || buckets.length === 0) {
    const key = `seq:${ev.seq}`;
    const bucket: TurnBucket = { turnKey: key, turnId: null, events: [ev] };
    bucketByKey.set(key, bucket);
    buckets.push(bucket);
    return;
  }

  buckets[buckets.length - 1]!.events.push(ev);
}

function partitionEvents(sorted: readonly ThreadEvent[]): {
  preambleEvents: ThreadEvent[];
  buckets: TurnBucket[];
} {
  const preambleEvents: ThreadEvent[] = [];
  const buckets: TurnBucket[] = [];
  const bucketByKey = new Map<string, TurnBucket>();

  for (const ev of sorted) {
    appendEventToPartition(ev, preambleEvents, buckets, bucketByKey);
  }

  return { preambleEvents, buckets };
}

function createTurnReducerState(bucket: TurnBucket): TurnReducerState {
  const firstEv = bucket.events[0];
  return {
    turnKey: bucket.turnKey,
    turnId: bucket.turnId,
    firstSeq: firstEv?.seq ?? 0,
    lastSeq: 0,
    processedCount: 0,
    userItem: null,
    plan: null,
    bodyItems: [],
    hasTurnStarted: false,
    startedAtMs: firstEv?.created_at_ms ?? 0,
    completedAtMs: null,
    explicitDurationMs: null,
    terminalOutcome: null,
    confirmedChanges: [],
    usageDeltaInput: 0,
    usageDeltaOutput: 0,
    latestUsageInTurn: null,
    lastActivityAtMs: firstEv?.created_at_ms ?? 0,
    assistantIndexByItemId: new Map(),
    streamingReasoningIds: new Set(),
    reasoningLocByItemId: new Map(),
    toolLocByCallId: new Map(),
    activityLocById: new Map(),
    requestedApprovals: new Map(),
    requestedQuestions: new Map(),
  };
}

/**
 * Incrementally folds `events[startIndex..]` into `state` using copy-on-write per touched item,
 * so untouched `WorkRail`s and settled `commentary` messages keep identical object references
 * across streaming ticks (`O(k)` per delta batch instead of `O(N)`).
 */
function applyTurnEvents(
  state: TurnReducerState,
  events: readonly ThreadEvent[],
  startIndex: number,
): void {
  if (startIndex >= events.length) return;

  const clonedBodyIndices = new Set<number>();
  const clonedStepKeys = new Set<string>();

  const ensureMutableBodyItem = <T extends TimelineItem>(idx: number): T => {
    if (!clonedBodyIndices.has(idx)) {
      const orig = state.bodyItems[idx]!;
      const cloned =
        orig.kind === "work_rail"
          ? ({ ...orig, steps: orig.steps.slice() } as TimelineItem)
          : ({ ...orig } as TimelineItem);
      state.bodyItems[idx] = cloned;
      clonedBodyIndices.add(idx);
    }
    return state.bodyItems[idx]! as T;
  };

  const ensureMutableStep = <T extends WorkRailStep>(railIndex: number, stepIndex: number): T => {
    const rail = ensureMutableBodyItem<Extract<TimelineItem, { kind: "work_rail" }>>(railIndex);
    const key = `${railIndex}:${stepIndex}`;
    if (!clonedStepKeys.has(key)) {
      rail.steps[stepIndex] = { ...rail.steps[stepIndex]! };
      clonedStepKeys.add(key);
    }
    return rail.steps[stepIndex]! as T;
  };

  const ensureWorkRailIndex = (seq: EventSeq): number => {
    const lastIdx = state.bodyItems.length - 1;
    if (lastIdx >= 0 && state.bodyItems[lastIdx]!.kind === "work_rail") {
      ensureMutableBodyItem<Extract<TimelineItem, { kind: "work_rail" }>>(lastIdx);
      return lastIdx;
    }
    const rail: Extract<TimelineItem, { kind: "work_rail" }> = {
      kind: "work_rail",
      seq,
      steps: [],
      isCompleted: false,
    };
    const nextIdx = state.bodyItems.length;
    state.bodyItems.push(rail);
    clonedBodyIndices.add(nextIdx);
    return nextIdx;
  };

  const closeLingeringInState = (
    danglingToolStatus: Exclude<ToolStepStatus, "running" | "completed">,
  ) => {
    for (let idx = 0; idx < state.bodyItems.length; idx += 1) {
      const item = state.bodyItems[idx]!;
      if (item.kind === "assistant" && item.streaming) {
        ensureMutableBodyItem<Extract<TimelineItem, { kind: "assistant" }>>(idx).streaming = false;
      } else if (item.kind === "work_rail") {
        const hasOpen = item.steps.some(
          (step) =>
            (step.kind === "reasoning" && step.streaming) ||
            (step.kind === "tool" && step.status === "running") ||
            isActiveCompactionStep(step),
        );
        if (!item.isCompleted || hasOpen) {
          const rail = ensureMutableBodyItem<Extract<TimelineItem, { kind: "work_rail" }>>(idx);
          rail.isCompleted = true;
          for (let sIdx = 0; sIdx < rail.steps.length; sIdx += 1) {
            const step = rail.steps[sIdx]!;
            if (step.kind === "reasoning" && step.streaming) {
              ensureMutableStep<Extract<WorkRailStep, { kind: "reasoning" }>>(
                idx,
                sIdx,
              ).streaming = false;
            } else if (step.kind === "tool" && step.status === "running") {
              ensureMutableStep<Extract<WorkRailStep, { kind: "tool" }>>(idx, sIdx).status =
                danglingToolStatus;
            } else if (isActiveCompactionStep(step)) {
              ensureMutableStep<Extract<WorkRailStep, { kind: "activity" }>>(idx, sIdx).activity = {
                kind: "context_compaction",
                phase: "interrupted",
              };
            }
          }
        }
      }
    }
  };

  for (let i = startIndex; i < events.length; i += 1) {
    const ev = events[i]!;
    if (state.processedCount === 0) {
      state.firstSeq = ev.seq;
      state.startedAtMs = ev.created_at_ms;
    }
    state.lastSeq = ev.seq;
    state.processedCount = i + 1;
    state.lastActivityAtMs = Math.max(state.lastActivityAtMs, ev.created_at_ms);

    // Some drivers switch directly from a summary delta to the next action.
    if (state.streamingReasoningIds.size && (
      ev.kind === "tool_call" || ev.kind === "assistant_message" || ev.kind === "approval_requested" ||
      ev.kind === "turn_completed" || ev.kind === "turn_cancelled" || ev.kind === "question_asked"
    )) {
      for (const id of state.streamingReasoningIds) {
        const loc = state.reasoningLocByItemId.get(id)!;
        const step = ensureMutableStep<Extract<WorkRailStep, { kind: "reasoning" }>>(
          loc.railIndex, loc.stepIndex,
        );
        step.streaming = false;
        step.completedAtMs = ev.created_at_ms;
      }
      state.streamingReasoningIds.clear();
    }

    switch (ev.kind) {
      case "user_message": {
        const parsed = parseUserMessage(ev.payload);
        const item: Extract<TimelineItem, { kind: "user" }> = {
          kind: "user",
          seq: ev.seq,
          turnId: ev.turn_id ?? null,
          text: parsed.text,
          context: parsed.context,
          createdAtMs: ev.created_at_ms,
        };
        if (!state.userItem) {
          state.userItem = item;
          state.startedAtMs = ev.created_at_ms;
        } else {
          state.bodyItems.push(item);
        }
        break;
      }

      case "plan_updated": {
        state.plan = parsePlanUpdated(ev.payload, ev.seq);
        break;
      }

      case "agent_activity": {
        const parsed = parseAgentActivity(ev.payload);
        if (!parsed) break;
        const existingLoc = state.activityLocById.get(parsed.activityId);
        if (!existingLoc) {
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          const step: Extract<WorkRailStep, { kind: "activity" }> = {
            kind: "activity",
            id: parsed.activityId,
            seq: ev.seq,
            activity: parsed.activity,
          };
          const stepIndex = rail.steps.length;
          rail.steps.push(step);
          clonedStepKeys.add(`${railIndex}:${stepIndex}`);
          state.activityLocById.set(parsed.activityId, { railIndex, stepIndex });
        } else {
          const step = ensureMutableStep<Extract<WorkRailStep, { kind: "activity" }>>(
            existingLoc.railIndex,
            existingLoc.stepIndex,
          );
          step.activity = parsed.activity;
        }
        break;
      }

      case "turn_started": {
        state.hasTurnStarted = true;
        if (!state.userItem) {
          state.startedAtMs = ev.created_at_ms;
        }
        break;
      }

      case "handoff_in": {
        const parsed = parseHandoffIn(ev.payload);
        state.bodyItems.push({
          kind: "handoff_in",
          seq: ev.seq,
          sourceThreadTitle: parsed.sourceThreadTitle,
          snapshotPath: parsed.snapshotPath,
          downgradedPermissionMode: parsed.downgradedPermissionMode,
          summary: parsed.summary ?? "Continued from previous thread hand off.",
          createdAtMs: ev.created_at_ms,
        });
        break;
      }

      case "reasoning": {
        const parsed = parseReasoning(ev.payload);
        let loc = state.reasoningLocByItemId.get(parsed.itemId);
        // Skip empty non-delta ReasoningCompleted markers (e.g. Codex `summary_parts: []`)
        // without creating an empty rail entry that would churn downstream items.
        if (!loc && !parsed.isDelta) {
          const nonEmpty = (parsed.summaryParts ?? [])
            .map((part) => part.trim())
            .filter((part) => part.length > 0);
          if (nonEmpty.length === 0) {
            break;
          }
        }
        if (!loc) {
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          const step: Extract<WorkRailStep, { kind: "reasoning" }> = {
            kind: "reasoning",
            id: parsed.itemId,
            seq: ev.seq,
            text: "",
            summaryParts: [],
            streaming: parsed.isDelta,
            startedAtMs: ev.created_at_ms,
          };
          const stepIndex = rail.steps.length;
          rail.steps.push(step);
          clonedStepKeys.add(`${railIndex}:${stepIndex}`);
          loc = { railIndex, stepIndex, partsByIndex: new Map<number, string>() };
          state.reasoningLocByItemId.set(parsed.itemId, loc);
        }

        const step = ensureMutableStep<Extract<WorkRailStep, { kind: "reasoning" }>>(
          loc.railIndex,
          loc.stepIndex,
        );
        if (parsed.isDelta) {
          const partIdx = parsed.summaryIndex ?? 0;
          const prevPart = loc.partsByIndex.get(partIdx) ?? "";
          loc.partsByIndex.set(partIdx, prevPart + (parsed.delta ?? ""));
          const orderedParts = [...loc.partsByIndex.entries()]
            .sort((a, b) => a[0] - b[0])
            .map(([, val]) => val)
            .filter((val) => val.length > 0);
          step.summaryParts = orderedParts;
          step.text = orderedParts.join("\n\n");
          step.streaming = true;
          state.streamingReasoningIds.add(parsed.itemId);
        } else {
          if (parsed.summaryParts !== undefined) {
            const nonEmpty = parsed.summaryParts
              .map((part) => part.trim())
              .filter((part) => part.length > 0);
            if (nonEmpty.length > 0) {
              step.summaryParts = nonEmpty;
              step.text = nonEmpty.join("\n\n");
            }
          }
          step.streaming = false;
          step.completedAtMs ??= ev.created_at_ms;
          state.streamingReasoningIds.delete(parsed.itemId);
        }
        break;
      }

      case "tool_call": {
        const parsed = parseToolCall(ev.payload);
        const existingLoc = state.toolLocByCallId.get(parsed.toolCallId);
        const title = formatToolStepTitle(parsed.kind, parsed);

        if (!existingLoc) {
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          const step: Extract<WorkRailStep, { kind: "tool" }> = {
            kind: "tool",
            id: parsed.toolCallId,
            seq: ev.seq,
            toolKind: parsed.kind,
            title,
            command: parsed.command,
            cwd: parsed.cwd,
            description: parsed.description,
            actions: parsed.actions,
            arguments: parsed.arguments,
            output: "",
            status: "running",
            fileChanges: parsed.changes,
            startedAtMs: ev.created_at_ms,
            lastOutputAtMs: ev.created_at_ms,
          };
          const stepIndex = rail.steps.length;
          rail.steps.push(step);
          clonedStepKeys.add(`${railIndex}:${stepIndex}`);
          state.toolLocByCallId.set(parsed.toolCallId, { railIndex, stepIndex });
        } else {
          const step = ensureMutableStep<Extract<WorkRailStep, { kind: "tool" }>>(
            existingLoc.railIndex,
            existingLoc.stepIndex,
          );
          step.toolKind = parsed.kind;
          step.title = title;
          if (parsed.command) step.command = parsed.command;
          if (parsed.description) step.description = parsed.description;
          if (parsed.actions) step.actions = parsed.actions;
          if (parsed.arguments !== undefined) step.arguments = parsed.arguments;
          if (parsed.changes) step.fileChanges = parsed.changes;
        }
        break;
      }

      case "tool_result": {
        const parsed = parseToolResult(ev.payload);
        let loc = state.toolLocByCallId.get(parsed.toolCallId);
        if (!loc) {
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          const toolKind = parsed.kind ?? "generic";
          const step: Extract<WorkRailStep, { kind: "tool" }> = {
            kind: "tool",
            id: parsed.toolCallId,
            seq: ev.seq,
            toolKind,
            title: parsed.hasInput ? formatToolStepTitle(toolKind, parsed) : "Tool output",
            command: parsed.command,
            cwd: parsed.cwd,
            description: parsed.description,
            actions: parsed.actions,
            arguments: parsed.arguments,
            output: "",
            status: "running",
            startedAtMs: ev.created_at_ms,
            lastOutputAtMs: ev.created_at_ms,
          };
          const stepIndex = rail.steps.length;
          rail.steps.push(step);
          clonedStepKeys.add(`${railIndex}:${stepIndex}`);
          loc = { railIndex, stepIndex };
          state.toolLocByCallId.set(parsed.toolCallId, loc);
        }
        const step = ensureMutableStep<Extract<WorkRailStep, { kind: "tool" }>>(
          loc.railIndex,
          loc.stepIndex,
        );
        if (parsed.kind) step.toolKind = parsed.kind;
        if (parsed.hasInput) {
          step.title = formatToolStepTitle(step.toolKind, parsed);
          if (parsed.command) step.command = parsed.command;
          if (parsed.cwd !== undefined) step.cwd = parsed.cwd;
          if (parsed.description) step.description = parsed.description;
          if (parsed.actions) step.actions = parsed.actions;
          if (parsed.arguments !== undefined) step.arguments = parsed.arguments;
        }
        if (parsed.autoReview) step.autoReview = parsed.autoReview;
        step.lastOutputAtMs = ev.created_at_ms;
        if (parsed.isDelta) {
          step.output += parsed.delta ?? "";
        } else {
          if (parsed.output !== undefined && parsed.output !== null) {
            step.output = parsed.output;
          }
          step.status = parsed.status ?? "completed";
          step.exitCode = parsed.exitCode;
          step.durationMs = parsed.durationMs;
          if (parsed.fileChanges && parsed.fileChanges.length > 0) {
            step.fileChanges = parsed.fileChanges;
            // A proposal alone never contributes to the turn's captured patch.
            if (parsed.status === "completed") {
              state.confirmedChanges = state.confirmedChanges.concat(parsed.fileChanges);
            }
            const diffs = parsed.fileChanges
              .map((fc) => fc.diff)
              .filter((d): d is string => Boolean(d));
            if (diffs.length > 0) {
              step.output = diffs.join("\n\n");
            }
          }
        }
        break;
      }

      case "assistant_message": {
        const parsed = parseAssistantMessage(ev.payload);
        let idx = state.assistantIndexByItemId.get(parsed.itemId);
        if (idx === undefined) {
          const msg: Extract<TimelineItem, { kind: "assistant" }> = {
            kind: "assistant",
            seq: ev.seq,
            itemId: parsed.itemId,
            text: "",
            phase: parsed.phase ?? "final_answer",
            streaming: parsed.isDelta,
            createdAtMs: ev.created_at_ms,
          };
          idx = state.bodyItems.length;
          state.bodyItems.push(msg);
          clonedBodyIndices.add(idx);
          state.assistantIndexByItemId.set(parsed.itemId, idx);
        }
        const msg = ensureMutableBodyItem<Extract<TimelineItem, { kind: "assistant" }>>(idx);
        if (parsed.phase) {
          msg.phase = parsed.phase;
        }
        if (parsed.isDelta) {
          msg.text += parsed.delta ?? "";
          msg.streaming = true;
        } else {
          if (parsed.text !== undefined) {
            msg.text = parsed.text;
          }
          msg.streaming = false;
        }
        break;
      }

      case "approval_requested": {
        const parsed = parseApprovalRequested(ev.payload);
        if (parsed) {
          const { approvalId, ...request } = parsed;
          state.requestedApprovals.set(approvalId, { ...request, seq: ev.seq });
          const loc = parsed.toolCallId && state.toolLocByCallId.get(parsed.toolCallId);
          if (loc && parsed.autoReview) {
            const step = ensureMutableStep<Extract<WorkRailStep, { kind: "tool" }>>(
              loc.railIndex, loc.stepIndex,
            );
            step.autoReview = parsed.autoReview;
          }
        }
        break;
      }

      case "approval_resolved": {
        const parsed = parseApprovalResolved(ev.payload);
        if (parsed) {
          const req = state.requestedApprovals.get(parsed.approvalId);
          const summary = summarizeDecision(parsed.decision, parsed.resolvedByProvider);
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          rail.steps.push({
            kind: "decision_audit",
            id: `audit_${parsed.approvalId}`,
            seq: ev.seq,
            outcome: summary.outcome,
            label: summary.label,
            detail: req ? summarizeApprovalAction(req.action) : undefined,
          });
        }
        break;
      }

      case "question_asked": {
        const parsed = parseQuestionAsked(ev.payload);
        if (parsed) {
          state.requestedQuestions.set(parsed.approvalId, {
            seq: ev.seq,
            toolCallId: parsed.toolCallId,
            isBlocking: parsed.isBlocking,
            questions: parsed.questions,
          });
          if (!parsed.isBlocking) {
            state.bodyItems.push({
              kind: "non_blocking_question",
              seq: ev.seq,
              approvalId: parsed.approvalId,
              questions: parsed.questions,
            });
          }
        }
        break;
      }

      case "question_answered": {
        const parsed = parseQuestionAnswered(ev.payload);
        if (parsed) {
          const summary = Object.values(parsed.answers)
            .map((vals) => vals.join(", "))
            .join(" / ");
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          rail.steps.push({
            kind: "decision_audit",
            id: `qa_${parsed.approvalId}`,
            seq: ev.seq,
            outcome: "answered",
            label: "Answered",
            detail: summary || "submitted",
          });
        }
        break;
      }

      case "usage_reported": {
        const parsed = parseUsageReported(ev.payload);
        if (parsed) {
          state.latestUsageInTurn = mergeUsageReport(state.latestUsageInTurn, parsed.usage);
          state.usageDeltaInput += Math.max(0, parsed.deltaInputTokens);
          state.usageDeltaOutput += Math.max(0, parsed.deltaOutputTokens);
        }
        break;
      }

      case "error": {
        const parsed = parseErrorEvent(ev.payload);
        state.bodyItems.push({
          kind: "error",
          seq: ev.seq,
          code: parsed.code,
          message: parsed.message,
          additionalDetails: parsed.additionalDetails,
          resetAtMs: parsed.resetAtMs,
          limitMb: parsed.limitMb,
          installHint: parsed.installHint,
          transient: parsed.transient,
        });
        if (!parsed.transient) {
          state.terminalOutcome = "error";
          state.completedAtMs = ev.created_at_ms;
          closeLingeringInState("failed");
        }
        break;
      }

      case "turn_completed": {
        const parsed = parseTurnCompleted(ev.payload);
        state.terminalOutcome = "completed";
        state.completedAtMs = ev.created_at_ms;
        if (parsed.durationMs !== undefined && parsed.durationMs !== null) {
          state.explicitDurationMs = parsed.durationMs;
        }
        closeLingeringInState("incomplete");
        break;
      }

      case "turn_cancelled": {
        state.terminalOutcome = "cancelled";
        state.completedAtMs = ev.created_at_ms;
        state.bodyItems.push({
          kind: "turn_cancelled",
          seq: ev.seq,
          createdAtMs: ev.created_at_ms,
        });
        closeLingeringInState("cancelled");
        break;
      }
    }
  }
}

function snapshotTurnFromState(
  state: TurnReducerState,
  index: number,
  status: ThreadStatus,
  isActiveTurnBucket: boolean,
): {
  turn: ProjectedTurn;
  latestUsageInTurn: UsageReport | null;
} {
  let activeDecision: ActiveDecision | null = null;
  if (isActiveTurnBucket && status.state === "needs_decision") {
    const reqApproval = state.requestedApprovals.get(status.approval_id);
    if (reqApproval) {
      activeDecision = {
        kind: "approval",
        approvalId: status.approval_id,
        ...reqApproval,
      };
    } else {
      const reqQuestion = state.requestedQuestions.get(status.approval_id);
      if (reqQuestion) {
        activeDecision = {
          kind: "question",
          approvalId: status.approval_id,
          toolCallId: reqQuestion.toolCallId,
          questions: reqQuestion.questions,
          seq: reqQuestion.seq,
        };
      }
    }
  }

  // If this turn is NOT active (either earlier turn or thread is no longer running/blocked),
  // clear any dangling streaming/running flags without ever fabricating tool success.
  const finalizedItems =
    !isActiveTurnBucket && state.terminalOutcome === null
      ? cloneAndCloseLingeringStreamingState(
          state.bodyItems,
          status.state === "error" ? "failed" : "incomplete",
        )
      : state.bodyItems.slice();

  const cleanedBodyItems = pruneEmptyWorkRails(finalizedItems);

  let outcome: TurnOutcome;
  if (isActiveTurnBucket && status.state === "needs_decision") {
    outcome = "needs_decision";
  } else if (isActiveTurnBucket && status.state === "running") {
    outcome = "running";
  } else if (state.terminalOutcome !== null) {
    outcome = state.terminalOutcome;
  } else if (status.state === "error" && isActiveTurnBucket) {
    outcome = "error";
  } else {
    outcome = "completed";
  }

  const settled = outcome !== "running" && outcome !== "needs_decision";
  const computedDurationMs =
    state.explicitDurationMs ??
    (state.completedAtMs !== null && state.completedAtMs >= state.startedAtMs
      ? state.completedAtMs - state.startedAtMs
      : null);

  const turn: ProjectedTurn = {
    turnKey: state.turnKey,
    turnId: state.turnId,
    index,
    userItem: state.userItem,
    plan: state.plan,
    items: cleanedBodyItems,
    startedAtMs: state.startedAtMs,
    completedAtMs: state.completedAtMs,
    durationMs: computedDurationMs,
    hasTurnStarted: state.hasTurnStarted,
    outcome,
    settled,
    activeDecision,
    confirmedChanges: state.confirmedChanges,
    usageDeltaInput: state.usageDeltaInput,
    usageDeltaOutput: state.usageDeltaOutput,
    firstSeq: state.firstSeq,
    lastSeq: state.lastSeq,
    lastActivityAtMs: state.lastActivityAtMs,
  };

  return { turn, latestUsageInTurn: state.latestUsageInTurn };
}

function deriveActiveTurnLive(
  status: ThreadStatus,
  activeTurn: ProjectedTurn | null,
  activeDecision: ActiveDecision | null,
  opts?: ProjectTimelineOptions,
): ActiveTurnLiveState | null {
  const driverLabel = opts?.driverLabel || "agent";
  const fallbackStart = opts?.statusUpdatedAtMs ?? Date.now();

  if (status.state === "needs_decision") {
    const isQuestion = activeDecision?.kind === "question";
    return {
      kind: "needs_decision",
      label: isQuestion ? "Clarification needed" : "Approval needed",
      detail: "Review",
      startedAtMs: activeTurn?.startedAtMs ?? fallbackStart,
      lastActivityAtMs: activeTurn?.lastActivityAtMs ?? fallbackStart,
      isToolOutputQuietCandidate: false,
      turnId: status.turn_id,
    };
  }

  if (status.state !== "running") {
    return null;
  }

  if (!activeTurn || (activeTurn.turnId && activeTurn.turnId !== status.turn_id)) {
    return {
      kind: "starting_driver",
      label: `Starting ${driverLabel}…`,
      startedAtMs: fallbackStart,
      lastActivityAtMs: fallbackStart,
      isToolOutputQuietCandidate: false,
      turnId: status.turn_id,
    };
  }

  // Inspect active turn's live items for truthful activity state.
  const runningTools: Extract<WorkRailStep, { kind: "tool" }>[] = [];
  let activeCompaction: Extract<WorkRailStep, { kind: "activity" }> | null = null;
  let streamingReasoning: Extract<WorkRailStep, { kind: "reasoning" }> | null = null;
  let streamingAssistant: Extract<TimelineItem, { kind: "assistant" }> | null = null;

  for (const item of activeTurn.items) {
    if (item.kind === "work_rail") {
      for (const step of item.steps) {
        if (step.kind === "tool" && step.status === "running") {
          runningTools.push(step);
        } else if (isActiveCompactionStep(step)) {
          activeCompaction = step as Extract<WorkRailStep, { kind: "activity" }>;
        } else if (step.kind === "reasoning" && step.streaming) {
          streamingReasoning = step;
        }
      }
    } else if (item.kind === "assistant" && item.streaming) {
      streamingAssistant = item;
    }
  }

  if (runningTools.length > 1) {
    const latestTool = runningTools[runningTools.length - 1]!;
    return {
      kind: "running_tool",
      label: `${runningTools.length} calls open`,
      detail: summarizeToolSubject(latestTool),
      startedAtMs: activeTurn.startedAtMs,
      lastActivityAtMs: Math.max(...runningTools.map((t) => t.lastOutputAtMs)),
      isToolOutputQuietCandidate: true,
      turnId: status.turn_id,
    };
  }

  if (runningTools.length === 1) {
    const tool = runningTools[0]!;
    return {
      kind: "running_tool",
      label: summarizeToolSubject(tool),
      startedAtMs: activeTurn.startedAtMs,
      lastActivityAtMs: tool.lastOutputAtMs,
      isToolOutputQuietCandidate: tool.toolKind === "command_execution",
      turnId: status.turn_id,
    };
  }

  if (activeCompaction) {
    return {
      kind: "compacting",
      label: "Compacting context",
      startedAtMs: activeTurn.startedAtMs,
      lastActivityAtMs: activeTurn.lastActivityAtMs,
      isToolOutputQuietCandidate: false,
      turnId: status.turn_id,
    };
  }

  if (streamingAssistant) {
    if (streamingAssistant.phase === "commentary") {
      return {
        kind: "updating",
        label: "Updating you",
        startedAtMs: activeTurn.startedAtMs,
        lastActivityAtMs: activeTurn.lastActivityAtMs,
        isToolOutputQuietCandidate: false,
        turnId: status.turn_id,
      };
    }
    return {
      kind: "writing",
      label: "Writing response",
      startedAtMs: activeTurn.startedAtMs,
      lastActivityAtMs: activeTurn.lastActivityAtMs,
      isToolOutputQuietCandidate: false,
      turnId: status.turn_id,
    };
  }

  if (streamingReasoning) {
    return {
      kind: "thinking",
      label: "Thinking",
      startedAtMs: activeTurn.startedAtMs,
      lastActivityAtMs: activeTurn.lastActivityAtMs,
      isToolOutputQuietCandidate: false,
      turnId: status.turn_id,
    };
  }

  if (activeTurn.hasTurnStarted || activeTurn.items.length > 0) {
    return {
      kind: "waiting",
      label: "Waiting for agent",
      startedAtMs: activeTurn.startedAtMs,
      lastActivityAtMs: activeTurn.lastActivityAtMs,
      isToolOutputQuietCandidate: false,
      turnId: status.turn_id,
    };
  }

  return {
    kind: "starting_driver",
    label: `Starting ${driverLabel}…`,
    startedAtMs: activeTurn.startedAtMs,
    lastActivityAtMs: activeTurn.lastActivityAtMs,
    isToolOutputQuietCandidate: false,
    turnId: status.turn_id,
  };
}

/**
 * Incremental Turn-scoped projection that reuses cached `ProjectedTurn` object identities
 * for settled historical turns so `React.memo` blocks avoid re-parsing Markdown on stream ticks.
 */
export function projectThreadTimelineIncremental(
  cache: TimelineProjectionCache | null,
  rawEvents: readonly ThreadEvent[],
  status: ThreadStatus,
  opts?: ProjectTimelineOptions,
): ProjectedTimeline {
  let preambleEvents: ThreadEvent[];
  let buckets: TurnBucket[];

  const prevPart = cache?.partition ?? null;
  let canExtendPartition = false;
  if (cache && prevPart && rawEvents.length >= prevPart.rawCount) {
    const prefixMatches =
      prevPart.rawCount === 0 ||
      (rawEvents[0]!.seq === prevPart.firstSeq &&
        rawEvents[prevPart.rawCount - 1]!.seq === prevPart.lastSeq);
    if (prefixMatches) {
      let prevSeq = prevPart.rawCount > 0 ? prevPart.lastSeq : -1;
      let tailStrictlyIncreasing = true;
      for (let i = prevPart.rawCount; i < rawEvents.length; i += 1) {
        const seq = rawEvents[i]!.seq;
        if (seq <= prevSeq) {
          tailStrictlyIncreasing = false;
          break;
        }
        prevSeq = seq;
      }
      canExtendPartition = tailStrictlyIncreasing;
    }
  }

  if (cache && prevPart && canExtendPartition) {
    for (let i = prevPart.rawCount; i < rawEvents.length; i += 1) {
      appendEventToPartition(
        rawEvents[i]!,
        prevPart.preambleEvents,
        prevPart.buckets,
        prevPart.bucketByKey,
      );
    }
    prevPart.rawCount = rawEvents.length;
    if (rawEvents.length > 0) {
      prevPart.firstSeq = rawEvents[0]!.seq;
      prevPart.lastSeq = rawEvents[rawEvents.length - 1]!.seq;
    }
    preambleEvents = prevPart.preambleEvents;
    buckets = prevPart.buckets;
  } else {
    const sorted = isStrictlyOrdered(rawEvents)
      ? rawEvents
      : [...rawEvents].sort((a, b) => a.seq - b.seq);
    const fresh = partitionEvents(sorted);
    preambleEvents = fresh.preambleEvents;
    buckets = fresh.buckets;
    if (cache) {
      cache.clear();
      const bucketByKey = new Map<string, TurnBucket>();
      for (const b of buckets) {
        bucketByKey.set(b.turnKey, b);
      }
      cache.partition = {
        rawCount: sorted.length,
        firstSeq: sorted[0]?.seq ?? 0,
        lastSeq: sorted[sorted.length - 1]?.seq ?? 0,
        preambleEvents,
        buckets,
        bucketByKey,
      };
    }
  }

  const preambleItems: TimelineItem[] = preambleEvents.map((ev) => {
    const parsed = parseHandoffIn(ev.payload);
    return {
      kind: "handoff_in",
      seq: ev.seq,
      sourceThreadTitle: parsed.sourceThreadTitle,
      snapshotPath: parsed.snapshotPath,
      downgradedPermissionMode: parsed.downgradedPermissionMode,
      summary: parsed.summary ?? "Continued from previous thread hand off.",
      createdAtMs: ev.created_at_ms,
    };
  });

  const activeTurnId =
    status.state === "running" || status.state === "needs_decision" ? status.turn_id : null;

  const validKeys = new Set<string>();
  const turns: ProjectedTurn[] = [];
  let latestUsage: UsageReport | null = null;
  let activeDecision: ActiveDecision | null = null;
  let activeTurn: ProjectedTurn | null = null;

  for (let i = 0; i < buckets.length; i += 1) {
    const bucket = buckets[i]!;
    const turnIndex = i + 1;
    validKeys.add(bucket.turnKey);

    const isLastBucket = i === buckets.length - 1;
    const isActiveTurnBucket =
      activeTurnId !== null &&
      (bucket.turnId === activeTurnId || (isLastBucket && bucket.turnId === null));

    const statusKey = isActiveTurnBucket
      ? status.state === "needs_decision"
        ? `decision:${status.turn_id}:${status.approval_id}`
        : `running:${activeTurnId}`
      : isLastBucket && status.state === "error"
        ? `error:${status.code}`
        : "settled";

    const firstSeq = bucket.events[0]?.seq ?? 0;
    const lastSeq = bucket.events[bucket.events.length - 1]?.seq ?? 0;
    const count = bucket.events.length;

    const cached = cache?.get(bucket.turnKey);
    if (
      cached &&
      cached.firstSeq === firstSeq &&
      cached.lastSeq === lastSeq &&
      cached.count === count &&
      cached.statusKey === statusKey &&
      cached.index === turnIndex
    ) {
      turns.push(cached.turn);
      if (cached.latestUsageInTurn) {
        latestUsage = mergeUsageReport(latestUsage, cached.latestUsageInTurn);
      }
      if (cached.turn.activeDecision) activeDecision = cached.turn.activeDecision;
      if (isActiveTurnBucket) activeTurn = cached.turn;
      continue;
    }

    let reducer = cache?.getReducer(bucket.turnKey);
    const canResumeReducer =
      reducer !== undefined &&
      reducer.processedCount <= bucket.events.length &&
      (reducer.processedCount === 0 ||
        (bucket.events[0]?.seq === reducer.firstSeq &&
          bucket.events[reducer.processedCount - 1]?.seq === reducer.lastSeq));

    if (!canResumeReducer || !reducer) {
      reducer = createTurnReducerState(bucket);
      applyTurnEvents(reducer, bucket.events, 0);
      cache?.setReducer(bucket.turnKey, reducer);
    } else if (reducer.processedCount < bucket.events.length) {
      applyTurnEvents(reducer, bucket.events, reducer.processedCount);
    }

    const projected = snapshotTurnFromState(reducer, turnIndex, status, isActiveTurnBucket);
    cache?.set(bucket.turnKey, {
      firstSeq,
      lastSeq,
      count,
      statusKey,
      index: turnIndex,
      turn: projected.turn,
      latestUsageInTurn: projected.latestUsageInTurn,
    });

    turns.push(projected.turn);
    if (projected.latestUsageInTurn) {
      latestUsage = mergeUsageReport(latestUsage, projected.latestUsageInTurn);
    }
    if (projected.turn.activeDecision) activeDecision = projected.turn.activeDecision;
    if (isActiveTurnBucket) activeTurn = projected.turn;
  }

  cache?.prune(validKeys);

  // Fallback check if an active decision belonged to an earlier turn bucket with matching approval_id.
  if (!activeDecision && status.state === "needs_decision") {
    for (let i = buckets.length - 1; i >= 0; i -= 1) {
      const b = buckets[i]!;
      for (let j = b.events.length - 1; j >= 0; j -= 1) {
        const ev = b.events[j]!;
        if (ev.kind === "approval_requested") {
          const parsed = parseApprovalRequested(ev.payload);
          if (parsed && parsed.approvalId === status.approval_id) {
            activeDecision = {
              kind: "approval",
              ...parsed,
              seq: ev.seq,
            };
            break;
          }
        } else if (ev.kind === "question_asked") {
          const parsed = parseQuestionAsked(ev.payload);
          if (parsed && parsed.approvalId === status.approval_id) {
            activeDecision = {
              kind: "question",
              approvalId: parsed.approvalId,
              toolCallId: parsed.toolCallId,
              questions: parsed.questions,
              seq: ev.seq,
            };
            break;
          }
        }
      }
      if (activeDecision) break;
    }
  }

  const activeTurnLive = deriveActiveTurnLive(status, activeTurn, activeDecision, opts);
  if (activeTurnLive && activeTurn?.plan) activeTurnLive.plan = activeTurn.plan;

  return {
    preambleItems,
    turns,
    activeDecision,
    latestUsage,
    activeTurnLive,
  };
}

/**
 * Pure deterministic projection from canonical Gate 1 `ThreadEvent[]` + `ThreadStatus`
 * into turn-scoped timeline structures.
 */
export function projectThreadTimeline(
  rawEvents: readonly ThreadEvent[],
  status: ThreadStatus,
  opts?: ProjectTimelineOptions,
): ProjectedTimeline {
  return projectThreadTimelineIncremental(null, rawEvents, status, opts);
}
