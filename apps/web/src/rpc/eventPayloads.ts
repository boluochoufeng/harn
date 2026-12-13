import type {
  AgentActivity,
  ApprovalAction,
  ApprovalDecision,
  ApprovalId,
  ApprovalOption,
  AssistantMessagePhase,
  ContextCompactionPhase,
  FileChangeEntry,
  JsonValue,
  PlanStep,
  PromptContext,
  QuestionItem,
  SubAgentActivityKind,
  ToolAutoReview,
  UsageReport,
} from "@/generated/protocol";

function asRecord(val: JsonValue): Record<string, JsonValue> | null {
  if (val && typeof val === "object" && !Array.isArray(val)) {
    return val as Record<string, JsonValue>;
  }
  return null;
}

function asString(val: JsonValue | undefined): string | null {
  return typeof val === "string" ? val : null;
}

function asNumber(val: JsonValue | undefined): number | null {
  return typeof val === "number" ? val : null;
}

function asBoolean(val: JsonValue | undefined): boolean | null {
  return typeof val === "boolean" ? val : null;
}

export interface ParsedUserMessage {
  text: string;
  context?: PromptContext;
}

export interface ParsedAssistantMessage {
  itemId: string;
  isDelta: boolean;
  delta?: string;
  text?: string;
  phase?: AssistantMessagePhase;
}

export interface ParsedReasoning {
  itemId: string;
  isDelta: boolean;
  summaryIndex?: number;
  delta?: string;
  summaryParts?: string[];
}

export interface ParsedTurnCompleted {
  turnId?: string;
  durationMs?: number | null;
}

export type ToolCallKind =
  | "command_execution"
  | "file_change"
  | "read"
  | "search"
  | "fetch"
  | "think"
  | "sub_agent"
  | "image_generation"
  | "generic";

export interface ParsedAgentActivity {
  activityId: string;
  activity: AgentActivity;
}

export type CommandAction =
  | { kind: "read"; name?: string; path: string; command?: string }
  | { kind: "list_files"; path?: string; command?: string }
  | { kind: "search"; query?: string; path?: string; command?: string }
  | { kind: "run"; command: string };

export interface ParsedToolCall {
  toolCallId: string;
  kind: ToolCallKind;
  command?: string;
  cwd?: string | null;
  description?: string;
  actions?: CommandAction[];
  title?: string;
  arguments?: JsonValue;
  changes?: FileChangeEntry[];
}

export interface ParsedToolResult {
  autoReview?: ToolAutoReview;
  toolCallId: string;
  kind?: ToolCallKind;
  hasInput: boolean;
  command?: string;
  cwd?: string | null;
  description?: string;
  actions?: CommandAction[];
  title?: string;
  arguments?: JsonValue;
  isDelta: boolean;
  delta?: string;
  status?: "completed" | "declined" | "cancelled" | "failed";
  output?: string | null;
  exitCode?: number | null;
  durationMs?: number | null;
  fileChanges?: FileChangeEntry[];
}

export interface ParsedApprovalRequested {
  autoReview?: ToolAutoReview;
  approvalId: ApprovalId;
  toolCallId: string | null;
  action: ApprovalAction;
  options: ApprovalOption[];
}

export interface ParsedApprovalResolved {
  approvalId: ApprovalId;
  decision?: ApprovalDecision;
  resolvedByProvider?: boolean;
}

export interface ParsedQuestionAsked {
  approvalId: ApprovalId;
  toolCallId: string | null;
  isBlocking: boolean;
  questions: QuestionItem[];
}

export interface ParsedQuestionAnswered {
  approvalId: ApprovalId;
  answers: Record<string, string[]>;
}

export interface ParsedUsageReported {
  usage: UsageReport;
  deltaInputTokens: number;
  deltaOutputTokens: number;
}

export interface ParsedErrorEvent {
  code: string;
  message: string;
  additionalDetails?: string | null;
  resetAtMs?: number | null;
  limitMb?: number | null;
  installHint?: string | null;
  transient: boolean;
}

