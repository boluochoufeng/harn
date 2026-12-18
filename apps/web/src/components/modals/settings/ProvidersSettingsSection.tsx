import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  Copy,
  Cpu,
  KeyRound,
  Plus,
  RefreshCw,
  Terminal,
} from "lucide-react";
import type { ProviderHealthStatus, ProviderInstance, ProviderInstanceId } from "@/generated/protocol";
import { driverDisplayName, driverWorkerProtectionNotes, isQuotaAvailabilityRateLimited, usesXdgIsolation } from "@/lib/driver";
import { formatCountdown } from "@/lib/format";
import { useWorkbench } from "@/state/workbenchStore";
import { ModelQuotaGroups } from "@/components/ui/ModelQuotaGroups";
import { AddProviderView } from "./AddProviderView";

function extractInstallHint(data: unknown): string | null {
  if (
    data &&
    typeof data === "object" &&
    !Array.isArray(data) &&
    "install_hint" in data &&
    typeof data.install_hint === "string" &&
    data.install_hint.trim().length > 0
  ) {
    return data.install_hint.trim();
  }
  return null;
}

function formatShellArg(raw: string): string {
  if (/^[A-Za-z0-9_./:@%+=,-]+$/.test(raw)) {
    return raw;
  }
  return `'${raw.replace(/'/g, "'\\''")}'`;
}

/**
 * Builds an exact runnable `codex login` command matching `crates/harn-ledger/src/isolation.rs`
 * so isolated accounts authenticate into their own `CODEX_HOME` instead of host `~/.codex`.
 */
function buildCodexLoginCommand(isolatedHomeDir?: string | null): string {
  if (isolatedHomeDir) {
    return `CODEX_HOME=${formatShellArg(isolatedHomeDir)} codex -c 'cli_auth_credentials_store="file"' login`;
  }
  return "codex login";
}

/** Matches the HOME and XDG paths set by IsolatedLaunchSpec::for_driver. */
function buildXdgIsolatedEnvPrefix(isolatedHomeDir: string): string {
  const base = isolatedHomeDir.endsWith("/") ? isolatedHomeDir.slice(0, -1) : isolatedHomeDir;
  return [
    `HOME=${formatShellArg(isolatedHomeDir)}`,
    `XDG_CONFIG_HOME=${formatShellArg(`${base}/.config`)}`,
    `XDG_DATA_HOME=${formatShellArg(`${base}/.local/share`)}`,
    `XDG_CACHE_HOME=${formatShellArg(`${base}/.cache`)}`,
    `XDG_STATE_HOME=${formatShellArg(`${base}/.local/state`)}`,
  ].join(" ");
}

function hasIndependentQuota(health: ProviderHealthStatus | undefined) {
  return health?.state === "healthy" && health.quota_support === "independent";
}

