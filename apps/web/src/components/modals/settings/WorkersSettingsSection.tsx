import { HarnRpcError } from "@/rpc";
import { useState } from "react";
import { Bot, Cpu, Terminal } from "lucide-react";
import type { ProviderInstance } from "@/generated/protocol";
import {
  driverDisplayName,
  driverWorkerProtectionNotes,
  groupProvidersByDriver,
} from "@/lib/driver";
import { useWorkbench } from "@/state/workbenchStore";

function WorkerAccountRow({
  inst,
  divided,
}: {
  inst: ProviderInstance;
  divided: boolean;
}) {
  const { updateProviderAccount } = useWorkbench();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function toggle() {
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      await updateProviderAccount(inst.id, inst.revision, {
        ...inst.settings,
        worker_access: inst.settings.worker_access === "enabled" ? "disabled" : "enabled",
      });
    } catch (err) {
      if (err instanceof HarnRpcError && err.structuredKind?.kind === "provider_conflict") {
        setError("This account changed. Review the latest settings and try again.");
      } else {
        setError(err instanceof Error ? err.message : "Could not update worker access");
      }
    } finally {
      setSaving(false);
    }
  }

  return (
    <div
      className="flex items-center justify-between gap-3 px-4 py-3"
      style={{ borderTop: divided ? "1px solid var(--harn-border-subtle)" : undefined }}
    >
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="truncate text-[13px] font-medium" style={{ color: "var(--harn-fg)" }}>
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
            {inst.isolation.mode === "managed" ? "Isolated" : "Default login"}
          </span>
        </div>
        {error && (
          <div role="alert" className="mt-1 text-[11.5px]" style={{ color: "var(--harn-error-fg)" }}>
            {error}
          </div>
        )}
      </div>

      <button
        type="button"
        role="switch"
        aria-label={`Allow as worker for ${inst.settings.label}`}
        aria-checked={inst.settings.worker_access === "enabled"}
        disabled={saving}
        onClick={() => void toggle()}
        className="flex h-[18px] w-[32px] shrink-0 cursor-pointer items-center rounded-full p-0.5 transition-colors disabled:cursor-not-allowed disabled:opacity-50"
        style={{
          background: inst.settings.worker_access === "enabled" ? "var(--harn-ink-bg)" : "var(--harn-border-strong)",
        }}
      >
        <span
          className={`size-3.5 rounded-full transition-transform ${inst.settings.worker_access === "enabled" ? "translate-x-[14px]" : ""}`}
          style={{
            background: inst.settings.worker_access === "enabled" ? "var(--harn-ink-fg)" : "var(--harn-fg)",
          }}
        />
      </button>
    </div>
  );
}

export function WorkersSettingsSection({ onOpenProviders }: { onOpenProviders: () => void }) {
  const wb = useWorkbench();
  const groups = groupProvidersByDriver(wb.providerInstances);

  return (
    <div className="flex flex-col gap-5">
      <div>
        <h3 className="text-[15px] font-semibold tracking-[-0.015em]" style={{ color: "var(--harn-fg)" }}>
          Workers
        </h3>
        <p className="mt-0.5 text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
          Choose which accounts other threads can dispatch as sub-agent workers. Turning an account
          off blocks only new worker runs; direct chats and running tasks stay unaffected.
        </p>
      </div>

      {groups.length === 0 ? (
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
            <Bot size={16} />
          </div>
          <div>
            <div className="text-[13.5px] font-medium" style={{ color: "var(--harn-fg)" }}>
              No provider accounts configured
            </div>
            <p className="mt-1 max-w-[38ch] text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              Add an account in Providers before configuring worker dispatch access.
            </p>
          </div>
          <button
            type="button"
            onClick={onOpenProviders}
            className="inline-flex h-8 cursor-pointer items-center rounded-[7px] px-3 text-[12.5px] font-medium hover:bg-[var(--harn-hover)]"
            style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
          >
            Open Providers
          </button>
        </div>
      ) : (
        <div className="flex flex-col gap-4">
          {groups.map(({ driverKind, instances }) => {
            const driverName = driverDisplayName(driverKind);
            const notes = driverWorkerProtectionNotes(driverKind);
            const enabledCount = instances.filter((inst) => inst.settings.worker_access === "enabled").length;
            return (
              <section
                key={driverKind}
                aria-label={`${driverName} workers`}
                className="overflow-hidden rounded-[10px]"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border)",
                }}
              >
                <div
                  className="flex flex-col gap-2 px-4 py-3"
                  style={{ borderBottom: "1px solid var(--harn-border)" }}
                >
                  <div className="flex items-center justify-between gap-3">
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
                    </div>
                    <span className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                      {enabledCount} of {instances.length} enabled
                    </span>
                  </div>

                  <div className="flex flex-col gap-0.5 text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                    <div>
                      <span style={{ color: "var(--harn-fg-2)" }}>Read-only</span> ·{" "}
                      <span>{notes.read_only}</span>
                    </div>
                    <div>
                      <span style={{ color: "var(--harn-fg-2)" }}>Isolated write</span> ·{" "}
                      <span>{notes.read_write}</span>
                    </div>
                  </div>
                </div>

                <div className="flex flex-col">
                  {instances.map((inst, index) => (
                    <WorkerAccountRow key={inst.id} inst={inst} divided={index > 0} />
                  ))}
                </div>
              </section>
            );
          })}
        </div>
      )}
    </div>
  );
}
