import { useEffect, useState } from "react";
import { Zap } from "lucide-react";
import type { ApprovalDecision, ApprovalOption } from "@/generated/protocol";
import { isDenial } from "@/lib/approval";
import type { ActiveDecision } from "@/state/timelineProjection";
import { useWorkbench } from "@/state/workbenchStore";
import { ToolReviewNote } from "./ToolReviewNote";

export function InlineDecisionCard({
  threadId,
  decision,
}: {
  threadId: string;
  decision: ActiveDecision;
}) {
  const wb = useWorkbench();
  const [denyReasonOpen, setDenyReasonOpen] = useState(false);
  const [denyReason, setDenyReason] = useState("");
  const [answers, setAnswers] = useState<Record<string, string[]>>({});
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    setDenyReasonOpen(false);
    setDenyReason("");
    setAnswers({});
    setSubmitting(false);
  }, [decision.approvalId]);

  const toDecision = (opt: ApprovalOption): ApprovalDecision => {
    if (opt.kind === "allow_once") return { decision: "allow_once" };
    if (opt.kind === "allow_session") return { decision: "allow_session" };
    if (opt.kind === "deny_once") {
      return { decision: "deny", reason: denyReason.trim() || null };
    }
    return { decision: "select_option", option_id: opt.option_id };
  };

  if (decision.kind === "approval") {
    const allowOptions = decision.options.filter((o) => !isDenial(o.kind));
    const denyOptions = decision.options.filter((o) => isDenial(o.kind));
    const canGiveReason = !denyOptions.length || denyOptions.some((opt) => opt.kind === "deny_once");

    const handleResolve = async (opt: ApprovalOption) => {
      setSubmitting(true);
      await wb.resolveApproval(threadId, decision.approvalId, toDecision(opt), opt.kind);
      setSubmitting(false);
    };

    return (
      <div
        role="region"
        aria-label="Pending approval"
        className="flex flex-col gap-2.5 rounded-[12px] p-3.5"
        style={{
          background: "var(--harn-elevated)",
          border: "1px solid var(--harn-decision-bd)",
        }}
      >
        <div className="flex items-center justify-between gap-2">
          <span
            className="inline-flex items-center gap-1.5 text-[13px] font-semibold"
            style={{ color: "var(--harn-decision-fg)" }}
          >
            <Zap size={13} fill="currentColor" strokeWidth={1.8} />
            <span>
              {decision.action.kind === "command_execution"
                ? "Allow command execution?"
                : decision.action.kind === "file_change"
                  ? "Allow file changes?"
                  : "Approval required"}
            </span>
          </span>
          <span className="harn-mono text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
            {decision.action.kind}
          </span>
        </div>

        {decision.autoReview && <ToolReviewNote review={decision.autoReview} />}

        <div
          className="harn-mono overflow-x-auto rounded-[8px] px-3 py-2 text-[12px]"
          style={{
            background: "var(--harn-code-bg)",
            border: "1px solid var(--harn-border)",
            color: "var(--harn-fg)",
          }}
        >
          {decision.action.kind === "command_execution" && (
            <>
              <div className="whitespace-pre">{decision.action.command}</div>
              {decision.action.cwd && (
                <div className="mt-1 text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
                  cwd: {decision.action.cwd}
                </div>
              )}
              {decision.action.reason && (
                <div className="mt-1 font-sans text-[12px]" style={{ color: "var(--harn-fg-2)" }}>
                  {decision.action.reason}
                </div>
              )}
            </>
          )}
          {decision.action.kind === "file_change" && (
            <div className="flex flex-col gap-1">
              {decision.action.changes.map((fc, idx) => (
                <div key={idx}>
                  {fc.change.kind}: {fc.path}
                  {fc.diff && (
                    <pre className="harn-scroll m-0 max-h-[220px] overflow-auto">{fc.diff}</pre>
                  )}
                </div>
              ))}
            </div>
          )}
          {decision.action.kind === "tool_call" && <div>{decision.action.title}</div>}
          {decision.action.kind === "permissions" && (
            <div>{decision.action.reason ?? JSON.stringify(decision.action.requested)}</div>
          )}
        </div>

        {denyReasonOpen && (
          <input
            type="text"
            value={denyReason}
            onChange={(e) => setDenyReason(e.target.value)}
            placeholder="Optional explanation passed back to the agent..."
            className="h-8 w-full rounded-[7px] px-2.5 text-[12.5px] outline-none"
            style={{
              background: "var(--harn-canvas)",
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg)",
            }}
          />
        )}

        <div className="flex flex-wrap items-center gap-2">
          {allowOptions.map((opt, idx) => (
            <button
              key={opt.option_id}
              type="button"
              disabled={submitting}
              onClick={() => void handleResolve(opt)}
              className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium transition-opacity duration-150 hover:opacity-90 disabled:opacity-50"
              style={
                idx === 0
                  ? {
                      background: "var(--harn-ink-bg)",
                      color: "var(--harn-ink-fg)",
                    }
                  : {
                      background: "transparent",
                      color: "var(--harn-fg)",
                      border: "1px solid var(--harn-border-strong)",
                    }
              }
            >
              {opt.label}
            </button>
          ))}

          <div className="ml-auto flex items-center gap-1.5">
            {!denyReasonOpen && canGiveReason && (
              <button
                type="button"
                onClick={() => setDenyReasonOpen(true)}
                className="h-[30px] cursor-pointer rounded-[7px] px-2 text-[12px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                + Reason
              </button>
            )}
            {(denyOptions.length > 0
              ? denyOptions
              : [{ option_id: "deny", label: "Deny", kind: "deny_once" as const }]
            ).map((opt) => (
              <button
                key={opt.option_id}
                type="button"
                disabled={submitting}
                onClick={() => void handleResolve(opt)}
                className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium hover:bg-[var(--harn-error-bg)] disabled:opacity-50"
                style={{
                  border: "1px solid var(--harn-error-bd)",
                  color: "var(--harn-error-fg)",
                }}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>
      </div>
    );
  }

  const handleSubmitAnswers = async () => {
    const payload: Record<string, string[]> = {};
    for (const q of decision.questions) {
      const values = answers[q.id]?.filter((value) => value.trim());
      if (values?.length) payload[q.id] = q.allow_other ? values.map((v) => v.trim()) : values;
    }
    if (Object.keys(payload).length === 0) return;
    setSubmitting(true);
    await wb.answerQuestion(threadId, decision.approvalId, payload);
    setSubmitting(false);
  };

  return (
    <div
      role="region"
      aria-label="Blocking clarification question"
      className="flex flex-col gap-2.5 rounded-[12px] p-3.5"
      style={{
        background: "var(--harn-elevated)",
        border: "1px solid var(--harn-decision-bd)",
      }}
    >
      <div className="flex items-center justify-between gap-2">
        <span
          className="inline-flex items-center gap-1.5 text-[13px] font-semibold"
          style={{ color: "var(--harn-decision-fg)" }}
        >
          <Zap size={13} fill="currentColor" strokeWidth={1.8} />
          <span>Agent clarification required</span>
        </span>
      </div>

      {decision.questions.map((q) => (
        <div key={q.id} className="flex flex-col gap-1.5">
          {q.header && (
            <div className="text-[12px] font-semibold" style={{ color: "var(--harn-fg-2)" }}>
              {q.header}
            </div>
          )}
          <div className="text-[13.5px]" style={{ color: "var(--harn-fg)" }}>
            {q.question}
          </div>
          {q.options && q.options.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {q.options.map((opt) => {
                const selected = answers[q.id]?.includes(opt.label) ?? false;
                return (
                  <button
                    key={opt.label}
                    type="button"
                    aria-pressed={selected}
                    onClick={() => setAnswers((prev) => {
                      const current = prev[q.id] ?? [];
                      const next = !q.allow_multiple ? [opt.label]
                        : current.includes(opt.label) ? current.filter((v) => v !== opt.label)
                        : [...current, opt.label];
                      return { ...prev, [q.id]: next };
                    })}
                    className="cursor-pointer rounded-[7px] px-3 py-1.5 text-left text-[12.5px]"
                    style={{
                      background: selected ? "var(--harn-ink-bg)" : "var(--harn-canvas)",
                      color: selected ? "var(--harn-ink-fg)" : "var(--harn-fg)",
                      border: `1px solid ${selected ? "var(--harn-ink-bg)" : "var(--harn-border-strong)"}`,
                    }}
                  >
                    <div className="font-medium">{opt.label}</div>
                    {opt.description && (
                      <div className="text-[11px]" style={{ opacity: selected ? 0.8 : 0.72 }}>
                        {opt.description}
                      </div>
                    )}
                  </button>
                );
              })}
            </div>
          )}
          {(q.allow_other || !q.options || q.options.length === 0) && (
            <input
              type={q.is_secret ? "password" : "text"}
              value={answers[q.id]?.[0] ?? ""}
              onChange={(e) => setAnswers((prev) => ({ ...prev, [q.id]: [e.target.value] }))}
              placeholder={q.is_secret ? "Enter secret value..." : "Or enter custom answer..."}
              className="h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
              style={{
                background: "var(--harn-canvas)",
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            />
          )}
        </div>
      ))}

      <div className="flex justify-end">
        <button
          type="button"
          disabled={submitting || Object.values(answers).every((values) => !values.some((v) => v.trim()))}
          onClick={() => void handleSubmitAnswers()}
          className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium disabled:opacity-45"
          style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
        >
          Submit answer
        </button>
      </div>
    </div>
  );
}