export interface ParsedHandoffIn {
  sourceThreadTitle?: string;
  snapshotPath?: string;
  downgradedPermissionMode?: string;
  summary?: string;
}

export function parseUserMessage(payload: JsonValue): ParsedUserMessage {
  const rec = asRecord(payload);
  return { text: asString(rec?.text) ?? "", context: rec?.context as PromptContext | undefined };
}

export function parsePlanUpdated(payload: JsonValue, seq: number) {
  const rec = asRecord(payload);
  const steps = (rec?.steps ?? []) as PlanStep[];
  const explanation = asString(rec?.explanation)?.trim();
  if (!steps.length && !explanation) return null;
  const completed = steps.filter((entry) => entry.status === "completed").length;
  const current = steps.find((entry) => entry.status === "in_progress")?.step;
  return { seq, steps, explanation, completed, current };
}

export function parseAssistantMessage(payload: JsonValue): ParsedAssistantMessage {
  const rec = asRecord(payload);
  const phaseRaw = asString(rec?.phase);
  const phase: AssistantMessagePhase | undefined =
    phaseRaw === "commentary" || phaseRaw === "final_answer" ? phaseRaw : undefined;
  return {
    itemId: asString(rec?.item_id) ?? "assistant-item",
    isDelta: asBoolean(rec?.is_delta) ?? false,
    delta: asString(rec?.delta) ?? undefined,
    text: asString(rec?.text) ?? undefined,
    phase,
  };
}

export function parseReasoning(payload: JsonValue): ParsedReasoning {
  const rec = asRecord(payload);
  const rawParts = rec?.summary_parts;
  const summaryParts = Array.isArray(rawParts)
    ? rawParts.filter((part): part is string => typeof part === "string")
    : undefined;
  return {
    itemId: asString(rec?.item_id) ?? "reasoning-item",
    isDelta: asBoolean(rec?.is_delta) ?? false,
    summaryIndex: asNumber(rec?.summary_index) ?? undefined,
    delta: asString(rec?.delta) ?? undefined,
    summaryParts,
  };
}

export function parseTurnCompleted(payload: JsonValue): ParsedTurnCompleted {
  const rec = asRecord(payload);
  return {
    turnId: asString(rec?.turn_id) ?? undefined,
    durationMs: asNumber(rec?.duration_ms),
  };
}

function parseCommandActions(raw: JsonValue | undefined): CommandAction[] | undefined {
  if (!Array.isArray(raw) || raw.length === 0) return undefined;
  const out: CommandAction[] = [];
  for (const item of raw) {
    const rec = asRecord(item);
    if (!rec) continue;
    const kind = asString(rec.kind);
    if (kind === "read") {
      const path = asString(rec.path) ?? "";
      const name = asString(rec.name) ?? undefined;
      if (name || path) {
        out.push({ kind: "read", name, path, command: asString(rec.command) ?? undefined });
      }
    } else if (kind === "list_files") {
      out.push({
        kind: "list_files",
        path: asString(rec.path) ?? undefined,
        command: asString(rec.command) ?? undefined,
      });
    } else if (kind === "search") {
      out.push({
        kind: "search",
        query: asString(rec.query) ?? undefined,
        path: asString(rec.path) ?? undefined,
        command: asString(rec.command) ?? undefined,
      });
    } else if (kind === "run") {
      const command = asString(rec.command);
      if (command) {
        out.push({ kind: "run", command });
      }
    }
  }
  return out.length > 0 ? out : undefined;
}

function parseToolCallKind(raw: string | null): ToolCallKind | undefined {
  if (
    raw === "command_execution" ||
    raw === "file_change" ||
    raw === "read" ||
    raw === "search" ||
    raw === "fetch" ||
    raw === "think" ||
    raw === "sub_agent" ||
    raw === "image_generation" ||
    raw === "generic"
  ) {
    return raw;
  }
  return undefined;
}

