import { useEffect, useState } from "react";
import { FileDiff, Globe, PanelRightClose, Plus, Terminal, X } from "lucide-react";
import { useWorkbench, type SidePane } from "@/state/workbenchStore";
import { DiffPane } from "./DiffPane";
import { LauncherPane } from "./LauncherPane";
import { PreviewPane } from "./PreviewPane";
import { TerminalPane } from "./TerminalPane";

const MIN_STAGE_WIDTH_FOR_DOCKED_INSPECTOR = 440;
const SIDEBAR_WIDTH_PX = 260;

export function InspectorPanel() {
  const wb = useWorkbench();
  const [dragging, setDragging] = useState(false);
  const [viewportWidth, setViewportWidth] = useState(
    () => (typeof window !== "undefined" ? window.innerWidth : 1280),
  );

  useEffect(() => {
    const onResize = () => {
      setViewportWidth(window.innerWidth);
    };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Temporarily float Inspector as an overlay if docking would squeeze the stage below 440px,
  // preserving the user's saved `inspectorWidth` preference (spec §2.2).
  const isOverlayMode =
    viewportWidth - (wb.sidebarOpen ? SIDEBAR_WIDTH_PX : 0) - wb.inspectorWidth <
    MIN_STAGE_WIDTH_FOR_DOCKED_INSPECTOR;

  if (wb.sidePanes.length === 0) return null;

  const activePane = wb.sidePanes.find((p) => p.id === wb.activePaneId) ?? wb.sidePanes[0]!;
  const isTerminalActive = activePane.kind === "terminal";
  const singlePane = wb.sidePanes.length === 1;

  const terminalIndices = new Map<string, number>();
  let termCount = 0;
  for (const p of wb.sidePanes) {
    if (p.kind === "terminal") {
      termCount += 1;
      terminalIndices.set(p.id, termCount);
    }
  }

  const getPaneLabel = (pane: SidePane) => {
    if (pane.kind === "diff") return "Changes";
    if (pane.kind === "preview") return "Preview";
    if (pane.kind === "terminal") {
      const idx = terminalIndices.get(pane.id) ?? 1;
      return idx > 1 ? `Terminal ${idx}` : "Terminal";
    }
    return "New panel";
  };

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    setDragging(true);
    const onMove = (ev: MouseEvent) => {
      const maxDocked = Math.max(340, window.innerWidth - (wb.sidebarOpen ? 260 : 0) - 440);
      const next = Math.max(340, Math.min(640, maxDocked, window.innerWidth - ev.clientX));
      wb.setInspectorWidth(next);
    };
    const onUp = () => {
      setDragging(false);
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const effectiveWidth = isOverlayMode
    ? Math.min(480, typeof window !== "undefined" ? window.innerWidth - 36 : 448)
    : Math.min(
        wb.inspectorWidth,
        typeof window !== "undefined"
          ? Math.max(340, window.innerWidth - (wb.sidebarOpen ? 260 : 0) - 420)
          : wb.inspectorWidth,
      );

  return (
    <>
      {wb.inspectorOpen && isOverlayMode && (
        <div
          onClick={() => wb.setInspectorOpen(false)}
          className="fixed inset-0 z-20"
          style={{ background: "var(--harn-scrim)" }}
        />
      )}

      {wb.inspectorOpen && !isOverlayMode && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize inspector drawer"
          data-dragging={dragging}
          onMouseDown={startResize}
          className="harn-resizer"
        />
      )}

      <aside
        aria-label="Contextual Panel"
        aria-hidden={!wb.inspectorOpen}
        className={
          wb.inspectorOpen
            ? `flex shrink-0 flex-col overflow-hidden ${
                isOverlayMode ? "fixed bottom-0 right-0 top-0 z-30" : ""
              }`
            : "hidden"
        }
        style={{
          width: `${effectiveWidth}px`,
          background: isTerminalActive ? "var(--harn-shell-bg)" : "var(--harn-drawer)",
          borderLeft: isOverlayMode ? "1px solid var(--harn-border-strong)" : undefined,
          boxShadow: isOverlayMode ? "var(--harn-popover-shadow)" : undefined,
        }}
      >
        {!singlePane && (
          <div
            role="tablist"
            aria-label="Open side panels"
            className="flex h-[44px] shrink-0 items-center justify-between gap-1 px-2 select-none"
            style={{
              borderBottom: `1px solid ${
                isTerminalActive ? "rgba(255, 255, 255, 0.08)" : "var(--harn-border)"
              }`,
            }}
          >
            <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto">
              {wb.sidePanes.map((pane) => {
                const isPaneActive = pane.id === activePane.id;
                const label = getPaneLabel(pane);
                const PaneIcon =
                  pane.kind === "terminal"
                    ? Terminal
                    : pane.kind === "diff"
                      ? FileDiff
                      : pane.kind === "preview"
                        ? Globe
                        : Plus;

                return (
                  <div
                    key={pane.id}
                    className={`group inline-flex h-7 shrink-0 items-center rounded-[7px] transition-[background-color,color] duration-150 ${
                      isTerminalActive ? "hover:bg-white/10" : "hover:bg-[var(--harn-hover)]"
                    }`}
                    style={{
                      background: isPaneActive
                        ? isTerminalActive
                          ? "rgba(255, 255, 255, 0.11)"
                          : "var(--harn-active)"
                        : "transparent",
                    }}
                  >
                    <button
                      type="button"
                      role="tab"
                      aria-selected={isPaneActive}
                      onClick={() => wb.selectSidePane(pane.id)}
                      className="inline-flex h-full cursor-pointer items-center gap-1.5 pl-2.5 pr-1 text-[12.5px] font-medium whitespace-nowrap"
                      style={{
                        color: isPaneActive
                          ? isTerminalActive
                            ? "#eef1f5"
                            : "var(--harn-fg)"
                          : isTerminalActive
                            ? "#8e99a8"
                            : "var(--harn-fg-muted)",
                      }}
                    >
                      <PaneIcon size={12.5} />
                      <span>{label}</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => wb.closeSidePane(pane.id)}
                      aria-label={`Close ${label}`}
                      title={`Close ${label}`}
                      className={`mr-1 inline-flex h-4 w-4 cursor-pointer items-center justify-center rounded-[4px] transition-opacity duration-100 ${
                        isPaneActive
                          ? "opacity-70 hover:opacity-100"
                          : "opacity-0 group-hover:opacity-75 hover:!opacity-100"
                      }`}
                      style={{
                        color: isTerminalActive ? "#cdd6e2" : "var(--harn-fg-muted)",
                      }}
                    >
                      <X size={11} />
                    </button>
                  </div>
                );
              })}

              <button
                type="button"
                onClick={wb.openNewLauncherPane}
                title="Add another side panel"
                aria-label="Add side panel"
                className={`inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[7px] ${
                  isTerminalActive ? "hover:bg-white/10" : "hover:bg-[var(--harn-hover)]"
                }`}
                style={{ color: isTerminalActive ? "#8e99a8" : "var(--harn-fg-muted)" }}
              >
                <Plus size={13.5} />
              </button>
            </div>

            <button
              type="button"
              onClick={() => wb.setInspectorOpen(false)}
              title="Hide side panel (keeps open panes alive)"
              aria-label="Hide panel"
              className={`inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] ${
                isTerminalActive ? "hover:bg-white/10" : "hover:bg-[var(--harn-hover)]"
              }`}
              style={{ color: isTerminalActive ? "#8e99a8" : "var(--harn-fg-muted)" }}
            >
              <PanelRightClose size={13.5} />
            </button>
          </div>
        )}

        {wb.sidePanes.map((pane) => {
          const isActive = pane.id === activePane.id;
          if (pane.kind === "launcher") {
            return (
              <LauncherPane
                key={pane.id}
                paneId={pane.id}
                isActive={isActive}
                singlePane={singlePane}
              />
            );
          }
          if (pane.kind === "diff") {
            return (
              <DiffPane
                key={pane.id}
                paneId={pane.id}
                isActive={isActive}
                singlePane={singlePane}
              />
            );
          }
          if (pane.kind === "preview") {
            return (
              <PreviewPane
                key={pane.id}
                paneId={pane.id}
                isActive={isActive}
                singlePane={singlePane}
              />
            );
          }
          return (
            <TerminalPane
              key={pane.id}
              paneId={pane.id}
              label={getPaneLabel(pane)}
              isActive={isActive}
              singlePane={singlePane}
            />
          );
        })}
      </aside>
    </>
  );
}