function WorkerAccessSwitch({ inst }: { inst: ProviderInstance }) {
  const notes = driverWorkerProtectionNotes(inst.driver_kind);
  const { setProviderWorkerAccess } = useWorkbench();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function toggle() {
    setSaving(true);
    setError(null);
    try {
      await setProviderWorkerAccess(inst.id, inst.allow_as_worker ? "disabled" : "enabled");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not update worker access");
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="flex items-center justify-between gap-3 border-t border-[var(--harn-border)] pt-3">
      <div>
        <div className="text-[13px] font-medium">Allow as worker</div>
        <div className="text-[12px] text-[var(--harn-fg-muted)]"><span>Read-only</span> · <span>{notes.read_only}</span></div>
        <div className="text-[12px] text-[var(--harn-fg-muted)]"><span>Isolated write</span> · <span>{notes.read_write}</span></div>
        {error && <div role="alert" className="text-[12px] text-[var(--harn-error)]">{error}</div>}
      </div>
      <button
        type="button"
        role="switch"
        aria-label={`Allow as worker for ${inst.label}`}
        aria-checked={inst.allow_as_worker}
        disabled={saving}
        onClick={toggle}
        className="flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full bg-[var(--harn-fg-muted)] p-0.5 transition-colors aria-checked:bg-[var(--harn-running)] disabled:opacity-50"
      >
        <span className={`size-4 rounded-full bg-white shadow-sm transition-transform ${inst.allow_as_worker ? "translate-x-4" : ""}`} />
      </button>
    </div>
  );
}

function ProviderInstructions({ instance }: { instance: ProviderInstance }) {
  const { providerHealthById, setProviderSystemPrompt } = useWorkbench();
  const health = providerHealthById[instance.id]?.health;
  const unsupported = health?.state === "healthy" && health.supports_system_prompt_append === false;
  const saved = instance.system_prompt_append ?? "";
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const value = draft ?? saved;

  const save = async () => {
    setSaving(true);
    setError(null);
    try {
      await setProviderSystemPrompt(instance.id, value);
      setDraft(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not save system instructions");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="flex flex-col gap-1.5 text-[12px]">
      <div className="flex items-center justify-between gap-2">
        <label htmlFor={`instructions-${instance.id}`} className="font-medium">
          Additional system instructions
        </label>
        <button
          type="button"
          disabled={saving || value === saved || (!saved && !value.trim())}
          onClick={() => void save()}
          className="cursor-pointer rounded-[6px] px-2 py-1 text-[11.5px] font-medium disabled:cursor-default disabled:opacity-50"
          style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
        >
          {saving ? "Saving…" : saved && !value.trim() ? "Clear instructions" : "Save instructions"}
        </button>
      </div>
      <textarea
        id={`instructions-${instance.id}`}
        rows={3}
        value={value}
        disabled={saving}
        onChange={(event) => setDraft(event.target.value)}
        placeholder="Optional instructions for this provider account"
        className="w-full resize-y rounded-[6px] px-2.5 py-2 leading-5"
        style={{ background: "var(--harn-canvas)", border: "1px solid var(--harn-border)" }}
      />
      <p className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
        Applies when a session starts or reconnects. Active sessions keep their current instructions.
      </p>
      {unsupported && (saved || value.trim()) && (
        <p role="alert" style={{ color: "var(--harn-decision-fg)" }}>
          This provider version does not support additional instructions. They won’t be applied.
        </p>
      )}
      {error && <p role="alert" style={{ color: "var(--harn-error)" }}>{error}</p>}
    </div>
  );
}

export function ProvidersSettingsSection({
  adding,
  onSetAdding,
}: {
  adding: boolean;
  onSetAdding: (next: boolean) => void;
}) {
  const wb = useWorkbench();
  const [probingId, setProbingId] = useState<string | null>(null);
  const [refreshingAll, setRefreshingAll] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [recentAddedId, setRecentAddedId] = useState<ProviderInstanceId | null>(null);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    };
  }, []);

  const copyText = async (key: string, text: string) => {
    if (typeof navigator === "undefined" || !navigator.clipboard?.writeText) {
      wb.notify("Clipboard is unavailable in this browser context");
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      wb.notify("Failed to copy to clipboard");
      return;
    }
    setCopiedKey(key);
    if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
    copyTimerRef.current = setTimeout(() => setCopiedKey(null), 1800);
  };

  const isProbeBusy = refreshingAll || probingId !== null;
  const [quotaStatus, setQuotaStatus] = useState<Record<string, "loading" | { error: string | null }>>({});
  const requested = useRef(new Set<string>());
  const { refreshQuotas } = wb;
  const refreshQuota = useCallback(async (id: ProviderInstanceId) => {
    requested.current.add(id);
    setQuotaStatus((prev) => ({ ...prev, [id]: "loading" }));
    const error = await refreshQuotas(id);
    setQuotaStatus((prev) => ({ ...prev, [id]: { error } }));
  }, [refreshQuotas]);

  useEffect(() => {
    if (refreshingAll) return;
    for (const inst of wb.providerInstances) {
      if (
        hasIndependentQuota(wb.providerHealthById[inst.id]?.health) &&
        !inst.quota_snapshot &&
        !requested.current.has(inst.id)
      ) {
        void refreshQuota(inst.id);
      }
    }
  }, [wb.providerInstances, wb.providerHealthById, refreshQuota, refreshingAll]);

  const handleRefreshAll = async () => {
    if (isProbeBusy) return;
    setRefreshingAll(true);
    try {
      const results = await wb.probeProviderHealth();
      await Promise.all(
        results
          .filter(({ health, instance_id }) =>
            hasIndependentQuota(health) && quotaStatus[instance_id] !== "loading",
          )
          .map(({ instance_id }) => refreshQuota(instance_id)),
      );
    } finally {
      setRefreshingAll(false);
    }
  };

  const handleProbeOne = async (instanceId: ProviderInstanceId) => {
    if (isProbeBusy) return;
    setProbingId(instanceId);
    try {
      await wb.probeProviderHealth(instanceId);
    } finally {
      setProbingId(null);
    }
  };

  if (adding) {
    return (
      <AddProviderView
        onBack={() => onSetAdding(false)}
        onAdded={(created: ProviderInstance) => {
          setRecentAddedId(created.id);
          onSetAdding(false);
        }}
      />
    );
  }

  return (
    <div className="flex flex-col gap-5">
      {/* Section Header */}
      <div className="flex items-start justify-between gap-4">
        <div>
          <h3 className="text-[15px] font-semibold tracking-[-0.015em]" style={{ color: "var(--harn-fg)" }}>
            Providers
          </h3>
          <p className="mt-0.5 text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
            Manage agent accounts, sign-in status, and quota windows.
          </p>
        </div>

        <div className="flex shrink-0 items-center gap-2">
          {wb.providerInstances.length > 0 && (
            <button
              type="button"
              disabled={isProbeBusy}
              onClick={() => void handleRefreshAll()}
              className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-2.5 text-[12.5px] font-medium hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-60"
              style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
            >
              <RefreshCw size={12} className={refreshingAll ? "animate-spin" : ""} />
              <span>Refresh</span>
            </button>
          )}
          <button
            type="button"
            onClick={() => onSetAdding(true)}
            className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3 text-[12.5px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            <Plus size={13} />
            <span>Add provider</span>
          </button>
        </div>
      </div>

      {/* Empty state */}
      {wb.providerInstances.length === 0 ? (
        <div
          className="flex flex-col items-center gap-3 rounded-[10px] px-6 py-10 text-center"
          style={{
            background: "var(--harn-elevated)",
            border: "1px dashed var(--harn-border-strong)",
          }}
        >
          <div
            className="inline-flex h-9 w-9 items-center justify-center rounded-[8px]"
            style={{ background: "var(--harn-canvas)", color: "var(--harn-fg-2)" }}
          >
            <KeyRound size={16} />
          </div>
          <div>
            <div className="text-[13.5px] font-medium" style={{ color: "var(--harn-fg)" }}>
              No providers configured
            </div>
            <p className="mt-1 max-w-[38ch] text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              Connect Codex, Antigravity, Qwen Code, or Cursor Agent to start live agent threads.
            </p>
          </div>
          <button
            type="button"
            onClick={() => onSetAdding(true)}
            className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[12.5px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            <Plus size={13} />
            <span>Add your first provider</span>
          </button>
        </div>
      ) : (
        <div className="flex flex-col gap-3">
          {wb.providerInstances.map((inst) => {
            const health = wb.providerHealthById[inst.id]?.health;
            const bucketsWithWindows = (inst.quota_snapshot?.buckets ?? []).filter(
              (b) => Boolean(b.primary || b.secondary),
            );
            const isLimited = isQuotaAvailabilityRateLimited(inst.quota_availability);
            const isUnavailable = health?.state === "unavailable";
            const isUnauth =
              health?.state === "healthy" && health.auth.state === "unauthenticated";
            const isConnected = health?.state === "healthy" && !isUnauth && !isLimited;
            const isProbing = probingId === inst.id;
            const isHighlighted = recentAddedId === inst.id;

            const statusBadge = isUnavailable
              ? {
                  label: "Unavailable",
                  dot: "var(--harn-error)",
                  bg: "var(--harn-error-bg)",
                  fg: "var(--harn-error-fg)",
                }
              : isLimited
                ? {
                    label: "Rate limited",
                    dot: "var(--harn-error)",
                    bg: "var(--harn-error-bg)",
                    fg: "var(--harn-error-fg)",
                  }
                : isUnauth
                  ? {
                      label: "Sign-in required",
                      dot: "var(--harn-decision)",
                      bg: "var(--harn-decision-bg)",
                      fg: "var(--harn-decision-fg)",
                    }
                  : isConnected
                    ? {
                        label: "Connected",
                        dot: "var(--harn-ready)",
                        bg: "var(--harn-ready-bg)",
                        fg: "var(--harn-ready-fg)",
                      }
                    : {
                        label: "Checking",
                        dot: "var(--harn-idle)",
                        bg: "var(--harn-elevated-2)",
                        fg: "var(--harn-fg-muted)",
                      };

            const loginHint =
              isUnauth && health.state === "healthy" && health.auth.state === "unauthenticated"
                ? (health.auth.login_hint ?? "Sign in via your host terminal and re-probe.")
                : null;
            const codexLoginCmd =
              isUnauth && inst.driver_kind === "codex"
                ? buildCodexLoginCommand(inst.isolated_home_dir)
                : null;
            const xdgIsolatedEnv =
              isUnauth && usesXdgIsolation(inst.driver_kind) && inst.isolated_home_dir
                ? buildXdgIsolatedEnvPrefix(inst.isolated_home_dir)
                : null;
            const installHint =
              isUnavailable && health.state === "unavailable"
                ? extractInstallHint(health.error.data)
                : null;
            const tier = health?.state === "healthy" ? health.tier : null;
            const plan = tier?.name ?? inst.quota_snapshot?.plan_type;
            const quota = quotaStatus[inst.id];
            const refreshing = quota === "loading";
            const cliVersion = health?.state === "healthy" ? health.cli_version : null;

            return (
              <section
                key={inst.id}
                aria-label={`Provider ${inst.label}`}
                className="flex flex-col gap-3 rounded-[10px] p-4"
                style={{
                  background: "var(--harn-elevated)",
                  border: `1px solid ${isHighlighted ? "var(--harn-fg)" : "var(--harn-border)"}`,
                }}
              >
                {/* Card Header */}
                <div className="flex items-start justify-between gap-3">
                  <div className="flex min-w-0 items-center gap-2.5">
                    <div
                      className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-[7px]"
                      style={{
                        background: "var(--harn-canvas)",
                        border: "1px solid var(--harn-border)",
                        color: "var(--harn-fg-2)",
                      }}
                      aria-hidden="true"
                    >
                      {inst.driver_kind === "codex" ? <Terminal size={14} /> : <Cpu size={14} />}
                    </div>

                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span
                          className="truncate text-[13.5px] font-semibold"
                          style={{ color: "var(--harn-fg)" }}
                        >
                          {inst.label}
                        </span>
                        <span
                          className="harn-mono rounded-[4px] px-1.5 py-0.5 text-[10.5px]"
                          style={{
                            background: "var(--harn-canvas)",
                            border: "1px solid var(--harn-border-subtle)",
                            color: "var(--harn-fg-muted)",
                          }}
                        >
                          {driverDisplayName(inst.driver_kind)}
                        </span>
                        {plan && (
                          <span
                            title={tier?.id}
                            className="rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium capitalize"
                            style={{
                              background: "var(--harn-canvas)",
                              color: "var(--harn-fg-2)",
                            }}
                          >
                            {plan}
                          </span>
                        )}
                      </div>
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-1.5">
                    <span
                      className="inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-[11.5px] font-medium"
                      style={{ background: statusBadge.bg, color: statusBadge.fg }}
                    >
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{ background: statusBadge.dot }}
                      />
                      <span>{statusBadge.label}</span>
                    </span>

                    <button
                      type="button"
                      disabled={isProbeBusy}
                      onClick={() => void handleProbeOne(inst.id)}
                      aria-label={`Probe health for ${inst.label}`}
                      title="Re-probe health & models"
                      className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                      style={{ color: "var(--harn-fg-2)" }}
                    >
                      <RefreshCw size={12} className={isProbing ? "animate-spin" : ""} />
                    </button>
                  </div>
                </div>

                {/* Actionable Auth / Unavailable Callout */}
                {isUnauth && (
                  <div
                    className="flex flex-col gap-2 rounded-[8px] px-3 py-2.5 text-[12px]"
                    style={{
                      background: "var(--harn-decision-bg)",
                      border: "1px solid var(--harn-decision-bd)",
                      color: "var(--harn-decision-fg)",
                    }}
                  >
                    {codexLoginCmd ? (
                      <>
                        <div className="text-[12px]">
                          {inst.isolated_home_dir
                            ? "Authenticate this isolated Codex account in your terminal, then click Re-probe:"
                            : "Sign in to Codex in your terminal, then click Re-probe:"}
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <code
                            className="harn-mono min-w-0 flex-1 break-all rounded-[5px] px-2 py-1 text-[11.5px]"
                            style={{
                              background: "var(--harn-canvas)",
                              color: "var(--harn-fg)",
                            }}
                          >
                            {codexLoginCmd}
                          </code>
                          <button
                            type="button"
                            onClick={() => void copyText(`login:${inst.id}`, codexLoginCmd)}
                            aria-label={`Copy login command for ${inst.label}`}
                            className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11px] font-medium"
                            style={{
                              background: "var(--harn-canvas)",
                              border: "1px solid var(--harn-border-strong)",
                              color: "var(--harn-fg)",
                            }}
                          >
                            {copiedKey === `login:${inst.id}` ? (
                              <Check size={11} />
                            ) : (
                              <Copy size={11} />
                            )}
                            <span>{copiedKey === `login:${inst.id}` ? "Copied" : "Copy"}</span>
                          </button>
                        </div>
                      </>
                    ) : (
                      <>
                        <div>{loginHint}</div>
                        {xdgIsolatedEnv && (
                          <div className="flex flex-col gap-1.5">
                            <div className="text-[11.5px] opacity-90">
                              Prefix your login command with the same environment that harnd uses.
                            </div>
                            <div className="flex items-center justify-between gap-2">
                              <code
                                className="harn-mono min-w-0 flex-1 break-all rounded-[5px] px-2 py-1 text-[11px]"
                                style={{
                                  background: "var(--harn-canvas)",
                                  color: "var(--harn-fg)",
                                }}
                              >
                                {xdgIsolatedEnv}
                              </code>
                              <button
                                type="button"
                                onClick={() => void copyText(`xdg-env:${inst.id}`, xdgIsolatedEnv)}
                                aria-label={`Copy isolated env for ${inst.label}`}
                                className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11px] font-medium"
                                style={{
                                  background: "var(--harn-canvas)",
                                  border: "1px solid var(--harn-border-strong)",
                                  color: "var(--harn-fg)",
                                }}
                              >
                                {copiedKey === `xdg-env:${inst.id}` ? (
                                  <Check size={11} />
                                ) : (
                                  <Copy size={11} />
                                )}
                                <span>{copiedKey === `xdg-env:${inst.id}` ? "Copied" : "Copy"}</span>
                              </button>
                            </div>
                          </div>
                        )}
                      </>
                    )}
                  </div>
                )}

                {isUnavailable && health.state === "unavailable" && (
                  <div
                    className="flex flex-col gap-1 rounded-[8px] px-3 py-2 text-[12px]"
                    style={{
                      background: "var(--harn-error-bg)",
                      border: "1px solid var(--harn-error-bd)",
                      color: "var(--harn-error-fg)",
                    }}
                  >
                    <div className="inline-flex items-center gap-1.5 font-medium">
                      <AlertTriangle size={12} />
                      <span>{health.error.message}</span>
                    </div>
                    {installHint && (
                      <div className="text-[11.5px]" style={{ color: "var(--harn-fg-2)" }}>
                        {installHint}
                      </div>
                    )}
                  </div>
                )}

                {hasIndependentQuota(health) && (
                  <div className="flex flex-col gap-2">
                    <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px]">
                      <span style={{ color: "var(--harn-fg-muted)" }}>
                        {inst.quota_updated_at_ms
                          ? `Updated ${new Date(inst.quota_updated_at_ms).toLocaleString()}`
                          : "Model quotas"}
                      </span>
                      <button
                        type="button"
                        disabled={refreshing || refreshingAll}
                        onClick={() => void refreshQuota(inst.id)}
                        aria-label={`Refresh quota for ${inst.label}`}
                        className="inline-flex cursor-pointer items-center gap-1 rounded px-2 py-1 hover:bg-[var(--harn-hover)] disabled:opacity-60"
                      >
                        <RefreshCw size={11} className={refreshing ? "animate-spin" : ""} />
                        {refreshing ? "Refreshing…" : "Refresh quota"}
                      </button>
                    </div>
                    {!refreshing && quota?.error && (
                      <div role="alert" className="text-[12px]" style={{ color: "var(--harn-error)" }}>
                        Quota refresh failed. {quota.error}
                      </div>
                    )}
                  </div>
                )}
                {!!inst.quota_snapshot?.model_groups?.length && (
                  <ModelQuotaGroups groups={inst.quota_snapshot.model_groups} />
                )}

                <WorkerAccessSwitch inst={inst} />

                {((health?.state === "healthy" && health.supports_system_prompt_append != null) ||
                  Boolean(inst.system_prompt_append)) && (
                  <ProviderInstructions instance={inst} />
                )}

                {/* Quota Windows (all reported buckets) */}
                {bucketsWithWindows.length > 0 && (
                  <div className="flex flex-col gap-2.5">
                    {bucketsWithWindows.map((bucket) => {
                      const showBucketTitle = bucketsWithWindows.length > 1;
                      const primaryExhausted =
                        (bucket.primary?.used_percent ?? 0) >= 100 && isLimited;
                      const secondaryExhausted =
                        (bucket.secondary?.used_percent ?? 0) >= 100 && isLimited;
                      return (
                        <div key={bucket.limit_id} className="flex flex-col gap-1.5">
                          {showBucketTitle && (
                            <div
                              className="harn-mono text-[11px] font-medium"
                              style={{ color: "var(--harn-fg-2)" }}
                            >
                              {bucket.limit_name ?? bucket.limit_id}
                            </div>
                          )}
                          <div className="grid grid-cols-2 gap-3">
                            {bucket.primary && (
                              <div className="flex flex-col gap-1">
                                <div className="flex items-center justify-between text-[11.5px]">
                                  <span style={{ color: "var(--harn-fg-muted)" }}>5h window</span>
                                  <span className="harn-mono" style={{ color: "var(--harn-fg-2)" }}>
                                    {Math.round(bucket.primary.used_percent)}% ·{" "}
                                    {formatCountdown(bucket.primary.resets_at_ms)}
                                  </span>
                                </div>
                                <div
                                  className="h-1.5 w-full overflow-hidden rounded-full"
                                  style={{ background: "var(--harn-border-strong)" }}
                                >
                                  <div
                                    className="h-full rounded-full"
                                    style={{
                                      width: `${Math.min(100, bucket.primary.used_percent)}%`,
                                      background: primaryExhausted
                                        ? "var(--harn-error)"
                                        : "var(--harn-fg)",
                                    }}
                                  />
                                </div>
                              </div>
                            )}

                            {bucket.secondary && (
                              <div className="flex flex-col gap-1">
                                <div className="flex items-center justify-between text-[11.5px]">
                                  <span style={{ color: "var(--harn-fg-muted)" }}>7d window</span>
                                  <span className="harn-mono" style={{ color: "var(--harn-fg-2)" }}>
                                    {Math.round(bucket.secondary.used_percent)}% ·{" "}
                                    {formatCountdown(bucket.secondary.resets_at_ms)}
                                  </span>
                                </div>
                                <div
                                  className="h-1.5 w-full overflow-hidden rounded-full"
                                  style={{ background: "var(--harn-border-strong)" }}
                                >
                                  <div
                                    className="h-full rounded-full"
                                    style={{
                                      width: `${Math.min(100, bucket.secondary.used_percent)}%`,
                                      background: secondaryExhausted
                                        ? "var(--harn-error)"
                                        : "var(--harn-fg)",
                                    }}
                                  />
                                </div>
                              </div>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}

                {/* Low-noise metadata footer */}
                <div
                  className="flex flex-wrap items-center justify-between gap-2 pt-2 text-[11px]"
                  style={{
                    borderTop: "1px solid var(--harn-border-subtle)",
                    color: "var(--harn-fg-muted)",
                  }}
                >
                  <span className="harn-mono">
                    {cliVersion ?? inst.driver_kind}
                  </span>

                  <div className="flex min-w-0 items-center gap-1.5">
                    {inst.isolated_home_dir ? (
                      <>
                        <span
                          className="harn-mono max-w-[260px] truncate"
                          title={inst.isolated_home_dir}
                        >
                          {inst.isolated_home_dir}
                        </span>
                        <button
                          type="button"
                          onClick={() => void copyText(`home:${inst.id}`, inst.isolated_home_dir!)}
                          aria-label={`Copy home path for ${inst.label}`}
                          className="inline-flex h-5 w-5 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)]"
                          style={{ color: "var(--harn-fg-muted)" }}
                        >
                          {copiedKey === `home:${inst.id}` ? <Check size={11} /> : <Copy size={11} />}
                        </button>
                      </>
                    ) : (
                      <span>Host default login</span>
                    )}
                  </div>
                </div>
              </section>
            );
          })}
        </div>
      )}
    </div>
  );
}
