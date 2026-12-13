import { useState } from "react";
import {
  ExternalLink,
  Monitor,
  PanelRightClose,
  Plus,
  RefreshCw,
  Smartphone,
  SquareMousePointer,
  X,
} from "lucide-react";
import { useWorkbench } from "@/state/workbenchStore";

export function PreviewPane({
  paneId,
  isActive,
  singlePane,
}: {
  paneId: string;
  isActive: boolean;
  singlePane: boolean;
}) {
  const wb = useWorkbench();
  const [previewPort, setPreviewPort] = useState("5173");
  const [previewPath, setPreviewPath] = useState("/login");
  const [viewportMode, setViewportMode] = useState<"desktop" | "mobile">("desktop");
  const [designMode, setDesignMode] = useState(true);

  const handlePickElement = (selector: string, summary: string, outerHtml: string) => {
    if (!designMode) return;
    wb.addComposerChip({
      kind: "dom",
      label: `DOM · ${selector}`,
      payload: `selector: ${selector}\n${summary}\nhtml: ${outerHtml}`,
    });
    wb.notify(`Attached ${selector} to composer`);
  };

  return (
    <div className={isActive ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
      <header
        className={`flex shrink-0 items-center gap-1 px-2.5 select-none ${
          singlePane ? "h-[44px]" : "h-[38px]"
        }`}
        style={{
          borderBottom: `1px solid ${singlePane ? "var(--harn-border)" : "var(--harn-border-subtle)"}`,
        }}
      >
        <div
          className="harn-mono flex h-7 min-w-0 flex-1 items-center overflow-hidden rounded-[7px] px-2.5 text-[12px]"
          style={{
            background: "var(--harn-elevated)",
            border: "1px solid var(--harn-border)",
            color: "var(--harn-fg-2)",
          }}
        >
          <span className="shrink-0">localhost:</span>
          <input
            aria-label="Preview port"
            size={4}
            disabled={!wb.hasExtensions}
            value={previewPort}
            onChange={(e) => setPreviewPort(e.target.value)}
            className="w-10 shrink-0 bg-transparent outline-none disabled:opacity-50"
            style={{ color: "var(--harn-fg)" }}
          />
          <input
            aria-label="Preview path"
            size={1}
            disabled={!wb.hasExtensions}
            value={previewPath}
            onChange={(e) => setPreviewPath(e.target.value)}
            className="min-w-0 flex-1 bg-transparent outline-none disabled:opacity-50"
            style={{ color: "var(--harn-fg-2)" }}
          />
        </div>

        <button
          type="button"
          disabled={!wb.hasExtensions}
          onClick={() => wb.notify(`Reloaded localhost:${previewPort}${previewPath}`)}
          title={wb.hasExtensions ? "Reload preview" : "Preview proxy requires Gate 3c extensions"}
          className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:bg-transparent"
          style={{ color: "var(--harn-fg-2)" }}
        >
          <RefreshCw size={13} />
        </button>

        <button
          type="button"
          disabled={!wb.hasExtensions}
          onClick={() => setViewportMode((m) => (m === "desktop" ? "mobile" : "desktop"))}
          title={
            wb.hasExtensions
              ? `Switch viewport (${viewportMode})`
              : "Preview viewport requires Gate 3c extensions"
          }
          className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:bg-transparent"
          style={{ color: "var(--harn-fg-2)" }}
        >
          {viewportMode === "desktop" ? <Monitor size={13} /> : <Smartphone size={13} />}
        </button>

        <button
          type="button"
          disabled={!wb.hasExtensions}
          onClick={() => setDesignMode((v) => !v)}
          aria-label="Pick element"
          aria-pressed={wb.hasExtensions && designMode}
          title={
            wb.hasExtensions
              ? "Pick element to attach selector & HTML to chat"
              : "DOM element picker requires Gate 3c extensions"
          }
          className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] transition-[background-color,border-color,color] duration-150 hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:bg-transparent"
          style={{
            background: wb.hasExtensions && designMode ? "var(--harn-running-bg)" : "transparent",
            border: `1px solid ${wb.hasExtensions && designMode ? "var(--harn-running-bd)" : "transparent"}`,
            color: wb.hasExtensions && designMode ? "var(--harn-running-fg)" : "var(--harn-fg-2)",
          }}
        >
          <SquareMousePointer size={14} />
        </button>

        <button
          type="button"
          disabled={!wb.hasExtensions}
          onClick={() => wb.notify(`Opened http://localhost:${previewPort}${previewPath} in browser`)}
          title={
            wb.hasExtensions
              ? "Open in System Browser"
              : "Preview proxy requires Gate 3c extensions"
          }
          className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:bg-transparent"
          style={{ color: "var(--harn-fg-2)" }}
        >
          <ExternalLink size={13} />
        </button>

        {singlePane && (
          <>
            <button
              type="button"
              onClick={wb.openNewLauncherPane}
              title="Add another side panel"
              aria-label="Add side panel"
              className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              <Plus size={14} />
            </button>
            <button
              type="button"
              onClick={() => wb.setInspectorOpen(false)}
              title="Hide panel (keep open)"
              aria-label="Hide panel"
              className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              <PanelRightClose size={13.5} />
            </button>
            <button
              type="button"
              onClick={() => wb.closeSidePane(paneId)}
              title="Close Preview"
              aria-label="Close panel"
              className="inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              <X size={14} />
            </button>
          </>
        )}
      </header>

      <div
        className={`flex flex-1 flex-col gap-3 overflow-y-auto p-3.5 ${
          designMode && wb.hasExtensions ? "harn-design-active" : ""
        }`}
      >
        {!wb.hasExtensions ? (
          <div className="py-12 text-center text-[13px]" style={{ color: "var(--harn-fg-muted)" }}>
            Reverse-proxy workspace preview and DOM element picker require Gate 3c extensions (not
            yet implemented in Gate 1 harnd).
          </div>
        ) : (
          <>
            <div className="text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
              {designMode
                ? "Click any element to attach its selector & HTML to chat"
                : "Reverse-proxy preview served by harnd"}
            </div>

            <div
              className="mx-auto flex w-full flex-1 flex-col gap-3 rounded-[10px] p-4 transition-[max-width] duration-150"
              style={{
                maxWidth: viewportMode === "mobile" ? "290px" : "100%",
                background: "var(--harn-canvas)",
                border: "1px solid var(--harn-border)",
              }}
            >
              <div
                onClick={() =>
                  handlePickElement(
                    "header.auth-bar",
                    "display: flex; padding: 12px 16px; border-bottom: 1px solid",
                    '<header class="auth-bar"><h1>Sign in to workspace</h1></header>',
                  )
                }
                className="harn-pickable relative cursor-pointer rounded-[8px] p-3.5 transition-[border-color,background-color] duration-150"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                }}
              >
                <span
                  className="harn-pick-hud harn-mono pointer-events-none absolute -top-5 left-1.5 hidden rounded-[4px] px-1.5 py-0.5 text-[10.5px] text-white"
                  style={{ background: "var(--harn-running)" }}
                >
                  header.auth-bar · 368×56
                </span>
                <div className="text-[14px] font-semibold" style={{ color: "var(--harn-fg)" }}>
                  Sign in to workspace
                </div>
                <div className="text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
                  PKCE local callback preview
                </div>
              </div>

              <div
                onClick={() =>
                  handlePickElement(
                    "button.pkce-submit",
                    "height: 38px; border-radius: 7px; font-weight: 500",
                    '<button class="pkce-submit">Continue with OAuth PKCE</button>',
                  )
                }
                className="harn-pickable relative flex cursor-pointer items-center justify-between rounded-[8px] px-3.5 py-2.5 transition-[border-color,background-color] duration-150"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                }}
              >
                <span
                  className="harn-pick-hud harn-mono pointer-events-none absolute -top-5 left-1.5 hidden rounded-[4px] px-1.5 py-0.5 text-[10.5px] text-white"
                  style={{ background: "var(--harn-running)" }}
                >
                  button.pkce-submit · 368×40
                </span>
                <span className="font-medium" style={{ color: "var(--harn-fg)" }}>
                  Continue with OAuth PKCE
                </span>
                <span className="harn-mono text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
                  primary
                </span>
              </div>

              <div
                onClick={() =>
                  handlePickElement(
                    "div.session-notice[role=status]",
                    "font-size: 12px; color: var(--decision-fg)",
                    '<div class="session-notice" role="status">Token expires in 15m</div>',
                  )
                }
                className="harn-pickable relative cursor-pointer rounded-[8px] px-3.5 py-2 transition-[border-color,background-color] duration-150"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                }}
              >
                <span
                  className="harn-pick-hud harn-mono pointer-events-none absolute -top-5 left-1.5 hidden rounded-[4px] px-1.5 py-0.5 text-[10.5px] text-white"
                  style={{ background: "var(--harn-running)" }}
                >
                  div.session-notice · 368×34
                </span>
                <span className="text-[12px]" style={{ color: "var(--harn-decision-fg)" }}>
                  Session expires in 15 minutes
                </span>
              </div>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
