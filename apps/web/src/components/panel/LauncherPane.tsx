import { FileDiff, Globe, Terminal, X } from "lucide-react";
import { useWorkbench } from "@/state/workbenchStore";

export function LauncherPane({
  paneId,
  isActive,
  singlePane,
}: {
  paneId: string;
  isActive: boolean;
  singlePane: boolean;
}) {
  const wb = useWorkbench();
  const totalAdd = wb.activeDiffResult?.total_additions ?? 0;
  const totalDel = wb.activeDiffResult?.total_deletions ?? 0;

  const hasOpenDiff = wb.sidePanes.some((p) => p.id !== paneId && p.kind === "diff");
  const hasOpenPreview = wb.sidePanes.some((p) => p.id !== paneId && p.kind === "preview");

  return (
    <div className={isActive ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
      {singlePane && (
        <header
          className="flex h-[44px] shrink-0 items-center justify-between px-3.5 select-none"
          style={{ borderBottom: "1px solid var(--harn-border)" }}
        >
          <span className="text-[12.5px] font-medium" style={{ color: "var(--harn-fg-muted)" }}>
            {wb.activeWorkspace?.branch_or_change ?? "Workspace"}
          </span>
          <button
            type="button"
            onClick={() => wb.closeSidePane(paneId)}
            title="Close panel"
            aria-label="Close panel"
            className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <X size={14} />
          </button>
        </header>
      )}

      <div className="flex flex-1 flex-col items-center justify-center px-6 pb-10">
        <div
          className="mb-3.5 text-[12.5px] font-medium"
          style={{ color: "var(--harn-fg-muted)" }}
        >
          Open in side panel
        </div>

        <div className="flex max-w-[300px] flex-wrap items-center justify-center gap-2">
          <button
            type="button"
            onClick={() => wb.assignPaneKind(paneId, "terminal")}
            className="inline-flex h-9 cursor-pointer items-center gap-2 rounded-[9px] px-3.5 text-[13px] font-medium transition-[background-color,border-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg)",
            }}
          >
            <Terminal size={14} style={{ color: "var(--harn-fg-2)" }} />
            <span>Terminal</span>
          </button>

          <button
            type="button"
            onClick={() => wb.assignPaneKind(paneId, "diff")}
            className="inline-flex h-9 cursor-pointer items-center gap-2 rounded-[9px] px-3.5 text-[13px] font-medium transition-[background-color,border-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg)",
            }}
          >
            <FileDiff size={14} style={{ color: "var(--harn-fg-2)" }} />
            <span>Changes</span>
            {(totalAdd > 0 || totalDel > 0) && (
              <span className="harn-mono text-[11px]">
                <span style={{ color: "var(--harn-diff-add-fg)" }}>+{totalAdd}</span>{" "}
                <span style={{ color: "var(--harn-diff-del-fg)" }}>-{totalDel}</span>
              </span>
            )}
            {hasOpenDiff && (
              <span
                className="h-1.5 w-1.5 rounded-full"
                style={{ background: "var(--harn-ready)" }}
                title="Already open"
              />
            )}
          </button>

          <button
            type="button"
            onClick={() => wb.assignPaneKind(paneId, "preview")}
            className="inline-flex h-9 cursor-pointer items-center gap-2 rounded-[9px] px-3.5 text-[13px] font-medium transition-[background-color,border-color,color] duration-150 hover:bg-[var(--harn-hover)]"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg)",
            }}
          >
            <Globe size={14} style={{ color: "var(--harn-fg-2)" }} />
            <span>Preview</span>
            {hasOpenPreview && (
              <span
                className="h-1.5 w-1.5 rounded-full"
                style={{ background: "var(--harn-ready)" }}
                title="Already open"
              />
            )}
          </button>
        </div>

        <div className="harn-mono mt-4 text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
          ⌃` Terminal · ⌘⇧D Changes · ⌘⇧P Preview
        </div>
      </div>
    </div>
  );
}
