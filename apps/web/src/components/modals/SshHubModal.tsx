import { useState } from "react";
import { HarnRpcError } from "@/rpc/types";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

const BOOTSTRAP_STAGES = [
  "1. SSH handshake & ControlMaster multiplex",
  "2. Probe uname -m & ~/.harn/bin/harnd SHA-256",
  "3. Upload static harnd binary (glibc 2.28+) & chmod +x",
  "4. Start remote harnd & forward Unix socket (-L)",
];

export function SshHubModal({ onClose }: { onClose: () => void }) {
  const wb = useWorkbench();
  const [tab, setTab] = useState<"config" | "manual">("config");
  const [manualSpec, setManualSpec] = useState("deploy@build-arm64.internal:22");
  const [bootState, setBootState] = useState<{
    host: string;
    activeStage: number;
    errorStage?: string;
    stderr?: string;
  } | null>(null);

  const handleConnect = async (aliasOrSpec: string) => {
    setBootState({ host: aliasOrSpec, activeStage: 0 });
    try {
      await wb.connectSshHost(aliasOrSpec, (idx) => {
        setBootState({ host: aliasOrSpec, activeStage: idx });
      });
      setBootState(null);
      onClose();
    } catch (err) {
      if (err instanceof HarnRpcError && err.structuredKind?.kind === "ssh_bootstrap_failed") {
        setBootState({
          host: aliasOrSpec,
          activeStage: 2,
          errorStage: err.structuredKind.stage,
          stderr: err.structuredKind.stderr,
        });
      } else {
        setBootState({
          host: aliasOrSpec,
          activeStage: 0,
          errorStage: "connect",
          stderr: err instanceof Error ? err.message : "SSH connection failed",
        });
      }
    }
  };

  return (
    <ModalShell title="SSH Remote Hosts" maxWidth="500px" onClose={onClose}>
      {!wb.hasExtensions && (
        <div
          className="rounded-[8px] px-3 py-2 text-[12px] leading-relaxed"
          style={{
            background: "var(--harn-elevated)",
            border: "1px solid var(--harn-border-strong)",
            color: "var(--harn-fg-2)",
          }}
        >
          SSH remote host discovery and static <code className="harn-mono">harnd</code> bootstrap
          require Gate 4 extensions (currently connected to Gate 1 local daemon).
        </div>
      )}

      <div
        role="tablist"
        className="inline-flex w-fit rounded-[7px] p-0.5"
        style={{ background: "var(--harn-elevated)" }}
      >
        <button
          type="button"
          role="tab"
          aria-selected={tab === "config"}
          onClick={() => setTab("config")}
          className="cursor-pointer rounded-[5px] px-2.5 py-1 text-[12px] font-medium"
          style={{
            background: tab === "config" ? "var(--harn-canvas)" : "transparent",
            color: tab === "config" ? "var(--harn-fg)" : "var(--harn-fg-2)",
          }}
        >
          From ~/.ssh/config
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "manual"}
          onClick={() => setTab("manual")}
          className="cursor-pointer rounded-[5px] px-2.5 py-1 text-[12px] font-medium"
          style={{
            background: tab === "manual" ? "var(--harn-canvas)" : "transparent",
            color: tab === "manual" ? "var(--harn-fg)" : "var(--harn-fg-2)",
          }}
        >
          Manual user@host
        </button>
      </div>

      {tab === "config" ? (
        <div className="flex flex-col gap-2">
          {wb.sshCandidates.filter((c) => !c.simulateFailure).length === 0 && (
            <div className="py-4 text-center text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              {wb.hasExtensions
                ? "No SSH hosts found in ~/.ssh/config."
                : "No SSH hosts loaded in Gate 1 local mode."}
            </div>
          )}
          {wb.sshCandidates
            .filter((c) => !c.simulateFailure)
            .map((cand) => {
              const liveEnv = wb.environments.find((e) => e.sshAlias === cand.alias);
              const isConnected = Boolean(liveEnv && liveEnv.status === "online");
              const isReconnecting = Boolean(liveEnv && liveEnv.status === "reconnecting");

              return (
                <div
                  key={cand.alias}
                  className="flex items-center justify-between gap-3 rounded-[9px] px-3 py-2.5"
                  style={{
                    background: "var(--harn-elevated)",
                    border: "1px solid var(--harn-border)",
                  }}
                >
                  <div className="flex min-w-0 flex-col gap-0.5">
                    <div className="flex items-center gap-2">
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{
                          background: isConnected
                            ? "var(--harn-ready)"
                            : isReconnecting
                              ? "var(--harn-decision)"
                              : "var(--harn-idle)",
                        }}
                      />
                      <span className="harn-mono font-semibold" style={{ color: "var(--harn-fg)" }}>
                        {cand.alias}
                      </span>
                      <span
                        className="harn-mono text-[11px]"
                        style={{ color: "var(--harn-fg-muted)" }}
                      >
                        {cand.hostSpec} · {cand.archHint}
                      </span>
                    </div>
                    <div className="text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
                      {isConnected
                        ? "Connected via ControlMaster · harnd socket forwarded"
                        : isReconnecting
                          ? "Reconnecting tunnel (remote harnd stays alive)"
                          : "Deploys static harnd automatically on first connect"}
                    </div>
                  </div>

                  {isConnected && liveEnv ? (
                    <button
                      type="button"
                      onClick={() => {
                        void wb.setEnvironmentStatus(liveEnv.id, "reconnecting");
                        onClose();
                      }}
                      className="h-7 shrink-0 cursor-pointer rounded-[6px] px-2.5 text-[12px] hover:bg-[var(--harn-hover)]"
                      style={{
                        border: "1px solid var(--harn-border-strong)",
                        color: "var(--harn-fg-2)",
                      }}
                    >
                      Disconnect
                    </button>
                  ) : isReconnecting && liveEnv ? (
                    <button
                      type="button"
                      onClick={() => {
                        void wb.setEnvironmentStatus(liveEnv.id, "online");
                        onClose();
                      }}
                      className="h-7 shrink-0 cursor-pointer rounded-[6px] px-2.5 text-[12px] font-medium"
                      style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
                    >
                      Reconnect
                    </button>
                  ) : (
                    <button
                      type="button"
                      onClick={() => void handleConnect(cand.alias)}
                      className="h-7 shrink-0 cursor-pointer rounded-[6px] px-3 text-[12px] font-medium"
                      style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
                    >
                      Connect
                    </button>
                  )}
                </div>
              );
            })}
        </div>
      ) : (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void handleConnect(manualSpec);
          }}
          className="flex flex-col gap-2.5"
        >
          <div>
            <label className="mb-1 block text-[12px]" style={{ color: "var(--harn-fg-2)" }}>
              Destination (user@host:port or ~/.ssh/config alias)
            </label>
            <input
              type="text"
              value={manualSpec}
              onChange={(e) => setManualSpec(e.target.value)}
              className="harn-mono h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
              style={{
                background: "var(--harn-elevated)",
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            />
          </div>
          <div className="text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
            Reuses local SSH Agent and ControlMaster. Zero public ports or cloud relays required.
          </div>
          <div className="flex justify-end">
            <button
              type="submit"
              className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium"
              style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
            >
              Connect
            </button>
          </div>
        </form>
      )}

      {bootState && (
        <div
          className="flex flex-col gap-1.5 rounded-[8px] p-3"
          style={{
            background: "var(--harn-code-bg)",
            border: "1px solid var(--harn-border)",
          }}
        >
          <div className="harn-mono text-[12px] font-semibold" style={{ color: "var(--harn-fg)" }}>
            Bootstrapping ssh:{bootState.host}
          </div>
          {BOOTSTRAP_STAGES.map((label, idx) => {
            const isFailed = Boolean(bootState.stderr) && idx === bootState.activeStage;
            const isDone = idx < bootState.activeStage;
            const isActive = !bootState.stderr && idx === bootState.activeStage;
            return (
              <div
                key={label}
                className="flex items-center justify-between text-[12px]"
                style={{
                  color: isFailed
                    ? "var(--harn-error-fg)"
                    : isDone
                      ? "var(--harn-ready-fg)"
                      : isActive
                        ? "var(--harn-fg)"
                        : "var(--harn-fg-muted)",
                }}
              >
                <span>{label}</span>
                <span className="harn-mono text-[11px]">
                  {isFailed ? "failed" : isDone ? "done" : isActive ? "running..." : "pending"}
                </span>
              </div>
            );
          })}
          {bootState.stderr && (
            <div
              className="harn-mono mt-1 rounded-[6px] p-2 text-[11.5px] leading-relaxed"
              style={{
                background: "var(--harn-error-bg)",
                border: "1px solid var(--harn-error-bd)",
                color: "var(--harn-error-fg)",
              }}
            >
              <div>Bootstrap failed ({bootState.errorStage})</div>
              <div className="mt-1">{bootState.stderr}</div>
            </div>
          )}
        </div>
      )}
    </ModalShell>
  );
}