function parseToolInputFields(inputRec: Record<string, JsonValue> | null) {
  const rawChanges = inputRec?.changes;
  const rawArgs = inputRec?.arguments;
  return {
    command: asString(inputRec?.command) ?? undefined,
    cwd: asString(inputRec?.cwd),
    description: asString(inputRec?.description) ?? undefined,
    actions: parseCommandActions(inputRec?.actions),
    title: asString(inputRec?.title) ?? undefined,
    arguments: rawArgs !== undefined && rawArgs !== null ? rawArgs : undefined,
    changes: Array.isArray(rawChanges) ? (rawChanges as unknown as FileChangeEntry[]) : undefined,
  };
}

export function parseToolCall(payload: JsonValue): ParsedToolCall {
  const rec = asRecord(payload);
  const kind = parseToolCallKind(asString(rec?.kind)) ?? "generic";
  const inputRec = rec?.input ? asRecord(rec.input) : null;
  return {
    toolCallId: asString(rec?.tool_call_id) ?? "tool-call",
    kind,
    ...parseToolInputFields(inputRec),
  };
}

function parseAutoReview(value: JsonValue | undefined): ToolAutoReview | undefined {
  const review = asRecord(value ?? null);
  const mode = asString(review?.mode);
  if (!mode) return undefined;
  if (review?.decision === "approved") return { decision: "approved", mode };
  if (review?.decision === "escalated") {
    const rationale = asString(review.rationale);
    return {
      decision: "escalated",
      mode,
      trigger: asString(review.trigger),
      ...(rationale ? { rationale } : {}),
    };
  }
  if (review?.decision === "denied") {
    const rationale = asString(review.rationale);
    return {
      decision: "denied",
      mode,
      reason: asString(review.reason),
      ...(rationale ? { rationale } : {}),
    };
  }
  return undefined;
}

export function parseToolResult(payload: JsonValue): ParsedToolResult {
  const rec = asRecord(payload);
  const statusRaw = asString(rec?.status);
  const status =
    statusRaw === "completed" ||
    statusRaw === "declined" ||
    statusRaw === "cancelled" ||
    statusRaw === "failed"
      ? statusRaw
      : undefined;
  const rawChanges = rec?.file_changes;
  const inputRec = rec?.input ? asRecord(rec.input) : null;
  const inputFields = parseToolInputFields(inputRec);
  return {
    toolCallId: asString(rec?.tool_call_id) ?? "tool-call",
    kind: parseToolCallKind(asString(rec?.kind)),
    hasInput: inputRec !== null,
    command: inputFields.command,
    cwd: inputFields.cwd,
    description: inputFields.description,
    actions: inputFields.actions,
    title: inputFields.title,
    arguments: inputFields.arguments,
    autoReview: parseAutoReview(rec?.auto_review),
    isDelta: asBoolean(rec?.is_delta) ?? false,
    delta: asString(rec?.delta) ?? undefined,
    status,
    output: asString(rec?.output),
    exitCode: asNumber(rec?.exit_code),
    durationMs: asNumber(rec?.duration_ms),
    fileChanges: Array.isArray(rawChanges) ? (rawChanges as unknown as FileChangeEntry[]) : undefined,
  };
}

export function parseAgentActivity(payload: JsonValue): ParsedAgentActivity | null {
  const rec = asRecord(payload);
  const activityId = asString(rec?.activity_id);
  const actRec = rec?.activity ? asRecord(rec.activity) : null;
  if (!activityId || !actRec) return null;
  const kind = asString(actRec.kind);
  if (kind === "context_compaction") {
    const phaseRaw = asString(actRec.phase);
    const phase: ContextCompactionPhase =
      phaseRaw === "active" || phaseRaw === "completed" || phaseRaw === "interrupted"
        ? phaseRaw
        : "completed";
    return { activityId, activity: { kind: "context_compaction", phase } };
  }
  if (kind === "sub_agent") {
    const actRaw = asString(actRec.activity);
    if (
      actRaw !== "started" &&
      actRaw !== "interacted" &&
      actRaw !== "interrupted" &&
      actRaw !== "completed"
    ) {
      return null;
    }
    const activity: SubAgentActivityKind = actRaw;
    return {
      activityId,
      activity: {
        kind: "sub_agent",
        agent_path: asString(actRec.agent_path) ?? "sub-agent",
        agent_thread_id: asString(actRec.agent_thread_id),
        activity,
        model: asString(actRec.model),
        reasoning_effort: asString(actRec.reasoning_effort),
      },
    };
  }
  return null;
}

