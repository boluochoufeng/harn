import { useCallback, useMemo, useRef, useState } from "react";
import type { InspectorTab, ShellLogLine, SidePane } from "./types";

const INITIAL_TERMINAL_LOG: ShellLogLine = {
  id: "init-shell",
  command: "git status -sb",
  output:
    "## feat/auth...origin/main\n M crates/harn-daemon/src/rpc.rs\n M apps/web/src/rpc/wsTransport.ts",
};

/**
 * Persistent multi-instance right side-panel state machine.
 *
 * Invariants:
 * - Opening "+" appends a launcher pane without destroying existing open panes.
 * - Singleton panes ("diff", "preview") deduplicate by focusing the already-open instance.
 * - Multiple "terminal" instances can coexist independently with isolated logs.
 * - Hiding the panel collapses visibility while keeping every open pane mounted.
 */
export function useSidePanes() {
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [inspectorWidth, setInspectorWidth] = useState(448);
  const [sidePanes, setSidePanes] = useState<SidePane[]>([]);
  const [activePaneId, setActivePaneId] = useState<string | null>(null);
  const [auxShellLogs, setAuxShellLogs] = useState<ShellLogLine[]>([INITIAL_TERMINAL_LOG]);
  const [terminalLogsByPaneId, setTerminalLogsByPaneId] = useState<Record<string, ShellLogLine[]>>(
    {},
  );
  const paneSeqRef = useRef(1);

  const activePane = useMemo(
    () => sidePanes.find((p) => p.id === activePaneId) ?? sidePanes[0] ?? null,
    [sidePanes, activePaneId],
  );
  const inspectorTab: InspectorTab = activePane?.kind ?? "launcher";
  const auxShellOpen = inspectorOpen && inspectorTab === "terminal";

  const createPaneId = useCallback(() => {
    const id = `pane_${paneSeqRef.current}`;
    paneSeqRef.current += 1;
    return id;
  }, []);

  const seedTerminalIfFirst = useCallback((paneId: string, existingPanes: SidePane[]) => {
    const hasTerminalAlready = existingPanes.some((p) => p.kind === "terminal");
    setTerminalLogsByPaneId((prev) => {
      if (prev[paneId]) return prev;
      return {
        ...prev,
        [paneId]: hasTerminalAlready ? [] : [{ ...INITIAL_TERMINAL_LOG, id: `init_${paneId}` }],
      };
    });
  }, []);

  const openNewLauncherPane = useCallback(() => {
    const existingLauncher = sidePanes.find((p) => p.kind === "launcher");
    if (existingLauncher) {
      setActivePaneId(existingLauncher.id);
      setInspectorOpen(true);
      return;
    }
    const id = createPaneId();
    setSidePanes((prev) => [...prev, { id, kind: "launcher" }]);
    setActivePaneId(id);
    setInspectorOpen(true);
  }, [sidePanes, createPaneId]);

  const assignPaneKind = useCallback(
    (paneId: string, kind: Exclude<InspectorTab, "launcher">) => {
      if (kind !== "terminal") {
        const existing = sidePanes.find((p) => p.id !== paneId && p.kind === kind);
        if (existing) {
          setSidePanes((prev) => prev.filter((p) => p.id !== paneId));
          setActivePaneId(existing.id);
          setInspectorOpen(true);
          return;
        }
      } else {
        seedTerminalIfFirst(paneId, sidePanes);
      }
      setSidePanes((prev) => prev.map((p) => (p.id === paneId ? { ...p, kind } : p)));
      setActivePaneId(paneId);
      setInspectorOpen(true);
    },
    [sidePanes, seedTerminalIfFirst],
  );

  const selectSidePane = useCallback((paneId: string) => {
    setActivePaneId(paneId);
    setInspectorOpen(true);
  }, []);

  const closeSidePane = useCallback(
    (paneId: string) => {
      const idx = sidePanes.findIndex((p) => p.id === paneId);
      if (idx === -1) return;
      const next = sidePanes.filter((p) => p.id !== paneId);
      setSidePanes(next);
      setTerminalLogsByPaneId((prev) => {
        if (!(paneId in prev)) return prev;
        const copy = { ...prev };
        delete copy[paneId];
        return copy;
      });
      if (next.length === 0) {
        setActivePaneId(null);
        setInspectorOpen(false);
      } else if (activePaneId === paneId) {
        const fallback = next[Math.min(idx, next.length - 1)]!;
        setActivePaneId(fallback.id);
      }
    },
    [sidePanes, activePaneId],
  );

  const ensureAndFocusKind = useCallback(
    (kind: InspectorTab) => {
      if (kind === "launcher") {
        openNewLauncherPane();
        return;
      }
      const existing = sidePanes.find((p) => p.kind === kind);
      if (existing) {
        setActivePaneId(existing.id);
        setInspectorOpen(true);
        return;
      }
      if (activePane?.kind === "launcher") {
        assignPaneKind(activePane.id, kind);
        return;
      }
      const id = createPaneId();
      if (kind === "terminal") {
        seedTerminalIfFirst(id, sidePanes);
      }
      setSidePanes((prev) => [...prev, { id, kind }]);
      setActivePaneId(id);
      setInspectorOpen(true);
    },
    [sidePanes, activePane, openNewLauncherPane, assignPaneKind, createPaneId, seedTerminalIfFirst],
  );

  const setInspectorTab = useCallback(
    (tab: InspectorTab) => {
      ensureAndFocusKind(tab);
    },
    [ensureAndFocusKind],
  );

  const toggleInspector = useCallback(
    (tab?: InspectorTab) => {
      if (tab) {
        if (inspectorOpen && activePane?.kind === tab) {
          setInspectorOpen(false);
        } else {
          ensureAndFocusKind(tab);
        }
      } else {
        openNewLauncherPane();
      }
    },
    [inspectorOpen, activePane, ensureAndFocusKind, openNewLauncherPane],
  );

  const setAuxShellOpen = useCallback(
    (open: boolean) => {
      if (open) {
        ensureAndFocusKind("terminal");
      } else if (inspectorTab === "terminal") {
        setInspectorOpen(false);
      }
    },
    [ensureAndFocusKind, inspectorTab],
  );

  const toggleAuxShell = useCallback(() => toggleInspector("terminal"), [toggleInspector]);

  const appendTerminalLog = useCallback((entry: ShellLogLine, paneId?: string) => {
    if (paneId) {
      setTerminalLogsByPaneId((prev) => ({
        ...prev,
        [paneId]: [...(prev[paneId] ?? []), entry],
      }));
    } else {
      setAuxShellLogs((prev) => [...prev, entry]);
    }
  }, []);

  const clearAuxShellLogs = useCallback((paneId?: string) => {
    if (paneId) {
      setTerminalLogsByPaneId((prev) => ({ ...prev, [paneId]: [] }));
    } else {
      setAuxShellLogs([]);
    }
  }, []);

  return {
    inspectorOpen,
    setInspectorOpen,
    inspectorWidth,
    setInspectorWidth,
    inspectorTab,
    sidePanes,
    activePaneId,
    auxShellOpen,
    auxShellLogs,
    terminalLogsByPaneId,
    setInspectorTab,
    toggleInspector,
    openNewLauncherPane,
    assignPaneKind,
    selectSidePane,
    closeSidePane,
    setAuxShellOpen,
    toggleAuxShell,
    appendTerminalLog,
    clearAuxShellLogs,
  };
}
