//! Pending follow-ups for the active thread, in daemon execution order.

import { useState } from "react";
import { ArrowDown, ArrowUp, ChevronRight, Pause, Pencil, Play, X } from "lucide-react";
import type { QueueAction, ThreadId, ThreadQueue } from "@/generated/protocol";
import { parsePromptAttachments, serializeComposerPrompt, summarizePromptFirstLine } from "@/lib/promptAttachments";
import { useWorkbench } from "@/state/workbenchStore";

const actionClass = "inline-flex h-6 shrink-0 cursor-pointer items-center justify-center gap-1 rounded-md px-1.5 hover:bg-[var(--harn-hover)] hover:text-[var(--harn-fg)] disabled:pointer-events-none disabled:opacity-35";

export function QueueBand({ threadId, queue, readOnly, waitingForWorkers }: {
  threadId: ThreadId;
  queue: ThreadQueue;
  readOnly: boolean;
  waitingForWorkers: boolean;
}) {
  const { updateQueue } = useWorkbench();
  const [expanded, setExpanded] = useState(false);
  const [edit, setEdit] = useState<{ index: number; revision: number; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const { items, paused, revision } = queue;
  const disabled = readOnly || busy;
  const changed = edit && edit.revision !== revision;

  async function apply(action: QueueAction) {
    setBusy(true);
    try {
      if (await updateQueue(threadId, revision, action)) setEdit(null);
    } finally {
      setBusy(false);
    }
  }

  const editing = edit && !changed ? items[edit.index] : undefined;
  function saveEdit() {
    if (!editing || !edit) return;
    const context = editing.context && { ...editing.context, body_text: edit.text.trim() };
    const text = context
      ? serializeComposerPrompt(edit.text, parsePromptAttachments(editing.text, context).attachments)
      : edit.text;
    void apply({ kind: "edit", index: edit.index, text, context });
  }

  function actions(index: number) {
    return (
      <>
        <button type="button" className={actionClass} disabled={disabled || !!edit}
          aria-label={`Edit queued message ${index + 1}`} title="Edit"
          onClick={() => {
            setExpanded(true);
            setEdit({ index, revision, text: items[index]!.context?.body_text ?? items[index]!.text });
          }}>
          <Pencil size={13} />
        </button>
        <button type="button" className={actionClass} disabled={disabled || !!edit}
          aria-label={`Delete queued message ${index + 1}`} title="Delete"
          onClick={() => void apply({ kind: "remove", index })}>
          <X size={14} />
        </button>
      </>
    );
  }

  const label = `${paused ? "Queue paused" : waitingForWorkers ? "After workers" : "Next after this turn"} · ${items.length}`;
  return (
    <section aria-label="Queued messages" className="min-w-0 border-b border-[var(--harn-border)] text-[12px] text-[var(--harn-fg-muted)]">
      <div className="flex h-[27px] items-center">
        <button type="button" className="flex h-full min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left hover:text-[var(--harn-fg)]"
          aria-expanded={expanded} aria-label={label} onClick={() => setExpanded(!expanded)}>
          <ChevronRight size={14} className={expanded ? "shrink-0 rotate-90" : "shrink-0"} />
          <span className="shrink-0 font-medium text-[var(--harn-fg)]">{label}</span>
          {paused && waitingForWorkers && <span className="shrink-0">After workers</span>}
          {!expanded && <span className="ml-1 truncate">{summarizePromptFirstLine(items[0]!.text, "Attachment", 72, items[0]!.context)}</span>}
        </button>
        {!expanded && actions(0)}
        <button type="button" className={actionClass} disabled={disabled || !!edit}
          aria-label={paused ? "Resume queue" : "Pause queue"}
          title={paused ? "Resume queued messages" : "Pause queued messages without stopping this turn"}
          onClick={() => void apply({ kind: paused ? "resume" : "pause" })}>
          {paused ? <Play size={12} /> : <Pause size={12} />}
          {paused ? "Resume" : "Pause"}
        </button>
      </div>
      {expanded && (
        <div className="harn-scroll max-h-[min(220px,30vh)] overflow-y-auto">
          {items.map((item, index) => (
            <div key={index} className="flex min-h-7 items-center pl-1">
              <span className="w-4 shrink-0 tabular-nums">{index + 1}</span>
              <span className="min-w-0 flex-1 truncate text-[var(--harn-fg)]" title={item.text}>
                {summarizePromptFirstLine(item.text, "Attachment", 160, item.context)}
              </span>
              {([-1, 1] as const).map((offset) => (
                <button key={offset} type="button" className={actionClass}
                  disabled={disabled || !!edit || !items[index + offset]}
                  aria-label={`Move queued message ${index + 1} ${offset < 0 ? "up" : "down"}`}
                  onClick={() => void apply({ kind: "move", index, to: index + offset })}>
                  {offset < 0 ? <ArrowUp size={13} /> : <ArrowDown size={13} />}
                </button>
              ))}
              {actions(index)}
            </div>
          ))}
          {edit && (
            <div className="py-1">
              {editing?.context?.attachments.map((chip) => (
                <span key={chip.id} className="mr-1 inline-block max-w-full truncate">{chip.label}</span>
              ))}
              <textarea autoFocus rows={3} aria-label="Edit queued message" value={edit.text}
                disabled={disabled}
                className="harn-scroll w-full resize-y rounded-md outline-offset-[-2px] focus:outline-[var(--harn-border-strong)] bg-[var(--harn-elevated-2)] p-2 text-[13px] text-[var(--harn-fg)]"
                onChange={(event) => setEdit({ ...edit, text: event.target.value })}
                onKeyDown={(event) => {
                  if (event.key === "Escape" && !event.nativeEvent.isComposing) {
                    event.stopPropagation();
                    setEdit(null);
                  }
                }} />
              <div className="flex items-center justify-end gap-1">
                {changed && <span role="status">Queue changed. Copy your edit before closing.</span>}
                <button type="button" className={actionClass} onClick={() => setEdit(null)}>Cancel</button>
                <button type="button" className={actionClass} disabled={disabled || !!changed || (!edit.text.trim() && !editing?.context?.attachments.length)}
                  onClick={saveEdit}>
                  Save
                </button>
              </div>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
