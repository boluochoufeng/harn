import { HarnRpcError } from "@/rpc";
import { AuthInstructions, authGuidanceFromError } from "@/components/ui/AuthInstructions";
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
  Trash2,
} from "lucide-react";
import type {
  DriverKind,
  ProviderRemovalImpact,
  ProviderInstance,
  ProviderInstanceId,
} from "@/generated/protocol";
import {
  driverDisplayName,
  groupProvidersByDriver,
  isRateLimited,
  driverDescriptor,
} from "@/lib/driver";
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

function AccountEditor({ instance, close }: { instance: ProviderInstance; close: () => void }) {
  const wb = useWorkbench();
  const [base, setBase] = useState(instance);
  const [draft, setDraft] = useState(instance.settings);
  const [conflict, setConflict] = useState<ProviderInstance | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const health = wb.providerHealthById[instance.id]?.health;
  const supportsPrompt = driverDescriptor(instance.driver_kind).system_prompt !== "unsupported";
  const changed = draft.label.trim() !== base.settings.label ||
    (draft.system_prompt?.trim() || undefined) !== base.settings.system_prompt ||
    draft.worker_access !== base.settings.worker_access;
  const save = async (revision: number) => {
    setSaving(true);
    setError("");
    try {
      await wb.updateProviderAccount(instance.id, revision, draft);
      wb.notify("Account saved");
      close();
    } catch (err) {
      const kind = err instanceof HarnRpcError ? err.structuredKind : null;
      if (kind?.kind === "provider_conflict") setConflict(kind.current);
      else setError(err instanceof Error ? err.message : "Failed to save account");
    } finally {
      setSaving(false);
    }
  };
  return (
    <form className="flex flex-col gap-3 rounded-lg bg-[var(--harn-elevated-2)] p-3 text-[12px]"
      onSubmit={(e) => { e.preventDefault(); if (changed && !saving && !conflict) void save(base.revision); }}>
      <label className="flex flex-col gap-1">Account label
        <input required className="rounded border border-[var(--harn-border)] px-2 py-1.5" value={draft.label}
          onChange={(e) => setDraft({ ...draft, label: e.target.value })} />
      </label>
      {supportsPrompt && <>
        <label className="flex flex-col gap-1">Additional system instructions
          <textarea className="rounded border border-[var(--harn-border)] p-2" rows={4}
            value={draft.system_prompt ?? ""} onChange={(e) => setDraft({ ...draft, system_prompt: e.target.value })} />
        </label>
        <div className="flex items-center justify-between gap-2">
          <span>Changes apply on the next turn.</span>
          <button type="button" onClick={() => setDraft({ ...draft, system_prompt: "" })}>Clear instructions</button>
        </div>
        {draft.system_prompt?.trim() && health?.state === "healthy" && health.supports_system_prompt_append === false &&
          <p role="alert">This provider version does not support additional instructions. They won’t be applied.</p>}
      </>}
      <label className="flex items-center gap-2">
        <input type="checkbox" checked={draft.worker_access === "enabled"}
          onChange={(e) => setDraft({ ...draft, worker_access: e.target.checked ? "enabled" : "disabled" })} />
        Allow as worker
      </label>
      {conflict && <div role="alert" className="rounded-md bg-[var(--harn-decision-bg)] p-2 text-[var(--harn-decision-fg)]">
        <p>Account changed to “{conflict.settings.label}” at revision {conflict.revision}. Your edits are still here.</p>
        <div className="mt-2 flex gap-4 font-medium">
          <button type="button" disabled={saving} onClick={() => { setBase(conflict); setDraft(conflict.settings); setConflict(null); }}>Reload latest</button>
          <button type="button" disabled={saving || !draft.label.trim()} onClick={() => void save(conflict.revision)}>Overwrite latest</button>
        </div>
      </div>}
      {error && <p role="alert">{error}</p>}
      <div className="flex justify-end gap-3">
        <button type="button" disabled={saving} onClick={close}>Cancel</button>
        <button type="submit" disabled={!changed || saving || !!conflict || !draft.label.trim()}
          className="rounded-md bg-[var(--harn-ink-bg)] px-3 py-1.5 text-[var(--harn-ink-fg)] disabled:opacity-50">Save changes</button>
      </div>
    </form>
  );
}

