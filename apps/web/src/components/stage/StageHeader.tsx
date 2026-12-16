import { useCallback, useEffect, useRef, useState } from "react";
import {
  ArrowLeft,
  ArrowUpRight,
  ChevronDown,
  CornerDownRight,
  ExternalLink,
  FileDiff,
  MoreHorizontal,
  PanelLeft,
  PanelRight,
  Plus,
} from "lucide-react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import type { Thread } from "@/generated/protocol";
import { useClickOutside } from "@/hooks/useClickOutside";
import { driverDisplayName } from "@/lib/driver";
import { orderWorkspaceThreads } from "@/lib/workerThreads";
import { formatClock } from "@/lib/format";
import { summarizePromptFirstLine } from "@/lib/promptAttachments";
import type { ProjectedTurn } from "@/state/timelineProjection";
import { useWorkbench } from "@/state/workbenchStore";

function turnStatusState(turn: ProjectedTurn): Thread["status"]["state"] {
  switch (turn.outcome) {
    case "running":
      return "running";
    case "needs_decision":
      return "needs_decision";
    case "error":
      return "error";
    case "completed":
      return "ready";
    default:
      return "idle";
  }
}

function firstPromptLine(turn: ProjectedTurn): string {
  if (!turn.userItem) {
    for (const item of turn.items) {
      if (item.kind === "worker_brief") return summarizePromptFirstLine(item.brief, "Worker task", 52);
      if (item.kind === "worker_wake") return `Worker results · ${item.runs.length}`;
      if (item.kind === "worker_dispatched") return `Workers dispatched · ${item.runs.length}`;
    }
  }
  return summarizePromptFirstLine(turn.userItem?.text ?? "", `Turn ${turn.index}`, 52, turn.userItem?.context);
}

