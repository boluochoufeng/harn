import { useMemo, useState } from "react";
import { ArrowUpRight, ChevronDown, ChevronRight, ChevronUp } from "lucide-react";
import type { DiffScope, FileChangeEntry } from "@/generated/protocol";
import { parseCapturedPatch, type CapturedLineJumpSpec } from "@/lib/capturedPatch";
import type { DiffLineTarget } from "@/lib/diffTarget";

/** Maximum file rows shown in the card before collapsing the rest behind an overflow toggle. */
const MAX_VISIBLE_FILES = 5;

type EditStatusBadge = "A" | "M" | "D" | "R" | "·";

export interface StageDiffJumpInput {
  paths?: string[];
  target?: string;
  lineTarget?: Omit<DiffLineTarget, "workspaceId" | "scope"> & { scope?: DiffScope };
  switchScope?: boolean;
  turnKey?: string | null;
  turnIndex?: number | null;
  sourceLabel?: string;
}

interface CollectedPatchEntry {
  entry: FileChangeEntry;
  oldPath: string;
  newPath: string;
}

interface CollectedFileEdits {
  status: EditStatusBadge;
  add: number;
  del: number;
  oldPath: string;
  newPath: string;
  patches: CollectedPatchEntry[];
}

function editStatusStyle(status: EditStatusBadge): { bg: string; fg: string; label: string } {
  switch (status) {
    case "A":
      return { bg: "var(--harn-diff-add-bg)", fg: "var(--harn-diff-add-fg)", label: "Added" };
    case "D":
      return { bg: "var(--harn-diff-del-bg)", fg: "var(--harn-diff-del-fg)", label: "Deleted" };
    case "R":
      return { bg: "var(--harn-running-bg)", fg: "var(--harn-running-fg)", label: "Renamed" };
    case "M":
      return { bg: "var(--harn-hover)", fg: "var(--harn-fg-2)", label: "Modified" };
    case "·":
      return { bg: "var(--harn-hover)", fg: "var(--harn-fg-muted)", label: "Changed" };
  }
}

function splitRelativePath(path: string): { fileName: string; dirPath: string } {
  const cleaned = path.replace(/\/+$/, "");
  const slashIdx = cleaned.lastIndexOf("/");
  if (slashIdx < 0) {
    return { fileName: cleaned || path, dirPath: "" };
  }
  return {
    fileName: cleaned.slice(slashIdx + 1),
    dirPath: cleaned.slice(0, slashIdx),
  };
}

function formatEditRowPath(file: CollectedFileEdits): {
  primary: string;
  secondary: string;
  fullLabel: string;
} {
  const newParts = splitRelativePath(file.newPath);
  if (file.oldPath === file.newPath) {
    return {
      primary: newParts.fileName,
      secondary: newParts.dirPath,
      fullLabel: file.newPath,
    };
  }
  const oldParts = splitRelativePath(file.oldPath);
  const fullLabel = `${file.oldPath} → ${file.newPath}`;
  if (oldParts.dirPath === newParts.dirPath) {
    return {
      primary: `${oldParts.fileName} → ${newParts.fileName}`,
      secondary: newParts.dirPath,
      fullLabel,
    };
  }
  if (oldParts.fileName === newParts.fileName) {
    return {
      primary: newParts.fileName,
      secondary: `${oldParts.dirPath || "."} → ${newParts.dirPath || "."}`,
      fullLabel,
    };
  }
  return {
    primary: newParts.fileName,
    secondary: `${newParts.dirPath ? `${newParts.dirPath} ` : ""}← ${file.oldPath}`,
    fullLabel,
  };
}