function RemoveAccount({ instance, close }: { instance: ProviderInstance; close: () => void }) {
  const { providerRemovalImpact, removeProviderAccount, selectThread, setActiveModal } = useWorkbench();
  const [impact, setImpact] = useState<ProviderRemovalImpact | null>(null);
  const [error, setError] = useState("");
  const [removing, setRemoving] = useState(false);
  useEffect(() => {
    let active = true;
    providerRemovalImpact(instance.id).then(
      (res) => { if (active) setImpact(res); },
      (err) => { if (active) setError(String(err)); },
    );
    return () => { active = false; };
  }, [instance.id, providerRemovalImpact]);
  const remove = async () => {
    if (!impact || impact.referencing_threads.length || removing) return;
    setRemoving(true);
    try {
      await removeProviderAccount(instance.id, impact.revision);
      close();
    } catch (err) {
      setError(err instanceof HarnRpcError && err.structuredKind?.kind === "provider_conflict"
        ? "This account changed. Cancel and review removal again." : String(err));
      setRemoving(false);
    }
  };
  return <div className="flex flex-col gap-2 rounded-md bg-[var(--harn-error-bg)] p-3 text-[12px] text-[var(--harn-error-fg)]">
    {error ? <p role="alert">{error}</p> : !impact ? "Checking for threads…" : impact.referencing_threads.length ? <>
      <p>These threads still use this account. Open each thread to review it before removal.</p>
      {impact.referencing_threads.map((t) =>
        <button key={t.thread_id} className="cursor-pointer text-left underline" onClick={() => {
          setActiveModal(null);
          selectThread(t.workspace_id, t.thread_id);
        }}>{t.project_name} / {t.workspace_name} / {t.title} · {t.status.state}</button>)}
    </> : <p>Remove “{instance.settings.label}”? {impact.retained_home
      ? <>Credentials will remain on disk at <code className="break-all">{impact.retained_home}</code>.</>
      : "Your host CLI login files will not be touched."}</p>}
    <div className="flex justify-end gap-4 font-medium">
      <button type="button" disabled={removing} onClick={close}>Cancel</button>
      {!error && impact && !impact.referencing_threads.length &&
        <button type="button" disabled={removing} onClick={() => void remove()}>Remove</button>}
    </div>
  </div>;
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
  const [addDriverKind, setAddDriverKind] = useState<DriverKind | undefined>(undefined);
  const [confirmRemoveId, setConfirmRemoveId] = useState<ProviderInstanceId | null>(null);
  const [editId, setEditId] = useState<string | null>(null);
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
        driverDescriptor(inst.driver_kind).quota_support === "independent" &&
        wb.providerHealthById[inst.id]?.health.state === "healthy" &&
        !wb.quotasById[inst.id]?.snapshot &&
        !requested.current.has(inst.id)
      ) {
        void refreshQuota(inst.id);
      }
    }
  }, [wb.providerInstances, wb.providerHealthById, wb.quotasById, refreshQuota, refreshingAll]);

  const handleRefreshAll = async () => {
    if (isProbeBusy) return;
    setRefreshingAll(true);
    try {
      const results = await wb.probeProviderHealth();
      await Promise.all(
        results
          .filter(({ health, instance_id }) =>
            health.state === "healthy" &&
            quotaStatus[instance_id] !== "loading" &&
            wb.providerInstances.some((p) =>
              p.id === instance_id && driverDescriptor(p.driver_kind).quota_support === "independent",
            ),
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

  const openAddView = (driverKind?: DriverKind) => {
    setAddDriverKind(driverKind);
    onSetAdding(true);
  };

  if (adding) {
    return (
      <AddProviderView
        initialDriverKind={addDriverKind}
        onBack={() => {
          setAddDriverKind(undefined);
          onSetAdding(false);
        }}
        onAdded={(created: ProviderInstance) => {
          setRecentAddedId(created.id);
          setAddDriverKind(undefined);
          onSetAdding(false);
        }}
      />
    );
  }

  const providerGroups = groupProvidersByDriver(wb.providerInstances);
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
            onClick={() => openAddView()}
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
            onClick={() => openAddView()}
            className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-3.5 text-[12.5px] font-medium"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            <Plus size={13} />
            <span>Add your first provider</span>
          </button>
        </div>
      ) : (
        <div className="flex flex-col gap-4">
          {providerGroups.map(({ driverKind, instances }) => {
            const driverName = driverDisplayName(driverKind);
            return (
              <section
                key={driverKind}
                aria-label={driverName}
                className="overflow-hidden rounded-[10px]"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                }}
              >
                <div
                  className="flex items-center justify-between gap-3 px-4 py-2.5"
                  style={{ borderBottom: "1px solid var(--harn-border)" }}
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    <div
                      className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px]"
                      style={{
                        background: "var(--harn-canvas)",
                        border: "1px solid var(--harn-border)",
                        color: "var(--harn-fg-2)",
                      }}
                      aria-hidden="true"
                    >
                      {driverKind === "codex" ? <Terminal size={13} /> : <Cpu size={13} />}
                    </div>
                    <h4
                      className="truncate text-[13.5px] font-semibold"
                      style={{ color: "var(--harn-fg)" }}
                    >
                      {driverName}
                    </h4>
                    <span
                      className="rounded-full px-2 py-0.5 text-[11px]"
                      style={{
                        background: "var(--harn-canvas)",
                        border: "1px solid var(--harn-border-subtle)",
                        color: "var(--harn-fg-muted)",
                      }}
                    >
                      {instances.length === 1 ? "1 account" : `${instances.length} accounts`}
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={() => openAddView(driverKind)}
                    aria-label={`Add ${driverName} account`}
                    className="inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] px-2 text-[12px] font-medium hover:bg-[var(--harn-hover)]"
                    style={{
                      border: "1px solid var(--harn-border-subtle)",
                      color: "var(--harn-fg-2)",
                    }}
                  >
                    <Plus size={12} />
                    <span>Add account</span>
                  </button>
                </div>

                <div className="flex flex-col">
                  {instances.map((inst, index) => {
            const health = wb.providerHealthById[inst.id]?.health;
            const bucketsWithWindows = (wb.quotasById[inst.id]?.snapshot?.buckets ?? []).filter(
              (b) => Boolean(b.primary || b.secondary),
            );
            const isLimited = isRateLimited(wb.quotasById[inst.id]?.state);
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

            const home = inst.isolation.mode === "managed" ? inst.isolation.home_dir : undefined;
            const accountQuota = wb.quotasById[inst.id];
            const authGuidance = authGuidanceFromError(health?.state === "unavailable" ? health.error : null);
            const installHint =
              isUnavailable && health.state === "unavailable"
                ? extractInstallHint(health.error.data)
                : null;
            const tier = health?.state === "healthy" ? health.tier : null;
            const plan = tier?.name ?? wb.quotasById[inst.id]?.snapshot?.plan_type;
            const quota = quotaStatus[inst.id];
            const refreshing = quota === "loading";
            const cliVersion = health?.state === "healthy" ? health.cli_version : null;

            return (
              <section
                key={inst.id}
                aria-label={`Provider ${inst.settings.label}`}
                className="flex flex-col gap-3 px-4 py-3.5"
                style={{
                  borderTop: index > 0 ? "1px solid var(--harn-border)" : undefined,
                  boxShadow: isHighlighted ? "inset 2px 0 0 var(--harn-fg)" : undefined,
                }}
              >
                {/* Account Header */}
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span
                        className="truncate text-[13px] font-semibold"
                        style={{ color: "var(--harn-fg)" }}
                      >
                        {inst.settings.label}
                      </span>
                      <span
                        className="rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium"
                        style={{
                          background: "var(--harn-canvas)",
                          border: "1px solid var(--harn-border-subtle)",
                          color: "var(--harn-fg-muted)",
                        }}
                      >
                        {home ? "Isolated" : "Default login"}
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
                      aria-label={`Probe health for ${inst.settings.label}`}
                      title="Re-probe health & models"
                      className="inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                      style={{ color: "var(--harn-fg-2)" }}
                    >
                      <RefreshCw size={12} className={isProbing ? "animate-spin" : ""} />
                    </button>

                    <button type="button" aria-label={`Edit provider ${inst.settings.label}`}
                      className="rounded-md px-2 py-1 text-[12px] hover:bg-[var(--harn-hover)]"
                      onClick={() => {setConfirmRemoveId(null); setEditId(inst.id);}}>Edit</button>
                    <button type="button" aria-label={`Remove provider ${inst.settings.label}`}
                      className="inline-flex h-7 w-7 items-center justify-center rounded-md hover:bg-[var(--harn-hover)]"
                      onClick={() => {setEditId(null); setConfirmRemoveId(inst.id);}}><Trash2 size={12} /></button>
                  </div>
                </div>
                {editId === inst.id && <AccountEditor instance={inst} close={() => setEditId(null)} />}
                {confirmRemoveId === inst.id && <RemoveAccount instance={inst} close={() => setConfirmRemoveId(null)} />}
                {health?.state === "healthy" && health.auth.state === "unauthenticated" && (
                  <div className="rounded-lg bg-[var(--harn-decision-bg)] p-3 text-[var(--harn-decision-fg)]">
                    <AuthInstructions guidance={health.auth.guidance} label={inst.settings.label} />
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
                    {authGuidance && <AuthInstructions guidance={authGuidance} label={inst.settings.label} />}
                    {installHint && (
                      <div className="text-[11.5px]" style={{ color: "var(--harn-fg-2)" }}>
                        {installHint}
                      </div>
                    )}
                  </div>
                )}

                {driverDescriptor(inst.driver_kind).quota_support === "independent" && (
                  <div className="flex flex-col gap-2">
                    <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px]">
                      <span style={{ color: "var(--harn-fg-muted)" }}>
                        {accountQuota?.snapshot_at_ms
                          ? `Updated ${new Date(accountQuota?.snapshot_at_ms).toLocaleString()}`
                          : "Model quotas"}
                      </span>
                      <button
                        type="button"
                        disabled={refreshing || refreshingAll}
                        onClick={() => void refreshQuota(inst.id)}
                        aria-label={`Refresh quota for ${inst.settings.label}`}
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
                {!!accountQuota?.snapshot?.model_groups?.length && (
                  <ModelQuotaGroups groups={accountQuota.snapshot.model_groups} />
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
                    {home ? (
                      <>
                        <span
                          className="harn-mono max-w-[260px] truncate"
                          title={home}
                        >
                          {home}
                        </span>
                        <button
                          type="button"
                          onClick={() => void copyText(`home:${inst.id}`, home!)}
                          aria-label={`Copy home path for ${inst.settings.label}`}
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
              </section>
            );
          })}
        </div>
      )}
    </div>
  );
}
