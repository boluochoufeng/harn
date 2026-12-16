import { useCallback, useEffect, useRef, useState } from "react";
import { Check, ChevronDown, PanelRightClose, Plus, RefreshCw, Send, X } from "lucide-react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import type { DiffAnnotation, DiffScope, FileDiff, Thread, ThreadId } from "@/generated/protocol";
import { useClickOutside } from "@/hooks/useClickOutside";
import { buildDiffNoteChip } from "@/lib/promptAttachments";
import { useWorkbench } from "@/state/workbenchStore";
import { isThreadSendable, threadUnavailableReason } from "./diffAnchorUtils";

interface DiffPaneHeaderProps {
  paneId: string;
  singlePane: boolean;
  baseRef: string;
  openNotes: readonly DiffAnnotation[];
  diffFiles: readonly FileDiff[];
  wsThreads: readonly Thread[];
  activeExtraNote: string;
  hasEditingOpenNotes: boolean;
  sendingBatch: boolean;
  onExtraNoteChange: (value: string) => void;
  onSendBatch: (threadId: ThreadId) => Promise<void>;
}

export function DiffPaneHeader({
  paneId,
  singlePane,
  baseRef,
  openNotes,
  diffFiles,
  wsThreads,
  activeExtraNote,
  hasEditingOpenNotes,
  sendingBatch,
  onExtraNoteChange,
  onSendBatch,
}: DiffPaneHeaderProps) {
  const wb = useWorkbench();
  const activeWsId = wb.activeWorkspaceId;
  const totalAdd = wb.activeDiffResult?.total_additions ?? 0;
  const totalDel = wb.activeDiffResult?.total_deletions ?? 0;
  const [sendMenuOpen, setSendMenuOpen] = useState(false);
  const [scopeMenuOpen, setScopeMenuOpen] = useState(false);
  const scopeMenuRef = useRef<HTMLDivElement | null>(null);
  const sendMenuRef = useRef<HTMLDivElement | null>(null);
  const closeScopeMenu = useCallback(() => setScopeMenuOpen(false), []);
  const closeSendMenu = useCallback(() => setSendMenuOpen(false), []);
  useClickOutside(scopeMenuRef, scopeMenuOpen, closeScopeMenu);
  useClickOutside(sendMenuRef, sendMenuOpen, closeSendMenu);

  useEffect(() => {
    setSendMenuOpen(false);
    setScopeMenuOpen(false);
  }, [activeWsId]);

  useEffect(() => {
    if (openNotes.length === 0) {
      setSendMenuOpen(false);
    }
  }, [openNotes.length]);

  return (
    <header
      className={`relative flex shrink-0 items-center justify-between gap-2 px-3 select-none ${
        singlePane ? "h-[44px]" : "h-[36px]"
      }`}
      style={{
        borderBottom: `1px solid ${singlePane ? "var(--harn-border)" : "var(--harn-border-subtle)"}`,
      }}
    >
      <div className="flex min-w-0 items-center gap-2">
        {singlePane && (
          <span
            className="text-[13px] font-semibold tracking-[-0.015em]"
            style={{ color: "var(--harn-fg)" }}
          >
            Changes
          </span>
        )}

        <div ref={scopeMenuRef} className="relative">
          <button
            type="button"
            onClick={() => setScopeMenuOpen((v) => !v)}
            aria-expanded={scopeMenuOpen}
            aria-label="Diff scope"
            className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[6px] px-1.5 text-[11.5px] font-medium transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{
              background: scopeMenuOpen ? "var(--harn-hover)" : "transparent",
              color: "var(--harn-fg-2)",
            }}
          >
            <span className="truncate">
              {wb.diffScope === "working_tree" ? "Working tree" : `Against ${baseRef}`}
            </span>
            <ChevronDown size={11} style={{ opacity: 0.7 }} />
          </button>

          {scopeMenuOpen && (
            <div
              role="menu"
              aria-label="Diff source scope"
              className="absolute left-0 top-7 z-30 flex w-[184px] flex-col gap-0.5 rounded-[9px] p-1"
              style={{
                background: "var(--harn-canvas)",
                border: "1px solid var(--harn-border-strong)",
                boxShadow: "var(--harn-popover-shadow)",
              }}
            >
              {(
                [
                  ["working_tree", "Working tree"],
                  ["against_base", `Against ${baseRef}`],
                ] as [DiffScope, string][]
              ).map(([scope, label]) => (
                <button
                  key={scope}
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    wb.setDiffScope(scope);
                    setScopeMenuOpen(false);
                  }}
                  className="flex cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                  style={{
                    background: wb.diffScope === scope ? "var(--harn-active)" : "transparent",
                    color: "var(--harn-fg)",
                  }}
                >
                  <span className="truncate">{label}</span>
                  {wb.diffScope === scope && <Check size={12} className="shrink-0" />}
                </button>
              ))}
            </div>
          )}
        </div>

        {(totalAdd > 0 || totalDel > 0) && (
          <span className="harn-mono text-[11.5px]">
            <span style={{ color: "var(--harn-diff-add-fg)" }}>+{totalAdd}</span>{" "}
            <span style={{ color: "var(--harn-diff-del-fg)" }}>-{totalDel}</span>
          </span>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-0.5">
        {openNotes.length > 0 && (
          <div ref={sendMenuRef} className="relative mr-1">
            <button
              type="button"
              disabled={sendingBatch}
              onClick={() => setSendMenuOpen((v) => !v)}
              aria-expanded={sendMenuOpen}
              className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[11.5px] font-medium hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-60"
              style={{
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            >
              <Send size={10.5} />
              <span>
                Send {openNotes.length} {openNotes.length === 1 ? "note" : "notes"} to ▾
              </span>
            </button>

            {sendMenuOpen && (
              <div
                role="dialog"
                aria-label="Send review notes batch"
                className="absolute right-0 top-8 z-30 flex w-[256px] flex-col gap-1.5 rounded-[9px] p-2"
                style={{
                  background: "var(--harn-canvas)",
                  border: "1px solid var(--harn-border-strong)",
                  boxShadow: "var(--harn-popover-shadow)",
                }}
              >
                <textarea
                  rows={2}
                  value={activeExtraNote}
                  disabled={sendingBatch}
                  aria-label="Extra note for batch"
                  onChange={(e) => onExtraNoteChange(e.target.value)}
                  placeholder="Optional instruction for the agent..."
                  className="w-full resize-none rounded-[6px] px-2 py-1.5 text-[12px] outline-none"
                  style={{
                    background: "var(--harn-elevated)",
                    border: "1px solid var(--harn-border)",
                    color: "var(--harn-fg)",
                  }}
                />

                {hasEditingOpenNotes && (
                  <div
                    role="alert"
                    className="rounded-[6px] px-2 py-1.5 text-[11.5px]"
                    style={{
                      background: "var(--harn-decision-bg)",
                      border: "1px solid var(--harn-decision-bd)",
                      color: "var(--harn-decision-fg)",
                    }}
                  >
                    Save or cancel open note edits before sending.
                  </div>
                )}

                <div className="harn-scroll flex max-h-[220px] flex-col gap-0.5 overflow-y-auto">
                  {wsThreads.length === 0 ? (
                    <div
                      className="flex items-center justify-between px-1.5 py-1 text-[11.5px]"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      <span>No threads yet</span>
                      <button
                        type="button"
                        onClick={() => {
                          setSendMenuOpen(false);
                          wb.startNewThreadDraft();
                        }}
                        className="cursor-pointer font-medium hover:underline"
                        style={{ color: "var(--harn-fg)" }}
                      >
                        New thread
                      </button>
                    </div>
                  ) : (
                    wsThreads.map((t) => {
                      const sendable = isThreadSendable(t.status.state);
                      return (
                        <button
                          key={t.id}
                          type="button"
                          disabled={!sendable || sendingBatch || hasEditingOpenNotes}
                          onClick={() => void onSendBatch(t.id).then(closeSendMenu)}
                          className="flex cursor-pointer items-center justify-between gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                          style={{ color: "var(--harn-fg)" }}
                        >
                          <span className="inline-flex min-w-0 items-center gap-1.5">
                            <StatusGlyph state={t.status.state} />
                            <span className="truncate">{t.title}</span>
                          </span>
                          {!sendable && (
                            <span
                              className="harn-mono shrink-0 text-[10.5px]"
                              style={{ color: "var(--harn-fg-muted)" }}
                            >
                              {threadUnavailableReason(t.status.state)}
                            </span>
                          )}
                        </button>
                      );
                    })
                  )}
                </div>

                <button
                  type="button"
                  disabled={sendingBatch}
                  onClick={() => {
                    setSendMenuOpen(false);
                    for (const n of openNotes) {
                      wb.addComposerChip(buildDiffNoteChip(n, { origin: "manual", diffFiles }));
                    }
                    wb.notify(`Attached ${openNotes.length} note(s) as composer chips`);
                  }}
                  className="cursor-pointer rounded-[5px] px-2 py-1.5 text-left text-[12px] hover:bg-[var(--harn-hover)] disabled:opacity-50"
                  style={{
                    borderTop: "1px solid var(--harn-border-subtle)",
                    color: "var(--harn-fg-2)",
                  }}
                >
                  Attach as composer chips
                </button>
              </div>
            )}
          </div>
        )}

        <button
          type="button"
          disabled={!activeWsId || wb.diffLoading}
          onClick={() => void wb.refreshDiff()}
          aria-label="Refresh diff"
          className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
          style={{ color: "var(--harn-fg-muted)" }}
        >
          <RefreshCw size={12.5} className={wb.diffLoading ? "animate-spin" : ""} />
        </button>

        {singlePane && (
          <>
            <button
              type="button"
              onClick={wb.openNewLauncherPane}
              aria-label="Add side panel"
              className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              <Plus size={14} />
            </button>
            <button
              type="button"
              onClick={() => wb.setInspectorOpen(false)}
              aria-label="Hide panel"
              className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              <PanelRightClose size={13.5} />
            </button>
            <button
              type="button"
              onClick={() => wb.closeSidePane(paneId)}
              aria-label="Close panel"
              className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              <X size={14} />
            </button>
          </>
        )}
      </div>
    </header>
  );
}
