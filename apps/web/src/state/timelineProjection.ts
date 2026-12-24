import type {
  AgentActivity,
  ApprovalAction,
  ApprovalId,
  ApprovalOption,
  ApprovalResolution,
  AssistantMessagePhase,
  CommandAction,
  EventSeq,
  FileChangeEntry,
  JsonValue,
  PlanStep,
  PlanUpdatedEvent,
  PromptContext,
  QuestionItem,
  ThreadEvent,
  ThreadStatus,
  ToolAutoReview,
  ToolCallInput,
  ToolCallKind,
  UsageReport,
  ThreadId,
  WorkerBatchId,
  WorkerDispatchedRun,
  WorkerRunId,
  WorkerRunWorkspace,
  WorkerWriteAccess,
  WorkerWakeItem,
  WorkerWakeMode,
} from "@/generated/protocol";
import { isDenial } from "@/lib/approval";
import { truncateCodePoints } from "@/lib/format";
import { summarizeToolStep } from "@/lib/toolSummary";
import { summarizeQuestionAnswers } from "@/lib/questionFormat";
import type { LiveThreadStream } from "./threadStreamStore";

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
      durationMs?: number;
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
      outcome: "allowed" | "denied" | "unknown" | "answered";
      detail?: string;
    };

export type TimelineItem =
  | {
      kind: "worker_dispatched";
      seq: EventSeq;
      batchId: WorkerBatchId;
      wakeMode: WorkerWakeMode;
      runs: WorkerDispatchedRun[];
      createdAtMs: number;
    }
  | {
      kind: "worker_brief";
      seq: EventSeq;
      batchId: WorkerBatchId;
      runId: WorkerRunId;
      parentThreadId: ThreadId;
      brief: string;
      paths: string[];
      workspace: WorkerRunWorkspace;
      writeAccess: WorkerWriteAccess;
      createdAtMs: number;
    }
  | {
      kind: "worker_wake";
      seq: EventSeq;
      runs: WorkerWakeItem[];
      createdAtMs: number;
    }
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
      incomplete: boolean;
      streaming: boolean;
      pace: boolean;
      snapshotGen: number;
      createdAtMs: number;
    }
  | {
      kind: "non_blocking_question";
      seq: EventSeq;
      approvalId: ApprovalId;
      message?: string;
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
      authGuidance?: import("@/generated/protocol").AuthGuidance;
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
      message?: string;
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

export interface ProjectedPlan {
  seq: EventSeq;
  steps: PlanStep[];
  explanation?: string;
  completed: number;
  current?: string;
}

export interface ProjectedTurn {
  plan: ProjectedPlan | null;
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
  decisionKind?: "approval" | "question";
  /** Concise evidence-based verb + subject phrase (no fake progress). */
  label: string;
  /** Optional secondary subject (command or concurrent tool count). */
  detail?: string;
  startedAtMs: number;
  lastActivityAtMs: number;
  isToolOutputQuietCandidate: boolean;
  turnId: string | null;
}

interface ActiveTurnIndexes {
  readonly index: number;
  readonly terminal: boolean;
  readonly assistantIndexByItemId: ReadonlyMap<string, number>;
  readonly completedReasoningIds: ReadonlySet<string>;
  readonly toolLocByCallId: ReadonlyMap<string, { readonly railIndex: number; readonly stepIndex: number }>;
}

export interface ProjectedTimeline {
  activeIndexes: ActiveTurnIndexes | null;
  preambleItems: TimelineItem[];
  turns: ProjectedTurn[];
  activeDecision: ActiveDecision | null;
  latestUsage: UsageReport | null;
  activeTurnLive: ActiveTurnLiveState | null;
}

export interface ProjectTimelineOptions {
  liveStream?: LiveThreadStream | null;
  /** Live turn observed before its durable history arrives. */
  liveTurnId?: string | null;
  /** Driver display label for cold-start live status (e.g. "Codex", "Gemini CLI"). */
  driverLabel?: string;
  /** Fallback timestamp when status is `running` before any turn events arrive. */
  statusUpdatedAtMs?: number;
}

interface CachedTurnEntry {
  activeIndexes: ActiveTurnIndexes | null;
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
  preambleEvents: Extract<ThreadEvent, { kind: "handoff_in" }>[];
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
  completedReasoningIds: Set<string>;
  toolLocByCallId: Map<string, { railIndex: number; stepIndex: number }>;
  activityLocById: Map<string, { railIndex: number; stepIndex: number }>;
  requestedApprovals: Map<
    ApprovalId,
    Omit<Extract<ActiveDecision, { kind: "approval" }>, "kind" | "approvalId">
  >;
  requestedQuestions: Map<
    ApprovalId,
    {
      seq: EventSeq;
      toolCallId: string | null;
      message?: string;
      isBlocking: boolean;
      questions: QuestionItem[];
    }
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

function buildProjectedPlan(payload: PlanUpdatedEvent, seq: EventSeq): ProjectedPlan | null {
  const explanation = payload.explanation?.trim() || undefined;
  if (!payload.steps.length && !explanation) return null;
  const completed = payload.steps.filter((entry) => entry.status === "completed").length;
  const current = payload.steps.find((entry) => entry.status === "in_progress")?.step;
  return { seq, steps: payload.steps, explanation, completed, current };
}

function extractToolInputFields(input: ToolCallInput): {
  command?: string;
  cwd?: string | null;
  description?: string;
  actions?: CommandAction[];
  title?: string;
  arguments?: JsonValue;
  changes?: FileChangeEntry[];
} {
  switch (input.kind) {
    case "command":
      return {
        command: input.command,
        cwd: input.cwd ?? null,
        description: input.description,
        actions: input.actions && input.actions.length > 0 ? input.actions : undefined,
      };
    case "file_change":
      return { changes: input.changes };
    case "generic":
      return {
        title: input.title,
        arguments: input.arguments,
      };
  }
}

function summarizeDecision(resolution: ApprovalResolution, options?: ApprovalOption[]): {
  outcome: "allowed" | "denied" | "unknown";
  label: string;
} {
  if (resolution.by === "provider") {
    return { outcome: "allowed", label: "Resolved by provider" };
  }
  const decision = resolution.decision;
  switch (decision.decision) {
    case "allow_once":
      return { outcome: "allowed", label: "Allowed once" };
    case "allow_session":
      return { outcome: "allowed", label: "Allowed for session" };
    case "select_option": {
      const matched = options?.find((option) => option.option_id === decision.option_id);
      return matched
        ? { outcome: isDenial(matched.kind) ? "denied" : "allowed", label: matched.label }
        : { outcome: "unknown", label: `Selected "${decision.option_id}"` };
    }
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
    if (item.kind === "work_rail") {
      const hasOpenStep = item.steps.some(
        (step) =>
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

interface TurnBucket {
  turnKey: string;
  turnId: string | null;
  events: ThreadEvent[];
}

function appendEventToPartition(
  ev: ThreadEvent,
  preambleEvents: Extract<ThreadEvent, { kind: "handoff_in" }>[],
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

  if (ev.kind === "user_message" || ev.kind === "worker_dispatched" || buckets.length === 0) {
    const key = `seq:${ev.seq}`;
    const bucket: TurnBucket = { turnKey: key, turnId: null, events: [ev] };
    bucketByKey.set(key, bucket);
    buckets.push(bucket);
    return;
  }

  buckets[buckets.length - 1]!.events.push(ev);
}

function partitionEvents(sorted: readonly ThreadEvent[]): {
  preambleEvents: Extract<ThreadEvent, { kind: "handoff_in" }>[];
  buckets: TurnBucket[];
} {
  const preambleEvents: Extract<ThreadEvent, { kind: "handoff_in" }>[] = [];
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
    completedReasoningIds: new Set(),
    toolLocByCallId: new Map(),
    activityLocById: new Map(),
    requestedApprovals: new Map(),
    requestedQuestions: new Map(),
  };
}

/** Folds new durable events into the reducer, copying only touched rails and steps. */
function applyTurnEvents(
  state: TurnReducerState,
  events: readonly ThreadEvent[],
  startIndex: number,
): void {
  if (startIndex >= events.length) return;

  const clonedBodyIndices = new Set<number>();
  const clonedStepKeys = new Set<string>();

  const ensureMutableRail = (idx: number) => {
    const rail = state.bodyItems[idx] as Extract<TimelineItem, { kind: "work_rail" }>;
    if (clonedBodyIndices.has(idx)) return rail;
    clonedBodyIndices.add(idx);
    return (state.bodyItems[idx] = { ...rail, steps: rail.steps.slice() });
  };

  const ensureMutableStep = <T extends WorkRailStep>(railIndex: number, stepIndex: number): T => {
    const rail = ensureMutableRail(railIndex);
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
      ensureMutableRail(lastIdx);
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
      if (item.kind === "work_rail") {
        const hasOpen = item.steps.some(
          (step) =>
            (step.kind === "tool" && step.status === "running") ||
            isActiveCompactionStep(step),
        );
        if (!item.isCompleted || hasOpen) {
          const rail = ensureMutableRail(idx);
          rail.isCompleted = true;
          for (let sIdx = 0; sIdx < rail.steps.length; sIdx += 1) {
            const step = rail.steps[sIdx]!;
            if (step.kind === "tool" && step.status === "running") {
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

    switch (ev.kind) {
      case "user_message": {
        const item: Extract<TimelineItem, { kind: "user" }> = {
          kind: "user",
          seq: ev.seq,
          turnId: ev.turn_id ?? null,
          text: ev.payload.text,
          context: ev.payload.context,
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
        state.plan = buildProjectedPlan(ev.payload, ev.seq);
        break;
      }

      case "agent_activity": {
        const { activity_id: activityId, activity } = ev.payload;
        const existingLoc = state.activityLocById.get(activityId);
        if (!existingLoc) {
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          const step: Extract<WorkRailStep, { kind: "activity" }> = {
            kind: "activity",
            id: activityId,
            seq: ev.seq,
            activity,
          };
          const stepIndex = rail.steps.length;
          rail.steps.push(step);
          clonedStepKeys.add(`${railIndex}:${stepIndex}`);
          state.activityLocById.set(activityId, { railIndex, stepIndex });
        } else {
          const step = ensureMutableStep<Extract<WorkRailStep, { kind: "activity" }>>(
            existingLoc.railIndex,
            existingLoc.stepIndex,
          );
          step.activity = activity;
        }
        break;
      }

      case "turn_started": {
        state.hasTurnStarted = true;
        if (!state.userItem && !state.bodyItems.some(
          (item) => item.kind === "worker_brief" || item.kind === "worker_wake",
        )) {
          state.startedAtMs = ev.created_at_ms;
        }
        break;
      }

      case "worker_dispatched":
        state.bodyItems.push({
          kind: ev.kind,
          seq: ev.seq,
          batchId: ev.payload.batch_id,
          wakeMode: ev.payload.wake_mode,
          runs: ev.payload.runs,
          createdAtMs: ev.created_at_ms,
        });
        break;

      case "worker_brief":
        if (!state.userItem) state.startedAtMs = ev.created_at_ms;
        state.bodyItems.push({
          kind: ev.kind,
          seq: ev.seq,
          batchId: ev.payload.batch_id,
          runId: ev.payload.run_id,
          parentThreadId: ev.payload.parent_thread_id,
          brief: ev.payload.brief,
          paths: ev.payload.paths,
          workspace: ev.payload.workspace,
          writeAccess: ev.payload.write_access,
          createdAtMs: ev.created_at_ms,
        });
        break;

      case "worker_wake":
        if (!state.userItem) state.startedAtMs = ev.created_at_ms;
        state.bodyItems.push({
          kind: ev.kind,
          seq: ev.seq,
          runs: ev.payload.runs,
          createdAtMs: ev.created_at_ms,
        });
        break;

      case "handoff_in": {
        state.bodyItems.push({
          kind: "handoff_in",
          seq: ev.seq,
          sourceThreadTitle: ev.payload.source_thread_title,
          snapshotPath: ev.payload.snapshot_path,
          downgradedPermissionMode: ev.payload.downgraded_permission_mode,
          summary: ev.payload.summary ?? "Continued from previous thread hand off.",
          createdAtMs: ev.created_at_ms,
        });
        break;
      }

      case "reasoning": {
        const { item_id, summary_parts, duration_ms } = ev.payload;
        state.completedReasoningIds.add(item_id);
        const parts = summary_parts.map((part) => part.trim()).filter(Boolean);
        if (!parts.length) break;
        const railIndex = ensureWorkRailIndex(ev.seq);
        const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
        rail.steps.push({
          kind: "reasoning",
          id: item_id,
          seq: ev.seq,
          text: parts.join("\n\n"),
          summaryParts: parts,
          streaming: false,
          durationMs: duration_ms,
        });
        break;
      }

      case "tool_call": {
        const { tool_call_id: toolCallId, kind, input } = ev.payload;
        const fields = extractToolInputFields(input);
        const existingLoc = state.toolLocByCallId.get(toolCallId);
        const title = formatToolStepTitle(kind, fields);

        if (!existingLoc) {
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          const step: Extract<WorkRailStep, { kind: "tool" }> = {
            kind: "tool",
            id: toolCallId,
            seq: ev.seq,
            toolKind: kind,
            title,
            command: fields.command,
            cwd: fields.cwd,
            description: fields.description,
            actions: fields.actions,
            arguments: fields.arguments,
            output: "",
            status: "running",
            fileChanges: fields.changes,
            startedAtMs: ev.created_at_ms,
            lastOutputAtMs: ev.created_at_ms,
          };
          const stepIndex = rail.steps.length;
          rail.steps.push(step);
          clonedStepKeys.add(`${railIndex}:${stepIndex}`);
          state.toolLocByCallId.set(toolCallId, { railIndex, stepIndex });
        } else {
          const step = ensureMutableStep<Extract<WorkRailStep, { kind: "tool" }>>(
            existingLoc.railIndex,
            existingLoc.stepIndex,
          );
          step.toolKind = kind;
          step.title = title;
          if (fields.command) step.command = fields.command;
          if (fields.description) step.description = fields.description;
          if (fields.actions) step.actions = fields.actions;
          if (fields.arguments !== undefined) step.arguments = fields.arguments;
          if (fields.changes) step.fileChanges = fields.changes;
        }
        break;
      }

      case "tool_result": {
        const payload = ev.payload;
        const toolCallId = payload.tool_call_id;
        let loc = state.toolLocByCallId.get(toolCallId);
        const completedInputFields = payload.input ? extractToolInputFields(payload.input) : null;
        if (!loc) {
          const railIndex = ensureWorkRailIndex(ev.seq);
          const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
          const toolKind = payload.kind;
          const step: Extract<WorkRailStep, { kind: "tool" }> = {
            kind: "tool",
            id: toolCallId,
            seq: ev.seq,
            toolKind,
            title: completedInputFields
              ? formatToolStepTitle(toolKind, completedInputFields)
              : "Tool output",
            command: completedInputFields?.command,
            cwd: completedInputFields?.cwd,
            description: completedInputFields?.description,
            actions: completedInputFields?.actions,
            arguments: completedInputFields?.arguments,
            output: "",
            status: "running",
            startedAtMs: ev.created_at_ms,
            lastOutputAtMs: ev.created_at_ms,
          };
          const stepIndex = rail.steps.length;
          rail.steps.push(step);
          clonedStepKeys.add(`${railIndex}:${stepIndex}`);
          loc = { railIndex, stepIndex };
          state.toolLocByCallId.set(toolCallId, loc);
        }
        const step = ensureMutableStep<Extract<WorkRailStep, { kind: "tool" }>>(
          loc.railIndex,
          loc.stepIndex,
        );
        step.lastOutputAtMs = ev.created_at_ms;
        step.toolKind = payload.kind;
        if (completedInputFields) {
          step.title = formatToolStepTitle(step.toolKind, completedInputFields);
          if (completedInputFields.command) step.command = completedInputFields.command;
          if (completedInputFields.cwd !== undefined) step.cwd = completedInputFields.cwd;
          if (completedInputFields.description) step.description = completedInputFields.description;
          if (completedInputFields.actions) step.actions = completedInputFields.actions;
          if (completedInputFields.arguments !== undefined) {
            step.arguments = completedInputFields.arguments;
          }
        }
        if (payload.auto_review) step.autoReview = payload.auto_review;
        if (payload.output !== undefined) {
          step.output = payload.output;
        }
        step.status = payload.status;
        step.exitCode = payload.exit_code ?? null;
        step.durationMs = payload.duration_ms ?? null;
        if (payload.file_changes && payload.file_changes.length > 0) {
          step.fileChanges = payload.file_changes;
          // A proposal alone never contributes to the turn's captured patch.
          if (payload.status === "completed") {
            state.confirmedChanges = state.confirmedChanges.concat(payload.file_changes);
          }
          const diffs = payload.file_changes
            .map((fc) => fc.diff)
            .filter((d): d is string => Boolean(d));
          if (diffs.length > 0) {
            step.output = diffs.join("\n\n");
          }
        }
        break;
      }

      case "assistant_message": {
        const payload = ev.payload;
        const idx = state.assistantIndexByItemId.get(payload.item_id) ?? state.bodyItems.length;
        state.assistantIndexByItemId.set(payload.item_id, idx);
        state.bodyItems[idx] = {
          kind: "assistant",
          seq: ev.seq,
          itemId: payload.item_id,
          text: payload.text,
          phase: payload.phase ?? "final_answer",
          streaming: false,
          pace: false,
          snapshotGen: 0,
          incomplete: Boolean(payload.incomplete),
          createdAtMs: ev.created_at_ms,
        };
        break;
      }

      case "approval_requested": {
        const payload = ev.payload;
        const toolCallId = payload.tool_call_id ?? null;
        state.requestedApprovals.set(payload.approval_id, {
          toolCallId,
          action: payload.action,
          autoReview: payload.auto_review,
          options: payload.options,
          seq: ev.seq,
        });
        const loc = toolCallId && state.toolLocByCallId.get(toolCallId);
        if (loc && payload.auto_review) {
          const step = ensureMutableStep<Extract<WorkRailStep, { kind: "tool" }>>(
            loc.railIndex,
            loc.stepIndex,
          );
          step.autoReview = payload.auto_review;
        }
        break;
      }

      case "approval_resolved": {
        const payload = ev.payload;
        const req = state.requestedApprovals.get(payload.approval_id);
        const summary = summarizeDecision(payload.resolution, req?.options);
        const railIndex = ensureWorkRailIndex(ev.seq);
        const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
        rail.steps.push({
          kind: "decision_audit",
          id: `audit_${payload.approval_id}`,
          seq: ev.seq,
          outcome: summary.outcome,
          label: summary.label,
          detail: req ? summarizeApprovalAction(req.action) : undefined,
        });
        break;
      }

      case "question_asked": {
        const payload = ev.payload;
        state.requestedQuestions.set(payload.approval_id, {
          seq: ev.seq,
          toolCallId: payload.tool_call_id ?? null,
          message: payload.message ?? undefined,
          isBlocking: payload.is_blocking,
          questions: payload.questions,
        });
        if (!payload.is_blocking) {
          state.bodyItems.push({
            kind: "non_blocking_question",
            seq: ev.seq,
            approvalId: payload.approval_id,
            message: payload.message ?? undefined,
            questions: payload.questions,
          });
        }
        break;
      }

      case "question_answered": {
        const payload = ev.payload;
        const req = state.requestedQuestions.get(payload.approval_id);
        const railIndex = ensureWorkRailIndex(ev.seq);
        const rail = state.bodyItems[railIndex] as Extract<TimelineItem, { kind: "work_rail" }>;
        rail.steps.push({
          kind: "decision_audit",
          id: `qa_${payload.approval_id}`,
          seq: ev.seq,
          outcome: "answered",
          label: "Answered",
          detail: summarizeQuestionAnswers(req?.questions, payload.answers),
        });
        break;
      }

      case "usage_reported": {
        const payload = ev.payload;
        state.latestUsageInTurn = mergeUsageReport(state.latestUsageInTurn, payload.usage);
        state.usageDeltaInput += Math.max(0, payload.delta_input_tokens);
        state.usageDeltaOutput += Math.max(0, payload.delta_output_tokens);
        break;
      }

      case "error": {
        const payload = ev.payload;
        state.bodyItems.push({
          kind: "error",
          seq: ev.seq,
          code: payload.code,
          message: payload.message,
          additionalDetails: payload.additional_details ?? null,
          resetAtMs: payload.reset_at_ms ?? null,
          limitMb: payload.limit_mb ?? null,
          authGuidance: payload.auth_guidance,
          installHint: payload.install_hint ?? null,
          transient: payload.transient,
        });
        if (!payload.transient) {
          state.terminalOutcome = "error";
          state.completedAtMs = ev.created_at_ms;
          closeLingeringInState("failed");
        }
        break;
      }

      case "turn_completed": {
        state.terminalOutcome = "completed";
        state.completedAtMs = ev.created_at_ms;
        if (ev.payload.duration_ms !== undefined) {
          state.explicitDurationMs = ev.payload.duration_ms;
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

/** Overlays a fresh body slice, copying only the durable rails touched by live items. */
function overlayLiveItems(
  state: ActiveTurnIndexes,
  bodyItems: TimelineItem[],
  live: LiveThreadStream,
) {
  const items = bodyItems.slice();
  let latestAssistant: Extract<TimelineItem, { kind: "assistant" }> | undefined;
  type Rail = Extract<TimelineItem, { kind: "work_rail" }>;
  const mutableRail = (index: number): Rail => {
    const rail = items[index] as Rail;
    if (rail !== bodyItems[index]) return rail;
    return (items[index] = { ...rail, steps: rail.steps.slice() });
  };

  for (const [index, item] of live.items.entries()) {
    // Negative view-local keys cannot collide with durable event sequences.
    const seq = -(index + 1);
    if (item.kind === "assistant_message") {
      if (state.assistantIndexByItemId.has(item.item_id)) continue;
      latestAssistant = {
        kind: "assistant",
        seq,
        itemId: item.item_id,
        phase: item.phase ?? "final_answer",
        text: item.text,
        streaming: true,
        pace: false,
        snapshotGen: live.snapshotGen,
        incomplete: false,
        createdAtMs: item.started_at_ms,
      };
      items.push(latestAssistant);
      continue;
    }

    let step: WorkRailStep;
    if (item.kind === "reasoning") {
      if (state.completedReasoningIds.has(item.item_id)) continue;
      const parts = item.summary_parts.filter(Boolean);
      const text = parts.join("\n\n");
      if (!text.trim()) continue;
      step = {
        kind: "reasoning",
        id: item.item_id,
        seq,
        text,
        summaryParts: parts,
        streaming: true,
      };
    } else {
      const loc = state.toolLocByCallId.get(item.tool_call_id);
      if (loc) {
        const rail = items[loc.railIndex] as Rail;
        const tool = rail.steps[loc.stepIndex]!;
        if (tool.kind === "tool" && tool.status === "running") {
          mutableRail(loc.railIndex).steps[loc.stepIndex] = {
            ...tool,
            output: item.output,
            lastOutputAtMs: item.updated_at_ms,
          };
        }
        continue;
      }
      step = {
        kind: "tool",
        id: item.tool_call_id,
        seq,
        toolKind: "generic",
        title: "Tool output",
        output: item.output,
        status: "running",
        startedAtMs: item.updated_at_ms,
        lastOutputAtMs: item.updated_at_ms,
      };
    }
    if (items.at(-1)?.kind === "work_rail") {
      mutableRail(items.length - 1).steps.push(step);
    } else {
      items.push({ kind: "work_rail", seq, steps: [step], isCompleted: false });
    }
  }
  return { items, latestAssistant };
}

/** Resolves only the active turn, independent of the number of historical turns. */
export function overlayLiveTurn(
  projection: ProjectedTimeline,
  live: LiveThreadStream | null,
  status: ThreadStatus,
  driverLabel?: string,
) {
  const indexes = projection.activeIndexes;
  if (!live || !indexes || indexes.terminal) return null;
  const turn = projection.turns[indexes.index]!;
  if (turn.turnId !== live.turnId) return null;
  const { items, latestAssistant } = overlayLiveItems(indexes, turn.items, live);
  const activeTurn = {
    ...turn,
    items,
    lastActivityAtMs: Math.max(turn.lastActivityAtMs, live.updatedAtMs),
  };
  const activeTurnLive = deriveActiveTurnLive(status, activeTurn, projection.activeDecision, { driverLabel });
  if ((activeTurnLive?.kind === "writing" || activeTurnLive?.kind === "updating") && latestAssistant && !turn.settled) {
    latestAssistant.pace = true;
  }
  if (activeTurnLive && activeTurn.plan) activeTurnLive.plan = activeTurn.plan;
  return { activeTurn, activeTurnLive };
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
          message: reqQuestion.message,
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
    items: finalizedItems,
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
  const fallbackStart = activeTurn?.startedAtMs ?? opts?.statusUpdatedAtMs ?? Date.now();

  if (status.state === "needs_decision") {
    const isQuestion = activeDecision?.kind === "question";
    return {
      kind: "needs_decision",
      decisionKind: activeDecision?.kind,
      label: isQuestion ? "Clarification needed" : "Approval needed",
      detail: "Review",
      startedAtMs: fallbackStart,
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
    const isCommentary = streamingAssistant.phase === "commentary";
    return {
      kind: isCommentary ? "updating" : "writing",
      label: isCommentary ? "Updating you" : "Writing response",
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
  let preambleEvents: Extract<ThreadEvent, { kind: "handoff_in" }>[];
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

  const preambleItems: TimelineItem[] = preambleEvents.map((ev) => ({
    kind: "handoff_in",
    seq: ev.seq,
    sourceThreadTitle: ev.payload.source_thread_title,
    snapshotPath: ev.payload.snapshot_path,
    downgradedPermissionMode: ev.payload.downgraded_permission_mode,
    summary: ev.payload.summary ?? "Continued from previous thread hand off.",
    createdAtMs: ev.created_at_ms,
  }));

  const activeTurnId =
    status.state === "running" || status.state === "needs_decision" ? status.turn_id : null;

  const liveTurnId = opts?.liveTurnId ?? opts?.liveStream?.turnId;
  if (
    activeTurnId && liveTurnId === activeTurnId &&
    !(cache?.partition
      ? cache.partition.bucketByKey.has(`turn:${activeTurnId}`)
      : buckets.some((bucket) => bucket.turnId === activeTurnId))
  ) {
    // A snapshot may precede history replay. Keep the temporary bucket out of the partition.
    buckets = [...buckets, { turnKey: `turn:${activeTurnId}`, turnId: activeTurnId, events: [] }];
  }

  const validKeys = new Set<string>();
  const turns: ProjectedTurn[] = [];
  let latestUsage: UsageReport | null = null;
  let activeDecision: ActiveDecision | null = null;
  let activeIndexes: ActiveTurnIndexes | null = null;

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
      if (cached.activeIndexes) activeIndexes = cached.activeIndexes;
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
      if (count === 0) {
        reducer.startedAtMs = reducer.lastActivityAtMs = opts?.statusUpdatedAtMs ?? Date.now();
      }
      applyTurnEvents(reducer, bucket.events, 0);
      cache?.setReducer(bucket.turnKey, reducer);
    } else if (reducer.processedCount < bucket.events.length) {
      applyTurnEvents(reducer, bucket.events, reducer.processedCount);
    }

    const projected = snapshotTurnFromState(reducer, turnIndex, status, isActiveTurnBucket);
    // A later reduction may run while the viewport still holds the previous snapshot.
    const indexes = isActiveTurnBucket ? {
      index: i,
      terminal: reducer.terminalOutcome !== null,
      assistantIndexByItemId: new Map(reducer.assistantIndexByItemId),
      completedReasoningIds: new Set(reducer.completedReasoningIds),
      toolLocByCallId: new Map(reducer.toolLocByCallId),
    } : null;
    if (indexes) activeIndexes = indexes;
    cache?.set(bucket.turnKey, {
      activeIndexes: indexes,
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
  }

  cache?.prune(validKeys);

  // Fallback check if an active decision belonged to an earlier turn bucket with matching approval_id.
  if (!activeDecision && status.state === "needs_decision") {
    for (let i = buckets.length - 1; i >= 0; i -= 1) {
      const b = buckets[i]!;
      for (let j = b.events.length - 1; j >= 0; j -= 1) {
        const ev = b.events[j]!;
        if (ev.kind === "approval_requested") {
          if (ev.payload.approval_id === status.approval_id) {
            activeDecision = {
              kind: "approval",
              approvalId: ev.payload.approval_id,
              toolCallId: ev.payload.tool_call_id ?? null,
              action: ev.payload.action,
              autoReview: ev.payload.auto_review,
              options: ev.payload.options,
              seq: ev.seq,
            };
            break;
          }
        } else if (ev.kind === "question_asked") {
          if (ev.payload.approval_id === status.approval_id) {
            activeDecision = {
              kind: "question",
              approvalId: ev.payload.approval_id,
              toolCallId: ev.payload.tool_call_id ?? null,
              message: ev.payload.message ?? undefined,
              questions: ev.payload.questions,
              seq: ev.seq,
            };
            break;
          }
        }
      }
      if (activeDecision) break;
    }
  }

  const activeTurn = activeIndexes ? turns[activeIndexes.index]! : null;
  const activeTurnLive = deriveActiveTurnLive(status, activeTurn, activeDecision, opts);
  if (activeTurnLive && activeTurn?.plan) activeTurnLive.plan = activeTurn.plan;

  const projection = { activeIndexes, preambleItems, turns, activeDecision, latestUsage, activeTurnLive };
  if (opts?.liveStream) {
    const overlay = overlayLiveTurn(projection, opts.liveStream, status, opts.driverLabel);
    if (overlay) {
      turns[overlay.activeTurn.index - 1] = overlay.activeTurn;
      projection.activeTurnLive = overlay.activeTurnLive;
    }
  }
  return projection;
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
