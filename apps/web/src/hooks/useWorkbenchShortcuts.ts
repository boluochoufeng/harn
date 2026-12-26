import { useEffect, useRef } from "react";
import {
  ESCAPE_LAYER_GLOBAL,
  ESCAPE_LAYER_MODAL,
  ESCAPE_LAYER_POPOVER,
  useEscapeLayer,
} from "@/hooks/useEscapeLayer";
import { findProjectRootWorkspace } from "@/lib/workspaceTree";
import { orderWorkspaceThreads } from "@/lib/workerThreads";
import { useWorkbench } from "@/state/workbenchStore";

const INTERRUPT_WINDOW_MS = 650;

/**
 * Keyboard-first shortcut baseline (`harn-mvp-spec.md §5.1`).
 */
export function useWorkbenchShortcuts(): void {
  const wb = useWorkbench();
  const lastEscRef = useRef<{ threadId: string; turnId: string; at: number } | null>(null);
  const threadId = wb.activeThread?.id;
  const status = wb.activeThread?.status;
  const turnId = status && "turn_id" in status ? status.turn_id : null;
  useEffect(() => {
    lastEscRef.current = null;
  }, [threadId, turnId, wb.composingNewThread, wb.activeModal, wb.quotaPopoverOpen]);

  useEscapeLayer(Boolean(wb.activeModal), ESCAPE_LAYER_MODAL, () => {
    wb.setActiveModal(null);
  });

  useEscapeLayer(wb.quotaPopoverOpen, ESCAPE_LAYER_POPOVER, () => {
    wb.setQuotaPopoverOpen(false);
  });

  useEscapeLayer(true, ESCAPE_LAYER_GLOBAL, () => {
    if (wb.composingNewThread) {
      wb.cancelNewThreadDraft();
      return true;
    }
    if (threadId && turnId) {
      const now = Date.now();
      const last = lastEscRef.current;
      if (last && last.threadId === threadId && last.turnId === turnId && now - last.at < INTERRUPT_WINDOW_MS) {
        void wb.cancelTurn(threadId, turnId);
        lastEscRef.current = null;
      } else {
        lastEscRef.current = { threadId, turnId, at: now };
        wb.notify("Press Esc again to interrupt active turn");
      }
      return true;
    }
    return false;
  });

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const mod = event.metaKey || event.ctrlKey;
      const key = event.key.toLowerCase();

      // Mod+K: Command Palette (surfaces pending attention items at top)
      if (mod && !event.shiftKey && key === "k") {
        event.preventDefault();
        wb.setActiveModal(
          wb.activeModal?.kind === "command_palette" ? null : { kind: "command_palette" },
        );
        return;
      }

      // Mod+,: Open or close unified Settings panel
      if (mod && !event.shiftKey && event.key === ",") {
        event.preventDefault();
        wb.setActiveModal((current) =>
          current?.kind === "settings" ? null : { kind: "settings", tab: "providers" },
        );
        return;
      }

      // Mod+Shift+N: New isolated workspace
      if (mod && event.shiftKey && key === "n") {
        event.preventDefault();
        const projectId = wb.activeWorkspace?.project_id ?? wb.projects[0]?.id;
        if (projectId) {
          const project = wb.projects.find((p) => p.id === projectId);
          const env = project
            ? wb.environments.find((e) => e.id === project.environment_id)
            : undefined;
          if (wb.connectionState !== "connected" || env?.status !== "online") {
            wb.notify("Reconnect before creating a worktree");
            return;
          }
          const rootWs = project ? findProjectRootWorkspace(project, wb.workspaces) : null;
          if (rootWs?.vcs_kind === "plain_directory") {
            wb.notify("Worktrees require a Git repository");
            return;
          }
          wb.setActiveModal({ kind: "new_workspace", projectId });
        }
        return;
      }

      // Do not fire background workbench shortcuts while a modal dialog is open.
      if (wb.activeModal) {
        return;
      }

      // Mod+J: Jump next Needs Decision / Error / Ready thread
      if (mod && !event.shiftKey && key === "j") {
        event.preventDefault();
        wb.jumpNextFocus();
        return;
      }

      // Mod+[: Return to workspace prior to jump
      if (mod && !event.shiftKey && event.key === "[") {
        if (wb.prevJumpOrigin) {
          event.preventDefault();
          wb.returnToPrevOrigin();
        }
        return;
      }

      // Mod+N: Start inline new thread draft (zero modal friction)
      if (mod && !event.shiftKey && key === "n") {
        event.preventDefault();
        if (wb.activeWorkspaceId) {
          wb.startNewThreadDraft();
        }
        return;
      }

      // Mod+1..9: Switch 1:N Thread tabs in active workspace
      if (mod && !event.shiftKey && key >= "1" && key <= "9") {
        if (wb.activeWorkspaceId) {
          const wsThreads = wb.threads.filter((t) => t.workspace_id === wb.activeWorkspaceId);
          const idx = Number(key) - 1;
          const target = orderWorkspaceThreads(wsThreads)[idx];
          if (target) {
            event.preventDefault();
            wb.selectThread(wb.activeWorkspaceId, target.id);
          }
        }
        return;
      }

      // Mod+Shift+D / P: Toggle Diff / Preview; Ctrl+` or Mod+Shift+`: Toggle Terminal
      if (mod && event.shiftKey && key === "d") {
        event.preventDefault();
        wb.toggleInspector("diff");
        return;
      }
      if (mod && event.shiftKey && key === "p") {
        event.preventDefault();
        wb.toggleInspector("preview");
        return;
      }
      if (
        (event.ctrlKey && !event.metaKey && !event.altKey && event.key === "`") ||
        (mod && event.shiftKey && (event.key === "`" || event.key === "~"))
      ) {
        event.preventDefault();
        wb.toggleAuxShell();
        return;
      }

      // Mod+O: Open workspace in external $EDITOR
      if (mod && !event.shiftKey && key === "o") {
        event.preventDefault();
        if (wb.activeWorkspace) {
          wb.notify(
            wb.hasExtensions
              ? `Opened ${wb.activeWorkspace.path} in $EDITOR`
              : "Open in $EDITOR requires desktop shell integration (Gate 2+)",
          );
        }
        return;
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [wb]);
}
