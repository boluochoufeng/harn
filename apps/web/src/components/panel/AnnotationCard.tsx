import { useEffect, useState } from "react";
import { ArrowUpRight, Check, Pencil, RotateCcw, Trash2 } from "lucide-react";
import { InlineCodeText } from "@/components/ui/InlineCodeText";
import type { AnnotationId, AnnotationStatus, DiffAnnotation, DiffScope } from "@/generated/protocol";

export interface AnnotationCardProps {
  note: DiffAnnotation;
  currentScope: DiffScope;
  showFilePath?: boolean;
  sentThreadTitle?: string | null;
  canJumpToSentTurn?: boolean;
  highlighted?: boolean;
  busy?: boolean;
  onEditingChange?: (noteId: AnnotationId, editing: boolean) => void;
  onJumpToSentTurn?: (note: DiffAnnotation) => void;
  onLocateInDiff?: (note: DiffAnnotation) => void;
  onUpdateBody: (note: DiffAnnotation, nextBody: string) => Promise<void>;
  onUpdateStatus: (note: DiffAnnotation, nextStatus: AnnotationStatus) => Promise<void>;
  onDelete: (note: DiffAnnotation) => Promise<void>;
}

export function formatAnnotationLocation(note: DiffAnnotation): string {
  const sideLabel = note.side === "old" ? "Old" : "New";
  const lineRange =
    note.end_line !== note.start_line ? `${note.start_line}-${note.end_line}` : `${note.start_line}`;
  return `${sideLabel} L${lineRange}`;
}

