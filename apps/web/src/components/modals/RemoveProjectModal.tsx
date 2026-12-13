import { useState } from "react";
import { AlertTriangle } from "lucide-react";
import type { WorkspaceId } from "@/generated/protocol";
import { HarnRpcError } from "@/rpc/types";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

interface DirtyProjectState {
  dirtyFiles: number;
  dirtyWorkspaceIds: WorkspaceId[];
}

export function RemoveProjectModal({
  projectId,
  onClose,
}: {
  projectId: string;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const project = wb.projects.find((p) => p.id === projectId);

  const [dirtyState, setDirtyState] = useState<DirtyProjectState | null>(null);
  const [confirmedForce, setConfirmedForce] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!project) return null;

  const projectWorkspaces = wb.workspaces.filter((w) => w.project_id === projectId);
  const managedWorktrees = projectWorkspaces.filter((w) => w.vcs_kind === "git_worktree");
  const localBindings = projectWorkspaces.filter((w) => w.vcs_kind !== "git_worktree");

  const forceRequired = dirtyState !== null;
  const affectedLabels = (dirtyState?.dirtyWorkspaceIds ?? []).map(
    (id) => wb.workspaces.find((w) => w.id === id)?.name ?? id,
  );

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isSubmitting) return;
    if (forceRequired && !confirmedForce) return;

    setError(null);
    setIsSubmitting(true);
    try {
      await wb.removeProject(projectId, forceRequired ? "force" : "safe");
      onClose();
    } catch (err) {
      if (err instanceof HarnRpcError && err.structuredKind?.kind === "dirty_workspace") {
        setDirtyState({
          dirtyFiles: err.structuredKind.dirty_files,
          dirtyWorkspaceIds: err.structuredKind.child_workspaces ?? [],
        });
        setConfirmedForce(false);
      } else {
        setError(err instanceof Error ? err.message : "Failed to remove project");
      }
    } finally {
      setIsSubmitting(false);
    }
  };

  return (
    <ModalShell title={`Remove project ${project.name}`} maxWidth="480px" onClose={onClose}>
      <form onSubmit={(e) => void handleSubmit(e)} className="flex flex-col gap-3">
        <fieldset
          disabled={isSubmitting}
          className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0 disabled:opacity-70"
        >
          <div className="flex flex-col gap-1 text-[12.5px]" style={{ color: "var(--harn-fg-2)" }}>
            <div>
              Path: <code className="harn-mono break-all">{project.root_path}</code>
            </div>
            <div style={{ color: "var(--harn-fg-muted)" }}>
              The repository directory and local branch checkouts will not be deleted. Only
              Harn-managed linked worktrees and session records are removed.
            </div>
          </div>

          <div
            className="flex flex-col gap-1 rounded-[8px] px-3 py-2 text-[12px]"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border)",
              color: "var(--harn-fg-2)",
            }}
          >
            <div className="flex items-center justify-between">
              <span>Managed Git worktrees (removed from disk)</span>
              <span className="harn-mono font-medium" style={{ color: "var(--harn-fg)" }}>
                {managedWorktrees.length}
              </span>
            </div>
            <div className="flex items-center justify-between">
              <span>Local branch bindings (files kept)</span>
              <span className="harn-mono font-medium" style={{ color: "var(--harn-fg)" }}>
                {localBindings.length}
              </span>
            </div>
          </div>

          {dirtyState && (
            <div
              role="alert"
              className="flex flex-col gap-2 rounded-[8px] p-3 text-[12.5px]"
              style={{
                background: "var(--harn-error-bg)",
                border: "1px solid var(--harn-error-bd)",
                color: "var(--harn-error-fg)",
              }}
            >
              <div className="flex items-center gap-1.5 font-semibold">
                <AlertTriangle size={14} />
                <span>Uncommitted changes in managed worktrees</span>
              </div>
              <div style={{ color: "var(--harn-fg)" }}>
                Detected <strong>{dirtyState.dirtyFiles}</strong> uncommitted or untracked file(s)
                {dirtyState.dirtyWorkspaceIds.length > 0 ? (
                  <>
                    {" "}
                    across <strong>{dirtyState.dirtyWorkspaceIds.length}</strong> managed
                    worktree(s) ({affectedLabels.join(", ")})
                  </>
                ) : null}
                .
              </div>
              <label
                className="flex cursor-pointer items-center gap-2 pt-1 text-[12.5px]"
                style={{ color: "var(--harn-fg)" }}
              >
                <input
                  type="checkbox"
                  checked={confirmedForce}
                  onChange={(e) => setConfirmedForce(e.target.checked)}
                />
                <span>Discard uncommitted changes in managed worktrees and remove project</span>
              </label>
            </div>
          )}
        </fieldset>

        {error && (
          <div role="alert" className="text-[12px]" style={{ color: "var(--harn-error-fg)" }}>
            {error}
          </div>
        )}

        <div className="flex justify-end gap-2 pt-1">
          <button
            type="button"
            onClick={onClose}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] hover:bg-[var(--harn-hover)]"
            style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={isSubmitting || (forceRequired && !confirmedForce)}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium disabled:cursor-not-allowed disabled:opacity-45"
            style={{ background: "var(--harn-error)", color: "#ffffff" }}
          >
            {isSubmitting
              ? "Removing..."
              : forceRequired
                ? "Force remove project"
                : "Remove project"}
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