export function StageHeader({
  wsThreads,
  activeThread,
  isEnvReadOnly,
  diffAdd,
  diffDel,
  turns,
  visibleTurnIndex,
  onJumpToTurn,
}: {
  wsThreads: Thread[];
  activeThread: Thread | null;
  isEnvReadOnly: boolean;
  diffAdd: number;
  diffDel: number;
  turns: readonly ProjectedTurn[];
  visibleTurnIndex: number;
  onJumpToTurn?: (turnKey: string) => void;
}) {
  const wb = useWorkbench();
  const [tabContextMenu, setTabContextMenu] = useState<{
    threadId: string;
    x: number;
    y: number;
  } | null>(null);
  const [moreMenuOpen, setMoreMenuOpen] = useState(false);
  const [turnIndexOpen, setTurnIndexOpen] = useState(false);
  const moreMenuRef = useRef<HTMLDivElement | null>(null);
  const turnIndexRef = useRef<HTMLDivElement | null>(null);

  const closeMoreMenu = useCallback(() => setMoreMenuOpen(false), []);
  const closeTurnIndex = useCallback(() => setTurnIndexOpen(false), []);
  useClickOutside(moreMenuRef, moreMenuOpen, closeMoreMenu);
  useClickOutside(turnIndexRef, turnIndexOpen, closeTurnIndex);

  useEffect(() => {
    if (!tabContextMenu) return;
    const onDown = () => setTabContextMenu(null);
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [tabContextMenu]);

  useEffect(() => {
    setTurnIndexOpen(false);
    setMoreMenuOpen(false);
  }, [activeThread?.id, wb.composingNewThread]);

  const prevOriginWs = wb.prevJumpOrigin
    ? wb.workspaces.find((w) => w.id === wb.prevJumpOrigin?.workspaceId)
    : null;
  const prevOriginThread = wb.prevJumpOrigin
    ? wb.threads.find((t) => t.id === wb.prevJumpOrigin?.threadId)
    : null;
  const showReturnBtn =
    Boolean(wb.prevJumpOrigin) &&
    (wb.prevJumpOrigin?.workspaceId !== wb.activeWorkspaceId ||
      Boolean(wb.prevJumpOrigin?.composingNewThread) !== wb.composingNewThread ||
      wb.prevJumpOrigin?.threadId !== activeThread?.id);

  const activeProject = wb.projects.find((p) => p.id === wb.activeWorkspace?.project_id);
  const activeEnv = wb.environments.find((e) => e.id === activeProject?.environment_id);

  const distinctProviders = new Set(wsThreads.map((t) => t.provider_instance_id));
  const showProviderHints = distinctProviders.size > 1;
  const showTurnIndex = !wb.composingNewThread && Boolean(activeThread) && turns.length > 1;
  const clampedTurnIndex = Math.max(1, Math.min(turns.length, visibleTurnIndex));

  return (
    <>
      <header
        className="flex h-[44px] shrink-0 items-center justify-between gap-2.5 px-3.5 select-none"
        style={{ borderBottom: "1px solid var(--harn-border)" }}
      >
        <div className="flex min-w-0 items-center gap-1.5">
          <div className="flex min-w-0 items-center gap-1.5 overflow-x-auto">
            {!wb.sidebarOpen && (
              <>
                <button
                  type="button"
                  onClick={wb.toggleSidebar}
                  title="Show sidebar"
                  aria-label="Show sidebar"
                  className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  <PanelLeft size={14} />
                </button>
                {wb.activeWorkspace && (
                  <span
                    className="harn-mono mr-1 inline-flex shrink-0 items-center gap-1 text-[12px]"
                    style={{ color: "var(--harn-fg-muted)" }}
                  >
                    <span>{activeProject?.name ?? wb.activeWorkspace.name}</span>
                    <span>/</span>
                    <span style={{ color: "var(--harn-fg-2)" }}>
                      {wb.activeWorkspace.branch_or_change}
                    </span>
                    {activeEnv?.kind === "ssh" && (
                      <span>· {activeEnv.sshAlias ?? activeEnv.label}</span>
                    )}
                  </span>
                )}
              </>
            )}

            {showReturnBtn && prevOriginWs && (
              <button
                type="button"
                onClick={wb.returnToPrevOrigin}
                title="Return to previous location (Mod+[)"
                className="inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[12px] hover:bg-[var(--harn-hover)]"
                style={{ color: "var(--harn-fg-2)" }}
              >
                <ArrowLeft size={12} />
                <span className="max-w-[120px] truncate">
                  {wb.prevJumpOrigin?.workspaceId !== wb.activeWorkspaceId
                    ? prevOriginWs.name
                    : wb.prevJumpOrigin?.composingNewThread
                      ? "New draft"
                      : prevOriginThread?.title ?? prevOriginWs.name}
                </span>
              </button>
            )}

            {orderWorkspaceThreads(wsThreads).map((t, idx) => {
              const isChildWorker = t.role.kind === "worker" &&
                wsThreads.some((parent) => parent.id === t.parent_thread_id);
              const isTabActive = !wb.composingNewThread && t.id === activeThread?.id;
              const prov = showProviderHints
                ? wb.providerInstances.find((p) => p.id === t.provider_instance_id)
                : null;
              return (
                <button
                  key={t.id}
                  type="button"
                  onClick={() => wb.selectThread(t.workspace_id, t.id)}
                  onContextMenu={(e) => {
                    if (isEnvReadOnly) return;
                    e.preventDefault();
                    setTabContextMenu({ threadId: t.id, x: e.clientX, y: e.clientY });
                  }}
                  title={`${t.title} (right-click for thread actions)`}
                  className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-[7px] px-2.5 text-[13px] whitespace-nowrap transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
                  style={{
                    background: isTabActive ? "var(--harn-active)" : "transparent",
                    color: isTabActive ? "var(--harn-fg)" : "var(--harn-fg-muted)",
                    fontWeight: 500,
                  }}
                >
                  {isChildWorker && <CornerDownRight size={12} className="text-[var(--harn-fg-muted)]" />}
                  <StatusGlyph state={t.status.state} />
                  <span className={isChildWorker ? "max-w-40 truncate text-[12px]" : undefined}>{t.title}</span>
                  {prov && (
                    <span
                      className="hidden text-[11px] font-normal xl:inline"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      {driverDisplayName(prov.driver_kind)}
                    </span>
                  )}
                  {wsThreads.length > 1 && idx < 9 && (
                    <span
                      className="harn-mono text-[11px]"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      {idx + 1}
                    </span>
                  )}
                </button>
              );
            })}

            {wb.activeWorkspaceId && !isEnvReadOnly && (
              <button
                type="button"
                onClick={wb.startNewThreadDraft}
                title="New thread in this workspace (Mod+N)"
                aria-label="New thread tab"
                className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[7px] hover:bg-[var(--harn-hover)]"
                style={{
                  background: wb.composingNewThread ? "var(--harn-active)" : "transparent",
                  color: wb.composingNewThread ? "var(--harn-fg)" : "var(--harn-fg-muted)",
                }}
              >
                <Plus size={14} />
              </button>
            )}
          </div>

          {/* Placed outside the horizontal tab scroller so the dropdown menu is never clipped. */}
          {activeThread && !wb.composingNewThread && !isEnvReadOnly && (
            <div ref={moreMenuRef} className="relative shrink-0">
              <button
                type="button"
                onClick={() => setMoreMenuOpen((v) => !v)}
                aria-label="Thread actions"
                aria-expanded={moreMenuOpen}
                title="Thread actions"
                className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[7px] hover:bg-[var(--harn-hover)]"
                style={{
                  background: moreMenuOpen ? "var(--harn-hover)" : "transparent",
                  color: "var(--harn-fg-muted)",
                }}
              >
                <MoreHorizontal size={14} />
              </button>

              {moreMenuOpen && (
                <div
                  role="menu"
                  aria-label="Active thread actions"
                  className="absolute left-0 top-8 z-50 flex w-[220px] flex-col gap-0.5 rounded-[9px] p-1"
                  style={{
                    background: "var(--harn-canvas)",
                    border: "1px solid var(--harn-border-strong)",
                    boxShadow: "var(--harn-popover-shadow)",
                  }}
                >
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      wb.setActiveModal({ kind: "hand_off", threadId: activeThread.id });
                    }}
                    className="flex cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg)" }}
                  >
                    <span>Hand Off to another agent...</span>
                    <ArrowUpRight size={12} style={{ color: "var(--harn-fg-muted)" }} />
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setMoreMenuOpen(false);
                      wb.startNewThreadDraft();
                    }}
                    className="flex cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg-2)" }}
                  >
                    <span>New thread</span>
                    <span className="harn-mono text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
                      ⌘N
                    </span>
                  </button>
                </div>
              )}
            </div>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {showTurnIndex && (
            <div ref={turnIndexRef} className="relative mr-0.5">
              <button
                type="button"
                onClick={() => setTurnIndexOpen((v) => !v)}
                aria-expanded={turnIndexOpen}
                aria-label={`Turn ${clampedTurnIndex} of ${turns.length}`}
                title="Jump to turn in this thread"
                className="harn-mono inline-flex h-7 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[11.5px] hover:bg-[var(--harn-hover)]"
                style={{
                  background: turnIndexOpen ? "var(--harn-active)" : "transparent",
                  color: "var(--harn-fg-muted)",
                }}
              >
                <span>
                  Turn {clampedTurnIndex} of {turns.length}
                </span>
                <ChevronDown size={11} />
              </button>

              {turnIndexOpen && (
                <div
                  role="menu"
                  aria-label="Turn index"
                  className="harn-scroll absolute right-0 top-8 z-50 flex max-h-[300px] w-[300px] flex-col gap-0.5 overflow-y-auto rounded-[10px] p-1"
                  style={{
                    background: "var(--harn-canvas)",
                    border: "1px solid var(--harn-border-strong)",
                    boxShadow: "var(--harn-popover-shadow)",
                  }}
                >
                  {turns.map((turn) => (
                    <button
                      key={turn.turnKey}
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setTurnIndexOpen(false);
                        onJumpToTurn?.(turn.turnKey);
                      }}
                      className="flex cursor-pointer items-center justify-between gap-2 rounded-[6px] px-2.5 py-1.5 text-left text-[12px] hover:bg-[var(--harn-hover)]"
                      style={{
                        background:
                          turn.index === clampedTurnIndex ? "var(--harn-active)" : "transparent",
                        color: "var(--harn-fg)",
                      }}
                    >
                      <span className="inline-flex min-w-0 items-center gap-1.5">
                        <StatusGlyph state={turnStatusState(turn)} />
                        <span className="harn-mono shrink-0 text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
                          #{turn.index}
                        </span>
                        <span className="truncate">{firstPromptLine(turn)}</span>
                      </span>
                      <span className="harn-mono shrink-0 text-[10.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                        {formatClock(turn.startedAtMs)}
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </div>
          )}

          <button
            type="button"
            onClick={() => {
              if (!wb.activeWorkspace) return;
              if (!wb.hasExtensions) {
                wb.notify("Open in $EDITOR requires desktop shell integration (Gate 2+)");
                return;
              }
              wb.notify(`Opened ${wb.activeWorkspace.path} in $EDITOR`);
            }}
            title="Open workspace in $EDITOR (Mod+O)"
            aria-label="Open in $EDITOR"
            className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[12px] font-medium hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            <ExternalLink size={13} />
            <span className={wb.inspectorOpen ? "hidden 2xl:inline" : "hidden sm:inline"}>Open</span>
          </button>

          <button
            type="button"
            onClick={() => wb.toggleInspector("diff")}
            title="Toggle Changes (Mod+Shift+D)"
            aria-label="Toggle Changes"
            aria-pressed={wb.inspectorOpen && wb.inspectorTab === "diff"}
            className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-[7px] px-2.5 text-[12px] font-medium transition-[background-color,border-color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{
              background:
                wb.inspectorOpen && wb.inspectorTab === "diff"
                  ? "var(--harn-active)"
                  : "transparent",
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg)",
            }}
          >
            <FileDiff size={13} />
            <span>Diff</span>
            {(diffAdd > 0 || diffDel > 0) && (
              <span className="harn-mono text-[11.5px]">
                <span style={{ color: "var(--harn-diff-add-fg)" }}>+{diffAdd}</span>{" "}
                <span style={{ color: "var(--harn-diff-del-fg)" }}>-{diffDel}</span>
              </span>
            )}
          </button>

          {!wb.inspectorOpen && wb.sidePanes.length > 0 && (
            <button
              type="button"
              onClick={() => wb.setInspectorOpen(true)}
              title={`Restore ${wb.sidePanes.length} open side ${wb.sidePanes.length === 1 ? "panel" : "panels"}`}
              aria-label="Restore side panel"
              className="relative inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[7px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
              style={{
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            >
              <PanelRight size={13.5} />
              <span
                className="harn-mono absolute -right-1 -top-1 flex h-3.5 min-w-3.5 items-center justify-center rounded-full px-0.5 text-[9.5px] font-semibold"
                style={{
                  background: "var(--harn-ink-bg)",
                  color: "var(--harn-ink-fg)",
                }}
              >
                {wb.sidePanes.length}
              </span>
            </button>
          )}

          <button
            type="button"
            onClick={wb.openNewLauncherPane}
            title={
              wb.sidePanes.length > 0
                ? "Add another side panel (keeps existing panels open)"
                : "Open side panel"
            }
            aria-label="Open side panel"
            className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[7px] transition-[background-color,border-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{
              background:
                wb.inspectorOpen && wb.inspectorTab === "launcher"
                  ? "var(--harn-active)"
                  : "transparent",
              border: "1px solid var(--harn-border-strong)",
              color:
                wb.inspectorOpen && wb.inspectorTab === "launcher"
                  ? "var(--harn-fg)"
                  : "var(--harn-fg-2)",
            }}
          >
            <Plus size={14} />
          </button>
        </div>
      </header>

      {tabContextMenu && (
        <div
          role="menu"
          aria-label="Thread tab actions"
          onMouseDown={(e) => e.stopPropagation()}
          className="fixed z-50 flex w-[220px] flex-col gap-0.5 rounded-[9px] p-1"
          style={{
            left: Math.min(tabContextMenu.x, window.innerWidth - 236),
            top: Math.min(tabContextMenu.y + 4, window.innerHeight - 100),
            background: "var(--harn-canvas)",
            border: "1px solid var(--harn-border-strong)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              const targetId = tabContextMenu.threadId;
              setTabContextMenu(null);
              wb.setActiveModal({ kind: "hand_off", threadId: targetId });
            }}
            className="flex cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg)" }}
          >
            <span>Hand Off to another agent...</span>
            <ArrowUpRight size={12} style={{ color: "var(--harn-fg-muted)" }} />
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setTabContextMenu(null);
              wb.startNewThreadDraft();
            }}
            className="flex cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            <span>New thread</span>
            <span className="harn-mono text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
              ⌘N
            </span>
          </button>
        </div>
      )}
    </>
  );
}
