import { useMemo, useState } from "react";
import { ArrowUpRight, ChevronDown, ChevronRight } from "lucide-react";
import type { DiffScope, FileChangeEntry } from "@/generated/protocol";
import { parseCapturedPatch, type CapturedLineJumpSpec } from "@/lib/capturedPatch";
import type { DiffLineTarget } from "@/lib/diffTarget";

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
  status: string;
  add: number;
  del: number;
  oldPath: string;
  newPath: string;
  patches: CollectedPatchEntry[];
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
    const status = moved ? "R" : { create: "A", update: "M", delete: "D", other: "·" }[change.kind];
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
  return { files, paths: [...paths] };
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
  const [expanded, setExpanded] = useState(false);
  const { files, paths } = useMemo(() => collectEdits(changes, root), [changes, root]);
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
    <section className="overflow-hidden rounded-lg border border-[var(--harn-border)] text-[12px] text-[var(--harn-fg-2)]">
      <div className="flex items-center gap-3 px-2.5 py-1.5">
        <button
          className="flex shrink-0 cursor-pointer items-center gap-1 font-medium"
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded((v) => !v)}
        >
          {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />} Reported edits
        </button>
        <div className="harn-scroll flex flex-1 gap-3 overflow-x-auto">
          {[...files].map(([path, file]) => (
            <button
              className="harn-mono flex shrink-0 cursor-pointer items-center gap-1 hover:underline"
              key={path}
              type="button"
              onClick={() =>
                onJumpToDiff({
                  target: path,
                  paths,
                  turnKey,
                  turnIndex,
                  sourceLabel: path,
                })
              }
            >
              <span>{file.status}</span>
              {path}
              {file.add > 0 && <span className="text-[var(--harn-diff-add-fg)]">+{file.add}</span>}
              {file.del > 0 && <span className="text-[var(--harn-diff-del-fg)]">−{file.del}</span>}
            </button>
          ))}
        </div>
        <button
          type="button"
          className="flex cursor-pointer items-center hover:underline"
          onClick={() =>
            onJumpToDiff({
              paths,
              turnKey,
              turnIndex,
              sourceLabel: "Reported edits",
            })
          }
        >
          Review <ArrowUpRight size={13} />
        </button>
      </div>
      {expanded && (
        <div className="harn-scroll max-h-80 overflow-auto bg-[var(--harn-code-bg)] p-3">
          <strong>Captured patch</strong>
          {[...files].map(([path, file]) => {
            const parsedPatches = parsedByPath.get(path) ?? [];
            const displayHeader =
              file.oldPath !== file.newPath ? `${file.oldPath} → ${file.newPath}` : path;

            return (
              <div key={path} className="mt-2.5">
                <div className="mb-1 flex items-center justify-between gap-2">
                  <span className="harn-mono font-medium" style={{ color: "var(--harn-fg)" }}>
                    {displayHeader}
                  </span>
                  <button
                    type="button"
                    onClick={() =>
                      onJumpToDiff({
                        target: path,
                        paths,
                        turnKey,
                        turnIndex,
                        sourceLabel: displayHeader,
                      })
                    }
                    className="inline-flex cursor-pointer items-center gap-0.5 rounded-[4px] px-1.5 py-0.5 text-[11px] hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg-muted)" }}
                  >
                    <span>Open file</span>
                    <ArrowUpRight size={11} />
                  </button>
                </div>

                {file.patches.map((patchEntry, patchIdx) => {
                  const parsed = parsedPatches[patchIdx];
                  if (!parsed || !parsed.hasReliableCoords) {
                    return (
                      <pre key={patchIdx} className="harn-mono m-0 select-text whitespace-pre-wrap">
                        {patchEntry.entry.diff || "No patch reported"}
                      </pre>
                    );
                  }

                  return (
                    <div
                      key={patchIdx}
                      className={patchIdx > 0 ? "mt-2 border-t border-[var(--harn-border-subtle)] pt-1.5" : ""}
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
                        <div key={hunkIdx} className="mt-1">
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
            );
          })}
        </div>
      )}
    </section>
  );
}
