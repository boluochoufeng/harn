import { useState } from "react";
import { FolderOpen } from "lucide-react";
import { DirectoryPicker } from "@/components/ui/DirectoryPicker";
import { HarnRpcError } from "@/rpc/types";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

type WorkspaceCreateTab = "new_worktree" | "existing_branch" | "register_local";

function normalizePathForCompare(raw: string): string {
  const collapsed = raw.replace(/\/+/g, "/");
  if (collapsed === "/") return "/";
  return collapsed.replace(/\/+$/, "");
}

export function NewWorkspaceModal({
  projectId,
  parentWorkspaceId,
  onClose,
}: {
  projectId: string;
  parentWorkspaceId?: string;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const project = wb.projects.find((p) => p.id === projectId);
  const parentWs = parentWorkspaceId
    ? wb.workspaces.find((w) => w.id === parentWorkspaceId)
    : undefined;

  const [mode, setMode] = useState<WorkspaceCreateTab>("new_worktree");
  const [branchName, setBranchName] = useState("");
  const [baseRef, setBaseRef] = useState("");
  const [workspaceName, setWorkspaceName] = useState("");
  const [localPath, setLocalPath] = useState("");
  const [localBranchLabel, setLocalBranchLabel] = useState("");
  const [pickerOpen, setPickerOpen] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [conflictPath, setConflictPath] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const effectiveMode: WorkspaceCreateTab = parentWs ? "new_worktree" : mode;
  const normalizedConflict = conflictPath ? normalizePathForCompare(conflictPath) : "";
  const conflictingWs = normalizedConflict
    ? (wb.workspaces.find(
        (w) => w.project_id === projectId && normalizePathForCompare(w.path) === normalizedConflict,
      ) ??
      wb.workspaces.find((w) => normalizePathForCompare(w.path) === normalizedConflict) ??
      null)
    : null;

  const switchMode = (next: WorkspaceCreateTab) => {
    if (isSubmitting) return;
    setMode(next);
    setPickerOpen(false);
    setError(null);
    setConflictPath(null);
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isSubmitting) return;
    setError(null);
    setConflictPath(null);

    if (effectiveMode === "register_local") {
      if (!localPath.trim()) {
        setError("Enter an existing local directory path to register.");
        return;
      }
      setPickerOpen(false);
      setIsSubmitting(true);
      try {
        await wb.registerLocalWorkspace({
          projectId,
          path: localPath,
          name: workspaceName || undefined,
          branchOrChange: localBranchLabel || undefined,
          baseRef: baseRef || undefined,
        });
        onClose();
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to register workspace");
      } finally {
        setIsSubmitting(false);
      }
      return;
    }

    const trimmedBranch = branchName.trim();
    if (!trimmedBranch) {
      setError("Enter a branch name.");
      return;
    }

    const trimmedName = workspaceName.trim() || null;
    const trimmedBaseRef = baseRef.trim() || null;

    setIsSubmitting(true);
    try {
      await wb.createWorkspace({
        project_id: projectId,
        name: trimmedName,
        mode:
          effectiveMode === "new_worktree"
            ? {
                kind: "new_worktree",
                branch_name: trimmedBranch,
                base_ref: trimmedBaseRef,
                parent_workspace_id: parentWs?.id ?? null,
              }
            : {
                kind: "existing_branch",
                branch_name: trimmedBranch,
                base_ref: trimmedBaseRef,
              },
      });
      onClose();
    } catch (err) {
      if (err instanceof HarnRpcError && err.structuredKind?.kind === "branch_in_use") {
        setConflictPath(err.structuredKind.conflict_path);
        setError(err.message);
      } else {
        setError(err instanceof Error ? err.message : "Failed to create workspace");
      }
    } finally {
      setIsSubmitting(false);
    }
  };

  const defaultBaseLabel = project?.default_base_ref ?? "main";
  const baseRefPlaceholder = parentWs
    ? `Inherit (${parentWs.branch_or_change})`
    : `Default (${defaultBaseLabel})`;

  const modeHelperText = parentWs
    ? `Derives a child Git worktree from ${parentWs.branch_or_change}. Leave Base ref blank to inherit the parent workspace's active branch or HEAD.`
    : effectiveMode === "new_worktree"
      ? "Creates a managed sibling Git worktree on a new branch."
      : effectiveMode === "existing_branch"
        ? "Checks out and binds an existing local branch in place at the project root."
        : "Registers an existing directory as a workspace without creating a Git worktree.";

  const inputStyle = {
    background: "var(--harn-elevated)",
    border: "1px solid var(--harn-border-strong)",
    color: "var(--harn-fg)",
  };

  return (
    <ModalShell
      title={
        parentWs
          ? `Create child worktree from ${parentWs.branch_or_change}`
          : `New workspace in ${project?.name ?? "project"}`
      }
      maxWidth={effectiveMode === "register_local" && pickerOpen ? "540px" : "480px"}
      onClose={onClose}
    >
      <form onSubmit={(e) => void handleSubmit(e)} className="flex flex-col gap-3">
        <fieldset
          disabled={isSubmitting}
          className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0 disabled:opacity-70"
        >
          {!parentWs && (
          <div
            role="tablist"
            className="inline-flex w-fit rounded-[7px] p-0.5"
            style={{ background: "var(--harn-elevated)" }}
          >
            {(
              [
                { id: "new_worktree", label: "New git worktree" },
                { id: "existing_branch", label: "Use existing branch" },
                { id: "register_local", label: "Register local directory" },
              ] as const
            ).map((tab) => (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={mode === tab.id}
                onClick={() => switchMode(tab.id)}
                className="cursor-pointer rounded-[5px] px-2.5 py-1 text-[12px] font-medium"
                style={{
                  background: mode === tab.id ? "var(--harn-canvas)" : "transparent",
                  color: mode === tab.id ? "var(--harn-fg)" : "var(--harn-fg-2)",
                }}
              >
                {tab.label}
              </button>
            ))}
          </div>
        )}

        <div className="text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
          {modeHelperText}
        </div>

        {effectiveMode === "register_local" ? (
          <>
            <div>
              <label
                htmlFor="new-ws-local-path"
                className="mb-1 block text-[12px]"
                style={{ color: "var(--harn-fg-2)" }}
              >
                Local directory path
              </label>
              <div className="flex gap-2">
                <input
                  id="new-ws-local-path"
                  type="text"
                  value={localPath}
                  onChange={(e) => setLocalPath(e.target.value)}
                  placeholder={project?.root_path ?? "/absolute/path/to/workspace"}
                  className="harn-mono h-8 min-w-0 flex-1 rounded-[7px] px-2.5 text-[13px] outline-none"
                  style={inputStyle}
                />
                <button
                  type="button"
                  onClick={() => setPickerOpen((open) => !open)}
                  aria-expanded={pickerOpen}
                  className="inline-flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-[7px] px-2.5 text-[12.5px] font-medium hover:bg-[var(--harn-hover)]"
                  style={{
                    background: pickerOpen ? "var(--harn-hover)" : "var(--harn-elevated)",
                    border: "1px solid var(--harn-border-strong)",
                    color: "var(--harn-fg)",
                  }}
                >
                  <FolderOpen size={13} />
                  <span>Browse</span>
                </button>
              </div>
              {pickerOpen && (
                <div className="mt-2">
                  <DirectoryPicker
                    initialPath={localPath || project?.root_path}
                    onSelect={(selected) => {
                      setLocalPath(selected);
                      setPickerOpen(false);
                      setError(null);
                    }}
                    onClose={() => setPickerOpen(false)}
                  />
                </div>
              )}
            </div>

            <div>
              <label
                htmlFor="new-ws-name"
                className="mb-1 block text-[12px]"
                style={{ color: "var(--harn-fg-2)" }}
              >
                Workspace name (optional)
              </label>
              <input
                id="new-ws-name"
                type="text"
                value={workspaceName}
                onChange={(e) => setWorkspaceName(e.target.value)}
                placeholder="Defaults to folder name"
                className="h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                style={inputStyle}
              />
            </div>

            <div className="grid grid-cols-[1fr_160px] gap-2.5">
              <div>
                <label
                  htmlFor="new-ws-branch-label"
                  className="mb-1 block text-[12px]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  Branch or label (optional)
                </label>
                <input
                  id="new-ws-branch-label"
                  type="text"
                  value={localBranchLabel}
                  onChange={(e) => setLocalBranchLabel(e.target.value)}
                  placeholder="Auto-detect branch"
                  className="harn-mono h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                  style={inputStyle}
                />
              </div>
              <div>
                <label
                  htmlFor="new-ws-base-ref"
                  className="mb-1 block text-[12px]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  Base ref (optional)
                </label>
                <input
                  id="new-ws-base-ref"
                  type="text"
                  value={baseRef}
                  onChange={(e) => setBaseRef(e.target.value)}
                  placeholder={baseRefPlaceholder}
                  className="harn-mono h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                  style={inputStyle}
                />
              </div>
            </div>
          </>
        ) : (
          <>
            <div className="grid grid-cols-[1fr_160px] gap-2.5">
              <div>
                <label
                  htmlFor="new-ws-branch"
                  className="mb-1 block text-[12px]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  Branch name
                </label>
                <input
                  id="new-ws-branch"
                  type="text"
                  value={branchName}
                  onChange={(e) => setBranchName(e.target.value)}
                  placeholder={
                    parentWs
                      ? `${parentWs.branch_or_change}-sub`
                      : effectiveMode === "existing_branch"
                        ? defaultBaseLabel
                        : "feat/new-task"
                  }
                  className="harn-mono h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                  style={inputStyle}
                />
              </div>
              <div>
                <label
                  htmlFor="new-ws-base-ref"
                  className="mb-1 block text-[12px]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  Base ref (optional)
                </label>
                <input
                  id="new-ws-base-ref"
                  type="text"
                  value={baseRef}
                  onChange={(e) => setBaseRef(e.target.value)}
                  placeholder={baseRefPlaceholder}
                  className="harn-mono h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                  style={inputStyle}
                />
              </div>
            </div>

            <div>
              <label
                htmlFor="new-ws-name"
                className="mb-1 block text-[12px]"
                style={{ color: "var(--harn-fg-2)" }}
              >
                Workspace name (optional)
              </label>
              <input
                id="new-ws-name"
                type="text"
                value={workspaceName}
                onChange={(e) => setWorkspaceName(e.target.value)}
                placeholder="Defaults to branch name"
                className="h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                style={inputStyle}
              />
            </div>
          </>
        )}
        </fieldset>

        {conflictPath !== null && (
          <div
            role="alert"
            className="flex flex-col gap-2 rounded-[8px] p-3 text-[12.5px]"
            style={{
              background: "var(--harn-decision-bg)",
              border: "1px solid var(--harn-decision-bd)",
              color: "var(--harn-decision-fg)",
            }}
          >
            <div>{error}</div>
            {conflictPath.length > 0 && (
              <div className="text-[11.5px] opacity-90">
                Conflict path: <code className="harn-mono break-all">{conflictPath}</code>
              </div>
            )}
            {conflictingWs ? (
              <button
                type="button"
                onClick={() => {
                  wb.selectWorkspace(conflictingWs.id);
                  onClose();
                }}
                className="w-fit cursor-pointer rounded-[6px] px-2.5 py-1 text-[12px] font-medium"
                style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
              >
                Jump to {conflictingWs.name}
              </button>
            ) : (
              <div className="text-[11.5px] opacity-90">
                This branch is checked out outside Harn. Switch branches there or choose a different
                branch name.
              </div>
            )}
          </div>
        )}

        {error && conflictPath === null && (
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
            disabled={isSubmitting}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium disabled:cursor-not-allowed disabled:opacity-60"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            {effectiveMode === "register_local"
              ? isSubmitting
                ? "Registering..."
                : "Register workspace"
              : isSubmitting
                ? "Creating..."
                : "Create workspace"}
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
