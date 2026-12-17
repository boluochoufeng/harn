import { memo, useState, type CSSProperties } from "react";
import {
  Bot,
  Brain,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Circle,
  CircleDot,
  CircleSlash,
  Copy,
  FilePenLine,
  FileText,
  FolderOpen,
  Globe,
  Image,
  Loader2,
  Minimize2,
  Search,
  ShieldCheck,
  ShieldX,
  Terminal,
  Wrench,
  XCircle,
} from "lucide-react";
import { useCopyFeedback } from "@/hooks/useCopyFeedback";
import {
  describeCommandAction,
  formatToolArguments,
  summarizeToolStep,
  type ToolIconKind,
} from "@/lib/toolSummary";
import type { ProjectedTurn, WorkRailStep } from "@/state/timelineProjection";
import { ToolReviewNote } from "./ToolReviewNote";
import { cleanOutput } from "./workTrace";

/** Tail character window rendered while a tool is actively streaming stdout to keep DOM light. */
const STREAMING_OUTPUT_TAIL_CHARS = 8_000;
/** Initial preview cap for very large completed tool outputs unless the user expands full output. */
const COMPLETED_OUTPUT_PREVIEW_CHARS = 16_000;
/** Initial preview cap for expanded JSON tool arguments unless the user expands full arguments. */
const ARGUMENTS_PREVIEW_CHARS = 4_000;

type ToolStep = Extract<WorkRailStep, { kind: "tool" }>;

function ToolIcon({ kind }: { kind: ToolIconKind }) {
  switch (kind) {
    case "edit":
      return <FilePenLine size={12.5} className="shrink-0" style={{ color: "var(--harn-syn-fn)" }} />;
    case "search":
      return <Search size={12.5} className="shrink-0" style={{ color: "var(--harn-syn-type)" }} />;
    case "read":
      return <FileText size={12.5} className="shrink-0" style={{ color: "var(--harn-fg-2)" }} />;
    case "list":
      return <FolderOpen size={12.5} className="shrink-0" style={{ color: "var(--harn-fg-2)" }} />;
    case "fetch":
      return <Globe size={12.5} className="shrink-0" style={{ color: "var(--harn-syn-str)" }} />;
    case "think":
      return <Brain size={12.5} className="shrink-0" style={{ color: "var(--harn-syn-kw)" }} />;
    case "sub_agent":
      return <Bot size={12.5} className="shrink-0" style={{ color: "var(--harn-syn-type)" }} />;
    case "image_generation":
      return <Image size={12.5} className="shrink-0" style={{ color: "var(--harn-syn-str)" }} />;
    case "shell":
      return <Terminal size={12.5} className="shrink-0" style={{ color: "var(--harn-fg-2)" }} />;
    case "tool":
      return <Wrench size={12.5} className="shrink-0" style={{ color: "var(--harn-fg-2)" }} />;
  }
}

function ToolStatusIcon({ status }: { status: ToolStep["status"] }) {
  switch (status) {
    case "running":
      return (
        <Loader2
          size={12}
          className="shrink-0 animate-spin"
          style={{ color: "var(--harn-running)" }}
          aria-label="Running"
        />
      );
    case "completed":
      return (
        <CheckCircle2
          size={12}
          strokeWidth={2.1}
          className="shrink-0"
          style={{ color: "var(--harn-ready)" }}
          aria-label="Completed"
        />
      );
    case "failed":
    case "declined":
      return (
        <XCircle
          size={12}
          strokeWidth={2.1}
          className="shrink-0"
          style={{ color: "var(--harn-error)" }}
          aria-label={status === "declined" ? "Declined" : "Failed"}
        />
      );
    case "cancelled":
    case "incomplete":
      return (
        <CircleSlash
          size={12}
          strokeWidth={2}
          className="shrink-0"
          style={{ color: "var(--harn-fg-muted)" }}
          aria-label={status === "cancelled" ? "Cancelled" : "Incomplete"}
        />
      );
  }
}

