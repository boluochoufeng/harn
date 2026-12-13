import { useEffect, useState, type CSSProperties } from "react";
import {
  ChevronDown,
  ChevronRight,
  GitFork,
  Moon,
  MoreHorizontal,
  Plus,
  Search,
  Server,
  SquarePen,
  Sun,
  Trash2,
  Unlink,
} from "lucide-react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import type { Workspace } from "@/generated/protocol";
import { getWorkspaceAggregateStatus, useWorkbench } from "@/state/workbenchStore";
import { QuotaHud } from "./QuotaHud";

/** Cap visual indentation so deep child worktree chains stay legible in the 260px sidebar. */
const MAX_VISUAL_TREE_DEPTH = 4;
const BASE_ITEM_PADDING_PX = 10;
const DEPTH_INDENT_STEP_PX = 14;
const BASE_BRANCH_OFFSET_PX = 14;

export interface OrderedWorkspace {
  ws: Workspace;
  depth: number;
}

export function orderProjectWorkspaces(projectWorkspaces: Workspace[]): OrderedWorkspace[] {
  const sorted = [...projectWorkspaces].sort(
    (a, b) =>
      a.sort_order - b.sort_order ||
      a.created_at_ms - b.created_at_ms ||
      a.id.localeCompare(b.id),
  );
  const byId = new Set(sorted.map((w) => w.id));
  const childrenMap = new Map<string, Workspace[]>();
  const roots: Workspace[] = [];

  for (const ws of sorted) {
    const parentId = ws.parent_workspace_id;
    if (parentId && parentId !== ws.id && byId.has(parentId)) {
      const list = childrenMap.get(parentId) ?? [];
      list.push(ws);
      childrenMap.set(parentId, list);
    } else {
      roots.push(ws);
    }
  }

  const result: OrderedWorkspace[] = [];
  const visited = new Set<string>();

  const visit = (ws: Workspace, depth: number) => {
    if (visited.has(ws.id)) return;
    visited.add(ws.id);
    result.push({ ws, depth });
    for (const child of childrenMap.get(ws.id) ?? []) {
      visit(child, depth + 1);
    }
  };

  for (const root of roots) {
    visit(root, 0);
  }

  // Fallback for cyclic parent references so no workspace is ever dropped from the sidebar.
  for (const ws of sorted) {
    if (!visited.has(ws.id)) {
      visit(ws, 0);
    }
  }

  return result;
}

export function SpatialSidebar() {
  const wb = useWorkbench();
  const [collapsedProjects, setCollapsedProjects] = useState<Record<string, boolean>>({});
  const [wsMenuId, setWsMenuId] = useState<string | null>(null);

  useEffect(() => {
    if (!wsMenuId) return;
    const onPointerDown = () => setWsMenuId(null);
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [wsMenuId]);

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

      <div className="harn-scroll flex-1 overflow-y-auto px-2 py-2.5">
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
                  <span>Add local project...</span>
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
                        onClick={() =>
                          setCollapsedProjects((prev) => ({
                            ...prev,
                            [proj.id]: !prev[proj.id],
                          }))
                        }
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
                            title={`New worktree or branch in ${proj.name} (Mod+Shift+N)`}
                            className="inline-flex h-5 cursor-pointer items-center gap-0.5 rounded-[4px] px-1.5 text-[11.5px] hover:bg-[var(--harn-hover)]"
                            style={{ color: "var(--harn-fg-muted)" }}
                          >
                            <Plus size={11} />
                            <span>ws</span>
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
                        <span>New workspace...</span>
                      </button>
                    )}

                    {!collapsed &&
                      ordered.map(({ ws, depth }) => {
                        const wsThreads = wb.threads.filter((t) => t.workspace_id === ws.id);
                        const aggStatus = getWorkspaceAggregateStatus(wsThreads);
                        const primaryThread =
                          wsThreads.find((t) => t.status.state === aggStatus) ?? wsThreads[0];
                        const isActive = ws.id === wb.activeWorkspaceId;
                        const menuOpen = wsMenuId === ws.id;
                        const visualDepth = Math.min(depth, MAX_VISUAL_TREE_DEPTH);
                        const rowStyle: CSSProperties & { "--harn-branch-offset"?: string } = {
                          background: isActive ? "var(--harn-active)" : "transparent",
                          paddingLeft: `${BASE_ITEM_PADDING_PX + visualDepth * DEPTH_INDENT_STEP_PX}px`,
                          ...(depth > 0
                            ? {
                                "--harn-branch-offset": `${BASE_BRANCH_OFFSET_PX + (visualDepth - 1) * DEPTH_INDENT_STEP_PX}px`,
                              }
                            : {}),
                        };

                        return (
                          <div
                            key={ws.id}
                            data-tree-depth={depth}
                            className={`group relative mb-0.5 flex items-center rounded-[7px] pr-2 transition-[background-color] duration-150 ${
                              depth > 0 ? "harn-child-branch" : ""
                            }`}
                            style={rowStyle}
                          >
                            <button
                              type="button"
                              disabled={isOffline}
                              onClick={() => wb.selectWorkspace(ws.id)}
                              className="flex min-w-0 flex-1 cursor-pointer items-center justify-between gap-2 py-1.5 text-left disabled:cursor-not-allowed"
                            >
                              <div className="flex min-w-0 flex-col gap-0.5">
                                <span
                                  className="truncate text-[13px] font-medium"
                                  style={{
                                    color: isActive ? "var(--harn-fg)" : "var(--harn-fg-2)",
                                  }}
                                >
                                  {primaryThread?.title ?? ws.name}
                                </span>
                                <span
                                  className="harn-mono truncate text-[11.5px]"
                                  style={{ color: "var(--harn-fg-muted)" }}
                                >
                                  {ws.branch_or_change}
                                  {wsThreads.length > 1 ? ` · ${wsThreads.length} tabs` : ""}
                                </span>
                              </div>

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
                            </button>

                            {!isOffline && (
                              <button
                                type="button"
                                onMouseDown={(e) => e.stopPropagation()}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  setWsMenuId(menuOpen ? null : ws.id);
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
                                onMouseDown={(e) => e.stopPropagation()}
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
                                    setWsMenuId(null);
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
                                <button
                                  type="button"
                                  onClick={() => {
                                    setWsMenuId(null);
                                    wb.setActiveModal({
                                      kind: "remove_workspace",
                                      workspaceId: ws.id,
                                    });
                                  }}
                                  className="flex cursor-pointer items-center gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-error-bg)]"
                                  style={{ color: "var(--harn-error-fg)" }}
                                >
                                  {ws.vcs_kind === "git_worktree" ? (
                                    <Trash2 size={12} />
                                  ) : (
                                    <Unlink size={12} />
                                  )}
                                  <span>
                                    {ws.vcs_kind === "git_worktree"
                                      ? "Remove workspace"
                                      : "Unregister workspace"}
                                  </span>
                                </button>
                              </div>
                            )}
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
    </aside>
  );
}
