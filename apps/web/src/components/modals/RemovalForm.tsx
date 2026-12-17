import { useState } from "react";
import { AlertTriangle } from "lucide-react";
import type { WorkspaceId, WorkspaceChildPolicy, RemoveMode } from "@/generated/protocol";
import { sameWorkspaceIds } from "@/lib/workspaceTree";
import { HarnRpcError } from "@/rpc/types";
import { useWorkbench } from "@/state/workbenchStore";

type Snapshot =
  { submittedWorkspaceIds: WorkspaceId[] } | { submittedPolicy: WorkspaceChildPolicy };
type DirtyState<T> = { snapshot: T; dirtyFiles: number; dirtyWorkspaceIds: WorkspaceId[] };

function matchesSnapshot(a: Snapshot, b: Snapshot) {
  if ("submittedWorkspaceIds" in a)
    return (
      "submittedWorkspaceIds" in b &&
      sameWorkspaceIds(a.submittedWorkspaceIds, b.submittedWorkspaceIds)
    );
  if (!("submittedPolicy" in b)) return false;
  const x = a.submittedPolicy,
    y = b.submittedPolicy;
  return x.kind === "keep_children"
    ? y.kind === x.kind
    : y.kind === "remove_children" &&
        sameWorkspaceIds(x.expected_descendant_ids, y.expected_descendant_ids);
}

export function useRemovalIds(local: WorkspaceId[]) {
  const [server, setServer] = useState<WorkspaceId[] | null>(null);
  const [changed, setChanged] = useState(false);
  if (server && sameWorkspaceIds(server, local)) setServer(null);
  function markChanged(ids: WorkspaceId[]) {
    setServer(ids);
    setChanged(true);
  }
  return { ids: server ?? local, changed, markChanged, clearChanged: () => setChanged(false) };
}

export function RemovalChangeAlert({ children }: { children: React.ReactNode }) {
  return (
    <div
      role="alert"
      className="rounded-[8px] p-3 text-[12.5px]"
      style={{
        background: "var(--harn-decision-bg)",
        border: "1px solid var(--harn-decision-bd)",
        color: "var(--harn-decision-fg)",
      }}
    >
      {children}
    </div>
  );
}

export function RemovalForm<T extends Snapshot>({
  scope,
  snapshot,
  remove,
  markChanged,
  clearChanged,
  onClose,
  children,
}: {
  scope: "project" | "workspace";
  snapshot: T;
  remove: (mode: RemoveMode, submitted: T) => Promise<unknown>;
  markChanged: (ids: WorkspaceId[]) => void;
  clearChanged: () => void;
  onClose: () => void;
  children: React.ReactNode;
}) {
  const { workspaces } = useWorkbench();
  const formatWorkspaceLabel = (id: WorkspaceId) =>
    workspaces.find((ws) => ws.id === id)?.name ?? id;
  const [dirtyState, setDirtyState] = useState<DirtyState<T> | null>(null);
  const [confirmedForce, setConfirmedForce] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // A catalog update can arrive before the safe attempt returns or after confirmation.
  if (dirtyState && !matchesSnapshot(dirtyState.snapshot, snapshot)) {
    setDirtyState(null);
    setConfirmedForce(false);
  }
  const forceRequired = dirtyState !== null;
  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isSubmitting || (forceRequired && !confirmedForce)) return;
    const submitted = dirtyState?.snapshot ?? snapshot;
    clearChanged();
    setIsSubmitting(true);
    setError(null);
    try {
      await remove(forceRequired ? "force" : "safe", submitted);
      onClose();
    } catch (err) {
      const kind = err instanceof HarnRpcError ? err.structuredKind : null;
      setConfirmedForce(false);
      if (kind?.kind === "workspaces_changed") {
        setDirtyState(null);
        markChanged(kind.actual_workspace_ids);
      } else if (kind?.kind === "dirty_workspace") {
        setDirtyState({
          snapshot: submitted,
          dirtyFiles: kind.dirty_files,
          dirtyWorkspaceIds: kind.dirty_workspace_ids ?? [],
        });
      } else setError(err instanceof Error ? err.message : `Failed to remove ${scope}`);
    } finally {
      setIsSubmitting(false);
    }
  };
  return (
    <form onSubmit={handleSubmit} className="flex flex-col gap-3">
      <fieldset
        disabled={isSubmitting}
        className="flex min-w-0 flex-col gap-3 text-[12.5px] disabled:opacity-70"
      >
        {children}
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
              <span>Uncommitted changes detected</span>
            </div>
            <div style={{ color: "var(--harn-fg)" }}>
              Detected <strong>{dirtyState.dirtyFiles}</strong> uncommitted or untracked file(s)
              {dirtyState.dirtyWorkspaceIds.length > 0 ? (
                <> in {dirtyState.dirtyWorkspaceIds.map(formatWorkspaceLabel).join(", ")}</>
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
              <span>Discard uncommitted changes and remove {scope}</span>
            </label>
            <p>Force removal also overrides locked worktrees and initialized submodules.</p>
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
              ? scope === "project"
                ? "Force remove project"
                : "Force remove"
              : `Remove ${scope}`}
        </button>
      </div>
    </form>
  );
}