export const PlanHeader = memo(function PlanHeader({
  plan, expanded, onToggle,
}: {
  plan: NonNullable<ProjectedTurn["plan"]>;
  expanded: boolean;
  onToggle: (open: boolean) => void;
}) {
  return (
    <div className="min-w-0 [overflow-wrap:anywhere] text-[12.5px] text-[var(--harn-fg-2)]">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => onToggle(!expanded)}
        className="inline-flex max-w-full cursor-pointer items-center gap-1.5 rounded-md px-1.5 py-0.5 hover:bg-[var(--harn-hover)]"
      >
        {expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
        <span className="shrink-0 font-medium tabular-nums">
          {plan.steps.length ? `Plan · ${plan.completed}/${plan.steps.length} done` : "Plan"}
        </span>
        {plan.current && <span className="truncate text-[var(--harn-fg-muted)]">· {plan.current}</span>}
      </button>
      {expanded && (
        <div data-trace-seq={plan.seq} className="ml-3 mt-1 space-y-1 border-l border-[var(--harn-border)] pl-3">
          {plan.explanation && <p className="whitespace-pre-wrap">{plan.explanation}</p>}
          <ol className="space-y-1">
            {plan.steps.map(({ step, status }, index) => (
              <li key={index} className="flex items-start gap-2">
                <span className="mt-0.5 shrink-0">
                  {status === "completed" ? <Check size={13} aria-label="Completed" /> :
                    status === "in_progress" ? <CircleDot size={13} aria-label="In progress" className="text-[var(--harn-running)]" /> :
                    <Circle size={13} aria-label="Pending" />}
                </span>
                <span className={status === "in_progress" ? "font-medium text-[var(--harn-fg)]" : "text-[var(--harn-fg-muted)]"}>{step}</span>
              </li>
            ))}
          </ol>
        </div>
      )}
    </div>
  );
});

export const WorkRail = memo(function WorkRail({
  steps,
  primary,
  open,
  onToggle,
  match,
  proposed,
}: {
  steps: WorkRailStep[];
  primary?: number;
  open: Record<number, boolean>;
  onToggle: (seq: number, expanded: boolean) => void;
  match?: number;
  proposed?: string | null;
}) {
  return (
    <div
      className="ml-0.5 flex flex-col gap-0.5 pl-3"
      style={{ borderLeft: "1.5px solid var(--harn-border-strong)" }}
    >
      {steps.map((step) => (
        <WorkStep
          key={step.seq}
          step={step}
          onToggle={onToggle}
          isOpen={!!open[step.seq] || step.seq === match}
          matched={match === step.seq}
          primary={step.seq === primary}
          proposed={
            step.kind === "tool" && step.status === "running" && step.id === proposed && !step.output
          }
        />
      ))}
    </div>
  );
});

