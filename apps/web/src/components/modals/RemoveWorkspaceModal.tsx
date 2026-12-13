import { useMemo, useState } from "react";
import { AlertTriangle } from "lucide-react";
import type { WorkspaceChildPolicy, WorkspaceId } from "@/generated/protocol";
import { collectDescendantWorkspaces } from "@/lib/workspaceTree";
import { HarnRpcError } from "@/rpc/types";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

interface PreflightDirtyState {
  policy: WorkspaceChildPolicy;
  dirtyFiles: number;
}

export function RemoveWorkspaceModal({
  workspaceId,
  onClose,
}: {
  workspaceId: string;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const ws = wb.workspaces.find((w) => w.id === workspaceId);

  const localDescendants = useMemo(
    () => collectDescendantWorkspaces(workspaceId, wb.workspaces),
    [workspaceId, wb.workspaces],
  );

  const [childPolicy, setChildPolicy] = useState<WorkspaceChildPolicy>("keep_children");
  const [serverDescendantIds, setServerDescendantIds] = useState<WorkspaceId[] | null>(null);
  const [preflightDirty, setPreflightDirty] = useState<PreflightDirtyState | null>(null);
  const [confirmedForce, setConfirmedForce] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!ws) return null;

  const isWorktree = ws.vcs_kind === "git_worktree";
  const forceRequired = preflightDirty !== null && preflightDirty.policy === childPolicy;
  const dirtyFiles = forceRequired ? preflightDirty.dirtyFiles : 0;
  const descendantIds = serverDescendantIds ?? localDescendants.map((d) => d.id);
  const hasDescendants = descendantIds.length > 0;
  const descendantLabels = descendantIds.map(
    (id) => wb.workspaces.find((w) => w.id === id)?.name ?? id,
  );
  const isUnregisterOnly = !isWorktree && childPolicy === "keep_children";

  const handleChildPolicyChange = (next: WorkspaceChildPolicy) => {
    if (isSubmitting || next === childPolicy) return;
    setChildPolicy(next);
    // Invalidate prior policy's preflight count and confirmation so the new policy runs `safe` first.
    setPreflightDirty(null);
    setConfirmedForce(false);
    setError(null);
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isSubmitting) return;
    if (forceRequired && !confirmedForce) return;

    setError(null);
    setIsSubmitting(true);
    try {
      await wb.removeWorkspace(workspaceId, forceRequired ? "force" : "safe", childPolicy);
      onClose();
    } catch (err) {
      if (err instanceof HarnRpcError && err.structuredKind?.kind === "dirty_workspace") {
        setServerDescendantIds(err.structuredKind.child_workspaces ?? []);
        setPreflightDirty({
          policy: childPolicy,
          dirtyFiles: err.structuredKind.dirty_files,
        });
        setConfirmedForce(false);
      } else {
        setError(err instanceof Error ? err.message : "Failed to remove workspace");
      }
    } finally {
      setIsSubmitting(false);
    }
  };

  const confirmCheckboxLabel =
    childPolicy === "remove_children"
      ? isWorktree
        ? dirtyFiles > 0
          ? "Discard uncommitted changes and remove this worktree and all descendants"
          : "Remove this worktree and all descendant workspaces"
        : dirtyFiles > 0
          ? "Unregister this workspace and discard uncommitted changes in all descendant worktrees"
          : "Unregister this workspace and remove all descendant worktrees"
      : isWorktree && dirtyFiles > 0 && hasDescendants
        ? "Discard uncommitted changes in this worktree and detach child workspaces"
        : isWorktree && dirtyFiles > 0
          ? "Discard uncommitted changes and remove this worktree"
          : isWorktree
            ? "Remove this worktree and detach child workspaces"
            : "Unregister this workspace and detach child workspaces";

  const submitLabel = isSubmitting
    ? isUnregisterOnly
      ? "Unregistering..."
      : "Removing..."
    : forceRequired
      ? isUnregisterOnly
        ? "Force unregister"
        : "Force remove"
      : isUnregisterOnly
        ? "Unregister workspace"
        : "Remove workspace";

  const warningHeading =
    dirtyFiles > 0 && hasDescendants
      ? "Uncommitted changes & child workspaces"
      : dirtyFiles > 0
        ? "Uncommitted changes detected"
        : "Child workspaces require confirmation";

  return (
    <ModalShell
      title={isWorktree ? `Remove workspace ${ws.name}` : `Unregister workspace ${ws.name}`}
      maxWidth="480px"
      onClose={onClose}
    >
      <form onSubmit={(e) => void handleSubmit(e)} className="flex flex-col gap-3">
        <fieldset
          disabled={isSubmitting}
          className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0 disabled:opacity-70"
        >
          <div className="flex flex-col gap-1 text-[12.5px]" style={{ color: "var(--harn-fg-2)" }}>
            <div>
              Path: <code className="harn-mono break-all">{ws.path}</code>
            </div>
            <div style={{ color: "var(--harn-fg-muted)" }}>
              {isWorktree
                ? "Removes this managed Git worktree directory from disk and stops its Harn sessions."
                : "Unregisters this workspace from Harn and stops its sessions. Files on disk and the local Git branch will not be deleted."}
            </div>
          </div>

          {hasDescendants && (
            <div
              role="radiogroup"
              aria-label="Child workspace policy"
              className="flex flex-col gap-2 rounded-[8px] p-2.5 text-[12.5px]"
              style={{
                background: "var(--harn-elevated)",
                border: "1px solid var(--harn-border)",
              }}
            >
              <div className="flex items-baseline justify-between gap-2">
                <span className="font-medium" style={{ color: "var(--harn-fg)" }}>
                  Child workspaces ({descendantIds.length})
                </span>
                <span
                  className="harn-mono truncate text-[11.5px]"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  {descendantLabels.join(", ")}
                </span>
              </div>

              <label
                className="flex cursor-pointer items-start gap-2 rounded-[6px] p-1.5"
                style={{
                  background:
                    childPolicy === "keep_children" ? "var(--harn-canvas)" : "transparent",
                  border:
                    childPolicy === "keep_children"
                      ? "1px solid var(--harn-border-strong)"
                      : "1px solid transparent",
                }}
              >
                <input
                  type="radio"
                  name="child-policy"
                  value="keep_children"
                  checked={childPolicy === "keep_children"}
                  onChange={() => handleChildPolicyChange("keep_children")}
                  className="mt-0.5"
                />
                <span className="flex flex-col gap-0.5">
                  <span className="font-medium" style={{ color: "var(--harn-fg)" }}>
                    Detach children
                  </span>
                  <span className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                    Keep descendant workspaces and promote direct children to top-level.
                  </span>
                </span>
              </label>

              <label
                className="flex cursor-pointer items-start gap-2 rounded-[6px] p-1.5"
                style={{
                  background:
                    childPolicy === "remove_children" ? "var(--harn-canvas)" : "transparent",
                  border:
                    childPolicy === "remove_children"
                      ? "1px solid var(--harn-border-strong)"
                      : "1px solid transparent",
                }}
              >
                <input
                  type="radio"
                  name="child-policy"
                  value="remove_children"
                  checked={childPolicy === "remove_children"}
                  onChange={() => handleChildPolicyChange("remove_children")}
                  className="mt-0.5"
                />
                <span className="flex flex-col gap-0.5">
                  <span className="font-medium" style={{ color: "var(--harn-fg)" }}>
                    Remove all descendants
                  </span>
                  <span className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                    Also remove {descendantIds.length} descendant workspace(s) and their managed
                    worktrees.
                  </span>
                </span>
              </label>
            </div>
          )}

          {forceRequired && (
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
                <span>{warningHeading}</span>
              </div>
              <div style={{ color: "var(--harn-fg)" }}>
                {dirtyFiles > 0 && hasDescendants ? (
                  <>
                    Detected <strong>{dirtyFiles}</strong> uncommitted or untracked file(s) and{" "}
                    <strong>{descendantIds.length}</strong> descendant workspace(s) (
                    {descendantLabels.join(", ")}).
                  </>
                ) : dirtyFiles > 0 ? (
                  <>
                    This worktree has <strong>{dirtyFiles}</strong> uncommitted or untracked
                    file(s).
                  </>
                ) : (
                  <>
                    This workspace has <strong>{descendantIds.length}</strong> descendant
                    workspace(s) ({descendantLabels.join(", ")}).
                  </>
                )}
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
                <span>{confirmCheckboxLabel}</span>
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
            {submitLabel}
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
