import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react";
import type { ThreadEvent, ThreadId } from "@/generated/protocol";
import type { RpcTransport } from "@/rpc";
import {
  EMPTY_THREAD_EVENTS,
  mergeEventsBatch,
  newThreadDraftKey,
  threadDraftKey,
  type LiveThreadStream,
  type ThreadStreamStore,
} from "./threadStreamStore";
import type { WorkbenchContextValue } from "./types";
import { useSidePanes } from "./useSidePanes";
import { WorkbenchController } from "./workbenchController";

export * from "./types";
export { mergeEventsBatch, newThreadDraftKey, threadDraftKey };

const WorkbenchContext = createContext<WorkbenchContextValue | null>(null);
const ThreadEventsContext = createContext<ThreadStreamStore | null>(null);

export interface WorkbenchProviderProps {
  transport?: RpcTransport;
  children: ReactNode;
}

export function WorkbenchProvider({
  transport: injectedTransport,
  children,
}: WorkbenchProviderProps) {
  const [controller] = useState(() => new WorkbenchController(injectedTransport));
  const panes = useSidePanes();
  const panesRef = useRef(panes);
  panesRef.current = panes;

  useEffect(() => {
    controller.setPaneBridge({
      openDiffPane: () => panesRef.current.setInspectorTab("diff"),
      appendTerminalLog: (entry, paneId) => panesRef.current.appendTerminalLog(entry, paneId),
    });
  }, [controller]);

  const isDiffPaneVisible = panes.inspectorOpen && panes.inspectorTab === "diff";
  useEffect(() => {
    controller.setDiffPaneVisible(isDiffPaneVisible);
  }, [controller, isDiffPaneVisible]);

  useEffect(() => {
    controller.connect(injectedTransport);
    return () => controller.disconnect();
  }, [controller, injectedTransport]);

  const snap = useSyncExternalStore(
    controller.subscribe,
    controller.getSnapshot,
    controller.getSnapshot,
  );

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", snap.theme);
  }, [snap.theme]);

  const value: WorkbenchContextValue = {
    ...snap,
    retryConnection: controller.retryConnection,
    setTheme: controller.setTheme,
    toggleTheme: controller.toggleTheme,
    toggleSidebar: controller.toggleSidebar,
    inspectorWidth: panes.inspectorWidth,
    setInspectorWidth: panes.setInspectorWidth,
    probeModel: controller.probeModel,
    inspectorOpen: panes.inspectorOpen,
    inspectorTab: panes.inspectorTab,
    sidePanes: panes.sidePanes,
    activePaneId: panes.activePaneId,
    setDiffReview: controller.setDiffReview,
    openDiffReview: controller.openDiffReview,
    returnFromDiffReview: controller.returnFromDiffReview,
    jumpToThreadTurn: controller.jumpToThreadTurn,
    clearPendingTurnJump: controller.clearPendingTurnJump,
    clearPendingScrollRestore: controller.clearPendingScrollRestore,
    auxShellOpen: panes.auxShellOpen,
    auxShellLogs: panes.auxShellLogs,
    terminalLogsByPaneId: panes.terminalLogsByPaneId,
    updateQueue: controller.updateQueue,
    selectWorkspace: controller.selectWorkspace,
    selectThread: controller.selectThread,
    startNewThreadDraft: controller.startNewThreadDraft,
    startNewThreadDraftInWorkspace: controller.startNewThreadDraftInWorkspace,
    startNewThreadDraftWith: controller.startNewThreadDraftWith,
    cancelNewThreadDraft: controller.cancelNewThreadDraft,
    jumpNextFocus: controller.jumpNextFocus,
    returnToPrevOrigin: controller.returnToPrevOrigin,
    saveThreadScrollTop: controller.saveThreadScrollTop,
    getThreadScrollTop: controller.getThreadScrollTop,
    confirmThreadOutcomeVisible: controller.confirmThreadOutcomeVisible,
    setInspectorOpen: panes.setInspectorOpen,
    setInspectorTab: panes.setInspectorTab,
    toggleInspector: panes.toggleInspector,
    openNewLauncherPane: panes.openNewLauncherPane,
    assignPaneKind: panes.assignPaneKind,
    selectSidePane: panes.selectSidePane,
    closeSidePane: panes.closeSidePane,
    setDiffScope: controller.setDiffScope,
    setAuxShellOpen: panes.setAuxShellOpen,
    toggleAuxShell: panes.toggleAuxShell,
    clearAuxShellLogs: panes.clearAuxShellLogs,
    setActiveModal: controller.setActiveModal,
    setQuotaPopoverOpen: controller.setQuotaPopoverOpen,
    notify: controller.notify,
    setComposerDraft: controller.setComposerDraft,
    addComposerChip: controller.addComposerChip,
    removeComposerChip: controller.removeComposerChip,
    updateComposerChipPayload: controller.updateComposerChipPayload,
    clearComposerChips: controller.clearComposerChips,
    sendMessage: controller.sendMessage,
    startThreadAndSend: controller.startThreadAndSend,
    cancelTurn: controller.cancelTurn,
    markThreadRead: controller.markThreadRead,
    resolveApproval: controller.resolveApproval,
    answerQuestion: controller.answerQuestion,
    createThread: controller.createThread,
    updateThreadLocalConfig: controller.updateThreadLocalConfig,
    addProject: controller.addProject,
    removeProject: controller.removeProject,
    addProviderAccount: controller.addProviderAccount,
    removeProviderAccount: controller.removeProviderAccount,
    loadWorkerBatch: controller.loadWorkerBatch,
    wakeWorkers: controller.wakeWorkers,
    stopAllWorkers: controller.stopAllWorkers,
    cancelWorkerRun: controller.cancelWorkerRun,
    selectDraftAccount: controller.selectDraftAccount,
    selectDraftPermissionMode: controller.selectDraftPermissionMode,
    discoverDrivers: controller.discoverDrivers,
    providerRemovalImpact: controller.providerRemovalImpact,
    updateProviderAccount: controller.updateProviderAccount,
    probeProviderHealth: controller.probeProviderHealth,
    refreshQuotas: controller.refreshQuotas,
    listDirectory: controller.listDirectory,
    preflightCreateWorkspace: controller.preflightCreateWorkspace,
    createWorkspace: controller.createWorkspace,
    getThreadDeleteState: controller.getThreadDeleteState,
    deleteThread: controller.deleteThread,
    removeWorkspace: controller.removeWorkspace,
    refreshDiff: controller.refreshDiff,
    createDiffAnnotation: controller.createDiffAnnotation,
    updateDiffAnnotation: controller.updateDiffAnnotation,
    deleteDiffAnnotation: controller.deleteDiffAnnotation,
    sendAnnotationsBatch: controller.sendAnnotationsBatch,
    connectSshHost: controller.connectSshHost,
    setEnvironmentStatus: controller.setEnvironmentStatus,
    handOffThread: controller.handOffThread,
    adjustMemoryLimit: controller.adjustMemoryLimit,
    runAuxShellCommand: controller.runAuxShellCommand,
  };

  return (
    <ThreadEventsContext.Provider value={controller.threadStream}>
      <WorkbenchContext.Provider value={value}>{children}</WorkbenchContext.Provider>
    </ThreadEventsContext.Provider>
  );
}