const WorkStep = memo(function WorkStep({
  step,
  onToggle,
  isOpen,
  matched,
  primary,
  proposed,
}: {
  step: WorkRailStep;
  onToggle: (seq: number, expanded: boolean) => void;
  isOpen: boolean;
  matched: boolean;
  primary: boolean;
  proposed: boolean;
}) {
  const { copiedKey: copiedId, copy } = useCopyFeedback();
  const [fullOutput, setFullOutput] = useState(false);
  const [fullArgs, setFullArgs] = useState(false);
  if (step.kind === "reasoning") {
    const [first, ...body] = step.text.trim().split("\n");
    const heading = first!.replace(/^\*\*|\*\*$/g, "");
    const preview = body.join("\n").trim() || (heading.length > 72 ? heading : "");
    const duration = step.durationMs ?? 0;
    return (
      <div
        data-trace-seq={step.seq}
        className="flex flex-col gap-1 text-[12.5px] leading-5 text-[var(--harn-fg-2)]"
      >
        <button
          type="button"
          aria-expanded={isOpen}
          onClick={() => onToggle(step.seq, !isOpen)}
          className="flex cursor-pointer items-center gap-1.5 rounded-[6px] text-left hover:bg-[var(--harn-hover)]"
        >
          <Brain size={13} className="shrink-0" />
          <span className={`truncate font-semibold ${step.streaming ? "harn-think-sweep" : ""}`}>
            {heading}
          </span>
          {duration > 0 && (
            <span className="harn-mono text-[11px]">{(duration / 1000).toFixed(1)}s</span>
          )}
          {isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
        </button>
        {isOpen ? (
          <div className="harn-scroll ml-4 max-h-[220px] overflow-auto rounded-[7px] bg-[var(--harn-code-bg)] px-3 py-2 whitespace-pre-wrap">
            {step.text}
          </div>
        ) : (
          step.streaming &&
          preview && (
            <div className="harn-reasoning-preview ml-4 flex max-h-10 flex-col justify-end overflow-hidden whitespace-pre-wrap">
              <span className="shrink-0">{preview.slice(-500)}</span>
            </div>
          )
        )}
      </div>
    );
  }

  if (step.kind === "tool") {
    const summary = summarizeToolStep(step);
    const formattedArguments = formatToolArguments(step);
    const hasDetails = Boolean(
      step.output ||
        formattedArguments ||
        summary.fullCommand ||
        step.cwd ||
        step.actions?.length ||
        step.fileChanges?.length,
    );
    const statusBadge = proposed
      ? "Proposed"
      : step.status === "failed" && step.exitCode != null
        ? `exit ${step.exitCode}`
        : step.durationMs
          ? `${(step.durationMs / 1000).toFixed(1)}s`
          : step.status === "completed"
            ? ""
            : step.status;
    const showFullOutput = fullOutput || matched;
    const showFullArgs = fullArgs || matched;
    const canTruncateArgs =
      formattedArguments !== null && formattedArguments.length > ARGUMENTS_PREVIEW_CHARS;
    const renderedArguments =
      isOpen && formattedArguments !== null
        ? showFullArgs || !canTruncateArgs
          ? formattedArguments
          : `${formattedArguments.slice(0, ARGUMENTS_PREVIEW_CHARS)}\n…`
        : "";
    const streaming = step.status === "running";
    const limit = streaming ? STREAMING_OUTPUT_TAIL_CHARS : COMPLETED_OUTPUT_PREVIEW_CHARS;
    const canTruncate = step.output.length > limit;
    const renderedOutput =
      isOpen || primary
        ? cleanOutput(
            showFullOutput || !canTruncate
              ? step.output
              : streaming
                ? step.output.slice(-limit)
                : step.output.slice(0, limit),
          )
        : "";
    const tail = primary && !proposed && !isOpen ? renderedOutput.trimEnd() : "";
    const tailLines = tail ? tail.split("\n").slice(-4) : [];
    const tooltip =
      summary.fullCommand ??
      (step.toolKind === "read"
        ? `${summary.action} ${step.title.replace(/^(?:Read|File)\s+/i, "").trim() || summary.target}`
        : `${summary.action} ${summary.target}`);
    return (
      <div data-trace-seq={step.seq} className="flex flex-col gap-1">
        <button
          type="button"
          aria-expanded={hasDetails ? isOpen : undefined}
          disabled={!hasDetails}
          onClick={() => onToggle(step.seq, !isOpen)}
          title={tooltip}
          className="group/step -ml-1.5 flex w-full cursor-pointer items-center justify-between gap-2 rounded-[6px] px-1.5 py-0.5 text-left text-[12.5px] leading-[20px] hover:bg-[var(--harn-hover)]"
          style={{ color: "var(--harn-fg-2)" }}
        >
          <span className="inline-flex min-w-0 items-center gap-1.5">
            <ToolIcon kind={summary.icon} />
            <span className="shrink-0 font-medium" style={{ color: "var(--harn-fg)" }}>
              {summary.action}
            </span>
            <span className="harn-mono truncate text-[12px]" style={{ color: "var(--harn-fg-2)" }}>
              {summary.target}
            </span>
            {summary.extraCount > 0 && (
              <span
                className="harn-mono shrink-0 rounded-[4px] px-1 text-[10.5px]"
                style={{
                  background: "var(--harn-hover)",
                  color: "var(--harn-fg-muted)",
                }}
              >
                +{summary.extraCount}
              </span>
            )}
          </span>

          <span className="inline-flex shrink-0 items-center gap-1.5">
            {statusBadge && (
              <span
                className="harn-mono text-[10.5px]"
                style={{
                  color:
                    step.status === "failed" || step.status === "declined"
                      ? "var(--harn-error-fg)"
                      : "var(--harn-fg-muted)",
                }}
              >
                {statusBadge}
              </span>
            )}
            {!proposed && <ToolStatusIcon status={step.status} />}
          </span>
        </button>

        {!proposed && step.autoReview && (
          <div className="ml-4">
            <ToolReviewNote review={step.autoReview} />
          </div>
        )}
        {tailLines.length > 0 && (
          <pre
            className={`harn-mono m-0 ml-4 overflow-hidden text-[11.5px] leading-[17px] text-[var(--harn-fg-2)] ${streaming && !matched ? "harn-live-tail" : ""}`}
            style={{ "--tail-lines": tailLines.length } as CSSProperties}
          >
            {tailLines.join("\n")}
          </pre>
        )}
        {isOpen && hasDetails && (
          <div
            className="harn-scroll ml-4 flex max-h-[220px] flex-col overflow-auto rounded-[7px] [&>*]:shrink-0"
            style={{
              background: "var(--harn-code-bg)",
              border: "1px solid var(--harn-border)",
            }}
          >
            {step.fileChanges?.map((entry, i) => (
              <span key={i} className="harn-mono px-3 pt-1 text-[11.5px]">
                {entry.path}
              </span>
            ))}
            {step.actions && step.actions.length > 1 && (
              <div
                className="flex flex-col gap-0.5 px-3 py-1.5"
                style={{ borderBottom: "1px solid var(--harn-border-subtle)" }}
              >
                {step.actions.map((act, idx) => {
                  const info = describeCommandAction(act);
                  return (
                    <div
                      key={idx}
                      className="flex items-center gap-1.5 text-[11.5px]"
                      style={{ color: "var(--harn-fg-2)" }}
                    >
                      <ToolIcon kind={info.icon} />
                      <span className="shrink-0 font-medium" style={{ color: "var(--harn-fg)" }}>
                        {info.action}
                      </span>
                      <span className="harn-mono truncate">{info.target}</span>
                    </div>
                  );
                })}
              </div>
            )}

            {step.cwd && (
              <div className="harn-mono px-3 pt-1 text-[11px] text-[var(--harn-fg-muted)]">
                {step.cwd}
              </div>
            )}
            {summary.fullCommand && (
              <div
                className="flex items-start justify-between gap-2 px-3 py-1.5"
                style={{
                  borderBottom: step.output ? "1px solid var(--harn-border-subtle)" : undefined,
                }}
              >
                <code
                  className="harn-mono min-w-0 whitespace-pre-wrap break-all text-[11.5px] leading-[17px]"
                  style={{ color: "var(--harn-fg)" }}
                >
                  $ {summary.fullCommand}
                </code>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    copy(summary.fullCommand!, "command");
                  }}
                  aria-label="Copy command"
                  title="Copy command"
                  className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
                  style={{
                    color: copiedId === "command" ? "var(--harn-ready-fg)" : "var(--harn-fg-muted)",
                  }}
                >
                  {copiedId === "command" ? <Check size={11} strokeWidth={2.4} /> : <Copy size={11} />}
                </button>
              </div>
            )}

            {formattedArguments && (
              <div
                className="flex flex-col"
                style={{
                  borderBottom: step.output ? "1px solid var(--harn-border-subtle)" : undefined,
                }}
              >
                <div
                  className="flex items-center justify-between gap-2 px-3 pt-1.5 text-[10.5px] font-medium uppercase tracking-wide"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  <span>Arguments</span>
                  {canTruncateArgs && !matched && (
                    <button
                      type="button"
                      aria-expanded={fullArgs}
                      onClick={() => setFullArgs(!fullArgs)}
                      className="cursor-pointer rounded-[4px] px-1.5 py-0.5 text-[11px] font-medium normal-case tracking-normal hover:bg-[var(--harn-hover)]"
                      style={{ color: "var(--harn-fg)" }}
                    >
                      {fullArgs ? "Show less" : "Show full arguments"}
                    </button>
                  )}
                </div>
                <pre
                  className="harn-mono m-0 whitespace-pre-wrap break-all px-3 py-1.5 text-[11.5px] leading-relaxed"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  {renderedArguments}
                </pre>
              </div>
            )}

            {step.output && (
              <pre
                className="harn-mono m-0 whitespace-pre-wrap break-all px-3 py-2 text-[11.5px] leading-relaxed"
                style={{ color: "var(--harn-fg-2)" }}
              >
                {renderedOutput}
              </pre>
            )}

            {step.output && (
              <div
                className="sticky bottom-0 flex items-center justify-between gap-2 bg-[var(--harn-code-bg)] px-3 py-1 text-[11px]"
                style={{
                  borderTop: "1px solid var(--harn-border-subtle)",
                  color: "var(--harn-fg-muted)",
                }}
              >
                <span className="harn-mono">
                  <button
                    type="button"
                    className="cursor-pointer"
                    onClick={() => copy(cleanOutput(step.output), "output")}
                  >
                    {copiedId === "output" ? "Copied" : "Copy output"}
                  </button>
                </span>
                {canTruncate && !matched && (
                  <button
                    type="button"
                    aria-expanded={fullOutput}
                    onClick={() => setFullOutput(!fullOutput)}
                    className="cursor-pointer rounded-[4px] px-1.5 py-0.5 font-medium hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg)" }}
                  >
                    {fullOutput ? "Show less" : streaming ? "Streaming tail · Show full output" : "Show full output"}
                  </button>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    );
  }

  if (step.kind === "activity") {
    const { activity } = step;
    if (activity.kind === "context_compaction") {
      const isActive = activity.phase === "active";
      const isInterrupted = activity.phase === "interrupted";
      const label = isActive
        ? "Compacting context"
        : isInterrupted
          ? "Compaction interrupted"
          : "Context compacted";
      return (
        <div
          data-trace-seq={step.seq}
          className="flex items-center gap-1.5 py-0.5 text-[12px]"
          style={{ color: "var(--harn-fg-muted)" }}
        >
          {isActive ? (
            <Loader2
              size={12}
              className="shrink-0 animate-spin"
              style={{ color: "var(--harn-running)" }}
              aria-hidden="true"
            />
          ) : isInterrupted ? (
            <CircleSlash size={12} className="shrink-0" aria-hidden="true" />
          ) : (
            <Minimize2 size={12} className="shrink-0" aria-hidden="true" />
          )}
          <span className="font-medium" style={{ color: isActive ? "var(--harn-fg-2)" : "var(--harn-fg-muted)" }}>
            {label}
          </span>
        </div>
      );
    }

    const modelNote = activity.model
      ? activity.reasoning_effort
        ? `${activity.model} · ${activity.reasoning_effort}`
        : activity.model
      : null;
    return (
      <div
        data-trace-seq={step.seq}
        className="flex items-center justify-between gap-2 py-0.5 text-[12px]"
        style={{ color: "var(--harn-fg-2)" }}
      >
        <span className="inline-flex min-w-0 items-center gap-1.5">
          <Bot size={12.5} className="shrink-0" style={{ color: "var(--harn-syn-type)" }} aria-hidden="true" />
          <span className="shrink-0 font-medium" style={{ color: "var(--harn-fg)" }}>
            Sub-agent
          </span>
          <span className="harn-mono truncate text-[12px]">{activity.agent_path}</span>
          <span className="shrink-0 text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
            · {activity.activity}
          </span>
        </span>
        {modelNote && (
          <span className="harn-mono shrink-0 text-[10.5px]" style={{ color: "var(--harn-fg-muted)" }}>
            {modelNote}
          </span>
        )}
      </div>
    );
  }

  return (
    <div
      data-trace-seq={step.seq}
      className="flex items-center justify-between gap-2 py-0.5 text-[12px]"
      style={{ color: "var(--harn-fg-2)" }}
    >
      <span className="inline-flex min-w-0 items-center gap-1.5">
        {step.outcome === "unknown" ? null : step.outcome === "denied" ? (
          <ShieldX size={12.5} className="shrink-0" style={{ color: "var(--harn-error)" }} />
        ) : (
          <ShieldCheck size={12.5} className="shrink-0" style={{ color: "var(--harn-ready)" }} />
        )}
        <span className="shrink-0 font-medium" style={{ color: "var(--harn-fg)" }}>
          {step.label}
        </span>
        {step.detail && <span className="harn-mono truncate text-[11.5px]">{step.detail}</span>}
      </span>
    </div>
  );
});
