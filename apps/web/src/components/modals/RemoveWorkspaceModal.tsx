import { useState } from "react";
import type { WorkspaceChildPolicy } from "@/generated/protocol";
import { collectDescendantWorkspaces } from "@/lib/workspaceTree";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";
import { RemovalChangeAlert, RemovalForm, useRemovalIds } from "./RemovalForm";

export function RemoveWorkspaceModal({
  workspaceId,
  onClose,
}: {
  workspaceId: string;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const ws = wb.workspaces.find((w) => w.id === workspaceId);

  const local = collectDescendantWorkspaces(workspaceId, wb.workspaces);
  const {
    ids: descendantIds,
    changed,
    markChanged,
    clearChanged,
  } = useRemovalIds(local.map((w) => w.id));
  const [childPolicyKind, setChildPolicyKind] =
    useState<WorkspaceChildPolicy["kind"]>("keep_children");
  if (!ws) return null;
  const hasDescendants = descendantIds.length > 0;
  if (!hasDescendants && childPolicyKind === "remove_children") setChildPolicyKind("keep_children");
  const descendantLabels = descendantIds.map(
    (id) => wb.workspaces.find((w) => w.id === id)?.name ?? id,
  );
  const submittedPolicy: WorkspaceChildPolicy =
    childPolicyKind === "remove_children"
      ? { kind: childPolicyKind, expected_descendant_ids: [...descendantIds] }
      : { kind: childPolicyKind };

  return (
    <ModalShell title={`Remove workspace ${ws.name}`} maxWidth="480px" onClose={onClose}>
      <RemovalForm
        scope="workspace"
        snapshot={{ submittedPolicy }}
        markChanged={markChanged}
        clearChanged={clearChanged}
        onClose={onClose}
        remove={(mode, { submittedPolicy }) =>
          wb.removeWorkspace(workspaceId, mode, submittedPolicy)
        }
      >
        {changed && (
          <RemovalChangeAlert>
            Child workspaces changed while this dialog was open.{" "}
            {hasDescendants
              ? "Review the updated list below before removing."
              : "No child workspaces remain. Review before removing."}
          </RemovalChangeAlert>
        )}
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
                className="harn-mono break-all text-[11.5px]"
                style={{ color: "var(--harn-fg-muted)" }}
              >
                {descendantLabels.join(", ")}
              </span>
            </div>

            <label
              className="flex cursor-pointer items-start gap-2 rounded-[6px] p-1.5"
              style={{
                background:
                  childPolicyKind === "keep_children" ? "var(--harn-canvas)" : "transparent",
                border:
                  childPolicyKind === "keep_children"
                    ? "1px solid var(--harn-border-strong)"
                    : "1px solid transparent",
              }}
            >
              <input
                type="radio"
                name="child-policy"
                value="keep_children"
                checked={childPolicyKind === "keep_children"}
                onChange={() => setChildPolicyKind("keep_children")}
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
                  childPolicyKind === "remove_children" ? "var(--harn-canvas)" : "transparent",
                border:
                  childPolicyKind === "remove_children"
                    ? "1px solid var(--harn-border-strong)"
                    : "1px solid transparent",
              }}
            >
              <input
                type="radio"
                name="child-policy"
                value="remove_children"
                checked={childPolicyKind === "remove_children"}
                onChange={() => setChildPolicyKind("remove_children")}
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

        <section className="space-y-1 rounded-[8px] bg-[var(--harn-elevated)] p-3">
          <h3 className="font-semibold">Will be permanently deleted</h3>
          <p>
            Managed Git worktree directory <code className="break-all">{ws.path}</code>
            {childPolicyKind === "remove_children"
              ? " and all managed descendant worktree directories"
              : ""}
            .
          </p>
          <p>
            Harn will stop active sessions and delete the selected workspace records, including
            threads, diff annotations, checkpoints and artifact index records.
          </p>
        </section>
        <section className="space-y-1 px-3">
          <h3 className="font-semibold">Will be kept</h3>
          {hasDescendants && childPolicyKind === "keep_children" && (
            <p>All descendants. Direct children become top-level workspaces.</p>
          )}
          <p>
            Local Git branches and external files on disk referenced by the artifact index,
            including snapshot files.
          </p>
        </section>
      </RemovalForm>
    </ModalShell>
  );
}
