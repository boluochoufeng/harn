import { useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Code2,
  ExternalLink,
  FileCode2,
  FileText,
  MessageSquareQuote,
  X,
} from "lucide-react";
import { InlineCodeText } from "@/components/ui/InlineCodeText";
import { formatDiffLineRange, formatDiffScopeLabel } from "@/lib/diffTarget";
import type { ComposerChip } from "@/state/types";
import type { StageDiffJumpInput } from "./ReportedEdits";

function AttachmentIcon({ kind }: { kind: ComposerChip["kind"] }) {
  switch (kind) {
    case "file":
      return <FileCode2 size={11.5} className="shrink-0" />;
    case "diff_note":
      return <FileText size={11.5} className="shrink-0" />;
    case "dom":
      return <Code2 size={11.5} className="shrink-0" />;
    case "quote":
      return <MessageSquareQuote size={11.5} className="shrink-0" />;
    case "paste":
      return <FileText size={11.5} className="shrink-0" />;
  }
}

export interface PromptAttachmentsProps {
  items: readonly ComposerChip[];
  /** Maximum visible capsules before collapsing overflow into `+N more` (spec §4.1: default 2). */
  maxVisible?: number;
  matchedIndex?: number;
  /** Enables remove button and in-place paste editing inside Composer. */
  editable?: boolean;
  turnKey?: string | null;
  turnIndex?: number | null;
  onRemove?: (id: string) => void;
  onUpdatePayload?: (id: string, nextPayload: string) => void;
  onJumpToDiff?: (req: StageDiffJumpInput) => void;
}

