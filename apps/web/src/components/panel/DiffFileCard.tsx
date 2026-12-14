import { ChevronDown, ChevronRight, ExternalLink } from "lucide-react";
import type { DiffAnnotation, DiffHunk, DiffSide, FileDiff } from "@/generated/protocol";
import { getDiffLineKey, type DiffTargetResolution } from "@/lib/diffTarget";
import { AnnotationCard, type AnnotationCardProps } from "./AnnotationCard";
import {
  fileStatusStyle,
  getFileAnchorPath,
  getFileDisplayPath,
  type WorkspaceNoteDraft,
} from "./diffAnchorUtils";

interface DiffFileCardProps {
  file: FileDiff;
  fileKey: string;
  targetRef?: React.Ref<HTMLDivElement>;
  collapsed: boolean;
  lineResolution: DiffTargetResolution | null;
  fileNotes: readonly DiffAnnotation[];
  annotationProps: (note: DiffAnnotation) => AnnotationCardProps;
  fileDraft: WorkspaceNoteDraft | null;
  isActiveDraftStale: boolean;
  savingDraft: boolean;
  diffRefreshing: boolean;
  onToggle: (fileKey: string) => void;
  onOpenEditor: (path: string) => void;
  onLineClick: (
    event: React.MouseEvent,
    file: FileDiff,
    hunk: DiffHunk,
    hunkIndex: number,
    side: DiffSide,
    lineNumber: number,
  ) => void;
  onDraftChange: (body: string) => void;
  onCancelDraft: () => void;
  onSaveDraft: () => Promise<void>;
}