function collectEdits(changes: FileChangeEntry[], root: string) {
  const files = new Map<string, CollectedFileEdits>();
  const paths = new Set<string>();
  const prefix = root ? root.replace(/\/$/, "") + "/" : "";
  const relative = (p: string) =>
    prefix && p.startsWith(prefix) ? p.slice(prefix.length) : p.replace(/^\.\//, "");
  for (const entry of changes) {
    const { change, diff } = entry;
    const moved = change.kind === "update" && change.move_path ? change.move_path : undefined;
    const oldPath = relative(entry.path);
    const newPath = relative(moved || entry.path);
    paths.add(oldPath);
    paths.add(newPath);
    const status: EditStatusBadge = moved
      ? "R"
      : ({ create: "A", update: "M", delete: "D", other: "·" } as const)[change.kind];
    const file = files.get(newPath) ?? {
      status,
      add: 0,
      del: 0,
      oldPath,
      newPath,
      patches: [],
    };
    if (status !== "M") file.status = status;
    file.patches.push({ entry, oldPath, newPath });
    let inHunk = false;
    for (const line of diff?.split("\n") ?? []) {
      if (line.startsWith("@@")) inHunk = true;
      if (!inHunk && (line.startsWith("+++ ") || line.startsWith("--- "))) continue;
      if (line.startsWith("+")) file.add++;
      if (line.startsWith("-")) file.del++;
    }
    files.set(newPath, file);
  }
  let totalAdd = 0;
  let totalDel = 0;
  for (const file of files.values()) {
    totalAdd += file.add;
    totalDel += file.del;
  }
  return { files, paths: [...paths], totalAdd, totalDel };
}

export function ReportedEdits({
  changes,
  root,
  turnKey,
  turnIndex,
  onJumpToDiff,
}: {
  changes: FileChangeEntry[];
  root: string;
  turnKey?: string;
  turnIndex?: number;
  onJumpToDiff: (req: StageDiffJumpInput) => void;
}) {
  const [cardOpen, setCardOpen] = useState(true);
  const [expandedFiles, setExpandedFiles] = useState<Record<string, boolean>>({});
  const [showAllFiles, setShowAllFiles] = useState(false);
  const { files, paths, totalAdd, totalDel } = useMemo(
    () => collectEdits(changes, root),
    [changes, root],
  );
  const parsedByPath = useMemo(() => {
    const map = new Map<string, ReturnType<typeof parseCapturedPatch>[]>();
    for (const [path, file] of files) {
      map.set(
        path,
        file.patches.map(({ entry, oldPath, newPath }) =>
          parseCapturedPatch(entry.diff, { oldPath, newPath }),
        ),
      );
    }
    return map;
  }, [files]);

  if (!files.size) return null;

  const fileEntries = [...files];
  const visibleFiles = showAllFiles ? fileEntries : fileEntries.slice(0, MAX_VISIBLE_FILES);
  const hiddenCount = Math.max(0, fileEntries.length - visibleFiles.length);
  const summaryLabel = `Edited ${fileEntries.length} ${fileEntries.length === 1 ? "file" : "files"}`;

  const toggleFile = (path: string) => {
    setExpandedFiles((prev) => ({ ...prev, [path]: !prev[path] }));
  };

  const jumpToLineTarget = (spec: CapturedLineJumpSpec, sourceLabel: string) => {
    onJumpToDiff({
      paths,
      lineTarget: {
        filePath: spec.filePath,
        alternateFilePath: spec.alternateFilePath,
        side: spec.side,
        startLine: spec.startLine,
        endLine: spec.endLine,
        evidence: spec.evidence,
        sourceLabel,
      },
      turnKey,
      turnIndex,
      sourceLabel,
    });
  };

  return (
    <section
      aria-label="Turn edits"
      className="overflow-hidden rounded-[9px] border border-[var(--harn-border)] text-[12px] text-[var(--harn-fg-2)]"
      style={{ background: "var(--harn-canvas)" }}
    >
      <div
        className={`flex items-center justify-between gap-2 px-3 py-2 ${cardOpen ? "border-b border-[var(--harn-border)]" : ""}`}
        style={{ background: "var(--harn-elevated)" }}
      >
        <button
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left"
          type="button"
          aria-expanded={cardOpen}
          onClick={() => setCardOpen((v) => !v)}
        >
          {cardOpen ? (
            <ChevronDown size={13} className="shrink-0" style={{ color: "var(--harn-fg-muted)" }} />
          ) : (
            <ChevronRight size={13} className="shrink-0" style={{ color: "var(--harn-fg-muted)" }} />
          )}
          <span className="shrink-0 font-medium" style={{ color: "var(--harn-fg)" }}>
            {summaryLabel}
          </span>
          {(totalAdd > 0 || totalDel > 0) && (
            <span className="harn-mono inline-flex shrink-0 items-center gap-1.5 text-[11.5px]">
              {totalAdd > 0 && (
                <span style={{ color: "var(--harn-diff-add-fg)" }}>+{totalAdd}</span>
              )}
              {totalDel > 0 && (
                <span style={{ color: "var(--harn-diff-del-fg)" }}>−{totalDel}</span>
              )}
            </span>
          )}
        </button>
        <button
          type="button"
          title="Review these files in Diff pane"
          className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] font-medium transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)]"
          style={{ color: "var(--harn-fg-2)" }}
          onClick={() =>
            onJumpToDiff({
              paths,
              turnKey,
              turnIndex,
              sourceLabel: summaryLabel,
            })
          }
        >
          <span>Review</span>
          <ArrowUpRight size={12} />
        </button>
      </div>

      {cardOpen && (
        <>
          <div className="divide-y divide-[var(--harn-border-subtle)]">
            {visibleFiles.map(([path, file]) => {
              const statusStyle = editStatusStyle(file.status);
              const { primary, secondary, fullLabel } = formatEditRowPath(file);
              const isFileOpen = Boolean(expandedFiles[path]);
              const parsedPatches = parsedByPath.get(path) ?? [];
              const displayHeader =
                file.oldPath !== file.newPath ? `${file.oldPath} → ${file.newPath}` : path;

              return (
                <div key={path}>
                  <div className="group/file flex min-w-0 items-center transition-[background-color] duration-100 hover:bg-[var(--harn-hover)]">
                    <button
                      type="button"
                      aria-expanded={isFileOpen}
                      title={fullLabel}
                      onClick={() => toggleFile(path)}
                      className="flex min-w-0 flex-1 cursor-pointer items-center justify-between gap-3 py-1.5 pl-3 pr-1.5 text-left"
                    >
                      <span className="flex min-w-0 flex-1 items-center gap-2">
                        {isFileOpen ? (
                          <ChevronDown
                            size={12}
                            className="shrink-0"
                            style={{ color: "var(--harn-fg-muted)" }}
                          />
                        ) : (
                          <ChevronRight
                            size={12}
                            className="shrink-0"
                            style={{ color: "var(--harn-fg-muted)" }}
                          />
                        )}
                        <span
                          className="harn-mono inline-flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-[4px] text-[10.5px] font-semibold"
                          style={{ background: statusStyle.bg, color: statusStyle.fg }}
                          title={statusStyle.label}
                        >
                          {file.status}
                        </span>
                        <span className="flex min-w-0 flex-1 items-baseline gap-2">
                          <span
                            className={`harn-mono truncate text-[12px] font-medium ${secondary ? "max-w-[65%] shrink-0" : "min-w-0"}`}
                            style={{ color: "var(--harn-fg)" }}
                          >
                            {primary}
                          </span>
                          {secondary && (
                            <span
                              className="harn-mono min-w-0 flex-1 truncate text-[11.5px]"
                              style={{ color: "var(--harn-fg-muted)" }}
                            >
                              {secondary}
                            </span>
                          )}
                        </span>
                      </span>
                      {(file.add > 0 || file.del > 0) && (
                        <span className="harn-mono flex shrink-0 items-center gap-1.5 text-[11.5px]">
                          {file.add > 0 && (
                            <span style={{ color: "var(--harn-diff-add-fg)" }}>+{file.add}</span>
                          )}
                          {file.del > 0 && (
                            <span style={{ color: "var(--harn-diff-del-fg)" }}>−{file.del}</span>
                          )}
                        </span>
                      )}
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        onJumpToDiff({
                          target: path,
                          paths,
                          turnKey,
                          turnIndex,
                          sourceLabel: fullLabel,
                        })
                      }
                      aria-label={`Open ${fullLabel} in Diff`}
                      title={`Open ${fullLabel} in Diff`}
                      className="mr-1.5 inline-flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[5px] opacity-60 transition-[background-color,color,opacity] duration-100 hover:bg-[var(--harn-active)] hover:text-[var(--harn-fg)] group-hover/file:opacity-100 group-focus-within/file:opacity-100"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      <ArrowUpRight size={12.5} />
                    </button>
                  </div>

                  {isFileOpen && (
                    <div className="harn-scroll max-h-72 overflow-auto border-t border-[var(--harn-border-subtle)] bg-[var(--harn-code-bg)] px-3 py-2">
                      {file.patches.map((patchEntry, patchIdx) => {
                        const parsed = parsedPatches[patchIdx];
                        if (!parsed || !parsed.hasReliableCoords) {
                          const rawDiff = patchEntry.entry.diff;
                          if (!rawDiff?.trim()) {
                            return (
                              <div
                                key={patchIdx}
                                className={
                                  patchIdx > 0
                                    ? "mt-2 border-t border-[var(--harn-border-subtle)] pt-1.5 text-[11.5px]"
                                    : "text-[11.5px]"
                                }
                                style={{ color: "var(--harn-fg-muted)" }}
                              >
                                No textual diff reported.
                              </div>
                            );
                          }
                          return (
                            <div
                              key={patchIdx}
                              className={`harn-mono min-w-max text-[11.5px] leading-[1.55] ${patchIdx > 0 ? "mt-2 border-t border-[var(--harn-border-subtle)] pt-1.5" : ""}`}
                            >
                              {rawDiff.split("\n").map((rawLine, lineIdx) => {
                                const isAdded =
                                  rawLine.startsWith("+") && !rawLine.startsWith("+++ ");
                                const isDeleted =
                                  rawLine.startsWith("-") && !rawLine.startsWith("--- ");
                                const lineBg = isAdded
                                  ? "var(--harn-diff-add-bg)"
                                  : isDeleted
                                    ? "var(--harn-diff-del-bg)"
                                    : "transparent";
                                const lineFg = isAdded
                                  ? "var(--harn-diff-add-fg)"
                                  : isDeleted
                                    ? "var(--harn-diff-del-fg)"
                                    : "var(--harn-fg-2)";
                                return (
                                  <div
                                    key={lineIdx}
                                    className="select-text whitespace-pre px-1.5"
                                    style={{ background: lineBg, color: lineFg }}
                                  >
                                    {rawLine || " "}
                                  </div>
                                );
                              })}
                            </div>
                          );
                        }

                        return (
                          <div
                            key={patchIdx}
                            className={
                              patchIdx > 0
                                ? "mt-2 border-t border-[var(--harn-border-subtle)] pt-1.5"
                                : ""
                            }
                          >
                            {parsed.preamble.length > 0 && (
                              <pre
                                className="harn-mono m-0 select-text whitespace-pre text-[11.5px]"
                                style={{ color: "var(--harn-fg-muted)" }}
                              >
                                {parsed.preamble.join("\n")}
                              </pre>
                            )}
                            {parsed.hunks.map((hunk, hunkIdx) => (
                              <div key={hunkIdx} className={hunkIdx > 0 ? "mt-1.5" : ""}>
                                <div
                                  className="harn-mono flex items-center justify-between gap-2 rounded-[4px] px-1.5 py-0.5 text-[11px]"
                                  style={{
                                    background: "var(--harn-elevated)",
                                    color: "var(--harn-fg-muted)",
                                  }}
                                >
                                  <span className="select-text truncate">{hunk.header}</span>
                                  {hunk.primaryTarget && (
                                    <button
                                      type="button"
                                      onClick={() =>
                                        jumpToLineTarget(
                                          hunk.primaryTarget!,
                                          `${displayHeader} ${hunk.header}`,
                                        )
                                      }
                                      aria-label={`Jump to ${hunk.primaryTarget.filePath} hunk ${hunk.header}`}
                                      className="inline-flex shrink-0 cursor-pointer items-center gap-0.5 rounded-[4px] px-1.5 py-0.5 text-[10.5px] select-none hover:bg-[var(--harn-hover)]"
                                      style={{ color: "var(--harn-fg-2)" }}
                                    >
                                      <span>Open hunk</span>
                                      <ArrowUpRight size={10} />
                                    </button>
                                  )}
                                </div>
                                <div className="mt-0.5">
                                  {hunk.lines.map((line, lineIdx) => {
                                    const lineBg =
                                      line.kind === "added"
                                        ? "var(--harn-diff-add-bg)"
                                        : line.kind === "deleted"
                                          ? "var(--harn-diff-del-bg)"
                                          : "transparent";
                                    const lineFg =
                                      line.kind === "added"
                                        ? "var(--harn-diff-add-fg)"
                                        : line.kind === "deleted"
                                          ? "var(--harn-diff-del-fg)"
                                          : line.kind === "no_newline"
                                            ? "var(--harn-fg-muted)"
                                            : "var(--harn-fg-2)";

                                    return (
                                      <div
                                        key={lineIdx}
                                        className="harn-mono flex min-w-max items-baseline text-[11.5px] leading-[1.55]"
                                        style={{ background: lineBg, color: lineFg }}
                                      >
                                        {line.kind === "deleted" ? (
                                          <button
                                            type="button"
                                            onClick={() =>
                                              jumpToLineTarget(
                                                line.target,
                                                `${line.target.filePath} Old L${line.oldLine}`,
                                              )
                                            }
                                            aria-label={`Jump to ${line.target.filePath} old line ${line.oldLine}`}
                                            title={`Locate ${line.target.filePath} old line ${line.oldLine} in Diff`}
                                            className="w-8 shrink-0 cursor-pointer pr-1.5 text-right select-none hover:bg-[var(--harn-hover)] hover:font-semibold"
                                            style={{ color: "var(--harn-fg-muted)" }}
                                          >
                                            {line.oldLine}
                                          </button>
                                        ) : (
                                          <span
                                            aria-hidden="true"
                                            className="w-8 shrink-0 pr-1.5 text-right select-none opacity-50"
                                            style={{ color: "var(--harn-fg-muted)" }}
                                          >
                                            {line.kind === "context" ? line.oldLine : ""}
                                          </span>
                                        )}

                                        {line.kind === "added" ? (
                                          <button
                                            type="button"
                                            onClick={() =>
                                              jumpToLineTarget(
                                                line.target,
                                                `${line.target.filePath} New L${line.newLine}`,
                                              )
                                            }
                                            aria-label={`Jump to ${line.target.filePath} new line ${line.newLine}`}
                                            title={`Locate ${line.target.filePath} new line ${line.newLine} in Diff`}
                                            className="w-8 shrink-0 cursor-pointer pr-1.5 text-right select-none hover:bg-[var(--harn-hover)] hover:font-semibold"
                                            style={{ color: "var(--harn-fg-muted)" }}
                                          >
                                            {line.newLine}
                                          </button>
                                        ) : (
                                          <span
                                            aria-hidden="true"
                                            className="w-8 shrink-0 pr-1.5 text-right select-none opacity-50"
                                            style={{ color: "var(--harn-fg-muted)" }}
                                          >
                                            {line.kind === "context" ? line.newLine : ""}
                                          </span>
                                        )}

                                        <span className="select-text whitespace-pre">{line.raw}</span>
                                      </div>
                                    );
                                  })}
                                </div>
                              </div>
                            ))}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              );
            })}
          </div>

          {fileEntries.length > MAX_VISIBLE_FILES && (
            <button
              type="button"
              aria-expanded={showAllFiles}
              onClick={() => setShowAllFiles((v) => !v)}
              className="flex w-full cursor-pointer items-center gap-1.5 border-t border-[var(--harn-border-subtle)] px-3 py-1.5 text-left text-[11.5px] transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              {showAllFiles ? (
                <ChevronUp size={12} className="shrink-0" />
              ) : (
                <ChevronDown size={12} className="shrink-0" />
              )}
              <span>
                {showAllFiles
                  ? "Show fewer files"
                  : `Show ${hiddenCount} more ${hiddenCount === 1 ? "file" : "files"}`}
              </span>
            </button>
          )}
        </>
      )}
    </section>
  );
}
