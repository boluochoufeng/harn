import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type RefObject,
} from "react";
import {
  ArrowUpRight,
  ChevronDown,
  ChevronRight,
  CornerDownRight,
  GitFork,
  Moon,
  MoreHorizontal,
  Plus,
  Search,
  Server,
  SquarePen,
  Sun,
  Trash2,
  Folder,
  GitBranch,
} from "lucide-react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import { ESCAPE_LAYER_POPOVER, useEscapeLayer } from "@/hooks/useEscapeLayer";
import { orderWorkspaceThreads } from "@/lib/workerThreads";
import { getWorkspaceDisplayTitle, orderProjectWorkspaces } from "@/lib/workspaceTree";
import { getWorkspaceAggregateStatus, useWorkbench } from "@/state/workbenchStore";
import { QuotaHud } from "./QuotaHud";

/** Cap visual indentation so deep child worktree chains stay legible in the 260px sidebar. */
const MAX_VISUAL_TREE_DEPTH = 4;
const BASE_ITEM_PADDING_PX = 10;
const DEPTH_INDENT_STEP_PX = 14;
const BASE_BRANCH_OFFSET_PX = 14;
const WORKER_EXTRA_INDENT_PX = 10;
const MENU_WIDTH_PX = 196;

type ThreadMenuState = {
  threadId: string;
  threadTitle: string;
  mode: "popover" | "context";
  x: number;
  y: number;
  triggerEl: HTMLElement | null;
};

function SidebarThreadMenu({
  menu,
  menuRef,
  blocker,
  onClose,
  onHandOff,
  onDelete,
}: {
  menu: ThreadMenuState;
  menuRef: RefObject<HTMLDivElement | null>;
  blocker: string | null;
  onClose: (restoreFocus: boolean) => void;
  onHandOff: () => void;
  onDelete: () => void;
}) {
  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>(
      'button[role="menuitem"]:not(:disabled)',
    );
    first?.focus();
  }, [menu.threadId, menu.mode, menu.x, menu.y, menuRef]);

  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const items = Array.from(
      menuRef.current?.querySelectorAll<HTMLButtonElement>(
        'button[role="menuitem"]:not(:disabled)',
      ) ?? [],
    );
    if (items.length === 0) return;
    const current = items.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === "ArrowDown") {
      e.preventDefault();
      items[(current + 1) % items.length]?.focus();
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      items[(current <= 0 ? items.length : current) - 1]?.focus();
    } else if (e.key === "Home") {
      e.preventDefault();
      items[0]?.focus();
    } else if (e.key === "End") {
      e.preventDefault();
      items[items.length - 1]?.focus();
    } else if (e.key === "Escape") {
      e.preventDefault();
      onClose(true);
    }
  };

  return (
    <div
      ref={menuRef}
      role="menu"
      aria-label={
        menu.mode === "context"
          ? "Sidebar thread actions"
          : `Thread actions menu for ${menu.threadTitle}`
      }
      onKeyDown={onKeyDown}
      className="fixed z-50 flex w-[196px] flex-col gap-0.5 rounded-[8px] p-1"
      style={{
        left: Math.max(8, Math.min(menu.x, window.innerWidth - MENU_WIDTH_PX - 16)),
        top: Math.max(8, Math.min(menu.y, window.innerHeight - 116)),
        background: "var(--harn-canvas)",
        border: "1px solid var(--harn-border-strong)",
        boxShadow: "var(--harn-popover-shadow)",
      }}
    >
      <button
        type="button"
        role="menuitem"
        onClick={onHandOff}
        className="flex cursor-pointer items-center justify-between rounded-[5px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)] focus:bg-[var(--harn-hover)] focus:outline-none"
        style={{ color: "var(--harn-fg)" }}
      >
        <span>Hand Off to another agent...</span>
        <ArrowUpRight size={12} style={{ color: "var(--harn-fg-muted)" }} />
      </button>
      <hr className="my-0.5 border-[var(--harn-border)]" />
      <button
        type="button"
        role="menuitem"
        title={blocker ?? undefined}
        disabled={Boolean(blocker)}
        onClick={onDelete}
        className="flex cursor-pointer items-center gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] enabled:hover:bg-[var(--harn-error-bg)] enabled:focus:bg-[var(--harn-error-bg)] focus:outline-none disabled:cursor-default disabled:opacity-50"
        style={{ color: "var(--harn-error-fg)" }}
      >
        <Trash2 size={12} />
        <span>Delete thread...</span>
      </button>
    </div>
  );
}