export function PromptAttachments({
  items,
  maxVisible = 2,
  matchedIndex,
  editable = false,
  turnKey,
  turnIndex,
  onRemove,
  onUpdatePayload,
  onJumpToDiff,
}: PromptAttachmentsProps) {
  const [showAll, setShowAll] = useState(false);
  const [expandedId, setExpandedId] = useState<string | null>(null);

  if (items.length === 0) return null;

  const match = matchedIndex === undefined ? undefined : items[matchedIndex];
  const visibleItems = showAll || match ? items : items.slice(0, maxVisible);
  const hiddenCount = Math.max(0, items.length - visibleItems.length);
  const expandedItem = match ?? items.find((it) => it.id === expandedId);

  const handleOpenDiff = (item: ComposerChip) => {
    if (!onJumpToDiff) return;
    if (item.kind === "diff_note" && item.diffNote && item.filePath) {
      const ref = item.diffNote;
      const evidence =
        ref.anchor && ref.anchor.target_lines?.length
          ? {
              targetLines: ref.anchor.target_lines,
              beforeContext: ref.anchor.before_context ?? [],
              afterContext: ref.anchor.after_context ?? [],
            }
          : undefined;
      onJumpToDiff({
        lineTarget: {
          scope: ref.scope,
          filePath: item.filePath,
          side: ref.side,
          startLine: ref.start_line,
          endLine: ref.end_line,
          hunkFingerprint: ref.hunk_fingerprint,
          evidence,
          annotationId: ref.annotation_id,
          sourceLabel: `${item.filePath} ${formatDiffLineRange(ref.side, ref.start_line, ref.end_line)}`,
          historicalNote: item.payload,
        },
        switchScope: true,
        turnKey,
        turnIndex,
        sourceLabel: item.label,
      });
      return;
    }

    onJumpToDiff({
      target: item.filePath,
      turnKey,
      turnIndex,
      sourceLabel: item.filePath ?? item.label,
    });
  };

  const expandedDiffNote = expandedItem?.kind === "diff_note" ? expandedItem.diffNote : undefined;
  const expandedExcerptLines = expandedDiffNote?.anchor?.target_lines ?? [];

  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex flex-wrap items-center gap-1.5">
        {visibleItems.map((item) => {
          const isExpanded = expandedItem?.id === item.id;
          return (
            <div
              key={item.id}
              className="harn-mono inline-flex h-6 max-w-full items-center gap-1 rounded-[6px] px-1.5 text-[11.5px] transition-[background-color,border-color] duration-100"
              style={{
                background: isExpanded ? "var(--harn-active)" : "var(--harn-elevated-2)",
                border: `1px solid ${isExpanded ? "var(--harn-border-strong)" : "var(--harn-border)"}`,
                color: "var(--harn-fg-2)",
              }}
            >
              <button
                type="button"
                onClick={() => setExpandedId((cur) => (cur === item.id ? null : item.id))}
                aria-expanded={isExpanded}
                title={item.filePath ? `${item.filePath} · ${item.label}` : `Inspect ${item.label}`}
                className="inline-flex min-w-0 cursor-pointer items-center gap-1.5 text-left"
              >
                <AttachmentIcon kind={item.kind} />
                <span className="max-w-[220px] truncate">{item.label}</span>
                {isExpanded ? <ChevronDown size={11} /> : <ChevronRight size={11} />}
              </button>

              {editable && onRemove && (
                <button
                  type="button"
                  onClick={() => {
                    if (expandedId === item.id) setExpandedId(null);
                    onRemove(item.id);
                  }}
                  aria-label={`Remove ${item.label}`}
                  className="ml-0.5 inline-flex h-4 w-4 cursor-pointer items-center justify-center rounded-[3px] hover:bg-[var(--harn-hover)]"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  <X size={10.5} />
                </button>
              )}
            </div>
          );
        })}

        {hiddenCount > 0 && (
          <button
            type="button"
            onClick={() => setShowAll(true)}
            className="harn-mono inline-flex h-6 cursor-pointer items-center rounded-[6px] px-2 text-[11px] hover:bg-[var(--harn-hover)]"
            style={{
              border: "1px solid var(--harn-border)",
              color: "var(--harn-fg-muted)",
            }}
          >
            +{hiddenCount} more
          </button>
        )}

        {showAll && items.length > maxVisible && (
          <button
            type="button"
            onClick={() => setShowAll(false)}
            className="inline-flex h-6 cursor-pointer items-center rounded-[6px] px-1.5 text-[11px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            Show less
          </button>
        )}
      </div>

      {expandedItem && (
        <div
          data-search-prompt={match ? "" : undefined}
          className="flex flex-col gap-1.5 rounded-[7px] p-2.5 text-[12px]"
          style={{
            background: "var(--harn-code-bg)",
            border: "1px solid var(--harn-border)",
            color: "var(--harn-fg-2)",
          }}
        >
          <div className="flex items-center justify-between gap-2">
            <div className="harn-mono flex min-w-0 flex-wrap items-center gap-1.5 text-[11.5px]">
              <span className="truncate font-medium" style={{ color: "var(--harn-fg)" }}>
                {expandedDiffNote && expandedItem.filePath ? expandedItem.filePath : expandedItem.label}
              </span>
              {expandedDiffNote && (
                <>
                  <span
                    className="rounded-[4px] px-1 py-0.5 text-[10.5px]"
                    style={{
                      background:
                        expandedDiffNote.side === "old"
                          ? "var(--harn-diff-del-bg)"
                          : "var(--harn-diff-add-bg)",
                      color:
                        expandedDiffNote.side === "old"
                          ? "var(--harn-diff-del-fg)"
                          : "var(--harn-diff-add-fg)",
                    }}
                  >
                    {formatDiffLineRange(
                      expandedDiffNote.side,
                      expandedDiffNote.start_line,
                      expandedDiffNote.end_line,
                    )}
                  </span>
                  <span className="text-[10.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                    {formatDiffScopeLabel(expandedDiffNote.scope)}
                  </span>
                </>
              )}
              {expandedItem.kind === "file" && (
                <span className="font-normal" style={{ color: "var(--harn-fg-muted)" }}>
                  Path only
                </span>
              )}
            </div>
            <div className="flex shrink-0 items-center gap-1.5">
              {(expandedItem.kind === "file" || expandedItem.kind === "diff_note") &&
                onJumpToDiff &&
                expandedItem.filePath && (
                  <button
                    type="button"
                    onClick={() => handleOpenDiff(expandedItem)}
                    className="inline-flex h-5 cursor-pointer items-center gap-1 rounded-[4px] px-1.5 text-[11px] hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg-2)" }}
                  >
                    <span>Open Diff</span>
                    <ExternalLink size={10} />
                  </button>
                )}
              <button
                type="button"
                onClick={() => setExpandedId(null)}
                aria-label="Close attachment preview"
                className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <X size={11} />
              </button>
            </div>
          </div>

          {editable && expandedItem.kind === "paste" && onUpdatePayload ? (
            <textarea
              value={expandedItem.payload}
              onChange={(e) => onUpdatePayload(expandedItem.id, e.target.value)}
              rows={Math.min(10, Math.max(4, expandedItem.payload.split("\n").length))}
              aria-label={`Edit ${expandedItem.label}`}
              className="harn-mono harn-scroll w-full resize-y rounded-[5px] p-2 text-[11.5px] leading-[1.5] outline-none"
              style={{
                background: "var(--harn-canvas)",
                border: "1px solid var(--harn-border)",
                color: "var(--harn-fg)",
              }}
            />
          ) : expandedDiffNote ? (
            <div className="flex flex-col gap-2">
              {expandedExcerptLines.length > 0 && (
                <pre
                  className="harn-mono harn-scroll m-0 max-h-[140px] overflow-auto rounded-[5px] px-2 py-1.5 text-[11.5px] leading-[1.5]"
                  style={{
                    background:
                      expandedDiffNote.side === "old"
                        ? "var(--harn-diff-del-bg)"
                        : "var(--harn-canvas)",
                    border: "1px solid var(--harn-border-subtle)",
                    color:
                      expandedDiffNote.side === "old"
                        ? "var(--harn-diff-del-fg)"
                        : "var(--harn-fg-2)",
                  }}
                >
                  {expandedDiffNote.side === "old"
                    ? expandedExcerptLines.map((line) => `-${line}`).join("\n")
                    : expandedExcerptLines.join("\n")}
                </pre>
              )}
              {expandedItem.payload.length > 0 && (
                <div className="whitespace-pre-wrap text-[12.5px] leading-[1.5]" style={{ color: "var(--harn-fg)" }}>
                  <InlineCodeText text={expandedItem.payload} compact />
                </div>
              )}
            </div>
          ) : (
            <pre className="harn-mono harn-scroll m-0 max-h-[180px] overflow-auto whitespace-pre-wrap text-[11.5px] leading-[1.5]">
              {expandedItem.payload}
            </pre>
          )}
        </div>
      )}
    </div>
  );
}