export function parseApprovalRequested(payload: JsonValue): ParsedApprovalRequested | null {
  const rec = asRecord(payload);
  const approvalId = asString(rec?.approval_id);
  const action = rec?.action ? asRecord(rec.action) : null;
  if (!approvalId || !action || typeof action.kind !== "string") {
    return null;
  }
  const options = Array.isArray(rec?.options) ? (rec.options as unknown as ApprovalOption[]) : [];
  return {
    approvalId,
    toolCallId: asString(rec?.tool_call_id),
    autoReview: parseAutoReview(rec?.auto_review),
    action: action as unknown as ApprovalAction,
    options,
  };
}

export function parseApprovalResolved(payload: JsonValue): ParsedApprovalResolved | null {
  const rec = asRecord(payload);
  const approvalId = asString(rec?.approval_id);
  if (!approvalId) {
    return null;
  }
  return {
    approvalId,
    decision: rec?.decision ? (rec.decision as unknown as ApprovalDecision) : undefined,
    resolvedByProvider: asBoolean(rec?.resolved_by_provider) ?? false,
  };
}

export function parseQuestionAsked(payload: JsonValue): ParsedQuestionAsked | null {
  const rec = asRecord(payload);
  const approvalId = asString(rec?.approval_id);
  if (!approvalId) {
    return null;
  }
  const questions = Array.isArray(rec?.questions)
    ? (rec.questions as unknown as QuestionItem[])
    : [];
  return {
    approvalId,
    toolCallId: asString(rec?.tool_call_id),
    isBlocking: asBoolean(rec?.is_blocking) ?? true,
    questions,
  };
}

export function parseQuestionAnswered(payload: JsonValue): ParsedQuestionAnswered | null {
  const rec = asRecord(payload);
  const approvalId = asString(rec?.approval_id);
  const answersRec = rec?.answers ? asRecord(rec.answers) : null;
  if (!approvalId || !answersRec) {
    return null;
  }
  const answers: Record<string, string[]> = {};
  for (const [k, v] of Object.entries(answersRec)) {
    if (Array.isArray(v)) {
      answers[k] = v.filter((item): item is string => typeof item === "string");
    }
  }
  return { approvalId, answers };
}

export function parseUsageReported(payload: JsonValue): ParsedUsageReported | null {
  const rec = asRecord(payload);
  const usageRec = rec?.usage ? asRecord(rec.usage) : null;
  if (!usageRec) {
    return null;
  }
  return {
    usage: usageRec as unknown as UsageReport,
    deltaInputTokens: asNumber(rec?.delta_input_tokens) ?? 0,
    deltaOutputTokens: asNumber(rec?.delta_output_tokens) ?? 0,
  };
}

export function parseErrorEvent(payload: JsonValue): ParsedErrorEvent {
  const rec = asRecord(payload);
  return {
    code: asString(rec?.code) ?? "error",
    message: asString(rec?.message) ?? "Unexpected error",
    additionalDetails: asString(rec?.additional_details),
    resetAtMs: asNumber(rec?.reset_at_ms),
    limitMb: asNumber(rec?.limit_mb),
    installHint: asString(rec?.install_hint),
    transient: asBoolean(rec?.transient) ?? false,
  };
}

export function parseHandoffIn(payload: JsonValue): ParsedHandoffIn {
  const rec = asRecord(payload);
  return {
    sourceThreadTitle: asString(rec?.source_thread_title) ?? undefined,
    snapshotPath: asString(rec?.snapshot_path) ?? undefined,
    downgradedPermissionMode: asString(rec?.downgraded_permission_mode) ?? undefined,
    summary: asString(rec?.summary) ?? undefined,
  };
}