export function SpatialSidebar() {
  const wb = useWorkbench();
  const [collapsedProjects, setCollapsedProjects] = useState<Record<string, boolean>>({});
  const [collapsedWorkspaces, setCollapsedWorkspaces] = useState<Record<string, boolean>>({});
  const [wsMenuId, setWsMenuId] = useState<string | null>(null);
  const [threadMenu, setThreadMenu] = useState<ThreadMenuState | null>(null);

  const wsMenuRef = useRef<HTMLDivElement | null>(null);
  const wsTriggerRef = useRef<HTMLElement | null>(null);
  const threadMenuRef = useRef<HTMLDivElement | null>(null);

  const closeMenus = useCallback((restoreFocus = false) => {
    const returnEl = restoreFocus ? (threadMenu?.triggerEl ?? wsTriggerRef.current) : null;
    setWsMenuId(null);
    setThreadMenu(null);
    wsTriggerRef.current = null;
    if (returnEl && returnEl.isConnected) {
      returnEl.focus();
    }
  }, [threadMenu]);

  const handleEscape = useCallback(() => closeMenus(true), [closeMenus]);
  useEscapeLayer(Boolean(wsMenuId || threadMenu), ESCAPE_LAYER_POPOVER, handleEscape);

  useEffect(() => {
    if (!wsMenuId && !threadMenu) return;
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (wsMenuRef.current?.contains(target) || wsTriggerRef.current?.contains(target)) {
        return;
      }
      if (
        threadMenuRef.current?.contains(target) ||
        (threadMenu?.mode === "popover" && threadMenu.triggerEl?.contains(target))
      ) {
        return;
      }
      closeMenus(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [wsMenuId, threadMenu, closeMenus]);

  // Dismiss any open sidebar menu when its target disappears, collapses, or goes read-only.
  useEffect(() => {
    if (!wb.sidebarOpen) {
      setWsMenuId(null);
      setThreadMenu(null);
      return;
    }
    if (wsMenuId) {
      const ws = wb.workspaces.find((w) => w.id === wsMenuId);
      const proj = ws ? wb.projects.find((p) => p.id === ws.project_id) : null;
      const env = proj ? wb.environments.find((e) => e.id === proj.environment_id) : null;
      if (
        !ws ||
        !proj ||
        collapsedProjects[proj.id] ||
        wb.connectionState !== "connected" ||
        env?.status !== "online"
      ) {
        setWsMenuId(null);
      }
    }
    if (threadMenu) {
      const thread = wb.threads.find((t) => t.id === threadMenu.threadId);
      const ws = thread ? wb.workspaces.find((w) => w.id === thread.workspace_id) : null;
      const proj = ws ? wb.projects.find((p) => p.id === ws.project_id) : null;
      const env = proj ? wb.environments.find((e) => e.id === proj.environment_id) : null;
      if (
        !thread ||
        !ws ||
        !proj ||
        collapsedProjects[proj.id] ||
        collapsedWorkspaces[ws.id] ||
        wb.connectionState !== "connected" ||
        env?.status !== "online"
      ) {
        setThreadMenu(null);
      }
    }
  }, [
    wb.sidebarOpen,
    wb.connectionState,
    wb.environments,
    wb.projects,
    wb.workspaces,
    wb.threads,
    wsMenuId,
    threadMenu,
    collapsedProjects,
    collapsedWorkspaces,
  ]);

  if (!wb.sidebarOpen) return null;

  return (
    <aside
      aria-label="Spatial Sidebar"
      className="relative flex w-[260px] shrink-0 flex-col select-none"
      style={{
        background: "var(--harn-sidebar)",
        borderRight: "1px solid var(--harn-border)",
      }}
    >
      <div
        className="flex h-[44px] shrink-0 items-center justify-between px-3"
        style={{ borderBottom: "1px solid var(--harn-border)" }}
      >
        <div
          className="inline-flex items-center gap-2 text-[14px] font-semibold tracking-[-0.025em]"
          style={{ color: "var(--harn-fg)" }}
        >
          <span
            className="inline-flex h-5 w-5 items-center justify-center rounded-[5px]"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
            aria-hidden="true"
          >
            <svg width="11" height="11" viewBox="0 0 12 12" fill="none">
              <path
                d="M2 2V10M10 2V10M2 6H10"
                stroke="currentColor"
                strokeWidth="1.9"
                strokeLinecap="square"
              />
            </svg>
          </span>
          <span>Harn</span>
        </div>

        <div className="flex items-center gap-0.5">
          <button
            type="button"
            onClick={() => wb.setActiveModal({ kind: "command_palette" })}
            title="Search & jump (Mod+K)"
            aria-label="Search"
            className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            <Search size={14} />
          </button>
          <button
            type="button"
            onClick={wb.toggleTheme}
            title={wb.theme === "dark" ? "Switch to Light theme" : "Switch to Dark theme"}
            aria-label="Toggle color theme"
            className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            {wb.theme === "dark" ? <Sun size={14} /> : <Moon size={14} />}
          </button>
          <button
            type="button"
            onClick={wb.startNewThreadDraft}
            title="New thread (Mod+N)"
            aria-label="New thread"
            className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            <SquarePen size={14} />
          </button>
        </div>
      </div>

      <div
        className="harn-scroll flex-1 overflow-y-auto px-2 py-2.5"
        onScroll={() => {
          if (wsMenuId || threadMenu) closeMenus(false);
        }}
      >
        {wb.environments.map((env) => {
          const isReconnecting = env.status === "reconnecting";
          const isDisconnected = env.status === "disconnected";
          const isOffline = isReconnecting || isDisconnected;
          const envProjects = wb.projects.filter((p) => p.environment_id === env.id);

          return (
            <section
              key={env.id}
              aria-label={`Environment ${env.label}`}
              className="mb-3.5"
              style={{ opacity: isOffline ? 0.62 : 1 }}
            >
              <div className="mb-1 flex items-center justify-between px-1.5">
                <button
                  type="button"
                  onClick={() => env.kind === "ssh" && wb.setActiveModal({ kind: "ssh_hub" })}
                  className={`inline-flex min-w-0 items-center gap-1.5 text-[12px] font-medium ${
                    env.kind === "ssh" ? "cursor-pointer hover:underline" : "cursor-default"
                  }`}
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{
                      background: isDisconnected
                        ? "var(--harn-error)"
                        : isReconnecting
                          ? "var(--harn-decision)"
                          : "var(--harn-ready)",
                    }}
                  />
                  <span className={env.kind === "ssh" ? "harn-mono truncate" : "truncate"}>
                    {env.label}
                  </span>
                  {isOffline && (
                    <span
                      className="text-[11px]"
                      style={{
                        color: isDisconnected ? "var(--harn-error-fg)" : "var(--harn-decision-fg)",
                      }}
                    >
                      {isDisconnected ? "offline" : "reconnecting"}
                    </span>
                  )}
                </button>

                {isOffline ? (
                  <button
                    type="button"
                    onClick={() => void wb.setEnvironmentStatus(env.id, "online")}
                    className="h-5 cursor-pointer rounded-[5px] px-1.5 text-[11px] font-medium"
                    style={{
                      background: "var(--harn-decision-bg)",
                      border: "1px solid var(--harn-decision-bd)",
                      color: "var(--harn-decision-fg)",
                    }}
                  >
                    Reconnect
                  </button>
                ) : (
                  <button
                    type="button"
                    onClick={() =>
                      wb.setActiveModal({ kind: "add_project", environmentId: env.id })
                    }
                    title={`Add project to ${env.label}`}
                    aria-label={`Add project to ${env.label}`}
                    className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[5px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg-muted)" }}
                  >
                    <Plus size={13} />
                  </button>
                )}
              </div>

              {wb.booted && !isOffline && envProjects.length === 0 && (
                <button
                  type="button"
                  onClick={() => wb.setActiveModal({ kind: "add_project", environmentId: env.id })}
                  className="mb-1 flex w-full cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-left text-[12px] hover:bg-[var(--harn-hover)]"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  <Plus size={12} />
                  <span>Add project...</span>
                </button>
              )}

              {envProjects.map((proj) => {
                const collapsed = Boolean(collapsedProjects[proj.id]);
                const ordered = orderProjectWorkspaces(
                  wb.workspaces.filter((w) => w.project_id === proj.id),
                );
                return (
                  <div key={proj.id} className="mb-1.5">
                    <div className="group flex items-center justify-between rounded-[6px] px-1.5 py-1">
                      <button
                        type="button"
                        onClick={() => {
                          closeMenus(false);
                          setCollapsedProjects((prev) => ({
                            ...prev,
                            [proj.id]: !prev[proj.id],
                          }));
                        }}
                        className="inline-flex min-w-0 flex-1 cursor-pointer items-center gap-1 text-left text-[13px] font-semibold"
                        style={{ color: "var(--harn-fg)" }}
                      >
                        <span style={{ color: "var(--harn-fg-muted)" }}>
                          {collapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
                        </span>
                        <span className="truncate">{proj.name}</span>
                      </button>

                      {!isOffline && (
                        <div className="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-within:opacity-100">
                          <button
                            type="button"
                            onClick={() =>
                              wb.setActiveModal({ kind: "new_workspace", projectId: proj.id })
                            }
                            aria-label={`New isolated workspace in ${proj.name}`}
                            title={`New isolated workspace in ${proj.name} (Mod+Shift+N)`}
                            className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
                            style={{ color: "var(--harn-fg-muted)" }}
                          >
                            <Plus size={11} />
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              wb.setActiveModal({ kind: "remove_project", projectId: proj.id })
                            }
                            aria-label={`Remove project ${proj.name}`}
                            className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[4px] text-[var(--harn-fg-muted)] hover:bg-[var(--harn-error-bg)] hover:text-[var(--harn-error-fg)]"
                          >
                            <Trash2 size={11} />
                          </button>
                        </div>
                      )}
                    </div>

                    {!collapsed && ordered.length === 0 && !isOffline && (
                      <button
                        type="button"
                        onClick={() =>
                          wb.setActiveModal({ kind: "new_workspace", projectId: proj.id })
                        }
                        className="ml-2.5 flex w-[calc(100%-10px)] cursor-pointer items-center gap-1.5 rounded-[6px] px-2 py-1 text-left text-[12px] hover:bg-[var(--harn-hover)]"
                        style={{ color: "var(--harn-fg-muted)" }}
                      >
                        <Plus size={11} />
                        <span>New isolated workspace...</span>
                      </button>
                    )}

                    {!collapsed &&
                      ordered.map(({ ws, depth }) => {
                        const wsThreads = wb.threads.filter((t) => t.workspace_id === ws.id);
                        const orderedThreads = orderWorkspaceThreads(wsThreads);
                        const userThreadIds = new Set(
                          wsThreads.filter((t) => t.role.kind === "user").map((t) => t.id),
                        );
                        const aggStatus = getWorkspaceAggregateStatus(wsThreads);
                        const isRoot = ws.vcs_kind === "project_folder";
                        const Icon = isRoot ? Folder : GitBranch;
                        const isActiveWs = ws.id === wb.activeWorkspaceId;
                        const wsCollapsed =
                          orderedThreads.length > 0 && Boolean(collapsedWorkspaces[ws.id]);
                        const highlightWs =
                          isActiveWs &&
                          (wb.composingNewThread || !wb.activeThread || wsCollapsed);
                        const showWsStatus = orderedThreads.length === 0 || wsCollapsed;
                        const menuOpen = wsMenuId === ws.id;
                        const visualDepth = Math.min(depth, MAX_VISUAL_TREE_DEPTH);
                        const wsDisplayTitle = getWorkspaceDisplayTitle(ws);
                        const wsSubtitle = isRoot
                          ? `${ws.branch_or_change} · Project folder`
                          : wsDisplayTitle !== ws.branch_or_change
                            ? ws.branch_or_change
                            : null;
                        const rowStyle: CSSProperties & { "--harn-branch-offset"?: string } = {
                          background: highlightWs ? "var(--harn-active)" : "transparent",
                          paddingLeft: `${BASE_ITEM_PADDING_PX + visualDepth * DEPTH_INDENT_STEP_PX}px`,
                          ...(depth > 0
                            ? {
                                "--harn-branch-offset": `${BASE_BRANCH_OFFSET_PX + (visualDepth - 1) * DEPTH_INDENT_STEP_PX}px`,
                              }
                            : {}),
                        };

                        return (
                          <div key={ws.id} className="mb-0.5">
                            <div
                              data-tree-depth={depth}
                              data-workspace-kind={isRoot ? "project_folder" : "isolated"}
                              className={`group relative flex items-center rounded-[7px] pr-2 transition-[background-color] duration-150 ${
                                depth > 0 ? "harn-child-branch" : ""
                              }`}
                              style={rowStyle}
                            >
                              {orderedThreads.length > 0 && (
                                <button
                                  type="button"
                                  aria-expanded={!wsCollapsed}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    closeMenus(false);
                                    setCollapsedWorkspaces((prev) => ({
                                      ...prev,
                                      [ws.id]: !prev[ws.id],
                                    }));
                                  }}
                                  aria-label={
                                    wsCollapsed
                                      ? `Expand threads for ${wsDisplayTitle}`
                                      : `Collapse threads for ${wsDisplayTitle}`
                                  }
                                  className="mr-0.5 inline-flex h-4 w-4 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
                                  style={{ color: "var(--harn-fg-muted)" }}
                                >
                                  {wsCollapsed ? (
                                    <ChevronRight size={12} />
                                  ) : (
                                    <ChevronDown size={12} />
                                  )}
                                </button>
                              )}

                              <button
                                type="button"
                                disabled={isOffline}
                                onClick={() => wb.selectWorkspace(ws.id)}
                                className={`flex min-w-0 flex-1 cursor-pointer items-center justify-between gap-2 text-left disabled:cursor-not-allowed ${
                                  wsSubtitle ? "py-1.5" : "py-1.25"
                                }`}
                              >
                                <div className="flex min-w-0 flex-col gap-0.5">
                                  <span
                                    className="inline-flex min-w-0 items-center gap-1"
                                    style={{
                                      color: highlightWs ? "var(--harn-fg)" : "var(--harn-fg-2)",
                                    }}
                                  >
                                    <Icon
                                      aria-hidden="true"
                                      size={12}
                                      className="shrink-0 text-[var(--harn-fg-muted)]"
                                    />
                                    <span
                                      className={
                                        wsSubtitle
                                          ? "truncate text-[13px] font-medium"
                                          : "harn-mono truncate text-[12.5px] font-medium"
                                      }
                                    >
                                      {wsDisplayTitle}
                                    </span>
                                  </span>
                                  {wsSubtitle && (
                                    <span
                                      className="harn-mono truncate text-[11.5px]"
                                      style={{ color: "var(--harn-fg-muted)" }}
                                    >
                                      {wsSubtitle}
                                    </span>
                                  )}
                                </div>

                                <span className="flex shrink-0 items-center gap-1.5">
                                  {wsCollapsed && (
                                    <span
                                      aria-label={`${orderedThreads.length} ${orderedThreads.length === 1 ? "thread" : "threads"}`}
                                      className="harn-mono rounded-[4px] px-1.5 py-0.5 text-[10.5px] leading-none"
                                      style={{
                                        background: "var(--harn-elevated)",
                                        border: "1px solid var(--harn-border)",
                                        color: "var(--harn-fg-muted)",
                                      }}
                                    >
                                      {orderedThreads.length}
                                    </span>
                                  )}
                                  {showWsStatus && (
                                    <span
                                      className={`shrink-0 ${
                                        !isOffline
                                          ? menuOpen
                                            ? "hidden"
                                            : "group-hover:hidden group-focus-within:hidden"
                                          : ""
                                      }`}
                                    >
                                      <StatusGlyph state={aggStatus} />
                                    </span>
                                  )}
                                </span>
                              </button>

                              {!isOffline && (
                                <button
                                  type="button"
                                  aria-haspopup="menu"
                                  aria-expanded={menuOpen}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    setThreadMenu(null);
                                    if (menuOpen) {
                                      wsTriggerRef.current = null;
                                      setWsMenuId(null);
                                    } else {
                                      wsTriggerRef.current = e.currentTarget;
                                      setWsMenuId(ws.id);
                                    }
                                  }}
                                  aria-label={`Workspace actions for ${ws.name}`}
                                  className={`${
                                    menuOpen
                                      ? "inline-flex"
                                      : "hidden group-hover:inline-flex group-focus-within:inline-flex"
                                  } h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[5px] hover:bg-[var(--harn-hover)]`}
                                  style={{ color: "var(--harn-fg-2)" }}
                                >
                                  <MoreHorizontal size={14} />
                                </button>
                              )}

                              {!isOffline && menuOpen && (
                                <div
                                  ref={wsMenuRef}
                                  className="absolute right-2 top-9 z-40 flex w-[188px] flex-col gap-0.5 rounded-[8px] p-1"
                                  style={{
                                    background: "var(--harn-canvas)",
                                    border: "1px solid var(--harn-border-strong)",
                                    boxShadow: "var(--harn-popover-shadow)",
                                  }}
                                >
                                  <button
                                    type="button"
                                    onClick={() => {
                                      closeMenus(false);
                                      wb.setActiveModal({
                                        kind: "new_workspace",
                                        projectId: ws.project_id,
                                        parentWorkspaceId: ws.id,
                                      });
                                    }}
                                    className="flex cursor-pointer items-center gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
                                    style={{ color: "var(--harn-fg)" }}
                                  >
                                    <GitFork size={12} />
                                    <span>Create child worktree</span>
                                  </button>
                                  {isRoot ? (
                                    <div
                                      aria-disabled="true"
                                      className="px-2 py-1.5 text-[12.5px] text-[var(--harn-fg-muted)]"
                                      title="Cannot remove the project folder separately. Use Remove project on the project row."
                                    >
                                      Removed with project
                                    </div>
                                  ) : (
                                    <button
                                      type="button"
                                      onClick={() => {
                                        closeMenus(false);
                                        wb.setActiveModal({
                                          kind: "remove_workspace",
                                          workspaceId: ws.id,
                                        });
                                      }}
                                      className="flex cursor-pointer items-center gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-error-bg)]"
                                      style={{ color: "var(--harn-error-fg)" }}
                                    >
                                      <Trash2 size={12} />
                                      <span>Remove workspace</span>
                                    </button>
                                  )}
                                </div>
                              )}
                            </div>

                            {!wsCollapsed &&
                              orderedThreads.map((t) => {
                                const isChildWorker =
                                  t.role.kind === "worker" &&
                                  Boolean(t.parent_thread_id && userThreadIds.has(t.parent_thread_id));
                                const isThreadActive =
                                  !wb.composingNewThread &&
                                  isActiveWs &&
                                  wb.activeThread?.id === t.id;
                                const threadTitle = t.title.trim() || "Untitled thread";
                                const threadDepth = Math.min(visualDepth + 1, MAX_VISUAL_TREE_DEPTH);
                                const threadPaddingLeft =
                                  BASE_ITEM_PADDING_PX +
                                  threadDepth * DEPTH_INDENT_STEP_PX +
                                  (isChildWorker ? WORKER_EXTRA_INDENT_PX : 0);
                                const popoverOpen =
                                  threadMenu?.mode === "popover" && threadMenu.threadId === t.id;

                                return (
                                  <div
                                    key={t.id}
                                    data-sidebar-thread-id={t.id}
                                    onContextMenu={(e) => {
                                      if (isOffline) return;
                                      e.preventDefault();
                                      setWsMenuId(null);
                                      wsTriggerRef.current = null;
                                      const rowButton = e.currentTarget.querySelector<HTMLElement>(
                                        "button",
                                      );
                                      setThreadMenu({
                                        threadId: t.id,
                                        threadTitle,
                                        mode: "context",
                                        x: e.clientX,
                                        y: e.clientY + 4,
                                        triggerEl: rowButton,
                                      });
                                    }}
                                    className={`group/thread relative mt-0.5 flex items-center rounded-[6px] pr-2 transition-[background-color] duration-150 ${
                                      isThreadActive
                                        ? "bg-[var(--harn-active)]"
                                        : "hover:bg-[var(--harn-hover)]"
                                    }`}
                                    style={{
                                      paddingLeft: `${threadPaddingLeft}px`,
                                    }}
                                  >
                                    <button
                                      type="button"
                                      disabled={isOffline}
                                      onClick={() => wb.selectThread(t.workspace_id, t.id)}
                                      className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 py-1 text-left disabled:cursor-not-allowed"
                                    >
                                      {isChildWorker && (
                                        <CornerDownRight
                                          aria-hidden="true"
                                          size={11}
                                          className="shrink-0 text-[var(--harn-fg-muted)]"
                                        />
                                      )}
                                      <span className="shrink-0">
                                        <StatusGlyph state={t.status.state} />
                                      </span>
                                      <span
                                        className={`truncate text-[12.5px] ${
                                          isThreadActive ? "font-medium" : ""
                                        }`}
                                        style={{
                                          color: isThreadActive
                                            ? "var(--harn-fg)"
                                            : "var(--harn-fg-2)",
                                        }}
                                      >
                                        {threadTitle}
                                      </span>
                                    </button>

                                    {!isOffline && (
                                      <button
                                        type="button"
                                        aria-haspopup="menu"
                                        aria-expanded={popoverOpen}
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          setWsMenuId(null);
                                          wsTriggerRef.current = null;
                                          if (popoverOpen) {
                                            setThreadMenu(null);
                                          } else {
                                            const rect = e.currentTarget.getBoundingClientRect();
                                            setThreadMenu({
                                              threadId: t.id,
                                              threadTitle,
                                              mode: "popover",
                                              x: rect.right - MENU_WIDTH_PX,
                                              y: rect.bottom + 4,
                                              triggerEl: e.currentTarget,
                                            });
                                          }
                                        }}
                                        aria-label={`Thread actions for ${threadTitle}`}
                                        className={`${
                                          popoverOpen
                                            ? "inline-flex"
                                            : "hidden group-hover/thread:inline-flex group-focus-within/thread:inline-flex"
                                        } h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[5px] hover:bg-[var(--harn-hover)]`}
                                        style={{ color: "var(--harn-fg-2)" }}
                                      >
                                        <MoreHorizontal size={13} />
                                      </button>
                                    )}
                                  </div>
                                );
                              })}
                          </div>
                        );
                      })}
                  </div>
                );
              })}
            </section>
          );
        })}

        <button
          type="button"
          onClick={() => wb.setActiveModal({ kind: "ssh_hub" })}
          className="mt-1 flex w-full cursor-pointer items-center gap-2 rounded-[7px] px-2 py-1.5 text-[12.5px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
          style={{ color: "var(--harn-fg-muted)" }}
        >
          <Server size={13} />
          <span>Connect SSH host...</span>
        </button>
      </div>

      <QuotaHud />

      {threadMenu && (
        <SidebarThreadMenu
          menu={threadMenu}
          menuRef={threadMenuRef}
          blocker={wb.getThreadDeleteState(threadMenu.threadId).blocker}
          onClose={closeMenus}
          onHandOff={() => {
            const targetId = threadMenu.threadId;
            closeMenus(false);
            wb.setActiveModal({ kind: "hand_off", threadId: targetId });
          }}
          onDelete={() => {
            const targetId = threadMenu.threadId;
            closeMenus(false);
            wb.setActiveModal({ kind: "delete_thread", threadId: targetId });
          }}
        />
      )}
    </aside>
  );
}
