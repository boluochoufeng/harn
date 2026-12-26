import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type RefObject,
} from "react";
import { createPortal } from "react-dom";
import {
  ChevronDown,
  ChevronRight,
  Folder,
  GitBranch,
  GitFork,
  Moon,
  MoreHorizontal,
  Plus,
  Search,
  Server,
  SquarePen,
  Sun,
  Trash2,
} from "lucide-react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import { ESCAPE_LAYER_POPOVER, useEscapeLayer } from "@/hooks/useEscapeLayer";
import {
  findProjectRootWorkspace,
  getWorkspaceDisplayTitle,
  isRootWorkspace,
  orderProjectWorkspaces,
} from "@/lib/workspaceTree";
import { getWorkspaceAggregateStatus, useWorkbench } from "@/state/workbenchStore";
import { QuotaHud } from "./QuotaHud";

/** Cap visual indentation so deep child worktree chains stay legible in the 260px sidebar. */
const MAX_VISUAL_TREE_DEPTH = 4;
/** Base left indent (px) so top-level workspaces sit cleanly beneath project titles. */
const BASE_ITEM_PADDING_PX = 20;
/** Additional left indent (px) per nested child worktree depth level. */
const DEPTH_INDENT_STEP_PX = 14;
/** Horizontal offset (px) to align child L-connectors with parent 12px workspace icon centers. */
const BASE_BRANCH_OFFSET_PX = 25;
/** Viewport-clamped width (px) for the portaled workspace action menu. */
const WS_MENU_WIDTH_PX = 196;
/** Estimated height (px) for flipping the workspace action menu upward near the viewport bottom. */
const WS_MENU_ESTIMATED_HEIGHT_PX = 92;
/** Viewport-clamped width (px) for the portaled project create menu. */
const PROJECT_MENU_WIDTH_PX = 236;
/** Estimated height (px) for flipping the project create menu upward near the viewport bottom. */
const PROJECT_MENU_ESTIMATED_HEIGHT_PX = 116;

type WorkspaceMenuState = {
  kind: "workspace";
  wsId: string;
  x: number;
  y: number;
  triggerEl: HTMLElement | null;
};

type ProjectMenuState = {
  kind: "project";
  projectId: string;
  x: number;
  y: number;
  triggerEl: HTMLElement | null;
};

type SidebarMenuState = WorkspaceMenuState | ProjectMenuState;

type ResolvedProjectMenu = ProjectMenuState & {
  projectName: string;
  rootWorkspaceId: string | null;
  rootLabel: string;
  rootPath: string;
  isPlainDirectory: boolean;
};

type ResolvedWorkspaceMenu = WorkspaceMenuState & {
  projectId: string;
  wsName: string;
  isRoot: boolean;
  isPlainDirectory: boolean;
};

function computeMenuCoords(
  trigger: HTMLElement,
  widthPx: number,
  estimatedHeightPx: number,
): { x: number; y: number } {
  const rect = trigger.getBoundingClientRect();
  const x = Math.max(8, Math.min(rect.right - widthPx, window.innerWidth - widthPx - 8));
  const spaceBelow = window.innerHeight - rect.bottom;
  const openUpward = spaceBelow < estimatedHeightPx + 12 && rect.top > estimatedHeightPx + 12;
  const rawY = openUpward ? rect.top - estimatedHeightPx - 4 : rect.bottom + 4;
  const y = Math.max(8, Math.min(rawY, window.innerHeight - estimatedHeightPx - 8));
  return { x, y };
}

function handleMenuKeyDown(
  e: ReactKeyboardEvent<HTMLDivElement>,
  menuRef: RefObject<HTMLDivElement | null>,
  onClose: (restoreFocus: boolean) => void,
) {
  if (e.key === "Escape") {
    e.preventDefault();
    onClose(true);
    return;
  }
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
  }
}

