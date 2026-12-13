import { useEffect, useRef, useState } from "react";
import { PanelRightClose, Plus, Terminal, Trash2, X } from "lucide-react";
import { useWorkbench } from "@/state/workbenchStore";

export function TerminalPane({
  paneId,
  label,
  isActive,
  singlePane,
}: {
  paneId: string;
  label: string;
  isActive: boolean;
  singlePane: boolean;
}) {
  const wb = useWorkbench();
  const [terminalInput, setTerminalInput] = useState("");
  const terminalInputRef = useRef<HTMLInputElement | null>(null);
  const terminalEndRef = useRef<HTMLDivElement | null>(null);

  const logs = wb.terminalLogsByPaneId[paneId] ?? wb.auxShellLogs;

  useEffect(() => {
    if (wb.inspectorOpen && isActive) {
      terminalInputRef.current?.focus();
    }
  }, [wb.inspectorOpen, isActive]);

  useEffect(() => {
    if (wb.inspectorOpen && isActive) {
      terminalEndRef.current?.scrollIntoView({ behavior: "smooth", block: "end" });
    }
  }, [wb.inspectorOpen, isActive, logs.length]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!terminalInput.trim()) return;
    const cmd = terminalInput;
    setTerminalInput("");
    await wb.runAuxShellCommand(cmd, paneId);
  };

  return (
    <div
      className={isActive ? "flex min-h-0 flex-1 flex-col" : "hidden"}
      style={{ color: "#cdd6e2" }}
    >
      <header
        className={`flex shrink-0 items-center justify-between gap-2 px-3.5 select-none ${
          singlePane ? "h-[44px]" : "h-[34px]"
        }`}
        style={{ borderBottom: "1px solid rgba(255, 255, 255, 0.08)" }}
      >
        <div className="flex min-w-0 items-center gap-2">
          {singlePane && (
            <>
              <Terminal size={13} style={{ color: "#8e99a8" }} />
              <span className="text-[13px] font-medium tracking-[-0.015em] text-[#eef1f5]">
                {label}
              </span>
            </>
          )}
          <span
            className="harn-mono truncate text-[11.5px]"
            style={{ color: "#7c8797" }}
            title={wb.activeWorkspace?.path ?? "~"}
          >
            {singlePane
              ? wb.activeWorkspace?.branch_or_change ?? "main"
              : wb.activeWorkspace?.path ?? "~"}
          </span>
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            onClick={() => wb.clearAuxShellLogs(paneId)}
            title="Clear terminal output"
            aria-label="Clear terminal"
            className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-[6px] text-[#8e99a8] hover:bg-white/10 hover:text-white"
          >
            <Trash2 size={12.5} />
          </button>
          {singlePane && (
            <>
              <button
                type="button"
                onClick={wb.openNewLauncherPane}
                title="Add another side panel"
                aria-label="Add side panel"
                className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] text-[#8e99a8] hover:bg-white/10 hover:text-white"
              >
                <Plus size={14} />
              </button>
              <button
                type="button"
                onClick={() => wb.setInspectorOpen(false)}
                title="Hide panel (keep running)"
                aria-label="Hide panel"
                className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] text-[#8e99a8] hover:bg-white/10 hover:text-white"
              >
                <PanelRightClose size={13.5} />
              </button>
              <button
                type="button"
                onClick={() => wb.closeSidePane(paneId)}
                title="Close Terminal"
                aria-label="Close panel"
                className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] text-[#8e99a8] hover:bg-white/10 hover:text-white"
              >
                <X size={14} />
              </button>
            </>
          )}
        </div>
      </header>

      <div
        onClick={() => terminalInputRef.current?.focus()}
        className="harn-scroll harn-mono flex-1 overflow-y-auto px-3.5 py-3 text-[12px] leading-[1.6]"
      >
        {logs.length === 0 && (
          <div className="text-[#687382]">
            {wb.hasExtensions
              ? `Workspace terminal ready (${wb.activeWorkspace?.branch_or_change ?? "main"}).`
              : "Embedded workspace PTY terminal requires Gate 2b extensions (not yet available in Gate 1 harnd)."}
          </div>
        )}
        {logs.map((entry) => (
          <div key={entry.id} className="mb-3">
            <div className="break-all">
              <span style={{ color: "#34c77b" }}>harn</span>:
              <span style={{ color: "#4c9aff" }}>
                {wb.activeWorkspace?.branch_or_change ?? "main"}
              </span>
              <span className="text-[#eef1f5]">$ {entry.command}</span>
            </div>
            <pre className="mt-1 whitespace-pre-wrap break-words text-[#a5b0be]">{entry.output}</pre>
          </div>
        ))}
        <div ref={terminalEndRef} />
      </div>

      <form
        onSubmit={(e) => void handleSubmit(e)}
        className="harn-mono flex shrink-0 items-center gap-2 px-3.5 py-2.5 text-[12px]"
        style={{ borderTop: "1px solid rgba(255, 255, 255, 0.08)" }}
      >
        <span className="shrink-0" style={{ color: "#34c77b" }}>
          $
        </span>
        <input
          ref={terminalInputRef}
          type="text"
          value={terminalInput}
          onChange={(e) => setTerminalInput(e.target.value)}
          placeholder="Run command..."
          className="min-w-0 flex-1 bg-transparent text-[#eef1f5] outline-none placeholder:text-[#687382]"
        />
      </form>
    </div>
  );
}
