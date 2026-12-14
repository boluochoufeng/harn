import { AlertTriangle, FolderPlus, KeyRound, RefreshCw } from "lucide-react";
import type { EnvironmentInfo } from "@/rpc";
import { useWorkbench } from "@/state/workbenchStore";

export function StageConnectionBanners({ activeEnv }: { activeEnv?: EnvironmentInfo }) {
  const wb = useWorkbench();
  return (
    <>
      {wb.connectionState === "error" && (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-3 px-4 py-2 text-[12.5px]"
          style={{
            background: "var(--harn-error-bg)",
            borderBottom: "1px solid var(--harn-error-bd)",
            color: "var(--harn-error-fg)",
          }}
        >
          <span className="inline-flex items-center gap-2">
            <AlertTriangle size={14} className="shrink-0" />
            <span>
              {wb.connectionError ?? "Cannot reach local harnd."} Start{" "}
              <code className="harn-mono">harnd --ws-listen 127.0.0.1:4869</code> and retry.
            </span>
          </span>
          <div className="flex items-center gap-2">
            <a
              href="?transport=mock"
              className="inline-flex h-6 items-center rounded-[6px] px-2 text-[12px] hover:underline"
              style={{ color: "var(--harn-fg)" }}
            >
              Mock preview
            </a>
            <button
              type="button"
              onClick={wb.retryConnection}
              className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2.5 text-[12px] font-medium"
              style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
            >
              <RefreshCw size={11} />
              <span>Retry</span>
            </button>
          </div>
        </div>
      )}

      {activeEnv?.status === "reconnecting" && (
        <div
          className="flex items-center justify-between gap-3 px-4 py-2 text-[12.5px]"
          style={{
            background: "var(--harn-decision-bg)",
            borderBottom: "1px solid var(--harn-decision-bd)",
            color: "var(--harn-decision-fg)",
          }}
        >
          <span>
            {activeEnv.label} tunnel disconnected. Remote harnd and running agents remain alive;
            view is read-only until reconnected.
          </span>
          <button
            type="button"
            onClick={() => void wb.setEnvironmentStatus(activeEnv.id, "online")}
            className="h-6 shrink-0 cursor-pointer rounded-[6px] px-2.5 text-[12px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            Reconnect now
          </button>
        </div>
      )}
    </>
  );
}

export function StageOnboardingHero() {
  const wb = useWorkbench();
  if (!wb.booted) {
    return (
      <div className="mx-auto flex max-w-[520px] flex-col items-center pt-20 text-center">
        <h1
          className="text-[17px] font-semibold tracking-[-0.02em]"
          style={{ color: "var(--harn-fg)" }}
        >
          {wb.connectionState === "error"
            ? "Local harnd daemon is unreachable"
            : "Connecting to harnd..."}
        </h1>
        <p className="mt-2 text-[13px] leading-relaxed" style={{ color: "var(--harn-fg-2)" }}>
          {wb.connectionState === "error" ? (
            <>
              {wb.connectionError ?? "WebSocket handshake failed."} Run{" "}
              <code className="harn-mono">
                HARN_HOME=/tmp/harn-dev-home harnd --ws-listen 127.0.0.1:4869
              </code>{" "}
              and click Retry.
            </>
          ) : (
            <>
              Handshaking over{" "}
              <code className="harn-mono">{wb.transportEndpoint ?? "/ws"}</code>.
            </>
          )}
        </p>
        {wb.connectionState === "error" && (
          <div className="mt-5 flex items-center gap-2.5">
            <button
              type="button"
              onClick={wb.retryConnection}
              className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium"
              style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
            >
              <RefreshCw size={13} />
              <span>Retry connection</span>
            </button>
            <a
              href="?transport=mock"
              className="inline-flex h-8 items-center rounded-[7px] px-3 text-[13px] hover:bg-[var(--harn-hover)]"
              style={{
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            >
              Open mock preview
            </a>
          </div>
        )}
      </div>
    );
  }

  return (
    <div className="mx-auto flex max-w-[540px] flex-col items-center pt-16 text-center">
      <h1
        className="text-[18px] font-semibold tracking-[-0.02em]"
        style={{ color: "var(--harn-fg)" }}
      >
        Connected to local harnd {wb.hello?.harnd_version ?? ""}
      </h1>
      <p className="mt-1.5 text-[13.5px]" style={{ color: "var(--harn-fg-2)" }}>
        This daemon database is empty. Add a local project workspace and a provider
        account to start your first live agent thread.
      </p>
      <div className="mt-6 flex flex-wrap justify-center gap-2.5">
        {wb.projects.length === 0 ? (
          <button
            type="button"
            onClick={() =>
              wb.setActiveModal({ kind: "add_project", environmentId: "local" })
            }
            className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            <FolderPlus size={14} />
            <span>Add local project</span>
          </button>
        ) : (
          <button
            type="button"
            onClick={() =>
              wb.setActiveModal({ kind: "new_workspace", projectId: wb.projects[0]!.id })
            }
            className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            <FolderPlus size={14} />
            <span>New workspace</span>
          </button>
        )}

        <button
          type="button"
          onClick={() =>
            wb.setActiveModal({ kind: "settings", tab: "providers", addingProvider: true })
          }
          className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[13px] font-medium hover:bg-[var(--harn-hover)]"
          style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
        >
          <KeyRound size={14} />
          <span>
            {wb.providerInstances.length > 0
              ? `Accounts (${wb.providerInstances.length}) · Add another`
              : "Add provider account"}
          </span>
        </button>
      </div>
    </div>
  );
}
