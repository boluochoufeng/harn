import { AuthInstructions, authGuidanceFromError } from "@/components/ui/AuthInstructions";
import { AlertTriangle, FileDiff, KeyRound, Terminal } from "lucide-react";
import type { ProviderHealthStatus } from "@/generated/protocol";
import { useWorkbench } from "@/state/workbenchStore";

type StarterIntent =
  | { label: string; draft: string }
  | { label: string; onClick: () => void };

export function NewThreadCanvas({
  effectiveHealth,
  isSelectedUnauth,
  diffStatus,
  diffFilesCount,
  diffAdd,
  diffDel,
  openNotesCount,
  onSelectPrompt,
}: {
  effectiveHealth?: ProviderHealthStatus;
  isSelectedUnauth: boolean;
  diffStatus: "loading" | "error" | "ready";
  diffFilesCount: number;
  diffAdd: number;
  diffDel: number;
  openNotesCount: number;
  onSelectPrompt: (prompt: string) => void;
}) {
  const wb = useWorkbench();
  const hasProviders = wb.providerInstances.length > 0;
  const unavailableError =
    effectiveHealth?.state === "unavailable" ? effectiveHealth.error : null;
  const authGuidance = authGuidanceFromError(unavailableError);
  const installHint =
    unavailableError?.data &&
    typeof unavailableError.data === "object" &&
    !Array.isArray(unavailableError.data) &&
    "install_hint" in unavailableError.data &&
    typeof unavailableError.data.install_hint === "string"
      ? unavailableError.data.install_hint
      : null;

  const activeWs = wb.activeWorkspace;
  const activeProject = wb.projects.find((p) => p.id === activeWs?.project_id);
  const activeEnv = wb.environments.find((e) => e.id === activeProject?.environment_id);

  const repoLabel = activeProject?.name ?? activeWs?.name ?? "workspace";
  const branchLabel = activeWs?.branch_or_change ?? "workspace";
  const baseRefLabel = activeWs?.base_ref ?? "base";
  const scopeLabel =
    wb.diffScope === "against_base" ? `Against ${baseRefLabel}` : "Working tree";

  const starterIntents: StarterIntent[] = [];
  if (openNotesCount > 0) {
    starterIntents.push({
      label: `Review ${openNotesCount} ${openNotesCount === 1 ? "note" : "notes"}`,
      onClick: () => {
        wb.setInspectorTab("diff");
        wb.setInspectorOpen(true);
      },
    });
  }
  if (diffStatus === "ready" && diffFilesCount > 0) {
    starterIntents.push({
      label: "Review these changes",
      draft:
        wb.diffScope === "against_base"
          ? `Review changes against ${baseRefLabel} in this worktree for edge cases and regressions.`
          : "Review uncommitted changes in this worktree for edge cases and regressions.",
    });
  } else {
    starterIntents.push({
      label: "Map this repository",
      draft: "Map the architecture, key entrypoints, and open TODOs in this repository.",
    });
  }
  starterIntents.push(
    {
      label: "Run project tests",
      draft: "Run the workspace test suite and verify error handling.",
    },
    {
      label: "Trace a symbol…",
      draft: "Trace how ",
    },
  );

  return (
    <section
      aria-label="Workspace brief"
      className="harn-stage-col flex flex-col items-start pt-10 text-left"
    >
      {/* Workspace orientation row */}
      <div
        className="flex w-full flex-col gap-1.5 pb-4"
        style={{ borderBottom: "1px solid var(--harn-border)" }}
      >
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <h1
            className="m-0 flex items-baseline gap-1.5 text-[15px] font-semibold tracking-[-0.015em]"
            style={{ color: "var(--harn-fg)" }}
          >
            <span>{repoLabel}</span>
            <span style={{ color: "var(--harn-fg-muted)" }}>/</span>
            <span className="harn-mono text-[14px] font-medium">{branchLabel}</span>
          </h1>
          {activeEnv && (
            <span
              className="harn-mono text-[12px]"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              {activeEnv.kind === "ssh"
                ? `ssh ${activeEnv.sshAlias ?? activeEnv.label}`
                : activeEnv.label}
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center justify-between gap-2 text-[12.5px]">
          <div className="flex flex-wrap items-center gap-2" style={{ color: "var(--harn-fg-2)" }}>
            <span>
              {scopeLabel} ·{" "}
              {diffStatus === "loading"
                ? "checking changes…"
                : diffStatus === "error"
                  ? "diff unavailable"
                  : diffFilesCount > 0
                    ? `${diffFilesCount} changed ${diffFilesCount === 1 ? "file" : "files"}`
                    : "clean"}
            </span>
            {diffStatus === "ready" && (diffAdd > 0 || diffDel > 0) && (
              <span className="harn-mono text-[12px]">
                <span style={{ color: "var(--harn-diff-add-fg)" }}>+{diffAdd}</span>{" "}
                <span style={{ color: "var(--harn-diff-del-fg)" }}>-{diffDel}</span>
              </span>
            )}
            {openNotesCount > 0 && (
              <span className="harn-mono text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
                · {openNotesCount} open {openNotesCount === 1 ? "note" : "notes"}
              </span>
            )}
          </div>

          <button
            type="button"
            onClick={() => {
              wb.setInspectorTab("diff");
              wb.setInspectorOpen(true);
            }}
            className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[12px] font-medium transition-[background-color,color] duration-100 hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            <FileDiff size={12} />
            <span>Open Diff</span>
          </button>
        </div>
      </div>

      {/* Contextual starter intents (prefill draft or open review notes — never auto-sends) */}
      <div className="mt-4 flex flex-wrap gap-2">
        {starterIntents.map((intent) => (
          <button
            key={intent.label}
            type="button"
            onClick={() => ("onClick" in intent ? intent.onClick() : onSelectPrompt(intent.draft))}
            className="cursor-pointer rounded-[8px] px-3 py-1.5 text-[12.5px] transition-[background-color,border-color,color] duration-100 hover:bg-[var(--harn-hover)]"
            style={{
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg-2)",
            }}
          >
            {intent.label}
          </button>
        ))}
      </div>

      {wb.draftAccount.kind === "removed" && (
        <div role="alert" className="mt-4 rounded-lg bg-[var(--harn-decision-bg)] p-3 text-[13px] text-[var(--harn-decision-fg)]">
          The selected account was removed. Your draft is saved. Choose another account before sending.
        </div>
      )}
      {!hasProviders && (
        <div
          className="mt-5 flex w-full max-w-[560px] flex-col items-start gap-2.5 rounded-[10px] p-3.5 text-left text-[12.5px]"
          style={{
            background: "var(--harn-elevated)",
            border: "1px solid var(--harn-border-strong)",
            color: "var(--harn-fg-2)",
          }}
        >
          <div>No provider account instances are configured in harnd yet.</div>
          <button
            type="button"
            onClick={() =>
              wb.setActiveModal({ kind: "settings", tab: "providers", addingProvider: true })
            }
            className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 text-[12px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            <KeyRound size={12} />
            <span>Add provider account</span>
          </button>
        </div>
      )}

      {unavailableError && (
        <div
          role="alert"
          className="mt-4 flex w-full max-w-[560px] flex-col items-start gap-1.5 rounded-[10px] p-3.5 text-left text-[12.5px]"
          style={{
            background: "var(--harn-error-bg)",
            border: "1px solid var(--harn-error-bd)",
            color: "var(--harn-error-fg)",
          }}
        >
          <div className="inline-flex items-center gap-1.5 font-semibold">
            <AlertTriangle size={13} />
            <span>{authGuidance ? "Sign-in required" : "Selected provider driver is unavailable"}</span>
          </div>
          <div style={{ color: "var(--harn-fg)" }}>{unavailableError.message}</div>
          {authGuidance && <AuthInstructions guidance={authGuidance} />}
          {installHint && (
            <code className="harn-mono text-[11.5px]" style={{ color: "var(--harn-fg-2)" }}>
              {installHint}
            </code>
          )}
        </div>
      )}

      {isSelectedUnauth &&
        effectiveHealth?.state === "healthy" &&
        effectiveHealth.auth.state === "unauthenticated" && (
          <div
            className="mt-4 flex w-full max-w-[560px] flex-col items-start gap-2 rounded-[10px] p-3.5 text-left text-[12.5px]"
            style={{
              background: "var(--harn-decision-bg)",
              border: "1px solid var(--harn-decision-bd)",
              color: "var(--harn-decision-fg)",
            }}
          >
            <AuthInstructions guidance={effectiveHealth.auth.guidance} />
            <button
              type="button"
              onClick={() => wb.setAuxShellOpen(true)}
              className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 text-[12px] font-medium"
              style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
            >
              <Terminal size={12} />
              <span>Open Terminal to sign in</span>
            </button>
          </div>
        )}
    </section>
  );
}