function SidebarProjectMenu({
  menu,
  menuRef,
  onClose,
  onNewThread,
  onNewWorktree,
}: {
  menu: ResolvedProjectMenu;
  menuRef: RefObject<HTMLDivElement | null>;
  onClose: (restoreFocus: boolean) => void;
  onNewThread: () => void;
  onNewWorktree: () => void;
}) {
  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>(
      'button[role="menuitem"]:not(:disabled)',
    );
    if (first) {
      first.focus();
    } else {
      menuRef.current?.focus();
    }
  }, [menu.projectId, menu.x, menu.y, menuRef]);

  const rootSubtitle = !menu.rootWorkspaceId
    ? "Project folder unavailable"
    : menu.isPlainDirectory
      ? "In project folder"
      : `In project root · ${menu.rootLabel}`;
  const worktreeDisabled = !menu.rootWorkspaceId || menu.isPlainDirectory;
  const worktreeSubtitle = !menu.rootWorkspaceId
    ? "Project folder unavailable"
    : menu.isPlainDirectory
      ? "Requires a Git repository"
      : "Create isolated Git worktree";
  const worktreeTitle = !menu.rootWorkspaceId
    ? "Project folder unavailable"
    : menu.isPlainDirectory
      ? "Requires a Git repository"
      : "Create an isolated Git worktree (Mod+Shift+N)";

  return createPortal(
    <div
      ref={menuRef}
      tabIndex={-1}
      role="menu"
      aria-label={`New actions for ${menu.projectName}`}
      onKeyDown={(e) => handleMenuKeyDown(e, menuRef, onClose)}
      className="fixed z-50 flex w-[236px] flex-col gap-0.5 rounded-[8px] p-1 outline-none"
      style={{
        left: menu.x,
        top: menu.y,
        background: "var(--harn-canvas)",
        border: "1px solid var(--harn-border-strong)",
        boxShadow: "var(--harn-popover-shadow)",
      }}
    >
      <button
        type="button"
        role="menuitem"
        disabled={!menu.rootWorkspaceId}
        title={menu.rootPath || undefined}
        onClick={onNewThread}
        className="flex cursor-pointer items-start gap-2 rounded-[5px] px-2 py-1.5 text-left enabled:hover:bg-[var(--harn-hover)] enabled:focus:bg-[var(--harn-hover)] focus:outline-none disabled:cursor-not-allowed disabled:opacity-55"
        style={{ color: "var(--harn-fg)" }}
      >
        <SquarePen size={12} className="mt-[3px] shrink-0" style={{ color: "var(--harn-fg-2)" }} />
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-[12.5px] font-medium leading-tight">New thread</span>
          <span
            className="harn-mono truncate text-[11px] leading-tight"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            {rootSubtitle}
          </span>
        </span>
      </button>
      <button
        type="button"
        role="menuitem"
        disabled={worktreeDisabled}
        title={worktreeTitle}
        onClick={onNewWorktree}
        className="flex cursor-pointer items-start gap-2 rounded-[5px] px-2 py-1.5 text-left enabled:hover:bg-[var(--harn-hover)] enabled:focus:bg-[var(--harn-hover)] focus:outline-none disabled:cursor-not-allowed disabled:opacity-55"
        style={{ color: worktreeDisabled ? "var(--harn-fg-muted)" : "var(--harn-fg)" }}
      >
        <GitFork
          size={12}
          className="mt-[3px] shrink-0"
          style={{ color: worktreeDisabled ? "var(--harn-fg-muted)" : "var(--harn-fg-2)" }}
        />
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-[12.5px] font-medium leading-tight">New worktree</span>
          <span
            className="truncate text-[11px] leading-tight"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            {worktreeSubtitle}
          </span>
        </span>
      </button>
    </div>,
    document.body,
  );
}