export function AnnotationCard({
  note,
  currentScope,
  showFilePath = false,
  sentThreadTitle = null,
  canJumpToSentTurn = false,
  highlighted = false,
  busy = false,
  onEditingChange,
  onJumpToSentTurn,
  onLocateInDiff,
  onUpdateBody,
  onUpdateStatus,
  onDelete,
}: AnnotationCardProps) {
  const [editing, setEditing] = useState(false);
  const [editDraft, setEditDraft] = useState(note.body_md);
  const [editError, setEditError] = useState<string | null>(null);

  const isOpen = note.status === "open";
  const isEditing = editing && isOpen;
  const isSent = note.status === "sent";
  const isDetached = note.status === "detached";
  const isResolved = note.status === "resolved";
  const showJumpToSentTurn = Boolean(
    canJumpToSentTurn &&
      onJumpToSentTurn &&
      (isSent || isResolved) &&
      note.sent_thread_id &&
      note.sent_turn_id,
  );
  const locationLabel = formatAnnotationLocation(note);
  const noteTargetLabel = `${note.file_path} ${locationLabel}`;

  useEffect(() => {
    if (!isOpen && editing) {
      setEditing(false);
      setEditError(null);
    }
  }, [isOpen, editing]);

  useEffect(() => {
    onEditingChange?.(note.id, isEditing);
  }, [note.id, isEditing, onEditingChange]);

  useEffect(() => {
    return () => {
      onEditingChange?.(note.id, false);
    };
  }, [note.id, onEditingChange]);

  const startEdit = () => {
    setEditDraft(note.body_md);
    setEditError(null);
    setEditing(true);
  };

  const cancelEdit = () => {
    setEditing(false);
    setEditError(null);
    setEditDraft(note.body_md);
  };

  const saveEdit = async () => {
    const trimmed = editDraft.trim();
    if (!trimmed) {
      setEditError("Review note cannot be empty.");
      return;
    }
    setEditError(null);
    try {
      await onUpdateBody(note, trimmed);
      setEditing(false);
    } catch (err) {
      setEditError(err instanceof Error ? err.message : "Failed to update review note");
    }
  };

  const statusTone = isDetached
    ? "var(--harn-decision-fg)"
    : isSent
      ? "var(--harn-running-fg)"
      : isResolved
        ? "var(--harn-ready-fg)"
        : "var(--harn-fg-muted)";

  return (
    <div
      data-annotation-id={note.id}
      data-annotation-status={note.status}
      className="rounded-[7px] px-2.5 py-2 text-[12.5px]"
      style={{
        background: highlighted ? "var(--harn-decision-bg)" : "var(--harn-canvas)",
        border: `1px solid ${
          highlighted ? "var(--harn-decision-bd)" : "var(--harn-border-strong)"
        }`,
        opacity: isResolved ? 0.72 : 1,
      }}
    >
      <div className="mb-1 flex items-center justify-between gap-2">
        <div
          className="harn-mono flex min-w-0 flex-wrap items-center gap-1.5 text-[11px]"
          style={{ color: "var(--harn-fg-muted)" }}
        >
          {showFilePath && (
            <span className="truncate font-medium" style={{ color: "var(--harn-fg-2)" }}>
              {note.file_path}
            </span>
          )}
          {onLocateInDiff ? (
            <button
              type="button"
              onClick={() => onLocateInDiff(note)}
              aria-label={`Locate ${noteTargetLabel} in Diff`}
              title="Locate in Diff"
              className="cursor-pointer rounded-[4px] px-1 py-0.5 text-[10.5px] transition-opacity hover:opacity-85"
              style={{
                background:
                  note.side === "old" ? "var(--harn-diff-del-bg)" : "var(--harn-diff-add-bg)",
                color: note.side === "old" ? "var(--harn-diff-del-fg)" : "var(--harn-diff-add-fg)",
              }}
            >
              {locationLabel}
            </button>
          ) : (
            <span
              className="rounded-[4px] px-1 py-0.5 text-[10.5px]"
              style={{
                background:
                  note.side === "old" ? "var(--harn-diff-del-bg)" : "var(--harn-diff-add-bg)",
                color: note.side === "old" ? "var(--harn-diff-del-fg)" : "var(--harn-diff-add-fg)",
              }}
            >
              {locationLabel}
            </span>
          )}
          <span style={{ color: statusTone }}>
            {isSent && sentThreadTitle ? `sent → ${sentThreadTitle}` : note.status}
          </span>
          {note.scope !== currentScope && (
            <span>· {note.scope === "against_base" ? "against base" : "working tree"}</span>
          )}
        </div>

        {!isEditing && (
          <div className="flex shrink-0 items-center gap-0.5">
            {showJumpToSentTurn && (
              <button
                type="button"
                disabled={busy}
                onClick={() => onJumpToSentTurn!(note)}
                aria-label={
                  sentThreadTitle ? `View message in ${sentThreadTitle}` : "View message"
                }
                title={
                  sentThreadTitle
                    ? `Jump to sent message in ${sentThreadTitle}`
                    : "Jump to sent message"
                }
                className="inline-flex h-5 cursor-pointer items-center gap-0.5 rounded-[4px] px-1.5 text-[11px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                style={{ color: "var(--harn-running-fg)" }}
              >
                <span>View message</span>
                <ArrowUpRight size={10.5} />
              </button>
            )}
            {isOpen && (
              <button
                type="button"
                disabled={busy}
                onClick={startEdit}
                aria-label={`Edit note ${noteTargetLabel}`}
                className="inline-flex h-5 cursor-pointer items-center gap-1 rounded-[4px] px-1.5 text-[11px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                style={{ color: "var(--harn-fg-2)" }}
              >
                <Pencil size={10.5} />
                <span>Edit</span>
              </button>
            )}

            {isResolved ? (
              <button
                type="button"
                disabled={busy}
                onClick={() => void onUpdateStatus(note, "open")}
                aria-label={`Reopen note ${noteTargetLabel}`}
                className="inline-flex h-5 cursor-pointer items-center gap-1 rounded-[4px] px-1.5 text-[11px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                style={{ color: "var(--harn-fg-2)" }}
              >
                <RotateCcw size={10.5} />
                <span>Reopen</span>
              </button>
            ) : (
              <button
                type="button"
                disabled={busy}
                onClick={() => void onUpdateStatus(note, "resolved")}
                aria-label={`Resolve note ${noteTargetLabel}`}
                className="inline-flex h-5 cursor-pointer items-center gap-1 rounded-[4px] px-1.5 text-[11px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                style={{ color: "var(--harn-fg-2)" }}
              >
                <Check size={10.5} />
                <span>Resolve</span>
              </button>
            )}

            <button
              type="button"
              disabled={busy}
              onClick={() => void onDelete(note)}
              aria-label={`Delete note ${noteTargetLabel}`}
              className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[4px] text-[var(--harn-fg-muted)] hover:bg-[var(--harn-error-bg)] hover:text-[var(--harn-error-fg)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              <Trash2 size={10.5} />
            </button>
          </div>
        )}
      </div>

      {isEditing ? (
        <div className="flex flex-col gap-1.5">
          <textarea
            rows={2}
            value={editDraft}
            disabled={busy}
            aria-label={`Edit note body ${noteTargetLabel}`}
            onChange={(e) => setEditDraft(e.target.value)}
            onKeyDown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                void saveEdit();
              } else if (e.key === "Escape") {
                e.preventDefault();
                e.stopPropagation();
                cancelEdit();
              }
            }}
            className="w-full resize-none rounded-[6px] px-2 py-1.5 text-[12.5px] outline-none"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border)",
              color: "var(--harn-fg)",
            }}
          />
          {editError && (
            <div role="alert" className="text-[11.5px]" style={{ color: "var(--harn-error-fg)" }}>
              {editError}
            </div>
          )}
          <div className="flex justify-end gap-1.5">
            <button
              type="button"
              disabled={busy}
              onClick={cancelEdit}
              className="h-6 cursor-pointer rounded-[5px] px-2 text-[11.5px] hover:bg-[var(--harn-hover)] disabled:opacity-50"
              style={{ color: "var(--harn-fg-2)" }}
            >
              Cancel
            </button>
            <button
              type="button"
              disabled={busy || !editDraft.trim()}
              onClick={() => void saveEdit()}
              className="h-6 cursor-pointer rounded-[5px] px-2.5 text-[11.5px] font-medium disabled:cursor-not-allowed disabled:opacity-50"
              style={{
                background: "var(--harn-ink-bg)",
                color: "var(--harn-ink-fg)",
              }}
            >
              Save
            </button>
          </div>
        </div>
      ) : (
        <div style={{ color: "var(--harn-fg)" }}>
          <InlineCodeText text={note.body_md} compact />
        </div>
      )}
    </div>
  );
}
