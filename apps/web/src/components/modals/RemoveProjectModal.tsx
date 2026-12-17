import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";
import { RemovalChangeAlert, RemovalForm, useRemovalIds } from "./RemovalForm";

export function RemoveProjectModal({
  projectId,
  onClose,
}: {
  projectId: string;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const project = wb.projects.find((p) => p.id === projectId);

  const projectWorkspaces = wb.workspaces.filter((w) => w.project_id === projectId);
  const {
    ids: workspaceIds,
    changed,
    markChanged,
    clearChanged,
  } = useRemovalIds(projectWorkspaces.map((w) => w.id));
  if (!project) return null;
  const selected = new Set(workspaceIds);
  const managed = projectWorkspaces.filter(
    (w) => selected.has(w.id) && w.vcs_kind === "git_worktree",
  );
  return (
    <ModalShell title={`Remove project ${project.name}`} maxWidth="480px" onClose={onClose}>
      <RemovalForm
        scope="project"
        snapshot={{ submittedWorkspaceIds: workspaceIds }}
        onClose={onClose}
        markChanged={markChanged}
        clearChanged={clearChanged}
        remove={(mode, { submittedWorkspaceIds }) =>
          wb.removeProject(projectId, mode, submittedWorkspaceIds)
        }
      >
        {changed && (
          <RemovalChangeAlert>
            Workspaces in this project changed while this dialog was open. Review the updated list
            below before removing.
            <p className="break-words">
              {workspaceIds
                .map((id) => projectWorkspaces.find((ws) => ws.id === id)?.name ?? id)
                .join(", ")}
            </p>
          </RemovalChangeAlert>
        )}
        <section className="space-y-1 rounded-[8px] bg-[var(--harn-elevated)] p-3">
          <h3 className="font-semibold">Will be permanently deleted</h3>
          <p>Managed Git worktree directories on disk ({managed.length} known).</p>
          <p>
            Harn will stop active sessions and delete records for all {workspaceIds.length}{" "}
            workspaces, including threads, diff annotations, checkpoints and artifact index records.
          </p>
        </section>
        <section className="space-y-1 px-3">
          <h3 className="font-semibold">Will be kept</h3>
          <p>
            Project folder <code className="break-all">{project.root_path}</code>
          </p>
          <p>
            Local Git branches and external files on disk referenced by the artifact index,
            including snapshot files.
          </p>
        </section>
      </RemovalForm>
    </ModalShell>
  );
}