function SidebarWorkspaceMenu({
  menu,
  menuRef,
  onClose,
  onCreateChild,
  onRemoveWorkspace,
}: {
  menu: ResolvedWorkspaceMenu;
  menuRef: RefObject<HTMLDivElement | null>;
  onClose: (restoreFocus: boolean) => void;
  onCreateChild: () => void;
  onRemoveWorkspace: () => void;
}) {
  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>(
      'button[role="menuitem"]:not(:disabled)',
    );
    if (first) {
      first.focus();
    } else {
      menuRef.current?.focus();
    }
  }, [menu.wsId, menu.x, menu.y, menuRef]);

  return createPortal(
    <div
      ref={menuRef}
      tabIndex={-1}
      role="menu"
      aria-label={`Workspace actions menu for ${menu.wsName}`}
      onKeyDown={(e) => handleMenuKeyDown(e, menuRef, onClose)}
      className="fixed z-50 flex w-[196px] flex-col gap-0.5 rounded-[8px] p-1 outline-none"
      style={{
        left: menu.x,
        top: menu.y,
        background: "var(--harn-canvas)",
        border: "1px solid var(--harn-border-strong)",
        boxShadow: "var(--harn-popover-shadow)",
      }}
    >
      <button
        type="button"
        role="menuitem"
        disabled={menu.isPlainDirectory}
        title={menu.isPlainDirectory ? "Requires a Git repository" : undefined}
        onClick={onCreateChild}
        className="flex cursor-pointer items-start gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] enabled:hover:bg-[var(--harn-hover)] enabled:focus:bg-[var(--harn-hover)] focus:outline-none disabled:cursor-not-allowed disabled:opacity-55"
        style={{ color: menu.isPlainDirectory ? "var(--harn-fg-muted)" : "var(--harn-fg)" }}
      >
        <GitFork size={12} className="mt-[3px] shrink-0" />
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="leading-tight">Create child worktree</span>
          {menu.isPlainDirectory && (
            <span className="text-[11px] leading-tight text-[var(--harn-fg-muted)]">
              Requires a Git repository
            </span>
          )}
        </span>
      </button>
      {menu.isRoot ? (
        <div
          role="menuitem"
          aria-disabled="true"
          className="px-2 py-1.5 text-[12.5px] text-[var(--harn-fg-muted)]"
          title="Cannot remove the project root separately. Use Remove project on the project row."
        >
          Removed with project
        </div>
      ) : (
        <button
          type="button"
          role="menuitem"
          onClick={onRemoveWorkspace}
          className="flex cursor-pointer items-center gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] hover:bg-[var(--harn-error-bg)] focus:bg-[var(--harn-error-bg)] focus:outline-none"
          style={{ color: "var(--harn-error-fg)" }}
        >
          <Trash2 size={12} />
          <span>Remove workspace</span>
        </button>
      )}
    </div>,
    document.body,
  );
}

