import { ActiveModals } from "@/components/modals/ActiveModals";
import { InspectorPanel } from "@/components/panel/InspectorPanel";
import { SpatialSidebar } from "@/components/sidebar/SpatialSidebar";
import { WorkspaceStage } from "@/components/stage/WorkspaceStage";
import { useWorkbenchShortcuts } from "@/hooks/useWorkbenchShortcuts";
import { useWorkbench, WorkbenchProvider } from "@/state/workbenchStore";
import type { RpcTransport } from "@/rpc/types";

function WorkbenchShell() {
  useWorkbenchShortcuts();
  const wb = useWorkbench();

  return (
    <div
      className="flex h-dvh w-screen overflow-hidden"
      style={{ background: "var(--harn-canvas)", color: "var(--harn-fg)" }}
    >
      <SpatialSidebar />
      <WorkspaceStage />
      <InspectorPanel />
      <ActiveModals />

      {wb.toastMessage && (
        <div
          role="status"
          aria-live="polite"
          className="pointer-events-none fixed top-[56px] right-4 z-50 max-w-[min(360px,calc(100vw-32px))] rounded-[8px] px-3 py-2 text-[12.5px] font-medium"
          style={{
            background: "var(--harn-ink-bg)",
            color: "var(--harn-ink-fg)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          {wb.toastMessage}
        </div>
      )}
    </div>
  );
}

export function App({ transport }: { transport?: RpcTransport }) {
  return (
    <WorkbenchProvider transport={transport}>
      <WorkbenchShell />
    </WorkbenchProvider>
  );
}

export default App;
