import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { WorkspaceCreatePreflightResult } from "@/generated/protocol";
import { HarnRpcError } from "@/rpc/types";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

const PREFLIGHT_DEBOUNCE_MS = 300;
type PreflightState =
  | { kind: "loading" }
  | { kind: "result"; outcome: WorkspaceCreatePreflightResult }
  | { kind: "rpc_error"; message: string };

function checkMessage(check: PreflightState) {
  if (check.kind === "loading") return "Checking Git repository...";
  if (check.kind === "rpc_error") return `Could not verify repository state: ${check.message}`;
  const outcome = check.outcome;
  switch (outcome.kind) {
    case "ready":
      return null;
    case "not_git_repository":
      return "This project folder is not a Git repository. Continue working in the project folder, or initialize Git and retry.";
    case "unborn_repository":
      return "This Git repository has no commits yet. Make an initial commit before creating an isolated worktree, or continue in the project folder.";
    case "base_ref_not_found":
      return `Base ref "${outcome.base_ref}" could not be resolved to a commit. Update Base ref below or retry.`;
    case "invalid_base_ref":
      return `Invalid base ref "${outcome.base_ref}": ${outcome.reason}.`;
    case "parent_head_unresolvable":
      return `Parent workspace HEAD (${outcome.reference}) has no commits yet and cannot be branched from. Set an explicit Base ref below or commit in the parent workspace.`;
    case "parent_not_in_repository":
      return "The parent workspace is not a Git checkout belonging to this project repository. Create a top-level isolated workspace from the project row instead.";
  }
}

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

  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [branchMode, setBranchMode] = useState<"new" | "existing">("new");
  const [workspaceName, setWorkspaceName] = useState("");
  const [branchName, setBranchName] = useState("");
  const [baseRef, setBaseRef] = useState("");
  const [preflight, setPreflight] = useState<PreflightState>({ kind: "loading" });
  const dialogRef = useRef<HTMLFormElement>(null);
  const submitBtnRef = useRef<HTMLButtonElement>(null);
  const preflightSeqRef = useRef(0);
  const timer = useRef<number | undefined>(undefined);
  const mountedRef = useRef(false);
  const { preflightCreateWorkspace } = wb;
  const runCheck = useCallback(
    async (seq: number, base: string) => {
      try {
        const outcome = await preflightCreateWorkspace({
          project_id: projectId,
          parent_workspace_id: parentWorkspaceId,
          base_ref: base.trim() || undefined,
        });
        if (!mountedRef.current || seq !== preflightSeqRef.current) return;
        setPreflight({ kind: "result", outcome });
        if (
          ["base_ref_not_found", "invalid_base_ref", "parent_head_unresolvable"].includes(
            outcome.kind,
          )
        )
          setAdvancedOpen(true);
      } catch (err) {
        if (!mountedRef.current || seq !== preflightSeqRef.current) return;
        setPreflight({
          kind: "rpc_error",
          message: err instanceof Error ? err.message : String(err),
        });
      }
    },
    [projectId, parentWorkspaceId, preflightCreateWorkspace],
  );

  useLayoutEffect(() => {
    dialogRef.current?.focus();
  }, []);
  useEffect(() => {
    mountedRef.current = true;
    void runCheck(++preflightSeqRef.current, "");
    return () => {
      mountedRef.current = false;
      window.clearTimeout(timer.current);
    };
  }, [runCheck]);

  function checkBase(value: string, delay: number) {
    window.clearTimeout(timer.current);
    const seq = ++preflightSeqRef.current;
    setPreflight({ kind: "loading" });
    if (delay) timer.current = window.setTimeout(() => void runCheck(seq, value), delay);
    else void runCheck(seq, value);
  }

  const ready =
    preflight.kind === "result" && preflight.outcome.kind === "ready" ? preflight.outcome : null;
  useEffect(() => {
    const dialog = dialogRef.current;
    const active = document.activeElement;
    if (ready && dialog && (active === null || !dialog.contains(active) || active === dialog))
      submitBtnRef.current?.focus();
  }, [ready]);

  const [isSubmitting, setIsSubmitting] = useState(false);
  const [conflictPath, setConflictPath] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const existing = !parentWorkspaceId && branchMode === "existing";
  const trimmedBranch = branchName.trim();
  const trimmedBaseRef = baseRef.trim() || undefined;
  const canSubmit = !isSubmitting && !!ready && (!existing || !!trimmedBranch);
  const normalizedConflict = conflictPath ? normalizePathForCompare(conflictPath) : "";
  const conflictingWs = normalizedConflict
    ? (wb.workspaces.find(
        (w) => w.project_id === projectId && normalizePathForCompare(w.path) === normalizedConflict,
      ) ??
      wb.workspaces.find((w) => normalizePathForCompare(w.path) === normalizedConflict) ??
      null)
    : null;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!canSubmit) return;
    setError(null);
    setConflictPath(null);
    setIsSubmitting(true);
    try {
      await wb.createWorkspace({
        project_id: projectId,
        name: workspaceName.trim() || undefined,
        mode: existing
          ? {
              kind: "existing_branch_worktree",
              branch_name: trimmedBranch,
              base_ref: trimmedBaseRef,
            }
          : {
              kind: "new_worktree",
              branch_name: trimmedBranch || undefined,
              base_ref: trimmedBaseRef,
              parent_workspace_id: parentWorkspaceId,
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

  const effectiveBase =
    ready?.resolved_base_ref ?? trimmedBaseRef ?? parentWs?.branch_or_change ?? defaultBaseLabel;
  const summary = existing
    ? trimmedBranch
      ? `Creates an isolated worktree checking out existing branch ${trimmedBranch}. Diffs compare against ${effectiveBase}.`
      : "Creates an isolated worktree checking out an existing local branch."
    : `Creates an isolated worktree on ${trimmedBranch ? "new branch " + trimmedBranch : "a new branch"} from ${effectiveBase}.`;
  const message = checkMessage(preflight);
  const inputClass = "mt-1 block h-8 w-full rounded-[7px] px-2.5 text-[13px]";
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
          : `New isolated workspace in ${project?.name ?? "project"}`
      }
      maxWidth="480px"
      onClose={onClose}
    >
      <form
        tabIndex={-1}
        ref={dialogRef}
        onSubmit={handleSubmit}
        className="flex flex-col gap-3 text-[12.5px] outline-none"
      >
        <p className="break-words text-[var(--harn-fg-2)]">{summary}</p>
        {message && (
          <div role="status" className="rounded-[7px] bg-[var(--harn-elevated)] p-2.5">
            {message}
            {preflight.kind !== "loading" && (
              <button
                type="button"
                className="ml-2 cursor-pointer underline"
                onClick={() => checkBase(baseRef, 0)}
              >
                Retry check
              </button>
            )}
          </div>
        )}
        <fieldset disabled={isSubmitting} className="flex min-w-0 flex-col gap-3">
          <button
            type="button"
            aria-expanded={advancedOpen}
            onClick={() => setAdvancedOpen(!advancedOpen)}
            className="flex w-fit cursor-pointer items-center gap-1 text-[12.5px] font-medium text-[var(--harn-fg-2)]"
          >
            {advancedOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}Advanced
          </button>
          {advancedOpen && (
            <>
              <label>
                Workspace name (optional)
                <input
                  className={inputClass}
                  style={inputStyle}
                  placeholder="Defaults to branch name"
                  value={workspaceName}
                  onChange={(e) => setWorkspaceName(e.target.value)}
                />
              </label>
              {!parentWorkspaceId && (
                <div
                  role="radiogroup"
                  aria-label="Branch mode"
                  className="flex gap-1 rounded-[7px] bg-[var(--harn-elevated)] p-1"
                >
                  {(["new", "existing"] as const).map((mode) => (
                    <button
                      key={mode}
                      type="button"
                      role="radio"
                      aria-checked={branchMode === mode}
                      onClick={() => {
                        setBranchMode(mode);
                        setError(null);
                        setConflictPath(null);
                      }}
                      className="flex-1 cursor-pointer rounded-[5px] py-1 aria-checked:bg-[var(--harn-canvas)]"
                    >
                      {mode === "new" ? "New branch" : "Existing local branch"}
                    </button>
                  ))}
                </div>
              )}
              <label>
                {existing ? "Existing local branch" : "New branch name (optional)"}
                <input
                  className={inputClass}
                  style={inputStyle}
                  value={branchName}
                  onChange={(e) => setBranchName(e.target.value)}
                  placeholder={existing ? "feat/existing-branch" : "Auto-generated (harn-...)"}
                />
              </label>
              {existing && (
                <p className="text-[var(--harn-fg-muted)]">
                  Checks out this branch into a new worktree directory. Base ref below is used only
                  for diff comparisons and does not change the checked-out commit.
                </p>
              )}
              <label>
                {existing ? "Base ref for diffs (optional)" : "Base ref (optional)"}
                <input
                  className={inputClass}
                  style={inputStyle}
                  placeholder={baseRefPlaceholder}
                  value={baseRef}
                  onChange={(e) => {
                    setBaseRef(e.target.value);
                    checkBase(e.target.value, PREFLIGHT_DEBOUNCE_MS);
                  }}
                />
              </label>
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
            ref={submitBtnRef}
            type="submit"
            disabled={!canSubmit}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium disabled:cursor-not-allowed disabled:opacity-60"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            {isSubmitting ? "Creating..." : "Create workspace"}
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
