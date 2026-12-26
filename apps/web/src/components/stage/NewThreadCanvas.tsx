import { AuthInstructions } from "@/components/ui/AuthInstructions";
import { AlertTriangle, FileDiff, KeyRound, Terminal } from "lucide-react";
import type { ProviderHealthStatus } from "@/generated/protocol";
import { useWorkbench } from "@/state/workbenchStore";

function HarnBrandMark() {
  return (
    <div
      aria-hidden="true"
      className="flex h-11 w-11 shrink-0 items-center justify-center rounded-[12px]"
      style={{
        background: "var(--harn-elevated)",
        border: "1px solid var(--harn-border-strong)",
        color: "var(--harn-fg)",
      }}
    >
      <svg
        xmlns="http://www.w3.org/2000/svg"
        width="20"
        height="20"
        viewBox="0 0 12 12"
        fill="none"
      >
        <path
          d="M2 2V10M10 2V10M2 6H10"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="square"
        />
      </svg>
    </div>
  );
}

export function NewThreadCanvas({
  effectiveHealth,
  isSelectedUnauth,
  diffStatus,
  diffFilesCount,
  diffAdd,
  diffDel,
  openNotesCount,
}: {
  effectiveHealth?: ProviderHealthStatus;
  isSelectedUnauth: boolean;
  diffStatus: "loading" | "error" | "ready";
  diffFilesCount: number;
  diffAdd: number;
  diffDel: number;
  openNotesCount: number;
}) {
  const wb = useWorkbench();
  const hasProviders = wb.providerInstances.length > 0;
  const unavailableError =
    effectiveHealth?.state === "unavailable" ? effectiveHealth.error : null;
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
  const hasChanges = diffStatus === "ready" && diffFilesCount > 0;
  const showStatusRow = hasChanges || diffStatus === "error" || openNotesCount > 0;

  const openDiff = () => {
    wb.setInspectorTab("diff");
    wb.setInspectorOpen(true);
  };

  return (
    <section
      aria-label="Workspace brief"
      className="harn-stage-col my-auto flex flex-col items-center pb-10 pt-6 text-center"
    >
      <div className="flex w-full max-w-[560px] flex-col items-center gap-3">
        <HarnBrandMark />

        <div className="flex flex-col items-center gap-1">
          <h1
            className="m-0 text-[26px] leading-[32px] font-semibold tracking-[-0.025em]"
            style={{ color: "var(--harn-fg)" }}
          >
            Let&apos;s build
          </h1>
          <div className="flex flex-wrap items-baseline justify-center gap-1.5">
            <span
              className="text-[14px] font-medium"
              style={{ color: "var(--harn-fg-2)" }}
            >
              {repoLabel}
            </span>
            <span className="text-[13.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              /
            </span>
            <span
              className="harn-mono text-[13.5px] font-medium"
              style={{ color: "var(--harn-fg-2)" }}
            >
              {branchLabel}
            </span>
            {activeEnv && (
              <>
                <span className="text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                  ·
                </span>
                <span
                  className="harn-mono text-[12.5px]"
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  {activeEnv.kind === "ssh"
                    ? `ssh ${activeEnv.sshAlias ?? activeEnv.label}`
                    : activeEnv.label}
                </span>
              </>
            )}
          </div>
        </div>

        {showStatusRow && (
          <div className="mt-1 flex flex-wrap items-center justify-center gap-2">
            {hasChanges && (
              <button
                type="button"
                onClick={openDiff}
                className="inline-flex h-[30px] cursor-pointer items-center gap-1.5 rounded-full px-3 text-[12px] transition-[background-color,border-color] duration-100 hover:bg-[var(--harn-hover)]"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                  color: "var(--harn-fg-2)",
                }}
              >
                <FileDiff size={12.5} style={{ color: "var(--harn-fg-muted)" }} />
                <span>
                  {wb.diffScope === "against_base" ? `Against ${baseRefLabel} · ` : ""}
                  {diffFilesCount} changed {diffFilesCount === 1 ? "file" : "files"}
                </span>
                {(diffAdd > 0 || diffDel > 0) && (
                  <span className="harn-mono text-[11.5px]">
                    <span style={{ color: "var(--harn-diff-add-fg)" }}>+{diffAdd}</span>{" "}
                    <span style={{ color: "var(--harn-diff-del-fg)" }}>−{diffDel}</span>
                  </span>
                )}
                <span style={{ color: "var(--harn-fg-muted)" }}>·</span>
                <span className="font-medium" style={{ color: "var(--harn-fg)" }}>
                  Open Diff
                </span>
              </button>
            )}

            {diffStatus === "error" && (
              <span
                className="inline-flex h-[30px] items-center rounded-full px-3 text-[12px]"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                  color: "var(--harn-fg-muted)",
                }}
              >
                Diff unavailable
              </span>
            )}

            {openNotesCount > 0 && (
              <button
                type="button"
                onClick={openDiff}
                className="inline-flex h-[30px] cursor-pointer items-center rounded-full px-3 text-[12px] font-medium transition-[background-color,border-color] duration-100"
                style={{
                  background: "var(--harn-running-bg)",
                  border: "1px solid var(--harn-border-strong)",
                  color: "var(--harn-running-fg)",
                }}
              >
                Review {openNotesCount} {openNotesCount === 1 ? "note" : "notes"}
              </button>
            )}
          </div>
        )}
      </div>

      {wb.draftChoices.account.kind === "removed" && (
        <div
          role="alert"
          className="mt-5 w-full max-w-[480px] rounded-lg bg-[var(--harn-decision-bg)] p-3 text-left text-[13px] text-[var(--harn-decision-fg)]"
        >
          The selected account was removed. Your draft is saved. Choose another account before
          sending.
        </div>
      )}
      {!hasProviders && (
        <div
          className="mt-5 flex w-full max-w-[480px] flex-col items-start gap-2.5 rounded-[10px] p-3.5 text-left text-[12.5px]"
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
          className="mt-4 flex w-full max-w-[480px] flex-col items-start gap-1.5 rounded-[10px] p-3.5 text-left text-[12.5px]"
          style={{
            background: "var(--harn-error-bg)",
            border: "1px solid var(--harn-error-bd)",
            color: "var(--harn-error-fg)",
          }}
        >
          <div className="inline-flex items-center gap-1.5 font-semibold">
            <AlertTriangle size={13} />
            <span>Selected provider driver is unavailable</span>
          </div>
          <div style={{ color: "var(--harn-fg)" }}>{unavailableError.message}</div>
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
            className="mt-4 flex w-full max-w-[480px] flex-col items-start gap-2 rounded-[10px] p-3.5 text-left text-[12.5px]"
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
