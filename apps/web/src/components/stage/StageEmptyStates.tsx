import { AlertTriangle, FolderPlus, KeyRound, RefreshCw } from "lucide-react";
import type { EnvironmentInfo } from "@/rpc";
import { useWorkbench } from "@/state/workbenchStore";

function isNormalizedLoopbackHostname(hostname: string): boolean {
  if (hostname === "[::1]") return true;
  if (!/^127(?:\.\d{1,3}){3}$/.test(hostname)) return false;
  return hostname.split(".").every((octet) => Number(octet) <= 255);
}

/**
 * Extracts a normalized loopback `host:port` for an explicit plain `ws://` endpoint matching
 * `harnd --ws-listen`'s `SocketAddr` loopback contract (`127.0.0.0/8` or `[::1]`, nonzero port),
 * returning `null` for missing, invalid, non-loopback, `wss://`, portless/`:0`, hostname (e.g.
 * `localhost`), or same-origin proxied endpoints (where the browser cannot see `HARN_WS_TARGET`).
 */
export function resolveDirectListenHost(
  endpoint: string | null,
  loc?: Pick<Location, "host">,
): string | null {
  if (!endpoint) return null;
  let parsed: URL;
  try {
    parsed = new URL(endpoint);
  } catch {
    return null;
  }
  if (
    parsed.protocol !== "ws:" ||
    !/^[1-9]\d*$/.test(parsed.port) ||
    !isNormalizedLoopbackHostname(parsed.hostname)
  ) {
    return null;
  }
  const normalizedHost = `${parsed.hostname}:${parsed.port}`;
  const pageLoc = loc ?? (typeof window !== "undefined" ? window.location : undefined);
  if (pageLoc?.host && normalizedHost === pageLoc.host) {
    return null;
  }
  return normalizedHost;
}

function DaemonRetryHint({ endpoint }: { endpoint: string | null }) {
  const listenHost = resolveDirectListenHost(endpoint);
  if (listenHost) {
    // Quote bracketed IPv6 so default zsh does not attempt glob expansion.
    const listenArg = listenHost.startsWith("[") ? `'${listenHost}'` : listenHost;
    return (
      <>
        Start <code className="harn-mono">harnd --ws-listen {listenArg}</code> and retry.
      </>
    );
  }
  return (
    <>
      Start or restart the configured <code className="harn-mono">harnd</code> daemon and retry.
    </>
  );
}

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
              {wb.connectionError ?? "Cannot reach local harnd."}{" "}
              <DaemonRetryHint endpoint={wb.transportEndpoint} />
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
              {wb.connectionError ?? "WebSocket handshake failed."}{" "}
              <DaemonRetryHint endpoint={wb.transportEndpoint} />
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
        Connected to local harnd {wb.hello?.daemon.version ?? ""}
      </h1>
      <p className="mt-1.5 text-[13.5px]" style={{ color: "var(--harn-fg-2)" }}>
        This daemon database is empty. Add a project folder and a provider account to start your
        first live agent thread.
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
            <span>Add project</span>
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
            <span>New isolated workspace</span>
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