export function useWorkbench(): WorkbenchContextValue {
  const ctx = useContext(WorkbenchContext);
  if (!ctx) {
    throw new Error("useWorkbench must be used inside WorkbenchProvider");
  }
  return ctx;
}

const NOOP_SUBSCRIBE = () => () => {};
const EMPTY_SNAPSHOT = () => EMPTY_THREAD_EVENTS;

/**
 * Subscribes exclusively to the canonical event stream for a single thread so streaming
 * deltas never trigger re-renders outside the active stage.
 */
export function useThreadEvents(threadId: ThreadId | null): readonly ThreadEvent[] {
  const store = useContext(ThreadEventsContext);
  if (!store) {
    throw new Error("useThreadEvents must be used inside WorkbenchProvider");
  }
  const subscribe = useCallback(
    (onStoreChange: () => void) =>
      threadId ? store.subscribeThreadEvents(threadId, onStoreChange) : NOOP_SUBSCRIBE(),
    [store, threadId],
  );
  const getSnapshot = useCallback(
    () => (threadId ? store.getThreadEventsSnapshot(threadId) : EMPTY_SNAPSHOT()),
    [store, threadId],
  );
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

function useLiveSnapshot<T>(
  hookName: string,
  threadId: ThreadId | null,
  select: (live: LiveThreadStream | null) => T,
): T {
  const store = useContext(ThreadEventsContext);
  if (!store) {
    throw new Error(`${hookName} must be used inside WorkbenchProvider`);
  }
  const subscribe = useCallback(
    (onStoreChange: () => void) =>
      threadId ? store.subscribeThreadEvents(threadId, onStoreChange) : NOOP_SUBSCRIBE(),
    [store, threadId],
  );
  const getSnapshot = () => select(threadId ? store.getThreadLiveStreamSnapshot(threadId) : null);
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

export function useThreadLiveStream(threadId: ThreadId | null): LiveThreadStream | null {
  return useLiveSnapshot("useThreadLiveStream", threadId, (live) => live);
}

export function useLiveTurnPresence(threadId: ThreadId | null, turnId: string | null) {
  return useLiveSnapshot("useLiveTurnPresence", turnId ? threadId : null, (live) =>
    live?.turnId === turnId ? turnId : null,
  );
}