export function SpatialSidebar() {
  const wb = useWorkbench();
  const [collapsedProjects, setCollapsedProjects] = useState<Record<string, boolean>>({});
  const [menu, setMenu] = useState<SidebarMenuState | null>(null);

  const menuRef = useRef<HTMLDivElement | null>(null);
  const prevActiveWsIdRef = useRef<string | null>(wb.activeWorkspaceId);
  const prevJumpNonceRef = useRef(wb.focusJumpNonce);

  const closeMenus = useCallback(
    (restoreFocus = false) => {
      const returnEl = restoreFocus ? menu?.triggerEl ?? null : null;
      setMenu(null);
      if (returnEl && returnEl.isConnected) {
        returnEl.focus();
      }
    },
    [menu],
  );

  const handleEscape = useCallback(() => closeMenus(true), [closeMenus]);
  useEscapeLayer(Boolean(menu), ESCAPE_LAYER_POPOVER, handleEscape);

  // Auto-expand the destination project on workspace changes or explicit focus jumps (`Mod+J`).
  useEffect(() => {
    const workspaceChanged = prevActiveWsIdRef.current !== wb.activeWorkspaceId;
    const jumped = prevJumpNonceRef.current !== wb.focusJumpNonce;
    prevActiveWsIdRef.current = wb.activeWorkspaceId;
    prevJumpNonceRef.current = wb.focusJumpNonce;
    if (!wb.activeWorkspaceId || (!workspaceChanged && !jumped)) return;
    const ws = wb.workspaces.find((w) => w.id === wb.activeWorkspaceId);
    if (!ws) return;
    setCollapsedProjects((current) =>
      current[ws.project_id] ? { ...current, [ws.project_id]: false } : current,
    );
  }, [wb.activeWorkspaceId, wb.focusJumpNonce, wb.workspaces]);

  useEffect(() => {
    if (!menu) return;
    const isInsideMenuOrTrigger = (target: Node | null) =>
      Boolean(target && (menuRef.current?.contains(target) || menu.triggerEl?.contains(target)));
    const onPointerDown = (e: MouseEvent) => {
      if (isInsideMenuOrTrigger(e.target as Node | null)) return;
      closeMenus(false);
    };
    const onFocusIn = (e: FocusEvent) => {
      if (isInsideMenuOrTrigger(e.target as Node | null)) return;
      closeMenus(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("focusin", onFocusIn);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("focusin", onFocusIn);
    };
  }, [menu, closeMenus]);

  // Dismiss any open sidebar menu when a modal opens or its target disappears, collapses, or goes read-only.
  useEffect(() => {
    if (!wb.sidebarOpen || wb.activeModal) {
      setMenu(null);
      return;
    }
    if (!menu) return;
    if (menu.kind === "workspace") {
      const ws = wb.workspaces.find((w) => w.id === menu.wsId);
      const proj = ws ? wb.projects.find((p) => p.id === ws.project_id) : null;
      const env = proj ? wb.environments.find((e) => e.id === proj.environment_id) : null;
      if (
        !ws ||
        !proj ||
        collapsedProjects[proj.id] ||
        wb.connectionState !== "connected" ||
        env?.status !== "online"
      ) {
        const hadFocus = Boolean(menuRef.current?.contains(document.activeElement));
        closeMenus(hadFocus);
      }
      return;
    }
    const proj = wb.projects.find((p) => p.id === menu.projectId);
    const env = proj ? wb.environments.find((e) => e.id === proj.environment_id) : null;
    if (!proj || wb.connectionState !== "connected" || env?.status !== "online") {
      const hadFocus = Boolean(menuRef.current?.contains(document.activeElement));
      closeMenus(hadFocus);
    }
  }, [
    wb.sidebarOpen,
    wb.activeModal,
    wb.connectionState,
    wb.environments,
    wb.projects,
    wb.workspaces,
    menu,
    collapsedProjects,
    closeMenus,
  ]);

  if (!wb.sidebarOpen) return null;

  const showEnvSections = wb.environments.length > 1;
  const singleEnv = !showEnvSections ? (wb.environments[0] ?? null) : null;
  const singleEnvConnecting = !showEnvSections && wb.connectionState === "connecting";
  const singleEnvReconnecting =
    !showEnvSections &&
    wb.connectionState === "connected" &&
    singleEnv?.status === "reconnecting";
  const singleEnvError =
    !showEnvSections &&
    (wb.connectionState === "error" ||
      (wb.connectionState === "connected" && singleEnv?.status === "disconnected"));
  const singleEnvUnavailable = singleEnvConnecting || singleEnvReconnecting || singleEnvError;

  const renderProjectGroup = (
    proj: (typeof wb.projects)[number],
    isEnvOffline: boolean,
  ) => {
    const collapsed = Boolean(collapsedProjects[proj.id]);
    const projWorkspaces = wb.workspaces.filter((w) => w.project_id === proj.id);
    const ordered = orderProjectWorkspaces(projWorkspaces, proj.root_workspace_id);
    const projectMenuOpen = menu?.kind === "project" && menu.projectId === proj.id;
    const hasActiveWs = projWorkspaces.some((w) => w.id === wb.activeWorkspaceId);
    const collapsedActive = collapsed && hasActiveWs;
    const collapsedStatus = collapsed
      ? getWorkspaceAggregateStatus(
          wb.threads.filter((t) => projWorkspaces.some((w) => w.id === t.workspace_id)),
        )
      : null;

    return (
      <div key={proj.id} className="mb-2 space-y-0.5">
        <div
          className={`group flex items-center justify-between rounded-[6px] px-1.5 py-1 transition-[background-color] duration-150 ${
            collapsedActive ? "" : "hover:bg-[var(--harn-hover)]"
          }`}
          style={{
            background: collapsedActive ? "var(--harn-active)" : undefined,
          }}
        >
          <button
            type="button"
            aria-expanded={!collapsed}
            onClick={() => {
              closeMenus(false);
              setCollapsedProjects((prev) => ({
                ...prev,
                [proj.id]: !prev[proj.id],
              }));
            }}
            className="inline-flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left text-[13px] font-semibold"
            style={{ color: "var(--harn-fg)" }}
          >
            <span style={{ color: "var(--harn-fg-muted)" }}>
              {collapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
            </span>
            <span className="truncate">{proj.name}</span>
          </button>

          {collapsedStatus && collapsedStatus !== "idle" && (
            <span className="mr-1 shrink-0">
              <StatusGlyph state={collapsedStatus} />
            </span>
          )}

          {!isEnvOffline && (
            <div
              className={`flex shrink-0 items-center gap-0.5 transition-opacity duration-150 ${
                projectMenuOpen
                  ? "opacity-100"
                  : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100"
              }`}
            >
              <button
                type="button"
                aria-haspopup="menu"
                aria-expanded={projectMenuOpen}
                onClick={(e) => {
                  e.stopPropagation();
                  if (projectMenuOpen) {
                    closeMenus(true);
                  } else {
                    const { x, y } = computeMenuCoords(
                      e.currentTarget,
                      PROJECT_MENU_WIDTH_PX,
                      PROJECT_MENU_ESTIMATED_HEIGHT_PX,
                    );
                    setMenu({
                      kind: "project",
                      projectId: proj.id,
                      x,
                      y,
                      triggerEl: e.currentTarget,
                    });
                  }
                }}
                aria-label={`New thread or worktree in ${proj.name}`}
                title={`New in ${proj.name}`}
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

        {!collapsed && ordered.length === 0 && !isEnvOffline && (
          <button
            type="button"
            onClick={() =>
              wb.setActiveModal({ kind: "new_workspace", projectId: proj.id })
            }
            className="ml-5 flex w-[calc(100%-20px)] cursor-pointer items-center gap-1.5 rounded-[6px] px-2 py-1 text-left text-[12px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <Plus size={11} />
            <span>New isolated workspace...</span>
          </button>
        )}

        {!collapsed &&
          ordered.map(({ ws, depth }) => {
            const wsThreads = wb.threads.filter((t) => t.workspace_id === ws.id);
            const aggStatus = getWorkspaceAggregateStatus(wsThreads);
            const isPlainFolder = ws.vcs_kind === "plain_directory";
            const isRoot = isRootWorkspace(ws, proj.root_workspace_id);
            const Icon = isPlainFolder ? Folder : GitBranch;
            const isActiveWs = ws.id === wb.activeWorkspaceId;
            const menuOpen = menu?.kind === "workspace" && menu.wsId === ws.id;
            const visualDepth = Math.min(depth, MAX_VISUAL_TREE_DEPTH);
            const wsTitle = isRoot
              ? ws.branch_or_change
              : getWorkspaceDisplayTitle(ws);
            const wsSubtitle = isRoot
              ? null
              : wsTitle !== ws.branch_or_change
                ? ws.branch_or_change
                : null;
            const singleLine = !wsSubtitle;
            const rowStyle: CSSProperties & { "--harn-branch-offset"?: string } = {
              background: isActiveWs ? "var(--harn-active)" : undefined,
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
                data-workspace-kind={isRoot ? "project_folder" : "isolated"}
                data-workspace-icon={isPlainFolder ? "folder" : "branch"}
                className={`group relative flex items-center gap-1 rounded-[7px] pr-1.5 transition-[background-color] duration-150 ${
                  isActiveWs ? "" : "hover:bg-[var(--harn-hover)]"
                } ${depth > 0 ? "harn-child-branch" : ""} ${
                  singleLine ? "" : "harn-child-branch-multiline"
                }`}
                style={rowStyle}
              >
                <button
                  type="button"
                  disabled={isEnvOffline}
                  aria-current={isActiveWs ? "true" : undefined}
                  title={isRoot ? `${ws.path} (root)` : ws.path}
                  onClick={() => wb.selectWorkspace(ws.id)}
                  className={`flex min-w-0 flex-1 cursor-pointer justify-between gap-2 text-left disabled:cursor-not-allowed ${
                    singleLine ? "items-center py-[5px]" : "items-start py-1.5"
                  }`}
                >
                  <span
                    className={`flex min-w-0 flex-1 gap-1.5 ${
                      singleLine ? "items-center" : "items-start"
                    }`}
                  >
                    <Icon
                      aria-hidden="true"
                      size={12}
                      className={`shrink-0 ${singleLine ? "" : "mt-[3px]"}`}
                      style={{
                        color: isActiveWs ? "var(--harn-fg-2)" : "var(--harn-fg-muted)",
                      }}
                    />
                    <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span
                        className={`truncate text-[12.5px] font-medium ${
                          singleLine ? "harn-mono" : ""
                        }`}
                        style={{
                          color: isActiveWs ? "var(--harn-fg)" : "var(--harn-fg-2)",
                        }}
                      >
                        {wsTitle}
                      </span>
                      {wsSubtitle && (
                        <span
                          className="harn-mono truncate text-[11px]"
                          style={{ color: "var(--harn-fg-muted)" }}
                        >
                          {wsSubtitle}
                        </span>
                      )}
                    </span>
                  </span>

                  <span
                    className={`flex shrink-0 items-center gap-1.5 ${
                      singleLine ? "" : "mt-0.5"
                    }`}
                  >
                    {isRoot && (
                      <span
                        className="harn-mono rounded-[4px] px-[5px] py-[1px] text-[10px] leading-none"
                        style={{
                          background: "var(--harn-elevated)",
                          border: "1px solid var(--harn-border)",
                          color: "var(--harn-fg-muted)",
                        }}
                      >
                        root
                      </span>
                    )}
                    {wsThreads.length > 1 && (
                      <span
                        aria-label={`${wsThreads.length} threads`}
                        className="harn-mono text-[10.5px] leading-none"
                        style={{ color: "var(--harn-fg-muted)" }}
                      >
                        {wsThreads.length}
                      </span>
                    )}
                    <span className="shrink-0">
                      <StatusGlyph state={aggStatus} />
                    </span>
                  </span>
                </button>

                {!isEnvOffline && (
                  <button
                    type="button"
                    aria-haspopup="menu"
                    aria-expanded={menuOpen}
                    onClick={(e) => {
                      e.stopPropagation();
                      if (menuOpen) {
                        closeMenus(true);
                      } else {
                        const { x, y } = computeMenuCoords(
                          e.currentTarget,
                          WS_MENU_WIDTH_PX,
                          WS_MENU_ESTIMATED_HEIGHT_PX,
                        );
                        setMenu({
                          kind: "workspace",
                          wsId: ws.id,
                          x,
                          y,
                          triggerEl: e.currentTarget,
                        });
                      }
                    }}
                    aria-label={`Workspace actions for ${ws.name}`}
                    className={`${
                      menuOpen
                        ? "opacity-100"
                        : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100"
                    } inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[5px] transition-opacity duration-150 hover:bg-[var(--harn-hover)]`}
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
  };

  const resolvedProjectMenu: ResolvedProjectMenu | null = (() => {
    if (menu?.kind !== "project" || wb.activeModal) return null;
    const proj = wb.projects.find((p) => p.id === menu.projectId);
    if (!proj) return null;
    const rootWs = findProjectRootWorkspace(proj, wb.workspaces);
    return {
      ...menu,
      projectName: proj.name,
      rootWorkspaceId: rootWs?.id ?? null,
      rootLabel: rootWs?.branch_or_change ?? "local",
      rootPath: rootWs?.path ?? proj.root_path,
      isPlainDirectory: rootWs?.vcs_kind === "plain_directory",
    };
  })();

  const resolvedWorkspaceMenu: ResolvedWorkspaceMenu | null = (() => {
    if (menu?.kind !== "workspace" || wb.activeModal) return null;
    const ws = wb.workspaces.find((w) => w.id === menu.wsId);
    if (!ws) return null;
    const proj = wb.projects.find((p) => p.id === ws.project_id);
    return {
      ...menu,
      projectId: ws.project_id,
      wsName: ws.name,
      isRoot: isRootWorkspace(ws, proj?.root_workspace_id),
      isPlainDirectory: ws.vcs_kind === "plain_directory",
    };
  })();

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
          if (menu) {
            const hadFocus = Boolean(menuRef.current?.contains(document.activeElement));
            closeMenus(hadFocus);
          }
        }}
      >
        {showEnvSections ? (
          wb.environments.map((env) => {
            const isReconnecting = env.status === "reconnecting";
            const isDisconnected = env.status === "disconnected";
            const isOffline = isReconnecting || isDisconnected;
            const envProjects = wb.projects.filter((p) => p.environment_id === env.id);

            return (
              <section
                key={env.id}
                aria-label={`Environment ${env.label}`}
                className="mb-3.5"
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
                          color: isDisconnected
                            ? "var(--harn-error-fg)"
                            : "var(--harn-decision-fg)",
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

                <div style={{ opacity: isOffline ? 0.62 : 1 }}>
                  {wb.booted && !isOffline && envProjects.length === 0 && (
                    <button
                      type="button"
                      onClick={() =>
                        wb.setActiveModal({ kind: "add_project", environmentId: env.id })
                      }
                      className="mb-1 flex w-full cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-left text-[12px] hover:bg-[var(--harn-hover)]"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      <Plus size={12} />
                      <span>Add project...</span>
                    </button>
                  )}

                  {envProjects.map((proj) => renderProjectGroup(proj, isOffline))}
                </div>
              </section>
            );
          })
        ) : (
          <section aria-label="Projects" className="mb-2">
            {singleEnvUnavailable && (
              <div
                role="status"
                aria-label={
                  singleEnvConnecting
                    ? "Daemon connecting"
                    : singleEnvReconnecting
                      ? "Daemon reconnecting"
                      : "Daemon offline"
                }
                className="mb-2 flex items-center justify-between gap-2 rounded-[6px] px-2 py-1"
                style={{
                  background: singleEnvConnecting
                    ? "var(--harn-elevated)"
                    : singleEnvError
                      ? "var(--harn-error-bg)"
                      : "var(--harn-decision-bg)",
                  border: `1px solid ${
                    singleEnvConnecting
                      ? "var(--harn-border)"
                      : singleEnvError
                        ? "var(--harn-error-bd)"
                        : "var(--harn-decision-bd)"
                  }`,
                }}
              >
                <span
                  className="inline-flex min-w-0 items-center gap-1.5 text-[11.5px] font-medium"
                  style={{
                    color: singleEnvConnecting
                      ? "var(--harn-fg-2)"
                      : singleEnvError
                        ? "var(--harn-error-fg)"
                        : "var(--harn-decision-fg)",
                  }}
                >
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{
                      background: singleEnvConnecting
                        ? "var(--harn-running)"
                        : singleEnvError
                          ? "var(--harn-error)"
                          : "var(--harn-decision)",
                    }}
                  />
                  <span className="truncate">
                    {singleEnvConnecting
                      ? "Connecting…"
                      : singleEnvReconnecting
                        ? "Reconnecting…"
                        : "Daemon offline"}
                  </span>
                </span>
                {!singleEnvConnecting && (
                  <button
                    type="button"
                    onClick={() => {
                      if (singleEnv) {
                        void wb.setEnvironmentStatus(singleEnv.id, "online");
                      } else {
                        wb.retryConnection();
                      }
                    }}
                    className="h-5 shrink-0 cursor-pointer rounded-[5px] px-1.5 text-[11px] font-medium hover:bg-[var(--harn-hover)]"
                    style={{
                      background: "var(--harn-canvas)",
                      border: "1px solid var(--harn-border-strong)",
                      color: "var(--harn-fg)",
                    }}
                  >
                    Reconnect
                  </button>
                )}
              </div>
            )}

            <div className="mb-1 flex items-center justify-between px-1.5">
              <span
                className="text-[11.5px] font-medium"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                Projects
              </span>
              {!singleEnvUnavailable && singleEnv && (
                <button
                  type="button"
                  onClick={() =>
                    wb.setActiveModal({ kind: "add_project", environmentId: singleEnv.id })
                  }
                  title="Add project"
                  aria-label="New project"
                  className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[5px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  <Plus size={13} />
                </button>
              )}
            </div>

            <div style={{ opacity: singleEnvUnavailable ? 0.62 : 1 }}>
              {wb.booted &&
                !singleEnvUnavailable &&
                singleEnv &&
                wb.projects.filter((p) => p.environment_id === singleEnv.id).length === 0 && (
                  <button
                    type="button"
                    onClick={() =>
                      wb.setActiveModal({ kind: "add_project", environmentId: singleEnv.id })
                    }
                    className="mb-1 flex w-full cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 py-1.5 text-left text-[12px] hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg-muted)" }}
                  >
                    <Plus size={12} />
                    <span>Add project...</span>
                  </button>
                )}

              {(singleEnv
                ? wb.projects.filter((p) => p.environment_id === singleEnv.id)
                : wb.projects
              ).map((proj) => renderProjectGroup(proj, singleEnvUnavailable))}
            </div>
          </section>
        )}

        {showEnvSections && (
          <button
            type="button"
            onClick={() => wb.setActiveModal({ kind: "ssh_hub" })}
            className="mt-1 flex w-full cursor-pointer items-center gap-2 rounded-[7px] px-2 py-1.5 text-[12.5px] transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <Server size={13} />
            <span>Connect SSH host...</span>
          </button>
        )}
      </div>

      <QuotaHud />

      {resolvedProjectMenu && (
        <SidebarProjectMenu
          menu={resolvedProjectMenu}
          menuRef={menuRef}
          onClose={closeMenus}
          onNewThread={() => {
            const { projectId, rootWorkspaceId } = resolvedProjectMenu;
            closeMenus(false);
            if (!rootWorkspaceId) return;
            setCollapsedProjects((prev) =>
              prev[projectId] ? { ...prev, [projectId]: false } : prev,
            );
            wb.startNewThreadDraftInWorkspace(rootWorkspaceId);
          }}
          onNewWorktree={() => {
            const { projectId, rootWorkspaceId, isPlainDirectory } = resolvedProjectMenu;
            if (!rootWorkspaceId || isPlainDirectory) return;
            closeMenus(false);
            wb.setActiveModal({ kind: "new_workspace", projectId });
          }}
        />
      )}

      {resolvedWorkspaceMenu && (
        <SidebarWorkspaceMenu
          menu={resolvedWorkspaceMenu}
          menuRef={menuRef}
          onClose={closeMenus}
          onCreateChild={() => {
            const { projectId, wsId, isPlainDirectory } = resolvedWorkspaceMenu;
            if (isPlainDirectory) return;
            closeMenus(false);
            wb.setActiveModal({
              kind: "new_workspace",
              projectId,
              parentWorkspaceId: wsId,
            });
          }}
          onRemoveWorkspace={() => {
            const { wsId } = resolvedWorkspaceMenu;
            closeMenus(false);
            wb.setActiveModal({
              kind: "remove_workspace",
              workspaceId: wsId,
            });
          }}
        />
      )}
    </aside>
  );
}