export function DiffFileCard({
  file,
  fileKey,
  targetRef,
  collapsed,
  lineResolution,
  fileNotes,
  annotationProps,
  fileDraft,
  isActiveDraftStale,
  savingDraft,
  diffRefreshing,
  onToggle,
  onOpenEditor,
  onLineClick,
  onDraftChange,
  onCancelDraft,
  onSaveDraft,
}: DiffFileCardProps) {
  const displayPath = getFileDisplayPath(file);
  const editorTargetPath = file.new_path ?? file.old_path ?? displayPath;
  const statusStyle = fileStatusStyle(file.status);

  return (
    <div
      ref={targetRef}
      data-diff-file-key={fileKey}
      data-file-status={file.status}
      className="shrink-0 overflow-hidden rounded-[9px]"
      style={{
        background: "var(--harn-code-bg)",
        border: "1px solid var(--harn-border)",
      }}
    >
      <div
        className="harn-mono flex items-center justify-between gap-2 px-2.5 py-2 text-[12px]"
        style={{
          background: "var(--harn-elevated)",
          borderBottom: collapsed ? undefined : "1px solid var(--harn-border)",
        }}
      >
        <button
          type="button"
          onClick={() => onToggle(fileKey)}
          aria-expanded={!collapsed}
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left"
        >
          <span className="shrink-0" style={{ color: "var(--harn-fg-muted)" }}>
            {collapsed ? <ChevronRight size={12.5} /> : <ChevronDown size={12.5} />}
          </span>
          <span
            className="shrink-0 rounded-[4px] px-1 py-0.5 text-[10px] font-medium"
            style={{ background: statusStyle.bg, color: statusStyle.fg }}
          >
            {file.status}
          </span>
          <span className="truncate" style={{ color: "var(--harn-fg)" }}>
            {displayPath}
          </span>
        </button>

        <div className="flex shrink-0 items-center gap-2">
          {!file.is_binary && (file.additions > 0 || file.deletions > 0) && (
            <span>
              <span style={{ color: "var(--harn-diff-add-fg)" }}>+{file.additions}</span>{" "}
              <span style={{ color: "var(--harn-diff-del-fg)" }}>-{file.deletions}</span>
            </span>
          )}
          <button
            type="button"
            onClick={() => onOpenEditor(editorTargetPath)}
            aria-label={`Open ${editorTargetPath} in $EDITOR`}
            className="cursor-pointer hover:opacity-100"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <ExternalLink size={12} />
          </button>
        </div>
      </div>

      {!collapsed && (
        <>
          {file.is_binary ? (
            <div
              className="px-3 py-2.5 text-[12px]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              Binary file diff is not displayed.
            </div>
          ) : file.is_truncated ? (
            <div
              className="px-3 py-2.5 text-[12px]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              File diff truncated due to size limits.
            </div>
          ) : file.hunks.length === 0 ? (
            <div
              className="px-3 py-2.5 text-[12px]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              {file.status === "renamed"
                ? "Renamed without textual changes."
                : "No textual hunks."}
            </div>
          ) : (
            <div className="harn-scroll overflow-x-auto">
              {file.hunks.map((hunk, hunkIdx) => (
                <div key={`${fileKey}_hunk_${hunkIdx}_${hunk.hunk_fingerprint}`}>
                  <div
                    className="harn-mono px-3 py-1 text-[11px]"
                    style={{
                      background: "var(--harn-elevated)",
                      color: "var(--harn-fg-muted)",
                      borderTop: hunkIdx > 0 ? "1px solid var(--harn-border-subtle)" : undefined,
                      borderBottom: "1px solid var(--harn-border-subtle)",
                    }}
                  >
                    {hunk.header}
                  </div>

                  <div className="py-1">
                    {hunk.lines.map((line, lineIdx) => {
                      const lineKey = getDiffLineKey(fileKey, hunkIdx, lineIdx);
                      const isTargetLine = Boolean(
                        lineResolution?.status === "resolved" &&
                          lineResolution.matchedLineKeys.has(lineKey),
                      );
                      const isSelected = Boolean(
                        fileDraft &&
                          !isActiveDraftStale &&
                          ((fileDraft.anchor.side === "old" &&
                            line.kind === "deleted" &&
                            line.old_line != null &&
                            fileDraft.anchor.hunkFingerprint === hunk.hunk_fingerprint &&
                            line.old_line >= fileDraft.anchor.startLine &&
                            line.old_line <= fileDraft.anchor.endLine) ||
                            (fileDraft.anchor.side === "new" &&
                              line.kind !== "deleted" &&
                              line.new_line != null &&
                              line.new_line >= fileDraft.anchor.startLine &&
                              line.new_line <= fileDraft.anchor.endLine)),
                      );

                      const rowBg = isSelected
                        ? "var(--harn-running-bg)"
                        : line.kind === "added"
                          ? "var(--harn-diff-add-bg)"
                          : line.kind === "deleted"
                            ? "var(--harn-diff-del-bg)"
                            : "transparent";
                      const rowFg =
                        line.kind === "added"
                          ? "var(--harn-diff-add-fg)"
                          : line.kind === "deleted"
                            ? "var(--harn-diff-del-fg)"
                            : "var(--harn-fg-2)";

                      return (
                        <div
                          key={lineKey}
                          data-diff-line-key={lineKey}
                          data-diff-target-line={isTargetLine ? "true" : undefined}
                          data-diff-target-side={
                            isTargetLine && lineResolution?.status === "resolved"
                              ? lineResolution.side
                              : undefined
                          }
                          className="harn-mono flex min-w-max pr-4 text-[12px] leading-[1.6]"
                          style={{ background: rowBg, color: rowFg }}
                        >
                          {line.kind === "deleted" && line.old_line != null ? (
                            <button
                              type="button"
                              onClick={(e) =>
                                onLineClick(e, file, hunk, hunkIdx, "old", line.old_line!)
                              }
                              aria-label={`Annotate ${getFileAnchorPath(file, "old")} old line ${line.old_line}`}
                              className="w-9 shrink-0 cursor-pointer pr-1.5 text-right select-none hover:bg-[var(--harn-hover)] hover:font-semibold"
                              style={{ color: "var(--harn-fg-muted)" }}
                            >
                              {line.old_line}
                            </button>
                          ) : (
                            <span
                              className="w-9 shrink-0 pr-1.5 text-right select-none opacity-55"
                              style={{ color: "var(--harn-fg-muted)" }}
                            >
                              {line.old_line ?? ""}
                            </span>
                          )}

                          {line.kind !== "deleted" && line.new_line != null ? (
                            <button
                              type="button"
                              onClick={(e) =>
                                onLineClick(e, file, hunk, hunkIdx, "new", line.new_line!)
                              }
                              aria-label={`Annotate ${getFileAnchorPath(file, "new")} new line ${line.new_line}`}
                              className="w-9 shrink-0 cursor-pointer pr-2 text-right select-none hover:bg-[var(--harn-hover)] hover:font-semibold"
                              style={{ color: "var(--harn-fg-muted)" }}
                            >
                              {line.new_line}
                            </button>
                          ) : (
                            <span
                              className="w-9 shrink-0 pr-2 select-none"
                              aria-hidden="true"
                            />
                          )}

                          <span className="whitespace-pre">
                            {line.kind === "added"
                              ? "+"
                              : line.kind === "deleted"
                                ? "-"
                                : " "}
                            {line.content}
                          </span>
                        </div>
                      );
                    })}
                  </div>
                </div>
              ))}
            </div>
          )}

          {fileNotes.length > 0 && (
            <div className="flex flex-col gap-1.5 px-2.5 pb-2.5 pt-1">
              {fileNotes.map((note) => (
                <AnnotationCard key={note.id} {...annotationProps(note)} />
              ))}
            </div>
          )}

          {fileDraft && (
            <div
              className="mx-2.5 mb-2.5 flex flex-col gap-2 rounded-[7px] p-2.5"
              style={{
                background: "var(--harn-canvas)",
                border: `1px solid ${
                  isActiveDraftStale
                    ? "var(--harn-decision-bd)"
                    : "var(--harn-border-strong)"
                }`,
              }}
            >
              <div
                className="harn-mono flex items-center justify-between text-[11px]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                <span>
                  {fileDraft.anchor.side === "old" ? "Old" : "New"} L
                  {fileDraft.anchor.startLine}
                  {fileDraft.anchor.endLine !== fileDraft.anchor.startLine
                    ? `-${fileDraft.anchor.endLine}`
                    : ""}{" "}
                  · Shift+click for range
                </span>
              </div>
              {isActiveDraftStale && (
                <div
                  role="alert"
                  className="rounded-[6px] px-2 py-1.5 text-[11.5px]"
                  style={{
                    background: "var(--harn-decision-bg)",
                    border: "1px solid var(--harn-decision-bd)",
                    color: "var(--harn-decision-fg)",
                  }}
                >
                  Selected lines changed after diff refresh. Click a line to re-anchor this
                  draft, or cancel.
                </div>
              )}
              <textarea
                rows={2}
                value={fileDraft.body}
                disabled={savingDraft}
                onChange={(e) => onDraftChange(e.target.value)}
                onKeyDown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                    e.preventDefault();
                    void onSaveDraft();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    e.stopPropagation();
                    onCancelDraft();
                  }
                }}
                placeholder="Write Markdown review note..."
                className="w-full resize-none rounded-[6px] px-2.5 py-1.5 text-[12.5px] outline-none"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                  color: "var(--harn-fg)",
                }}
              />
              {fileDraft.error && (
                <div
                  role="alert"
                  className="text-[11.5px]"
                  style={{ color: "var(--harn-error-fg)" }}
                >
                  {fileDraft.error}
                </div>
              )}
              <div className="flex justify-end gap-1.5">
                <button
                  type="button"
                  disabled={savingDraft}
                  onClick={onCancelDraft}
                  className="h-6 cursor-pointer rounded-[5px] px-2 text-[12px] hover:bg-[var(--harn-hover)] disabled:opacity-50"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  disabled={
                    savingDraft ||
                    isActiveDraftStale ||
                    diffRefreshing ||
                    !fileDraft.body.trim()
                  }
                  onClick={() => void onSaveDraft()}
                  className="h-6 cursor-pointer rounded-[5px] px-2.5 text-[12px] font-medium disabled:cursor-not-allowed disabled:opacity-50"
                  style={{
                    background: "var(--harn-ink-bg)",
                    color: "var(--harn-ink-fg)",
                  }}
                >
                  {savingDraft ? "Saving..." : "Save note"}
                </button>
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
}
